use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anvil_api::{CommissionState, NewCampaign, NewCommission};
use anvild::engine::{Engine, EngineConfig};
use anvild::harness::{Harness, OpencodeHarness};
use anvild::sandbox::{PodmanProvider, SandboxProvider};
use anvild::store::Store;
use serde_json::{json, Value};

use crate::checks::{CheckRunner, Executor};
use crate::forge::LocalGitForge;
use crate::grader::grade;
use crate::report::{
    Artifacts, AttemptSpend, AttentionRecord, BudgetConfig, CampaignReport, ConfigAggregate,
    ConfigIdentity, GapEvent, Outcome, PublicCheckOutcome, RolloutRecord, Spend, TaskIdentity,
    UnrunPair,
};
use crate::EvalError;

/// Everything one rollout needs. The runner seeds a provisioned commission
/// in scratch state and drives the production engine directly — this
/// measures post-admission convergence, not GitHub admission or PR
/// shepherding.
pub struct RolloutOptions {
    pub fixture: crate::fixtures::Fixture,
    pub snapshot: PathBuf,
    pub rollout_dir: PathBuf,
    pub campaign: String,
    pub config: ConfigIdentity,
    pub repeat: u32,
    pub budget: BudgetConfig,
    pub executor: Executor,
    pub sandbox_image: String,
    /// Contents of the opencode auth json, onboarded into the scratch store
    /// through the same credential path `anvil auth add` uses. `None` blocks
    /// the live run explicitly.
    pub auth_json: Option<String>,
    pub tick_interval: Duration,
    pub code_revision: String,
}

/// Run one rollout end to end: seed, drive the loop to a stop condition,
/// freeze the final SHA, grade it once, and write the record. Operator-local
/// state is never touched — the rollout dir is the rollout's own scratch
/// (own db, own workspace roots, own bare remote).
pub async fn run_rollout(opts: RolloutOptions) -> Result<RolloutRecord, EvalError> {
    ensure_private_grader_isolated(&opts.sandbox_image).await?;
    let started = Instant::now();
    let RolloutOptions {
        fixture,
        snapshot,
        rollout_dir,
        campaign,
        config,
        repeat,
        budget,
        executor,
        sandbox_image,
        auth_json,
        tick_interval,
        code_revision,
    } = opts;

    std::fs::create_dir_all(&rollout_dir)?;
    let rollout_dir = rollout_dir.canonicalize()?;
    // A repeat always owns fresh state. Refuse reuse rather than silently
    // reopening a prior database or resetting an existing remote.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(rollout_dir.join("rollout.started"))?;
    let state_dir = rollout_dir.join("state");
    std::fs::create_dir_all(state_dir.join("workspaces"))?;
    let verify_root = rollout_dir.join("verify");
    std::fs::create_dir_all(&verify_root)?;

    let campaign_slug = "eval".to_owned();
    let commission_slug = fixture.slug();
    let workspace = state_dir.join("workspaces").join(&commission_slug);
    let remote = workspace.join("remote.git");
    let branch = format!("anvil/{campaign_slug}/{commission_slug}");

    // Provider credentials through the authorized onboarding path: the same
    // store call `anvil auth add` lands on, aimed at this scratch store.
    let strategy = config.strategy.clone();
    let auth_name = strategy
        .get("opencode_auth")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(name) = &auth_name {
        if auth_json.is_none() {
            return Err(EvalError::Message(format!(
                "live run blocked: strategy names opencode_auth {name:?} but no auth json was provided (pass --auth-json or set OPENCODE_AUTH_JSON_FILE)"
            )));
        }
    }

    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| EvalError::Message(format!("scratch key: {e}")))?;
    let key_hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut key_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(rollout_dir.join("secret.key"))?;
    key_file.write_all(key_hex.as_bytes())?;
    let store = Store::open(&rollout_dir.join("anvil.db")).await?;
    let campaign_id = store
        .insert_campaign(NewCampaign {
            name: campaign.clone(),
            slug: campaign_slug.clone(),
            context: String::new(),
            strategy: strategy.clone(),
        })
        .await?;
    let commission_id = store
        .insert_commission(NewCommission {
            campaign_id,
            title: fixture.manifest.instance_id.clone(),
            slug: commission_slug.clone(),
            spec: fixture.spec()?,
            repo: remote.display().to_string(),
            target_ref: fixture.manifest.target_ref.clone(),
            target_sha: String::new(),
            wave: 1,
            budget: json!({
                "turns": budget.turns,
                "tokens": budget.tokens,
            }),
            strategy: json!({}),
        })
        .await?;
    // Preserve the public issue verbatim as the durable obligation. Curator
    // interpretations (which may reflect knowledge of gold) never enter the
    // agent prompt.
    store
        .insert_obligation(commission_id, &fixture.spec()?)
        .await?;
    if let (Some(name), Some(auth_json)) = (&auth_name, &auth_json) {
        store
            .put_credential(&format!("opencode-auth:{name}"), auth_json)
            .await?;
    }

    let check_runner = CheckRunner::open(
        fixture.manifest.checks.clone(),
        executor.clone(),
        &remote,
        &verify_root,
        Duration::from_secs(fixture.manifest.grader.timeout_secs),
        &rollout_dir.join("check-results.json"),
    )?;
    let forge = Arc::new(LocalGitForge::new(&snapshot, &remote, check_runner.clone()));

    // The sandbox-facing signal path: anvilctl inside the sandbox reaches
    // this ephemeral listener, exactly as it reaches the production daemon.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| EvalError::Message(format!("cannot bind the signal listener: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| EvalError::Message(format!("no signal listener address: {e}")))?
        .port();
    let router_store = store.clone();
    let signal_server = tokio::spawn(async move {
        let _ = axum::serve(listener, anvild::http::router(router_store)).await;
    });

    let engine = Engine::new(
        store.clone(),
        EngineConfig {
            state_dir: state_dir.clone(),
            daemon_url: format!("http://10.0.2.2:{port}"),
            sandbox_image: sandbox_image.clone(),
            ..EngineConfig::default()
        },
    )
    .with_forge(forge.clone())
    .with_sandbox(Arc::new(PodmanProvider::default()) as Arc<dyn SandboxProvider>)
    .with_harness(Arc::new(Harness::Opencode(OpencodeHarness::new())));

    // Drive the cadence tick until a stop condition or the wall clock.
    let deadline = Duration::from_secs(budget.deadline_mins * 60);
    let mut stop_reason = String::new();
    let mut final_state = CommissionState::Pending;
    let drive = tokio::time::timeout(deadline, async {
        loop {
            engine
                .tick()
                .await
                .map_err(|e| EvalError::Message(format!("engine tick failed: {e}")))?;
            let commission = store
                .commission(commission_id)
                .await?
                .ok_or_else(|| EvalError::Message("the commission vanished".into()))?;
            final_state = commission.state.clone();
            match &final_state {
                CommissionState::NeedsReview => {
                    stop_reason = "needs-review".into();
                    return Ok::<(), EvalError>(());
                }
                CommissionState::Escalated { .. } => {
                    stop_reason = "escalated".into();
                    return Ok(());
                }
                CommissionState::Failed { .. } => {
                    stop_reason = "failed".into();
                    return Ok(());
                }
                CommissionState::Cancelled => {
                    stop_reason = "cancelled".into();
                    return Ok(());
                }
                _ => {}
            }
            tokio::time::sleep(tick_interval).await;
        }
    })
    .await;
    match drive {
        Ok(result) => result?,
        Err(_) => {
            stop_reason = "deadline".into();
        }
    }

    let rollout_duration = started.elapsed().as_secs();
    // Stop the agent before freezing: no late push may race the exported
    // patch or the independent grade.
    destroy_rollout_sandboxes(&commission_slug, &store, commission_id).await;
    signal_server.abort();
    // Freeze the final pushed SHA and read the loop's last observations.
    let frozen_sha = forge.branch_head(&branch).await?;
    let commission = store
        .commission(commission_id)
        .await?
        .ok_or_else(|| EvalError::Message("the commission vanished".into()))?;
    let target_sha = commission.target_sha.clone();
    let external = forge.observe(&branch, "main", &target_sha).await;
    let (work_present, public_checks) = match external {
        Ok(state) => (state.work_present, Some(state.checks)),
        Err(_) => (false, None),
    };
    let public_checks_final = public_checks
        .unwrap_or_default()
        .into_iter()
        .map(|check| PublicCheckOutcome {
            name: check.name,
            conclusion: format!("{:?}", check.conclusion),
        })
        .collect();

    // Collect spend and the gap trail from the store — the record of what
    // the loop actually did.
    let attempts = store.attempts(commission_id).await?;
    let mut attempts_detail = Vec::new();
    let mut turns_total = 0u64;
    for attempt in &attempts {
        let turns = store.turns(attempt.id).await?;
        turns_total += turns.len() as u64;
        attempts_detail.push(AttemptSpend {
            n: attempt.n,
            model: attempt
                .strategy
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned(),
            opencode_auth: attempt
                .strategy
                .get("opencode_auth")
                .and_then(Value::as_str)
                .map(str::to_owned),
            turns: turns.len() as u64,
            tokens: attempt.tokens,
        });
    }
    let tokens = store.commission_tokens_spent(commission_id).await?;
    let mut gap_payloads = store
        .recent_commission_events(commission_id, "gap-detected", 0, 1000)
        .await?;
    gap_payloads.reverse();
    let gap_sequence: Vec<GapEvent> = gap_payloads
        .iter()
        .map(|payload| GapEvent {
            via: payload
                .get("via")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            gaps: payload
                .get("gaps")
                .and_then(Value::as_array)
                .map(|gaps| {
                    gaps.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect();
    let attention: Vec<AttentionRecord> = store
        .open_attention()
        .await?
        .into_iter()
        .map(|item| AttentionRecord {
            kind: item.kind.to_string(),
            payload: item.payload,
        })
        .collect();

    let failure_category = categorize(&stop_reason, &final_state);
    let (grade_report, patch) = grade(
        &fixture,
        &executor,
        &remote,
        &verify_root,
        &target_sha,
        &frozen_sha,
        work_present,
    )
    .await?;
    if let Some(patch) = &patch {
        crate::fixtures::write_file(&rollout_dir.join("patch.diff"), patch)?;
    }

    let record = RolloutRecord {
        schema: "anvil-eval/rollout/1".into(),
        campaign: campaign.clone(),
        task: TaskIdentity {
            instance_id: fixture.manifest.instance_id.clone(),
            repo: fixture.manifest.repo.clone(),
            base_commit: fixture.manifest.base_commit.clone(),
            dataset_revision: fixture.manifest.dataset_revision.clone(),
            calibrated: fixture.manifest.calibrated,
            environment_lock_sha256: {
                use sha2::{Digest, Sha256};
                format!(
                    "{:x}",
                    Sha256::digest(std::fs::read(fixture.dir.join("env/flake.lock"))?)
                )
            },
            snapshot_sha: target_sha,
        },
        config,
        repeat,
        code_revision,
        grader_revision: fixture.grader_revision(),
        outcome: Outcome {
            anvil_state: final_state.kind().to_owned(),
            stop_reason: stop_reason.clone(),
            failure_category,
            public_review_ready: matches!(final_state, CommissionState::NeedsReview),
            public_checks_final,
            attention,
            operator_interventions: 0,
        },
        grade: grade_report,
        spend: Spend {
            turns: turns_total,
            attempts: attempts.len() as u64,
            tokens,
            duration_secs: rollout_duration,
            attempts_detail,
            gap_sequence,
        },
        budget: budget.clone(),
        artifacts: Artifacts {
            rollout_dir: rollout_dir.display().to_string(),
            patch: patch
                .as_ref()
                .map(|_| rollout_dir.join("patch.diff").display().to_string()),
        },
    };
    record.write(&rollout_dir)?;
    Ok(record)
}

/// Refuse live inference if an earlier Nix source import placed private
/// fixture material in the store that agents would mount. Never delete or
/// garbage-collect the operator's store to repair this condition.
async fn ensure_private_grader_isolated(image: &str) -> Result<(), EvalError> {
    let output = tokio::process::Command::new("podman")
        .args(["run", "--rm", "--network=none", "-v", "/nix/store:/nix/store:ro",
            "--entrypoint", "/bin/bash", image, "-c",
            "for file in /nix/store/*/eval/{fixtures,private}/*/{gold.patch,hidden-tests.patch}; do if test -f \"$file\"; then exit 42; fi; done"])
        .output().await?;
    if !output.status.success() {
        return Err(EvalError::Message(
            "live run blocked: private grader material may be visible in the mounted Nix store (or the isolation probe failed); use a clean eval substrate".into()));
    }
    Ok(())
}

async fn destroy_rollout_sandboxes(
    commission_slug: &str,
    store: &Store,
    commission: anvil_api::CommissionId,
) {
    let provider = PodmanProvider::default();
    let base = format!("anvil-eval-{commission_slug}");
    let mut names = vec![base.clone()];
    if let Ok(attempts) = store.attempts(commission).await {
        names.extend(attempts.iter().map(|a| format!("{base}-a{}", a.n)));
    }
    for name in names {
        let _ = provider.destroy(&name).await;
    }
}

fn categorize(stop_reason: &str, state: &CommissionState) -> String {
    match state {
        CommissionState::NeedsReview => "converged-public".to_owned(),
        CommissionState::Escalated { reason } => {
            if reason.contains("turn budget") {
                "turn-budget".into()
            } else if reason.contains("token budget") {
                "token-budget".into()
            } else if reason.contains("same gap") {
                "gap-loop".into()
            } else if reason.contains("stalled") || reason.contains("timeout") {
                "stall".into()
            } else {
                "escalated-other".into()
            }
        }
        CommissionState::Failed { .. } => "env-failure".into(),
        CommissionState::Cancelled => "cancelled".into(),
        _ => match stop_reason {
            "deadline" => "deadline".into(),
            other => other.to_owned(),
        },
    }
}

/// The two-configuration comparison campaign: pair by task, repeat, and
/// interleave runs so the two arms of each pair sit adjacent in time. A
/// total token ceiling may leave pairs unrun — they are recorded, and the
/// report flags the comparison as incomplete rather than hiding it.
pub struct CampaignOptions {
    pub fixtures: Vec<crate::fixtures::Fixture>,
    pub snapshots: BTreeMap<String, PathBuf>,
    pub campaign_dir: PathBuf,
    pub campaign: String,
    pub lever: String,
    pub configs: Vec<ConfigIdentity>,
    pub repeats: u32,
    pub ceiling_tokens: Option<i64>,
    pub budget: BudgetConfig,
    pub executor: Executor,
    pub sandbox_image: String,
    pub auth_json: Option<String>,
    pub tick_interval: Duration,
    pub code_revision: String,
}

pub async fn run_campaign(opts: CampaignOptions) -> Result<CampaignReport, EvalError> {
    let CampaignOptions {
        fixtures,
        snapshots,
        campaign_dir,
        campaign,
        lever,
        configs,
        repeats,
        ceiling_tokens,
        budget,
        executor,
        sandbox_image,
        auth_json,
        tick_interval,
        code_revision,
    } = opts;

    std::fs::create_dir_all(&campaign_dir)?;
    let mut runs = Vec::new();
    let mut unrun = Vec::new();
    let mut spent: i64 = 0;

    for repeat in 1..=repeats {
        for fixture in &fixtures {
            for config in &configs {
                let task_dir = campaign_dir.join(fixture.slug());
                let rollout_dir = task_dir
                    .join(config.name.clone())
                    .join(format!("r{repeat}"));
                let over_ceiling = ceiling_tokens.is_some_and(|ceiling| spent >= ceiling);
                if over_ceiling {
                    unrun.push(UnrunPair {
                        task: fixture.id().to_owned(),
                        config: config.name.clone(),
                        repeat,
                        reason: "campaign token ceiling reached".into(),
                    });
                    continue;
                }
                let snapshot =
                    snapshots
                        .get(fixture.id())
                        .cloned()
                        .ok_or_else(|| EvalError::Fixture {
                            id: fixture.id().to_owned(),
                            message: "snapshot not materialized; run `anvil-eval fetch`".into(),
                        })?;
                eprintln!(
                    "anvil-eval: {} x {} (repeat {repeat})",
                    fixture.id(),
                    config.name
                );
                let result = run_rollout(RolloutOptions {
                    fixture: fixture.clone(),
                    snapshot,
                    rollout_dir: rollout_dir.clone(),
                    campaign: campaign.clone(),
                    config: config.clone(),
                    repeat,
                    budget: budget.clone(),
                    executor: executor.clone(),
                    sandbox_image: sandbox_image.clone(),
                    auth_json: auth_json.clone(),
                    tick_interval,
                    code_revision: code_revision.clone(),
                })
                .await;
                match result {
                    Ok(record) => {
                        spent += record.spend.tokens;
                        runs.push(record);
                    }
                    Err(error) => {
                        unrun.push(UnrunPair {
                            task: fixture.id().to_owned(),
                            config: config.name.clone(),
                            repeat,
                            reason: format!("rollout failed: {error}"),
                        });
                    }
                }
            }
        }
    }

    let mut aggregate = BTreeMap::new();
    for run in &runs {
        let entry = aggregate
            .entry(run.config.name.clone())
            .or_insert_with(ConfigAggregate::default);
        entry.record(run);
    }
    let report = CampaignReport {
        schema: "anvil-eval/campaign/1".into(),
        campaign,
        code_revision,
        lever,
        configs,
        runs,
        unrun,
        aggregate,
        ceiling_tokens,
    };
    crate::fixtures::write_file(
        &campaign_dir.join("campaign.json"),
        &serde_json::to_string_pretty(&report).unwrap_or_default(),
    )?;
    Ok(report)
}
