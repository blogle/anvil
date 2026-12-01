use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::EvalError;

/// One pinned eval task: everything the harness needs to reproduce it —
/// dataset revision, instance id, upstream base commit, the environment
/// lock (flake), the issue statement, the declared public checks, and the
/// hidden grader. The gold patch and hidden tests live in the fixture
/// directory but never enter agent-visible Git history, checkouts, or
/// mounts: the snapshot handed to the loop is a single fresh commit.
#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub instance_id: String,
    /// Pinned dataset revision (e.g. the HuggingFace dataset git revision).
    pub dataset_revision: String,
    /// Upstream clone URL the base snapshot is materialized from.
    pub repo: String,
    /// Pinned upstream commit the snapshot captures.
    pub base_commit: String,
    /// The ref the work branch is cut from (always "main" in the snapshot).
    pub target_ref: String,
    /// The file in the fixture dir holding the verbatim problem statement.
    pub spec_file: String,
    /// Declared, nonempty set of agent-visible checks gating convergence.
    pub checks: Vec<PublicCheck>,
    pub grader: GraderSpec,
    /// Whether the public checks were calibrated to fail at base and pass
    /// at gold (recorded per fixture; the grader is always validated).
    #[serde(default)]
    pub calibrated: bool,
    /// Optional environment-data step run once inside the fresh snapshot
    /// (through its own pinned devShell) before the base commit is sealed —
    /// e.g. importing pinned CLDR data the upstream repo ships without.
    #[serde(default)]
    pub snapshot_prepare: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PublicCheck {
    pub name: String,
    pub command: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GraderSpec {
    /// Curator-only files, outside tracked source and every agent mount.
    #[serde(default)]
    pub private_dir: Option<String>,
    #[serde(default)]
    pub gold_sha256: Option<String>,
    #[serde(default)]
    pub hidden_sha256: Option<String>,
    /// Command run in a fresh, credential-less environment over the base
    /// tree + hidden tests + exported patch.
    pub command: String,
    /// The hidden-test patch applied before grading (agent-invisible).
    pub hidden_patch: String,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_timeout() -> u64 {
    900
}

/// A loaded fixture: manifest plus its directory and pinned file digests.
#[derive(Debug, Clone)]
pub struct Fixture {
    pub dir: PathBuf,
    pub manifest: Manifest,
}

impl Fixture {
    pub fn load(dir: &Path) -> Result<Self, EvalError> {
        let err = |message: String| EvalError::Fixture {
            id: dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            message,
        };
        let raw = std::fs::read_to_string(dir.join("manifest.json"))
            .map_err(|e| err(format!("cannot read manifest.json: {e}")))?;
        let manifest: Manifest =
            serde_json::from_str(&raw).map_err(|e| err(format!("manifest.json: {e}")))?;
        if manifest.checks.is_empty() {
            return Err(err("the declared public check set must be nonempty".into()));
        }
        let fixture = Self {
            dir: dir.to_owned(),
            manifest,
        };
        for path in [
            fixture.spec_path(),
            fixture.gold_path(),
            fixture.hidden_tests_path(),
        ] {
            if !path.is_file() {
                return Err(err(format!("missing pinned file: {}", path.display())));
            }
        }
        for (path, expected) in [
            (fixture.gold_path(), &fixture.manifest.grader.gold_sha256),
            (
                fixture.hidden_tests_path(),
                &fixture.manifest.grader.hidden_sha256,
            ),
        ] {
            if let Some(expected) = expected {
                use sha2::{Digest, Sha256};
                let actual = format!("{:x}", Sha256::digest(std::fs::read(&path)?));
                if actual != *expected {
                    return Err(err(format!("grader digest mismatch: {}", path.display())));
                }
            }
        }
        Ok(fixture)
    }

    pub fn load_dir(root: &Path) -> Result<Vec<Self>, EvalError> {
        let mut fixtures = Vec::new();
        let mut entries: Vec<_> = std::fs::read_dir(root)
            .map_err(|e| EvalError::Message(format!("cannot read fixtures root: {e}")))?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_dir() && path.join("manifest.json").is_file())
            .collect();
        entries.sort();
        for entry in entries {
            fixtures.push(Self::load(&entry)?);
        }
        if fixtures.is_empty() {
            return Err(EvalError::Message(format!(
                "no fixtures under {}",
                root.display()
            )));
        }
        Ok(fixtures)
    }

    pub fn id(&self) -> &str {
        &self.manifest.instance_id
    }

    /// A [a-z0-9-] slug for sandbox and branch names (instance ids contain
    /// underscores, which podman and the branch validator reject).
    pub fn slug(&self) -> String {
        let slug: String = self
            .manifest
            .instance_id
            .to_ascii_lowercase()
            .chars()
            .map(|ch| {
                if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
                    ch
                } else {
                    '-'
                }
            })
            .collect();
        let trimmed = slug.trim_matches('-').to_string();
        format!("t-{}", &trimmed[..trimmed.len().min(48)])
    }

    pub fn spec(&self) -> Result<String, EvalError> {
        std::fs::read_to_string(self.spec_path()).map_err(|e| EvalError::Fixture {
            id: self.id().to_owned(),
            message: format!("cannot read spec: {e}"),
        })
    }

    pub fn spec_path(&self) -> PathBuf {
        self.dir.join(&self.manifest.spec_file)
    }

    pub fn gold_patch(&self) -> Result<String, EvalError> {
        std::fs::read_to_string(self.gold_path()).map_err(|e| EvalError::Fixture {
            id: self.id().to_owned(),
            message: format!("cannot read gold patch: {e}"),
        })
    }

    pub fn gold_path(&self) -> PathBuf {
        self.private_dir().join("gold.patch")
    }

    pub fn hidden_tests_patch(&self) -> Result<String, EvalError> {
        std::fs::read_to_string(self.hidden_tests_path()).map_err(|e| EvalError::Fixture {
            id: self.id().to_owned(),
            message: format!("cannot read hidden tests: {e}"),
        })
    }

    pub fn hidden_tests_path(&self) -> PathBuf {
        self.private_dir().join(&self.manifest.grader.hidden_patch)
    }

    fn private_dir(&self) -> PathBuf {
        self.manifest
            .grader
            .private_dir
            .as_ref()
            .map(|path| self.dir.join(path))
            .unwrap_or_else(|| self.dir.clone())
    }

    /// The environment overlay: every file under the fixture's `env/`
    /// directory is copied onto the snapshot root (flake.nix, flake.lock, and
    /// the `.anvil-eval/` public-check scripts).
    pub fn env_files(&self) -> Vec<(PathBuf, PathBuf)> {
        let root = self.dir.join("env");
        let mut out = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.filter_map(|e| e.ok()) {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    if let Ok(relative) = path.strip_prefix(&root) {
                        out.push((path.clone(), relative.to_path_buf()));
                    }
                }
            }
        }
        out
    }

    /// The materialized base-commit snapshot: a single-commit git repo whose
    /// tree is the upstream project at `base_commit` plus the fixture's
    /// environment overlay (flake.nix/flake.lock). Cached under
    /// `<cache>/<instance>/snapshot`.
    pub fn snapshot_path(&self, cache: &Path) -> PathBuf {
        cache.join(&self.manifest.instance_id).join("snapshot")
    }

    /// The pinned grader revision: a digest over the gold patch and hidden
    /// tests, recorded per rollout so every result names its grader.
    pub fn grader_revision(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(self.manifest.grader.command.as_bytes());
        digest.update(self.manifest.grader.timeout_secs.to_le_bytes());
        let _ = self.gold_patch().map(|gold| digest.update(gold.as_bytes()));
        let _ = self
            .hidden_tests_patch()
            .map(|tests| digest.update(tests.as_bytes()));
        let result = digest.finalize();
        result.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Materialize the snapshot for one fixture: clone/fetch the upstream repo
/// (pinned by `base_commit`), then build a fresh single-commit repo from its
/// tree plus the environment overlay. Idempotent; skips work when the
/// snapshot already exists.
pub async fn materialize_snapshot(fixture: &Fixture, cache: &Path) -> Result<PathBuf, EvalError> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"snapshot-format-2-checkout-index");
    hash.update(std::fs::read(fixture.dir.join("manifest.json"))?);
    let mut overlay = fixture.env_files();
    overlay.sort_by(|a, b| a.1.cmp(&b.1));
    for (source, relative) in &overlay {
        hash.update(relative.to_string_lossy().as_bytes());
        hash.update(std::fs::read(source)?);
    }
    let fingerprint = format!("{:x}", hash.finalize());
    let upstream = cache.join(&fixture.manifest.instance_id).join("upstream");
    let snapshot = fixture.snapshot_path(cache);
    let stamp = cache
        .join(&fixture.manifest.instance_id)
        .join("snapshot.sha256");
    if snapshot.join(".git").is_dir()
        && std::fs::read_to_string(&stamp).ok().as_deref() == Some(&fingerprint)
    {
        return Ok(snapshot);
    }
    let id = fixture.id().to_owned();
    let err = move |message: String| EvalError::Fixture { id, message };

    if !upstream.join(".git").is_dir() {
        git(
            &[
                "clone",
                &fixture.manifest.repo,
                &upstream.display().to_string(),
            ],
            None,
        )
        .await?;
    }
    git(&["fetch", "--all", "--tags"], Some(&upstream)).await?;
    git(
        &["checkout", "--detach", &fixture.manifest.base_commit],
        Some(&upstream),
    )
    .await?;
    let head = git(&["rev-parse", "HEAD"], Some(&upstream)).await?;
    if head.trim() != fixture.manifest.base_commit {
        return Err(err(format!(
            "upstream does not have the pinned base commit {}: got {head}",
            fixture.manifest.base_commit
        )));
    }

    // Build the snapshot as one fresh commit: no upstream history (and thus
    // no gold/hidden material, ever) enters the agent-visible repo.
    if snapshot.exists() {
        std::fs::remove_dir_all(&snapshot)?;
    }
    std::fs::create_dir_all(&snapshot)?;
    // Export tracked files from the pinned index, preserving symlinks and
    // executable bits without copying upstream history or untracked build
    // products. Unlike git archive, this does not omit export-ignore tests.
    let destination = std::env::current_dir()?.join(&snapshot);
    git(
        &[
            "checkout-index",
            "--all",
            &format!("--prefix={}/", destination.display()),
        ],
        Some(&upstream),
    )
    .await?;
    for (source, name) in fixture.env_files() {
        let target = snapshot.join(name);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(source, &target)?;
    }
    let base =
        fixture.manifest.base_commit[..12.min(fixture.manifest.base_commit.len())].to_owned();
    git(
        &["init", "--quiet", "--initial-branch=main"],
        Some(&snapshot),
    )
    .await?;
    git(&["add", "-A", "--force"], Some(&snapshot)).await?;
    git(
        &[
            "-c",
            "user.name=anvil-eval",
            "-c",
            "user.email=eval@anvil.invalid",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            &format!("anvil-eval: base snapshot {base}"),
        ],
        Some(&snapshot),
    )
    .await?;
    if let Some(prepare) = &fixture.manifest.snapshot_prepare {
        run_prepare(&snapshot, prepare).await?;
        // Generated environment data is often gitignored upstream (it is a
        // build artifact there); fold it in regardless, by force.
        git(&["add", "-A", "--force"], Some(&snapshot)).await?;
        git(
            &[
                "-c",
                "user.name=anvil-eval",
                "-c",
                "user.email=eval@anvil.invalid",
                "commit",
                "--quiet",
                "--amend",
                "--no-edit",
            ],
            Some(&snapshot),
        )
        .await?;
    }
    std::fs::write(stamp, fingerprint)?;
    Ok(snapshot)
}

/// Run the fixture's declared environment-data step inside the snapshot's
/// own pinned devShell, then fold the result into the sealed base commit.
async fn run_prepare(snapshot: &Path, prepare: &str) -> Result<(), EvalError> {
    let output = tokio::process::Command::new("nix")
        .args(["develop", "--command", "bash", "-c", prepare])
        .current_dir(snapshot)
        .output()
        .await
        .map_err(|e| EvalError::Message(format!("snapshot prepare: {e}")))?;
    if !output.status.success() {
        return Err(EvalError::Message(format!(
            "snapshot prepare failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Run git, returning trimmed stdout; the error carries stderr.
pub async fn git(args: &[&str], cwd: Option<&Path>) -> Result<String, EvalError> {
    let mut command = tokio::process::Command::new("git");
    command.args(args);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let output = command
        .output()
        .await
        .map_err(|e| EvalError::Git(format!("{:?}: {e}", args.first())))?;
    if !output.status.success() {
        return Err(EvalError::Git(format!(
            "{:?}: {}",
            args.first(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if args.first() == Some(&"diff") {
        Ok(stdout.into_owned())
    } else {
        Ok(stdout.trim().to_owned())
    }
}

/// Write a string to a file, creating parents.
pub fn write_file(path: &Path, contents: &str) -> Result<(), EvalError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::File::create(path)?;
    file.write_all(contents.as_bytes())?;
    Ok(())
}
