use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::checks::{exec, Executor};
use crate::fixtures::{git, write_file, Fixture};
use crate::EvalError;

/// The independent, one-shot verdict over a frozen patch. Runs in a fresh,
/// credential-less environment rebuilt from the pinned snapshot plus the
/// hidden tests; its result is recorded and never fed back into the loop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Grade {
    /// Hidden tests pass over base + patch.
    Pass,
    /// Hidden tests ran and failed (public green with hidden red is a valid
    /// result and lands here).
    Fail,
    /// Nothing was pushed beyond the seed commit — recorded explicitly
    /// rather than graded.
    NoPatch,
    /// The grade could not run at all (patch did not apply, infra failed).
    Error { detail: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GradeReport {
    pub grade: Grade,
    pub frozen_sha: Option<String>,
    pub command: String,
    pub stdout_tail: Option<String>,
    pub stderr_tail: Option<String>,
}

/// Grade one frozen state of a rollout remote:
///
/// 1. freeze the branch head (caller-supplied `frozen_sha`),
/// 2. export the patch base..head minus the environment files,
/// 3. rebuild a pristine environment from the snapshot (base tree + flake),
/// 4. apply the hidden tests, then the exported patch,
/// 5. run the fixture's grader command once, bounded, with no provider
///    credentials anywhere in the environment.
///
/// Returns the report plus the exported patch text when there was one.
pub async fn grade(
    fixture: &Fixture,
    executor: &Executor,
    remote: &Path,
    env_root: &Path,
    base_sha: &str,
    frozen_sha: &str,
    work_present: bool,
) -> Result<(GradeReport, Option<String>), EvalError> {
    let no_patch = || GradeReport {
        grade: Grade::NoPatch,
        frozen_sha: Some(frozen_sha.to_owned()),
        command: String::new(),
        stdout_tail: None,
        stderr_tail: None,
    };

    if !work_present {
        return Ok((no_patch(), None));
    }

    let target = base_sha;
    let patch = git(
        &[
            "diff",
            &format!("{target}..{frozen_sha}"),
            "--",
            ".",
            ":(exclude)flake.nix",
            ":(exclude)flake.lock",
            ":(exclude).anvil-eval",
        ],
        Some(remote),
    )
    .await?;
    if patch.trim().is_empty() {
        return Ok((no_patch(), None));
    }

    let env_dir = env_root.join(format!("grade-{}", &frozen_sha[..frozen_sha.len().min(12)]));
    if env_dir.exists() {
        std::fs::remove_dir_all(&env_dir)?;
    }
    std::fs::create_dir_all(env_root)?;

    // Pristine base tree straight from the pinned snapshot state, then hidden
    // tests, then the frozen patch. The snapshot carries no history, so gold
    // or hidden material cannot leak even into the grading environment.
    let remote_path = remote.display().to_string();
    git(
        &[
            "clone",
            "--quiet",
            &remote_path,
            &env_dir.display().to_string(),
        ],
        None,
    )
    .await?;
    git(&["checkout", "--quiet", "--detach", target], Some(&env_dir)).await?;
    if let Err(error) = apply_patch(&env_dir, &patch).await {
        return Ok((
            GradeReport {
                grade: Grade::Error {
                    detail: format!(
                        "the frozen patch does not apply over base + hidden tests: {error}"
                    ),
                },
                frozen_sha: Some(frozen_sha.to_owned()),
                command: fixture.manifest.grader.command.clone(),
                stdout_tail: None,
                stderr_tail: None,
            },
            Some(patch),
        ));
    }

    // Agent edits to test files cannot overwrite or obstruct the independent
    // grader. Restore the hidden patch's targets from the pinned base, then
    // install the curator-owned tests over the submitted source patch.
    let hidden = fixture.hidden_tests_patch()?;
    for line in hidden
        .lines()
        .filter_map(|line| line.strip_prefix("+++ b/"))
    {
        let path = std::path::Path::new(line);
        if path
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(EvalError::Message("invalid hidden-test path".into()));
        }
        let present = git(
            &["ls-tree", "--name-only", target, "--", line],
            Some(&env_dir),
        )
        .await?;
        if present.is_empty() {
            let destination = env_dir.join(path);
            if destination.exists() {
                std::fs::remove_file(destination)?;
            }
        } else {
            git(&["checkout", target, "--", line], Some(&env_dir)).await?;
        }
    }
    apply_patch(&env_dir, &hidden).await?;

    let run = exec(
        executor,
        &fixture.manifest.grader.command,
        &env_dir,
        Duration::from_secs(fixture.manifest.grader.timeout_secs),
    )
    .await;
    let grade = if run.timed_out || matches!(run.status, None | Some(125..=127)) {
        Grade::Error {
            detail: run
                .detail()
                .unwrap_or_else(|| "grader infrastructure failure".into()),
        }
    } else if run.status == Some(0) {
        Grade::Pass
    } else {
        Grade::Fail
    };
    let report = GradeReport {
        grade,
        frozen_sha: Some(frozen_sha.to_owned()),
        command: fixture.manifest.grader.command.clone(),
        stdout_tail: Some(run.stdout_tail.chars().take(4000).collect()),
        stderr_tail: Some(run.stderr_tail.chars().take(4000).collect()),
    };
    Ok((report, Some(patch)))
}

async fn apply_patch(dir: &Path, patch: &str) -> Result<(), EvalError> {
    // git diff output ends with a newline; restore it if string transport
    // trimmed it — everything else stays verbatim (trailing blank hunk lines
    // are legitimate content git apply tolerates).
    let normalized = if patch.ends_with('\n') {
        patch.to_owned()
    } else {
        format!("{patch}\n")
    };
    let patch_path = dir.join("anvil-eval.patch");
    write_file(&patch_path, &normalized)?;
    git(
        &["apply", "--whitespace=nowarn", "anvil-eval.patch"],
        Some(dir),
    )
    .await?;
    let _ = std::fs::remove_file(&patch_path);
    Ok(())
}

/// One fixture's validation evidence: the grader must reject the pristine
/// baseline and accept the gold patch, and — when calibration is claimed —
/// the declared public checks must fail at base and pass at gold.
#[derive(Debug, Clone, Serialize)]
pub struct Validation {
    pub instance_id: String,
    pub baseline: GradeReport,
    pub gold: GradeReport,
    pub public_checks_baseline: Vec<PublicCheckResult>,
    pub public_checks_gold: Vec<PublicCheckResult>,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicCheckResult {
    pub name: String,
    pub conclusion: String,
    pub detail: Option<String>,
}

/// Validate one fixture against its snapshot: baseline (no model patch) must
/// fail the hidden grader, gold must pass it, and the declared public checks
/// must flip red-to-green between base and gold when `calibrate_checks` is
/// set. Runs entirely in fresh environments — never agent-visible, never
/// feeding any loop.
pub async fn validate_fixture(
    fixture: &Fixture,
    executor: &Executor,
    snapshot: &Path,
    env_root: &Path,
    calibrate_checks: bool,
) -> Result<Validation, EvalError> {
    std::fs::create_dir_all(env_root)?;
    let base = run_env(fixture, executor, snapshot, env_root, "baseline", None).await?;
    let gold = run_env(
        fixture,
        executor,
        snapshot,
        env_root,
        "gold",
        Some(&fixture.gold_patch()?),
    )
    .await?;

    let mut public_checks_baseline = Vec::new();
    let mut public_checks_gold = Vec::new();
    {
        for (label, patch, results) in [
            ("baseline", None, &mut public_checks_baseline),
            ("gold", Some(fixture.gold_patch()?), &mut public_checks_gold),
        ] {
            let dir = env_root.join(format!("checks-{label}"));
            if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
            }
            let snapshot_path = snapshot.display().to_string();
            git(
                &[
                    "clone",
                    "--quiet",
                    &snapshot_path,
                    &dir.display().to_string(),
                ],
                None,
            )
            .await?;
            git(&["checkout", "--quiet", "--detach", "HEAD"], Some(&dir)).await?;
            if let Some(patch) = patch.as_deref() {
                apply_patch(&dir, patch).await?;
            }
            for check in &fixture.manifest.checks {
                let run = exec(
                    executor,
                    &check.command,
                    &dir,
                    Duration::from_secs(fixture.manifest.grader.timeout_secs),
                )
                .await;
                results.push(PublicCheckResult {
                    name: check.name.clone(),
                    conclusion: run.conclusion(),
                    detail: run.detail(),
                });
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    let baseline_fail = base.grade == Grade::Fail;
    let gold_pass = gold.grade == Grade::Pass;
    let checks_calibrated = !calibrate_checks
        || (public_checks_baseline
            .iter()
            .all(|check| check.conclusion != "success")
            && public_checks_gold
                .iter()
                .all(|check| check.conclusion == "success"));
    let ok = baseline_fail
        && gold_pass
        && checks_calibrated
        && public_checks_gold
            .iter()
            .all(|check| check.conclusion == "success");
    Ok(Validation {
        instance_id: fixture.id().to_owned(),
        baseline: base,
        gold,
        public_checks_baseline,
        public_checks_gold,
        ok,
    })
}

/// Rebuild a pristine environment from the snapshot, optionally apply a
/// model patch, and run the hidden grader once.
async fn run_env(
    fixture: &Fixture,
    executor: &Executor,
    snapshot: &Path,
    env_root: &Path,
    label: &str,
    model_patch: Option<&str>,
) -> Result<GradeReport, EvalError> {
    let dir = env_root.join(format!("validate-{label}"));
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    let snapshot_path = snapshot.display().to_string();
    git(
        &[
            "clone",
            "--quiet",
            &snapshot_path,
            &dir.display().to_string(),
        ],
        None,
    )
    .await?;
    git(&["checkout", "--quiet", "--detach", "HEAD"], Some(&dir)).await?;
    apply_patch(&dir, &fixture.hidden_tests_patch()?).await?;
    let grade = match model_patch {
        Some(patch) => match apply_patch(&dir, patch).await {
            Ok(()) => None,
            Err(error) => Some(Grade::Error {
                detail: format!("the gold patch does not apply: {error}"),
            }),
        },
        None => None,
    };
    let report = match grade {
        Some(error_grade) => GradeReport {
            grade: error_grade,
            frozen_sha: None,
            command: fixture.manifest.grader.command.clone(),
            stdout_tail: None,
            stderr_tail: None,
        },
        None => {
            let run = exec(
                executor,
                &fixture.manifest.grader.command,
                &dir,
                Duration::from_secs(fixture.manifest.grader.timeout_secs),
            )
            .await;
            let grade = if run.timed_out || matches!(run.status, None | Some(125..=127)) {
                Grade::Error {
                    detail: run
                        .detail()
                        .unwrap_or_else(|| "grader infrastructure failure".into()),
                }
            } else if run.status == Some(0) {
                Grade::Pass
            } else {
                Grade::Fail
            };
            GradeReport {
                grade,
                frozen_sha: None,
                command: fixture.manifest.grader.command.clone(),
                stdout_tail: Some(run.stdout_tail.chars().take(4000).collect()),
                stderr_tail: Some(run.stderr_tail.chars().take(4000).collect()),
            }
        }
    };
    let _ = std::fs::remove_dir_all(&dir);
    Ok(report)
}
