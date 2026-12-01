use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anvil_api::{CheckConclusion, CheckStatus};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Semaphore};

use crate::fixtures::{git, write_file, PublicCheck};
use crate::EvalError;

/// Where a declared check runs. The podman tier verifies pushed SHAs inside a
/// clean container from the sandbox image — the host never executes
/// agent-influenced code (N13). The host tier exists only for the
/// deterministic tests of the runner itself.
#[derive(Debug, Clone)]
pub enum Executor {
    Podman { image: String },
    Host,
}

/// Result of one verification pass, pinned to one commit SHA. A new push is a
/// new SHA and therefore a fresh verification: prior results are invalid by
/// construction, and missing, stale, or timed-out outcomes can never read as
/// green.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckRecord {
    pub sha: String,
    #[serde(default)]
    pub configuration: String,
    pub checks: Vec<RecordedCheck>,
    #[serde(skip)]
    pub completed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedCheck {
    pub name: String,
    pub conclusion: String,
    pub detail: Option<String>,
}

impl RecordedCheck {
    pub fn status(&self) -> CheckStatus {
        CheckStatus {
            name: self.name.clone(),
            conclusion: match self.conclusion.as_str() {
                "success" => CheckConclusion::Pass,
                "failure" | "timed_out" => CheckConclusion::Fail,
                _ => CheckConclusion::Pending,
            },
        }
    }
}

/// Runs the declared public checks against exact pushed SHAs, in clean
/// checkouts outside any agent-writable workspace. Verifications run in the
/// background, bounded in number and time; until one lands the forge
/// reports every declared check as PENDING. Results persist to a JSON file
/// so a restarted rollout reloads them — keyed by SHA, they still never
/// apply to a different commit.
#[derive(Clone)]
pub struct CheckRunner {
    inner: Arc<Inner>,
}

struct Inner {
    configuration: String,
    checks: Vec<PublicCheck>,
    executor: Executor,
    remote: PathBuf,
    verify_root: PathBuf,
    timeout: Duration,
    results_path: PathBuf,
    results: Mutex<HashMap<String, CheckRecord>>,
    inflight: Mutex<HashSet<String>>,
    permits: Semaphore,
}

impl CheckRunner {
    pub fn open(
        checks: Vec<PublicCheck>,
        executor: Executor,
        remote: &Path,
        verify_root: &Path,
        timeout: Duration,
        results_path: &Path,
    ) -> Result<Self, EvalError> {
        if checks.is_empty() {
            return Err(EvalError::Message("public checks must be nonempty".into()));
        }
        use sha2::{Digest, Sha256};
        let mut config_hash = Sha256::new();
        config_hash.update(format!("{executor:?}:{timeout:?}"));
        for check in &checks {
            config_hash.update(check.name.as_bytes());
            config_hash.update([0]);
            config_hash.update(check.command.as_bytes());
            config_hash.update([0]);
        }
        let configuration = format!("{:x}", config_hash.finalize());
        let mut results = HashMap::new();
        if let Ok(raw) = std::fs::read_to_string(results_path) {
            let loaded: Vec<CheckRecord> = serde_json::from_str(&raw).map_err(|e| {
                EvalError::Message(format!("cannot parse {}: {e}", results_path.display()))
            })?;
            for record in loaded {
                if record.configuration == configuration
                    && checks.iter().all(|required| {
                        record
                            .checks
                            .iter()
                            .any(|check| check.name == required.name)
                    })
                {
                    results.insert(record.sha.clone(), record);
                }
            }
        }
        Ok(Self {
            inner: Arc::new(Inner {
                configuration,
                checks,
                executor,
                remote: remote.to_owned(),
                verify_root: verify_root.to_owned(),
                timeout,
                results_path: results_path.to_owned(),
                results: Mutex::new(results),
                inflight: Mutex::new(HashSet::new()),
                permits: Semaphore::new(2),
            }),
        })
    }

    /// Public-check conclusions for a SHA. Kicks off verification when none
    /// has run; returns PENDING for every declared check until it lands.
    pub async fn results_for(&self, sha: &str) -> Vec<CheckStatus> {
        let inner = &self.inner;
        if let Some(record) = inner.results.lock().await.get(sha) {
            return record.checks.iter().map(RecordedCheck::status).collect();
        }
        if !inner.inflight.lock().await.insert(sha.to_owned()) {
            return Self::pending(&inner.checks);
        }
        let runner = Arc::clone(inner);
        let sha = sha.to_owned();
        tokio::spawn(async move {
            let record = verify(&runner, &sha).await;
            let mut results = runner.results.lock().await;
            results.insert(sha.clone(), record);
            persist(&runner, &results);
            runner.inflight.lock().await.remove(&sha);
        });
        Self::pending(&inner.checks)
    }

    /// Conclusions if already known, without scheduling verification.
    pub async fn peek(&self, sha: &str) -> Option<Vec<CheckStatus>> {
        let record = self.inner.results.lock().await.get(sha).cloned()?;
        Some(record.checks.iter().map(RecordedCheck::status).collect())
    }

    fn pending(checks: &[PublicCheck]) -> Vec<CheckStatus> {
        checks
            .iter()
            .map(|check| CheckStatus {
                name: check.name.clone(),
                conclusion: CheckConclusion::Pending,
            })
            .collect()
    }
}

async fn verify(inner: &Inner, sha: &str) -> CheckRecord {
    let mut checks = Vec::new();
    if let Err(error) = run_one(inner, sha, &mut checks).await {
        checks.push(RecordedCheck {
            name: "verification".to_owned(),
            conclusion: "failure".to_owned(),
            detail: Some(error.to_string()),
        });
    }
    CheckRecord {
        sha: sha.to_owned(),
        configuration: inner.configuration.clone(),
        checks,
        completed: true,
    }
}

async fn run_one(
    inner: &Inner,
    sha: &str,
    checks: &mut Vec<RecordedCheck>,
) -> Result<(), EvalError> {
    let _permit = inner
        .permits
        .acquire()
        .await
        .map_err(|_| EvalError::Message("verification semaphore closed".into()))?;
    let checkout = inner
        .verify_root
        .join(format!("verify-{}", &sha[..sha.len().min(12)]));
    // Clean checkout of the exact pushed SHA, outside the agent workspace.
    let remote = inner.remote.display().to_string();
    let _ = std::fs::remove_dir_all(&checkout);
    git(
        &["clone", "--quiet", &remote, &checkout.display().to_string()],
        None,
    )
    .await?;
    git(&["checkout", "--quiet", "--detach", sha], Some(&checkout)).await?;
    let mut outcomes = Vec::new();
    for check in &inner.checks {
        let run = exec(&inner.executor, &check.command, &checkout, inner.timeout).await;
        outcomes.push(RecordedCheck {
            name: check.name.clone(),
            conclusion: run.conclusion(),
            detail: run.detail(),
        });
    }
    checks.extend(outcomes);
    let _ = std::fs::remove_dir_all(&checkout);
    Ok(())
}

fn persist(inner: &Inner, results: &HashMap<String, CheckRecord>) {
    let mut records: Vec<&CheckRecord> = results.values().collect();
    records.sort_by(|a, b| a.sha.cmp(&b.sha));
    if let Ok(json) = serde_json::to_string_pretty(&records) {
        let _ = write_file(&inner.results_path, &json);
    }
}

/// One bounded command execution in the executor's substrate.
#[derive(Debug, Clone)]
pub struct CommandRun {
    pub timed_out: bool,
    pub status: Option<i32>,
    pub stdout_tail: String,
    pub stderr_tail: String,
}

impl CommandRun {
    pub fn conclusion(&self) -> String {
        if self.timed_out {
            "timed_out".to_owned()
        } else if self.status == Some(0) {
            "success".to_owned()
        } else {
            "failure".to_owned()
        }
    }

    pub fn detail(&self) -> Option<String> {
        if self.timed_out {
            Some("verification timed out".to_owned())
        } else if self.status == Some(0) {
            None
        } else {
            Some(tail(&self.stderr_tail, 2000))
        }
    }
}

fn tail(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.len() <= limit {
        return trimmed.to_owned();
    }
    let mut start = trimmed.len() - limit;
    while !trimmed.is_char_boundary(start) {
        start += 1;
    }
    trimmed[start..].to_owned()
}

pub async fn exec(executor: &Executor, command: &str, cwd: &Path, timeout: Duration) -> CommandRun {
    match executor {
        Executor::Host => exec_host(command, cwd, timeout).await,
        Executor::Podman { image } => exec_podman(image, command, cwd, timeout).await,
    }
}

async fn exec_host(command: &str, cwd: &Path, timeout: Duration) -> CommandRun {
    let child = tokio::process::Command::new("bash")
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("bash spawns");
    let wait = child.wait_with_output();
    match tokio::time::timeout(timeout, wait).await {
        Ok(Ok(output)) => CommandRun {
            timed_out: false,
            status: output.status.code(),
            stdout_tail: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr_tail: String::from_utf8_lossy(&output.stderr).to_string(),
        },
        Ok(Err(error)) => CommandRun {
            timed_out: false,
            status: None,
            stdout_tail: String::new(),
            stderr_tail: error.to_string(),
        },
        Err(_) => CommandRun {
            timed_out: true,
            status: None,
            stdout_tail: String::new(),
            stderr_tail: String::new(),
        },
    }
}

/// Clean container from the sandbox image: host nix store read-only plus the
/// daemon socket (N14 sharing), checkout mounted at /workspace, nothing
/// from the agent's environment, and no provider credentials.
async fn exec_podman(image: &str, command: &str, cwd: &Path, timeout: Duration) -> CommandRun {
    // podman parses relative -v paths as volume names; mount an absolute one.
    let cwd = cwd
        .canonicalize()
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default().join(cwd));
    let provider = anvild::sandbox::PodmanProvider::default();
    let name = format!("anvil-verify-{}", uuid_suffix(&cwd));
    let mut args: Vec<String> = vec![
        "run".to_owned(),
        "--rm".to_owned(),
        "--name".to_owned(),
        name.clone(),
    ];
    args.extend(anvild::sandbox::nix_bind_args(
        provider.nix_store(),
        provider.nix_socket_dir(),
    ));
    args.push("-v".to_owned());
    args.push(format!("{}:/workspace", cwd.display()));
    args.push("-e".to_owned());
    args.push("HOME=/tmp".to_owned());
    args.push("-e".to_owned());
    args.push("NIX_REMOTE=daemon".to_owned());
    args.push("-e".to_owned());
    args.push("NIX_CONFIG=experimental-features = nix-command flakes".to_owned());
    args.push("--entrypoint".to_owned());
    args.push("/bin/bash".to_owned());
    args.push(image.to_owned());
    args.push("-c".to_owned());
    args.push(format!("cd /workspace && {command}"));

    let child = match tokio::process::Command::new("podman")
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            return CommandRun {
                timed_out: false,
                status: None,
                stdout_tail: String::new(),
                stderr_tail: error.to_string(),
            }
        }
    };
    let wait = child.wait_with_output();
    match tokio::time::timeout(timeout, wait).await {
        Ok(Ok(output)) => CommandRun {
            timed_out: false,
            status: output.status.code(),
            stdout_tail: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr_tail: String::from_utf8_lossy(&output.stderr).to_string(),
        },
        Ok(Err(error)) => CommandRun {
            timed_out: false,
            status: None,
            stdout_tail: String::new(),
            stderr_tail: error.to_string(),
        },
        Err(_) => {
            // The podman client was killed mid-run; remove the container
            // explicitly so nothing lingers holding the checkout mount.
            let _ = tokio::process::Command::new("podman")
                .args(["rm", "-f", &name])
                .output()
                .await;
            CommandRun {
                timed_out: true,
                status: None,
                stdout_tail: String::new(),
                stderr_tail: String::new(),
            }
        }
    }
}

fn uuid_suffix(seed: &Path) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(
        format!(
            "{}:{}:{}",
            seed.display(),
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        )
        .as_bytes(),
    );
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}
