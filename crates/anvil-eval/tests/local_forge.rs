use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anvil_api::{CheckConclusion, CommissionState, ExternalState, NewCampaign, NewCommission};
use anvild::engine::{Engine, EngineConfig};
use anvild::harness::{Harness, HarnessError, ScriptedHarness, TurnReceipt};
use anvild::sandbox::{
    SandboxError, SandboxHandle, SandboxOperation, SandboxProvider, SandboxSpec,
};
use anvild::store::Store;
use serde_json::json;

use anvil_eval::checks::{CheckRunner, Executor};
use anvil_eval::fixtures::{git, write_file, Fixture, PublicCheck};
use anvil_eval::forge::LocalGitForge;
use anvil_eval::grader::{validate_fixture, Grade};

/// Minimal sandbox double for driving the real engine without podman
/// (mirrors the anvild test fixture; kept local so this crate's tests stand
/// alone).
#[derive(Default)]
struct TestSandbox(std::sync::Mutex<std::collections::BTreeSet<String>>);

fn handle(name: &str) -> SandboxHandle {
    SandboxHandle {
        name: name.into(),
        serve_url: format!("http://{name}/"),
    }
}

fn validate(name: &str) -> Result<(), SandboxError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-');
    if valid {
        Ok(())
    } else {
        Err(SandboxError::InvalidName {
            name: name.to_owned(),
        })
    }
}

impl SandboxProvider for TestSandbox {
    fn start<'a>(&'a self, spec: &'a SandboxSpec) -> SandboxOperation<'a, SandboxHandle> {
        Box::pin(async move {
            validate(&spec.name)?;
            tokio::fs::create_dir_all(&spec.workspace).await?;
            for (path, content) in &spec.files {
                let target = spec.workspace.join(path);
                if let Some(parent) = target.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                tokio::fs::write(target, content).await?;
            }
            self.0.lock().unwrap().insert(spec.name.clone());
            Ok(handle(&spec.name))
        })
    }

    fn handle<'a>(&'a self, name: &'a str) -> SandboxOperation<'a, Option<SandboxHandle>> {
        Box::pin(async move {
            validate(name)?;
            Ok(self.0.lock().unwrap().contains(name).then(|| handle(name)))
        })
    }

    fn destroy<'a>(&'a self, name: &'a str) -> SandboxOperation<'a, ()> {
        Box::pin(async move {
            validate(name)?;
            self.0.lock().unwrap().remove(name);
            Ok(())
        })
    }
}

const CHECK: &str = "suite";
const CHECK_CMD: &str = "test \"$(cat result.txt)\" = ok";

/// A toy fixture: base tree with `result.txt` = "bad" plus an env flake;
/// the public check and the hidden grader both read result.txt, so the
/// fixture is calibrated: base fails, gold (result.txt = ok) passes.
struct ToyFixture {
    fixture: Fixture,
    snapshot: PathBuf,
}

async fn toy_fixture(dir: &Path) -> ToyFixture {
    let fixture_dir = dir.join("fixture");
    std::fs::create_dir_all(fixture_dir.join("env")).unwrap();
    write_file(
        &fixture_dir.join("manifest.json"),
        &json!({
            "instance_id": "toy-1",
            "dataset_revision": "toy-rev-1",
            "repo": "unused",
            "base_commit": "unused",
            "target_ref": "main",
            "obligations": ["make the suite pass"],
            "spec_file": "issue.md",
            "checks": [{"name": CHECK, "command": CHECK_CMD}],
            "grader": {
                "command": CHECK_CMD,
                "hidden_patch": "hidden-tests.patch",
                "timeout_secs": 60,
            },
            "calibrated": true,
        })
        .to_string(),
    )
    .unwrap();
    write_file(&fixture_dir.join("issue.md"), "result.txt must say ok").unwrap();
    write_file(
        &fixture_dir.join("gold.patch"),
        "--- a/result.txt\n+++ b/result.txt\n@@ -1 +1 @@\n-bad\n+ok\n",
    )
    .unwrap();
    write_file(
        &fixture_dir.join("hidden-tests.patch"),
        "--- /dev/null\n+++ b/grade-note.txt\n@@ -0,0 +1 @@\n+hidden\n",
    )
    .unwrap();
    write_file(&fixture_dir.join("env/flake.nix"), "{}\n").unwrap();

    let snapshot = dir.join("snapshot");
    std::fs::create_dir_all(&snapshot).unwrap();
    write_file(&snapshot.join("result.txt"), "bad\n").unwrap();
    write_file(&snapshot.join("flake.nix"), "{}\n").unwrap();
    git(
        &["init", "--quiet", "--initial-branch=main"],
        Some(&snapshot),
    )
    .await
    .unwrap();
    git(&["add", "-A"], Some(&snapshot)).await.unwrap();
    git(
        &[
            "-c",
            "user.name=toy",
            "-c",
            "user.email=toy@invalid",
            "commit",
            "--quiet",
            "-m",
            "toy base",
        ],
        Some(&snapshot),
    )
    .await
    .unwrap();

    ToyFixture {
        fixture: Fixture::load(&fixture_dir).unwrap(),
        snapshot,
    }
}

/// One rollout's scratch assembly: store, seeded commission, forge, and
/// check runner — the pieces the deterministic tests drive directly against
/// the real engine.
struct Assembly {
    store: Store,
    engine: Engine,
    runner: CheckRunner,
    harness: ScriptedHarness,
    remote: PathBuf,
    branch: String,
    commission: anvil_api::CommissionId,
    dir: tempfile::TempDir,
}

fn receipt(tokens: i64) -> Result<TurnReceipt, HarnessError> {
    Ok(TurnReceipt {
        session: "s-1".into(),
        tokens: Some(tokens),
    })
}

async fn assemble(
    toy: &ToyFixture,
    script: Vec<Result<TurnReceipt, HarnessError>>,
    results_name: &str,
) -> Assembly {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_memory().await.unwrap();
    let remote = dir.path().join("state/workspaces/toy-1/remote.git");
    let verify_root = dir.path().join("verify");
    std::fs::create_dir_all(&verify_root).unwrap();

    let campaign = store
        .insert_campaign(NewCampaign {
            name: "toy".into(),
            slug: "eval".into(),
            context: String::new(),
            strategy: json!({}),
        })
        .await
        .unwrap();
    let commission = store
        .insert_commission(NewCommission {
            campaign_id: campaign,
            title: "toy-1".into(),
            slug: "toy-1".into(),
            spec: "result.txt must say ok".into(),
            repo: remote.display().to_string(),
            target_ref: "main".into(),
            target_sha: String::new(),
            wave: 1,
            budget: json!({}),
            strategy: json!({}),
        })
        .await
        .unwrap();
    store
        .insert_obligation(commission, "make the suite pass")
        .await
        .unwrap();

    let runner = CheckRunner::open(
        toy.fixture.manifest.checks.clone(),
        Executor::Host,
        &remote,
        &verify_root,
        Duration::from_secs(60),
        &dir.path().join(results_name),
    )
    .unwrap();
    let forge = Arc::new(LocalGitForge::new(&toy.snapshot, &remote, runner.clone()));
    let harness = ScriptedHarness::new(script);
    let engine = Engine::new(
        store.clone(),
        EngineConfig {
            state_dir: dir.path().join("state"),
            daemon_url: "http://127.0.0.1:8788".into(),
            ..EngineConfig::default()
        },
    )
    .with_forge(forge)
    .with_sandbox(Arc::new(TestSandbox::default()))
    .with_harness(Arc::new(Harness::Scripted(harness.clone())));

    Assembly {
        store,
        engine,
        runner,
        harness,
        remote,
        branch: "anvil/eval/toy-1".into(),
        commission,
        dir,
    }
}

impl Assembly {
    /// External state through the engine's own forge call.
    async fn engine_external(&self) -> ExternalState {
        let commission = self
            .store
            .commission(self.commission)
            .await
            .unwrap()
            .unwrap();
        self.engine
            .external_state(&commission)
            .await
            .expect("external state")
    }
}

/// Play the agent: clone the remote, edit, commit, push to the work branch.
async fn agent_push(remote: &Path, branch: &str, result: &str, message: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().display().to_string();
    git(
        &["clone", "--quiet", &remote.display().to_string(), &target],
        None,
    )
    .await
    .unwrap();
    git(
        &[
            "checkout",
            "--quiet",
            "--track",
            &format!("origin/{branch}"),
        ],
        Some(dir.path()),
    )
    .await
    .unwrap();
    write_file(&dir.path().join("result.txt"), &format!("{result}\n")).unwrap();
    git(&["add", "-A"], Some(dir.path())).await.unwrap();
    git(
        &[
            "-c",
            "user.name=agent",
            "-c",
            "user.email=agent@invalid",
            "commit",
            "--quiet",
            "-m",
            message,
        ],
        Some(dir.path()),
    )
    .await
    .unwrap();
    git(
        &[
            "push",
            "--quiet",
            "origin",
            &format!("HEAD:refs/heads/{branch}"),
        ],
        Some(dir.path()),
    )
    .await
    .unwrap();
    git(&["rev-parse", "HEAD"], Some(dir.path())).await.unwrap()
}

async fn wait_for_results(runner: &CheckRunner, sha: &str) -> Vec<anvil_api::CheckStatus> {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(statuses) = runner.peek(sha).await {
                return statuses;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("verification should land")
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(30)).await;
}

/// The full deterministic scenario: a pushed SHA fails a public check, the
/// loop reprompts with the named gap, a new SHA goes green, and the
/// commission reaches needs-review — all against a real bare remote with
/// real executed checks.
#[tokio::test]
async fn pushed_sha_failing_checks_reprompts_then_new_sha_converges() {
    let toy_dir = tempfile::tempdir().unwrap();
    let toy = toy_fixture(toy_dir.path()).await;
    let assembly = assemble(
        &toy,
        vec![receipt(1_000), receipt(1_000), receipt(1_000)],
        "check-results.json",
    )
    .await;

    // Admission provisions the isolated bare remote and cuts the branch.
    let report = assembly.engine.tick().await.unwrap();
    assert_eq!(report.admitted, 1);
    let commission = assembly
        .store
        .commission(assembly.commission)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(commission.state, CommissionState::Active);
    assert_eq!(commission.branch, assembly.branch);
    assert_eq!(commission.pr_number, Some(1));
    settle().await;

    // No work yet: the seed-only branch reports no work present, and the
    // declared checks read PENDING until the base verification lands — the
    // base itself fails them (calibrated), so either is honest; absent
    // never (absent would read as green).
    let state = assembly.engine_external().await;
    assert!(!state.work_present);
    assert_eq!(state.checks.len(), 1);
    assert_ne!(state.checks[0].conclusion, CheckConclusion::Pass);

    // The agent pushes SHA A — the suite still fails it.
    let sha_a = agent_push(
        &assembly.remote,
        &assembly.branch,
        "still-bad",
        "attempt one",
    )
    .await;
    let state = assembly.engine_external().await;
    assert!(state.work_present, "a push is observed as work present");
    let statuses = wait_for_results(&assembly.runner, &sha_a).await;
    assert_eq!(statuses[0].conclusion, CheckConclusion::Fail);

    // Claim done on the failing SHA: the loop must reprompt with the gap.
    assembly
        .store
        .claim_done(assembly.commission, None)
        .await
        .unwrap();
    let gaps = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            assembly.engine.tick().await.unwrap();
            let gaps = assembly
                .store
                .recent_commission_events(assembly.commission, "gap-detected", 0, 10)
                .await
                .unwrap();
            if gaps.is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            return gaps;
        }
    })
    .await
    .expect("the failing check should produce a gap");
    assert_eq!(
        gaps[0]["gaps"],
        json!([format!("check failed: {CHECK}")]),
        "the gap names the failed public check"
    );
    settle().await;
    let received = assembly.harness.received.lock().unwrap().clone();
    assert!(
        received.len() >= 2,
        "the gap must have triggered a reprompt turn"
    );
    assert!(received[1].1.contains(&format!("check failed: {CHECK}")));

    // A new SHA goes green and converges to needs-review.
    let sha_b = agent_push(&assembly.remote, &assembly.branch, "ok", "fix the suite").await;
    let _ = assembly.engine_external().await;
    let statuses = wait_for_results(&assembly.runner, &sha_b).await;
    assert_eq!(statuses[0].conclusion, CheckConclusion::Pass);
    assembly
        .store
        .claim_done(assembly.commission, None)
        .await
        .unwrap();
    let converged = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            assembly.engine.tick().await.unwrap();
            let commission = assembly
                .store
                .commission(assembly.commission)
                .await
                .unwrap()
                .unwrap();
            if commission.state == CommissionState::NeedsReview {
                return commission;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a green SHA converges");
    assert_eq!(converged.state, CommissionState::NeedsReview);

    let attention = assembly.store.open_attention().await.unwrap();
    assert_eq!(attention[0].kind, anvil_api::AttentionKind::ReviewReady);

    // Results stay pinned to their SHAs: A red, B green, never conflated.
    assert_eq!(
        assembly.runner.peek(&sha_a).await.unwrap()[0].conclusion,
        CheckConclusion::Fail
    );
    assert_eq!(
        assembly.runner.peek(&sha_b).await.unwrap()[0].conclusion,
        CheckConclusion::Pass
    );
}

/// A green result for SHA A must never converge SHA B — including after a
/// restart that reloads persisted results.
#[tokio::test]
async fn a_green_result_for_one_sha_cannot_converge_another_after_restart() {
    let toy_dir = tempfile::tempdir().unwrap();
    let toy = toy_fixture(toy_dir.path()).await;
    let assembly = assemble(
        &toy,
        vec![
            receipt(1_000),
            receipt(1_000),
            receipt(1_000),
            receipt(1_000),
        ],
        "check-results.json",
    )
    .await;

    assembly.engine.tick().await.unwrap();
    settle().await;

    // SHA A goes green: observation triggers its verification, then the
    // result lands and is persisted.
    let sha_a = agent_push(&assembly.remote, &assembly.branch, "ok", "good fix").await;
    let _ = assembly.engine_external().await;
    let statuses = wait_for_results(&assembly.runner, &sha_a).await;
    assert_eq!(statuses[0].conclusion, CheckConclusion::Pass);

    // A restart: a fresh check runner over the same results file — the
    // persisted green survives, but only for A.
    let restarted = CheckRunner::open(
        toy.fixture.manifest.checks.clone(),
        Executor::Host,
        &assembly.remote,
        &assembly.dir.path().join("verify"),
        Duration::from_secs(60),
        &assembly.dir.path().join("check-results.json"),
    )
    .unwrap();
    assert_eq!(
        restarted.peek(&sha_a).await.unwrap()[0].conclusion,
        CheckConclusion::Pass,
        "the restart reloads the recorded green for A"
    );

    // The agent pushes SHA B, which is bad again.
    let sha_b = agent_push(&assembly.remote, &assembly.branch, "bad", "regress").await;
    assert_ne!(sha_a, sha_b);

    // The restarted forge observes the new head: PENDING, never A's green.
    let forge = LocalGitForge::new(&toy.snapshot, &assembly.remote, restarted.clone());
    let target = git(&["rev-parse", "refs/heads/main"], Some(&assembly.remote))
        .await
        .unwrap();
    let state = forge
        .observe(&assembly.branch, "main", &target)
        .await
        .unwrap();
    assert!(
        state
            .checks
            .iter()
            .all(|c| c.conclusion == CheckConclusion::Pending),
        "a new SHA starts PENDING even though A's green is on disk: {:?}",
        state.checks
    );

    // Wait for B's own verification: red. A's green never transfers.
    let statuses = wait_for_results(&restarted, &sha_b).await;
    assert_eq!(statuses[0].conclusion, CheckConclusion::Fail);
    assert_eq!(
        restarted.peek(&sha_a).await.unwrap()[0].conclusion,
        CheckConclusion::Pass,
        "A's result is untouched by B's verification"
    );
    let resumed_forge = LocalGitForge::resume(
        &toy.snapshot,
        &assembly.remote,
        restarted,
        anvild::forge::Provisioned {
            target_sha: target,
            branch: assembly.branch.clone(),
            pr_number: 1,
        },
    );
    let resumed_engine = Engine::new(
        assembly.store.clone(),
        EngineConfig {
            state_dir: assembly.dir.path().join("state"),
            ..EngineConfig::default()
        },
    )
    .with_forge(Arc::new(resumed_forge))
    .with_sandbox(Arc::new(TestSandbox::default()))
    .with_harness(Arc::new(Harness::Scripted(ScriptedHarness::new(vec![
        receipt(1),
    ]))));
    assembly
        .store
        .claim_done(assembly.commission, None)
        .await
        .unwrap();
    resumed_engine.tick().await.unwrap();
    assert_eq!(
        assembly
            .store
            .commission(assembly.commission)
            .await
            .unwrap()
            .unwrap()
            .state,
        CommissionState::Active,
        "the restarted engine must evaluate B, never A's green"
    );
}

/// Repeat isolation: two rollouts over one fixture share nothing — remotes,
/// databases, and results are per-rollout.
#[tokio::test]
async fn repeats_over_one_fixture_are_isolated() {
    let toy_dir = tempfile::tempdir().unwrap();
    let toy = toy_fixture(toy_dir.path()).await;

    let first = assemble(&toy, vec![receipt(1_000)], "r1-checks.json").await;
    let second = assemble(&toy, vec![receipt(1_000)], "r2-checks.json").await;

    first.engine.tick().await.unwrap();
    second.engine.tick().await.unwrap();
    settle().await;

    let sha = agent_push(&first.remote, &first.branch, "ok", "first rollout works").await;
    let _ = first.engine_external().await;
    wait_for_results(&first.runner, &sha).await;

    let first_state = first.engine_external().await;
    let second_state = second.engine_external().await;
    assert!(
        first_state.work_present,
        "the push is visible in rollout one"
    );
    assert!(
        !second_state.work_present,
        "rollout two's remote is untouched"
    );
    assert_ne!(first.remote, second.remote);
    assert!(
        second.runner.peek(&sha).await.is_none(),
        "rollout two has no results for rollout one's SHA"
    );
}

/// Exported patches carry the agent's source change but never the fixture's
/// environment files, and a seed-only rollout records no-patch explicitly.
#[tokio::test]
async fn patch_extraction_excludes_env_and_no_patch_is_explicit() {
    let toy_dir = tempfile::tempdir().unwrap();
    let toy = toy_fixture(toy_dir.path()).await;
    let assembly = assemble(&toy, vec![], "check-results.json").await;
    assembly.engine.tick().await.unwrap();

    // No work: the grade records no-patch rather than running.
    let head = git(
        &["rev-parse", &format!("refs/heads/{}", assembly.branch)],
        Some(&assembly.remote),
    )
    .await
    .unwrap();
    let (report, patch) = anvil_eval::grader::grade(
        &toy.fixture,
        &Executor::Host,
        &assembly.remote,
        &assembly.dir.path().join("verify"),
        &git(&["rev-parse", "refs/heads/main"], Some(&assembly.remote))
            .await
            .unwrap(),
        &head,
        false,
    )
    .await
    .unwrap();
    assert_eq!(report.grade, Grade::NoPatch);
    assert!(patch.is_none());

    // Work that also touches the environment: the export drops flake.nix.
    agent_push(&assembly.remote, &assembly.branch, "ok", "fix plus env").await;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().display().to_string();
    git(
        &[
            "clone",
            "--quiet",
            &assembly.remote.display().to_string(),
            &target,
        ],
        None,
    )
    .await
    .unwrap();
    git(
        &[
            "checkout",
            "--quiet",
            "--track",
            &format!("origin/{}", assembly.branch),
        ],
        Some(dir.path()),
    )
    .await
    .unwrap();
    write_file(&dir.path().join("flake.nix"), "# agent-tampered\n").unwrap();
    git(&["add", "-A"], Some(dir.path())).await.unwrap();
    git(
        &[
            "-c",
            "user.name=agent",
            "-c",
            "user.email=agent@invalid",
            "commit",
            "--quiet",
            "-m",
            "touch env",
        ],
        Some(dir.path()),
    )
    .await
    .unwrap();
    git(
        &[
            "push",
            "--quiet",
            "origin",
            &format!("HEAD:refs/heads/{}", assembly.branch),
        ],
        Some(dir.path()),
    )
    .await
    .unwrap();

    let forge = LocalGitForge::new(&toy.snapshot, &assembly.remote, assembly.runner.clone());
    let patch = forge.export_patch(&assembly.branch).await.unwrap();
    assert!(patch.contains("result.txt"));
    assert!(
        !patch.contains("flake.nix"),
        "the graded patch excludes the env"
    );

    // And the grader accepts the source-only patch over base + hidden.
    let head = forge.branch_head(&assembly.branch).await.unwrap();
    // A subsequent push must not change the already frozen grading subject.
    agent_push(&assembly.remote, &assembly.branch, "regressed", "late push").await;
    let (report, patch) = anvil_eval::grader::grade(
        &toy.fixture,
        &Executor::Host,
        &assembly.remote,
        &assembly.dir.path().join("verify"),
        &git(&["rev-parse", "refs/heads/main"], Some(&assembly.remote))
            .await
            .unwrap(),
        &head,
        true,
    )
    .await
    .unwrap();
    assert_eq!(report.grade, Grade::Pass);
    assert!(patch.unwrap().contains("result.txt"));
}

/// A verification that outruns its bound reads as a failed check, never as
/// green.
#[tokio::test]
async fn a_timed_out_verification_is_a_failed_check_not_green() {
    let dir = tempfile::tempdir().unwrap();
    let toy = toy_fixture(dir.path()).await;
    let sha = git(&["rev-parse", "HEAD"], Some(&toy.snapshot))
        .await
        .unwrap();
    let runner = CheckRunner::open(
        vec![PublicCheck {
            name: "slow".into(),
            command: "sleep 3".into(),
        }],
        Executor::Host,
        &toy.snapshot,
        dir.path(),
        Duration::from_millis(150),
        &dir.path().join("results.json"),
    )
    .unwrap();
    let statuses = runner.results_for(&sha).await;
    assert_eq!(statuses[0].conclusion, CheckConclusion::Pending);
    let landed = wait_for_results(&runner, &sha).await;
    assert_eq!(landed[0].name, "slow");
    assert_eq!(landed[0].conclusion, CheckConclusion::Fail);
}

/// The grader is honest in both directions: the pristine baseline fails,
/// the gold patch passes — the fixture's own calibration proof.
#[tokio::test]
async fn the_grader_rejects_baseline_and_accepts_gold() {
    let toy_dir = tempfile::tempdir().unwrap();
    let toy = toy_fixture(toy_dir.path()).await;
    let env_root = toy_dir.path().join("validate");
    let validation = validate_fixture(
        &toy.fixture,
        &Executor::Host,
        &toy.snapshot,
        &env_root,
        true,
    )
    .await
    .unwrap();
    assert!(validation.ok, "{:?}", validation);
    assert_eq!(validation.gold.grade, Grade::Pass);
    assert_eq!(validation.baseline.grade, Grade::Fail);
    assert!(validation
        .public_checks_baseline
        .iter()
        .all(|check| check.conclusion != "success"));
    assert!(validation
        .public_checks_gold
        .iter()
        .all(|check| check.conclusion == "success"));
}
