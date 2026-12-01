use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use serde::Deserialize;

use anvil_eval::checks::Executor;
use anvil_eval::fixtures::{materialize_snapshot, Fixture};
use anvil_eval::grader::validate_fixture;
use anvil_eval::report::{BudgetConfig, CampaignReport, ConfigIdentity, RolloutRecord};
use anvil_eval::rollout::{run_campaign, run_rollout, CampaignOptions, RolloutOptions};
use anvil_eval::EvalError;

/// anvil-eval — the internal comparative eval instrument (spec §6,
/// amended). Opt-in operator tooling: never a routine CI gate, never an
/// external benchmark claim. Production commissions keep GitHub PRs.
#[derive(Parser)]
#[command(name = "anvil-eval", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Import one pinned dataset row into the gitignored curator-only directory.
    ImportPrivate {
        #[arg(long)]
        fixture: PathBuf,
        #[arg(long)]
        row: PathBuf,
    },
    /// Materialize pinned base-commit snapshots for all fixtures.
    Fetch {
        /// Fixtures root (default: eval/fixtures).
        #[arg(long, default_value = "eval/fixtures")]
        fixtures: PathBuf,
        /// Snapshot cache root (default: <fixtures>/cache).
        #[arg(long)]
        cache: Option<PathBuf>,
    },
    /// Validate fixtures: baseline fails the hidden grader, gold passes;
    /// optionally prove public-check calibration. Also re-pins digests.
    Validate {
        #[arg(long, default_value = "eval/fixtures")]
        fixtures: PathBuf,
        #[arg(long)]
        cache: Option<PathBuf>,
        /// Validate only this instance id.
        #[arg(long)]
        task: Option<String>,
        /// Run checks/grading inside podman (the sandbox image) instead of
        /// on the host.
        #[arg(long)]
        live: bool,
        /// Prove the public checks fail at base and pass at gold.
        #[arg(long)]
        calibrate: bool,
        #[arg(long, default_value = "anvil-sandbox:latest")]
        image: String,
    },
    /// Run one live rollout (engine + podman + OpenCode) and grade it once.
    Run {
        #[arg(long, default_value = "eval/fixtures")]
        fixtures: PathBuf,
        #[arg(long)]
        cache: Option<PathBuf>,
        #[arg(long)]
        task: String,
        /// Named strategy config JSON: {"name": "...", "strategy": {...}}.
        #[arg(long)]
        config: PathBuf,
        #[arg(long, default_value = "eval/runs")]
        runs_dir: PathBuf,
        #[arg(long, default_value = "1")]
        repeat: u32,
        #[arg(long, default_value = "12")]
        budget_turns: Option<u64>,
        #[arg(long)]
        budget_tokens: Option<i64>,
        #[arg(long, default_value = "90")]
        deadline_mins: u64,
        /// Path to the opencode auth json (default: $OPENCODE_AUTH_JSON_FILE).
        #[arg(long)]
        auth_json: Option<PathBuf>,
        #[arg(long, default_value = "anvil-sandbox:latest")]
        image: String,
        #[arg(long, default_value = "10")]
        tick_secs: u64,
    },
    /// The paired, interleaved two-configuration comparison campaign.
    Compare {
        #[arg(long, default_value = "eval/fixtures")]
        fixtures: PathBuf,
        #[arg(long)]
        cache: Option<PathBuf>,
        /// Named strategy config for arm A.
        #[arg(long)]
        config_a: PathBuf,
        /// Named strategy config for arm B.
        #[arg(long)]
        config_b: PathBuf,
        /// The one named lever the two configurations differ by.
        #[arg(long)]
        lever: String,
        #[arg(long, default_value = "eval/runs")]
        runs_dir: PathBuf,
        #[arg(long, default_value = "compare")]
        campaign: String,
        #[arg(long, default_value = "2")]
        repeats: u32,
        /// Comma-separated instance ids (default: all fixtures).
        #[arg(long)]
        tasks: Option<String>,
        /// Total token ceiling for the whole campaign; pairs past it are
        /// recorded unrun and the report flags incompleteness.
        #[arg(long)]
        ceiling_tokens: Option<i64>,
        #[arg(long, default_value = "12")]
        budget_turns: Option<u64>,
        #[arg(long)]
        budget_tokens: Option<i64>,
        #[arg(long, default_value = "90")]
        deadline_mins: u64,
        #[arg(long)]
        auth_json: Option<PathBuf>,
        #[arg(long, default_value = "anvil-sandbox:latest")]
        image: String,
        #[arg(long, default_value = "10")]
        tick_secs: u64,
    },
}

#[derive(Debug, Deserialize)]
struct NamedConfig {
    #[serde(default)]
    pub name: Option<String>,
    pub strategy: serde_json::Value,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::ImportPrivate { fixture, row } => import_private(&fixture, &row),
        Command::Fetch { fixtures, cache } => fetch(fixtures, cache).await,
        Command::Validate {
            fixtures,
            cache,
            task,
            live,
            calibrate,
            image,
        } => validate(fixtures, cache, task, live, calibrate, image).await,
        Command::Run {
            fixtures,
            cache,
            task,
            config,
            runs_dir,
            repeat,
            budget_turns,
            budget_tokens,
            deadline_mins,
            auth_json,
            image,
            tick_secs,
        } => {
            run(
                fixtures,
                cache,
                &task,
                config,
                runs_dir,
                repeat,
                budget_turns,
                budget_tokens,
                deadline_mins,
                auth_json,
                image,
                tick_secs,
            )
            .await
        }
        Command::Compare {
            fixtures,
            cache,
            config_a,
            config_b,
            lever,
            runs_dir,
            campaign,
            repeats,
            tasks,
            ceiling_tokens,
            budget_turns,
            budget_tokens,
            deadline_mins,
            auth_json,
            image,
            tick_secs,
        } => {
            compare(
                fixtures,
                cache,
                config_a,
                config_b,
                lever,
                runs_dir,
                campaign,
                repeats,
                tasks,
                ceiling_tokens,
                budget_turns,
                budget_tokens,
                deadline_mins,
                auth_json,
                image,
                tick_secs,
            )
            .await
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("anvil-eval: {error}");
            ExitCode::FAILURE
        }
    }
}

fn import_private(dir: &Path, row_path: &Path) -> Result<(), EvalError> {
    use sha2::{Digest, Sha256};
    let manifest: anvil_eval::fixtures::Manifest =
        serde_json::from_slice(&std::fs::read(dir.join("manifest.json"))?)
            .map_err(|e| EvalError::Message(e.to_string()))?;
    let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(row_path)?)
        .map_err(|e| EvalError::Message(e.to_string()))?;
    let row = raw.get("to_json(t)").unwrap_or(&raw);
    if row["instance_id"].as_str() != Some(&manifest.instance_id)
        || row["base_commit"].as_str() != Some(&manifest.base_commit)
    {
        return Err(EvalError::Message(
            "dataset row identity does not match fixture".into(),
        ));
    }
    let private = manifest
        .grader
        .private_dir
        .as_ref()
        .ok_or_else(|| EvalError::Message("fixture has no curator-only directory".into()))?;
    for (field, name, digest) in [
        (
            "patch",
            "gold.patch",
            manifest.grader.gold_sha256.as_deref(),
        ),
        (
            "test_patch",
            manifest.grader.hidden_patch.as_str(),
            manifest.grader.hidden_sha256.as_deref(),
        ),
    ] {
        let bytes = row[field]
            .as_str()
            .ok_or_else(|| EvalError::Message(format!("dataset row lacks {field}")))?;
        if digest != Some(format!("{:x}", Sha256::digest(bytes.as_bytes())).as_str()) {
            return Err(EvalError::Message(format!(
                "pinned {field} digest mismatch"
            )));
        }
        anvil_eval::fixtures::write_file(&dir.join(private).join(name), bytes)?;
    }
    Fixture::load(dir)?;
    Ok(())
}

fn cache_of(fixtures: &Path, cache: Option<&Path>) -> PathBuf {
    cache
        .map(Path::to_owned)
        .unwrap_or_else(|| fixtures.join("cache"))
}

async fn fetch(fixtures: PathBuf, cache: Option<PathBuf>) -> Result<(), EvalError> {
    let root = fixtures.clone();
    let fixtures = Fixture::load_dir(&root)?;
    let cache = cache_of(&root, cache.as_deref());
    for fixture in &fixtures {
        let path = materialize_snapshot(fixture, &cache).await?;
        println!("anvil-eval: {} -> {}", fixture.id(), path.display());
    }
    Ok(())
}

fn load_named(path: &Path) -> Result<ConfigIdentity, EvalError> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| EvalError::Message(format!("cannot read {}: {e}", path.display())))?;
    let config: NamedConfig = serde_json::from_str(&raw)
        .map_err(|e| EvalError::Message(format!("{}: {e}", path.display())))?;
    let name = config
        .name
        .clone()
        .unwrap_or_else(|| file_stem(path).unwrap_or_else(|| "config".into()));
    Ok(ConfigIdentity {
        name,
        lever: "adhoc".into(),
        strategy: config.strategy,
    })
}

fn file_stem(path: &Path) -> Option<String> {
    path.file_stem().map(|s| s.to_string_lossy().to_string())
}

fn executor(live: bool, image: &str) -> Executor {
    if live {
        Executor::Podman {
            image: image.to_owned(),
        }
    } else {
        Executor::Host
    }
}

async fn auth_json_contents(path: Option<&Path>) -> Result<Option<String>, EvalError> {
    let path = match path {
        Some(path) => Some(path.to_owned()),
        None => std::env::var("OPENCODE_AUTH_JSON_FILE")
            .ok()
            .map(PathBuf::from),
    };
    match path {
        None => Ok(None),
        Some(path) => Ok(Some(std::fs::read_to_string(&path).map_err(|e| {
            EvalError::Message(format!("cannot read auth json {}: {e}", path.display()))
        })?)),
    }
}

fn code_revision() -> String {
    std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".into())
}

async fn validate(
    fixtures: PathBuf,
    cache: Option<PathBuf>,
    task: Option<String>,
    live: bool,
    calibrate: bool,
    image: String,
) -> Result<(), EvalError> {
    let all = Fixture::load_dir(&fixtures)?;
    let cache = cache_of(&fixtures, cache.as_deref());
    let executor = executor(live, &image);
    let mut failed = false;
    for fixture in all.iter().filter(|f| {
        task.as_deref()
            .is_none_or(|task| f.id() == task || f.slug() == task)
    }) {
        let snapshot = materialize_snapshot(fixture, &cache).await?;
        let env_root = cache.join(fixture.id()).join("validate");
        let validation = validate_fixture(fixture, &executor, &snapshot, &env_root, calibrate)
            .await
            .map_err(|e| {
                failed = true;
                eprintln!("anvil-eval: {}: {e}", fixture.id());
                e
            })?;
        let state = if validation.ok { "ok" } else { "FAILED" };
        anvil_eval::fixtures::write_file(
            &env_root.join("validation.json"),
            &serde_json::to_string_pretty(&validation)
                .map_err(|e| EvalError::Message(e.to_string()))?,
        )?;
        if !validation.ok {
            eprintln!(
                "gold grader stderr: {}",
                validation.gold.stderr_tail.as_deref().unwrap_or_default()
            );
            eprintln!(
                "gold grader stdout: {}",
                validation.gold.stdout_tail.as_deref().unwrap_or_default()
            );
        }
        if !validation.ok {
            failed = true;
        }
        println!(
            "anvil-eval: {state} {} (baseline {:?}, gold {:?})",
            fixture.id(),
            validation.baseline.grade,
            validation.gold.grade
        );
        if calibrate {
            for check in validation
                .public_checks_baseline
                .iter()
                .chain(validation.public_checks_gold.iter())
            {
                println!(
                    "  check {} -> {}{}",
                    check.name,
                    check.conclusion,
                    check.detail.as_deref().unwrap_or_default()
                );
            }
        }
    }
    if failed {
        return Err(EvalError::Message("fixture validation failed".into()));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run(
    fixtures: PathBuf,
    cache: Option<PathBuf>,
    task: &str,
    config: PathBuf,
    runs_dir: PathBuf,
    repeat: u32,
    budget_turns: Option<u64>,
    budget_tokens: Option<i64>,
    deadline_mins: u64,
    auth_json: Option<PathBuf>,
    image: String,
    tick_secs: u64,
) -> Result<(), EvalError> {
    let all = Fixture::load_dir(&fixtures)?;
    let fixture = all
        .iter()
        .find(|f| f.id() == task || f.slug() == task)
        .ok_or_else(|| EvalError::Message(format!("no fixture {task}")))?
        .clone();
    let cache = cache_of(&fixtures, cache.as_deref());
    let snapshot = materialize_snapshot(&fixture, &cache).await?;
    let config = load_named(&config)?;
    let auth_json = auth_json_contents(auth_json.as_deref()).await?;
    let budget = BudgetConfig {
        turns: budget_turns,
        tokens: budget_tokens,
        deadline_mins,
    };
    let rollout_dir = runs_dir
        .join("solo")
        .join(fixture.slug())
        .join(format!("r{repeat}"));
    let record = run_rollout(RolloutOptions {
        fixture,
        snapshot,
        rollout_dir: rollout_dir.clone(),
        campaign: "solo".into(),
        config,
        repeat,
        budget,
        executor: Executor::Podman {
            image: image.clone(),
        },
        sandbox_image: image,
        auth_json,
        tick_interval: Duration::from_secs(tick_secs),
        code_revision: code_revision(),
    })
    .await?;
    print_record(&record);
    println!("anvil-eval: rollout recorded in {}", rollout_dir.display());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn compare(
    fixtures: PathBuf,
    cache: Option<PathBuf>,
    config_a: PathBuf,
    config_b: PathBuf,
    lever: String,
    runs_dir: PathBuf,
    campaign: String,
    repeats: u32,
    tasks: Option<String>,
    ceiling_tokens: Option<i64>,
    budget_turns: Option<u64>,
    budget_tokens: Option<i64>,
    deadline_mins: u64,
    auth_json: Option<PathBuf>,
    image: String,
    tick_secs: u64,
) -> Result<(), EvalError> {
    let all = Fixture::load_dir(&fixtures)?;
    let selected: Vec<Fixture> = match tasks.as_deref() {
        None => all,
        Some(list) => {
            let wanted: Vec<&str> = list.split(',').map(str::trim).collect();
            wanted
                .into_iter()
                .map(|id| {
                    all.iter()
                        .find(|f| f.id() == id || f.slug() == id)
                        .cloned()
                        .ok_or_else(|| EvalError::Message(format!("no fixture {id}")))
                })
                .collect::<Result<Vec<_>, _>>()?
        }
    };
    if selected.is_empty() {
        return Err(EvalError::Message("no fixtures selected".into()));
    }
    let cache = cache_of(&fixtures, cache.as_deref());
    let mut snapshots = BTreeMap::new();
    for fixture in &selected {
        let path = materialize_snapshot(fixture, &cache).await?;
        snapshots.insert(fixture.id().to_owned(), path);
    }
    let mut config_a = load_named(&config_a)?;
    config_a.lever = lever.clone();
    let mut config_b = load_named(&config_b)?;
    config_b.lever = lever.clone();
    if config_a.name == config_b.name {
        return Err(EvalError::Message(
            "comparison config names must differ".into(),
        ));
    }
    let mut arm_a = config_a.strategy.clone();
    let mut arm_b = config_b.strategy.clone();
    let (Some(a), Some(b)) = (arm_a.as_object_mut(), arm_b.as_object_mut()) else {
        return Err(EvalError::Message("strategies must be JSON objects".into()));
    };
    if a.remove(&lever) == b.remove(&lever) || arm_a != arm_b {
        return Err(EvalError::Message(
            "configurations must differ only in the named lever".into(),
        ));
    }
    let auth_json = auth_json_contents(auth_json.as_deref()).await?;
    let budget = BudgetConfig {
        turns: budget_turns,
        tokens: budget_tokens,
        deadline_mins,
    };
    let campaign_dir = runs_dir.join(&campaign);
    let report = run_campaign(CampaignOptions {
        fixtures: selected,
        snapshots,
        campaign_dir: campaign_dir.clone(),
        campaign: campaign.clone(),
        lever,
        configs: vec![config_a, config_b],
        repeats,
        ceiling_tokens,
        budget,
        executor: Executor::Podman {
            image: image.clone(),
        },
        sandbox_image: image,
        auth_json,
        tick_interval: Duration::from_secs(tick_secs),
        code_revision: code_revision(),
    })
    .await?;
    for record in &report.runs {
        print_record(record);
    }
    for unrun in &report.unrun {
        println!(
            "anvil-eval: UNRUN {} x {} (r{}): {}",
            unrun.task, unrun.config, unrun.repeat, unrun.reason
        );
    }
    print_aggregate(&report);
    println!(
        "anvil-eval: campaign recorded in {}",
        campaign_dir.display()
    );
    Ok(())
}

fn print_record(record: &RolloutRecord) {
    println!(
        "anvil-eval: {} x {} (r{}) -> {} / hidden {:?} | turns {} tokens {} in {}s",
        record.task.instance_id,
        record.config.name,
        record.repeat,
        record.outcome.stop_reason,
        record.grade.grade,
        record.spend.turns,
        record.spend.tokens,
        record.spend.duration_secs
    );
}

fn print_aggregate(report: &CampaignReport) {
    println!("\nanvil-eval: aggregate over {} run(s)", report.runs.len());
    for (name, aggregate) in &report.aggregate {
        let rate = |value: Option<f64>| {
            value
                .map(|v| format!("{:.0}%", 100.0 * v))
                .unwrap_or_else(|| "n/a".into())
        };
        println!(
            "  {name}: review-ready {} hidden-pass {} (pass {}/{} no-patch {} errors {}) turns ~{} tokens ~{}",
            rate(aggregate.review_ready_rate()),
            rate(aggregate.hidden_pass_rate()),
            aggregate.hidden_pass,
            aggregate.runs,
            aggregate.no_patch,
            aggregate.grade_errors,
            aggregate
                .mean_turns()
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "n/a".into()),
            aggregate
                .mean_tokens()
                .map(|v| format!("{v:.0}"))
                .unwrap_or_else(|| "n/a".into()),
        );
    }
    if !report.unrun.is_empty() {
        println!(
            "  INCOMPLETE: {} pair(s) left unrun{}",
            report.unrun.len(),
            report
                .ceiling_tokens
                .map(|c| format!(" (ceiling {c} tokens)"))
                .unwrap_or_default()
        );
    }
    println!("  per-task hidden outcomes:");
    for (name, aggregate) in &report.aggregate {
        for (task, outcome) in &aggregate.per_task {
            println!(
                "    {name} / {task}: pass {} fail {} no-patch {} review-ready {}",
                outcome.hidden_pass, outcome.hidden_fail, outcome.no_patch, outcome.review_ready
            );
        }
    }
}
