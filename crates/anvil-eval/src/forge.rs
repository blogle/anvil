use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anvil_api::ExternalState;
use anvild::forge::{Forge, ForgeError, ForgeOperation, Provisioned};

use crate::checks::CheckRunner;
use crate::fixtures::git;

/// The eval-only repository/check backend: one rollout's isolated bare git
/// remote plus its declared public checks. Provisioning recreates the bare
/// repo from the fixture snapshot, cuts the work branch with the same
/// `anvil: begin` seed commit the GitHub backend uses, and returns a
/// synthetic PR identity (1) rather than touching the production data
/// model. External state is observed live from the remote — head SHA, work
/// presence, target movement — and public-check conclusions are always keyed
/// to the exact current head, so a result for one SHA can never converge
/// another.
pub struct LocalGitForge {
    snapshot: PathBuf,
    remote: PathBuf,
    checks: CheckRunner,
    /// The branch this forge provisioned; one rollout drives exactly one
    /// commission, so this is also the external-state subject.
    provisioned: Mutex<Option<Provisioned>>,
}

impl LocalGitForge {
    /// Reattach an engine to an already provisioned rollout using the
    /// commission's durable provisioning snapshot; never reset its remote.
    pub fn resume(
        snapshot: &Path,
        remote: &Path,
        checks: CheckRunner,
        provisioned: Provisioned,
    ) -> Self {
        Self {
            snapshot: snapshot.to_owned(),
            remote: remote.to_owned(),
            checks,
            provisioned: Mutex::new(Some(provisioned)),
        }
    }

    pub fn new(snapshot: &Path, remote: &Path, checks: CheckRunner) -> Self {
        Self {
            snapshot: snapshot.to_owned(),
            remote: remote.to_owned(),
            checks,
            provisioned: Mutex::new(None),
        }
    }

    fn git_error(error: crate::EvalError) -> ForgeError {
        ForgeError::Git(error.to_string())
    }

    /// The remote's current branch head — the frozen SHA the rollout grades.
    pub async fn branch_head(&self, branch: &str) -> Result<String, crate::EvalError> {
        git(
            &["rev-parse", &format!("refs/heads/{branch}")],
            Some(&self.remote),
        )
        .await
    }

    /// Live external state for the rollout: head SHA, work presence, target
    /// movement, mergeability, and the public-check conclusions keyed to
    /// that exact head. The trait method delegates here with the
    /// provisioned branch; the rollout driver calls it directly after the
    /// loop stops.
    pub async fn observe(
        &self,
        branch: &str,
        target_ref: &str,
        admitted_target_sha: &str,
    ) -> Result<ExternalState, crate::EvalError> {
        let head = self.branch_head(branch).await?;
        let work_present = self.work_present(admitted_target_sha, &head).await?;
        let mergeable = self.mergeable(admitted_target_sha, &head).await?;
        let current_target = git(
            &["rev-parse", &format!("refs/heads/{target_ref}")],
            Some(&self.remote),
        )
        .await?;
        let checks = self.checks.results_for(&head).await;
        Ok(ExternalState {
            checks,
            mergeable,
            head_moved: current_target != admitted_target_sha,
            work_present,
        })
    }

    /// Export the agent's patch: the diff from the pinned base to the head,
    /// excluding the fixture's environment files, which are never graded.
    pub async fn export_patch(&self, branch: &str) -> Result<String, crate::EvalError> {
        let target = git(&["rev-parse", "refs/heads/main"], Some(&self.remote)).await?;
        git(
            &[
                "diff",
                &format!("{target}..refs/heads/{branch}"),
                "--",
                ".",
                ":(exclude)flake.nix",
                ":(exclude)flake.lock",
                ":(exclude).anvil-eval",
            ],
            Some(&self.remote),
        )
        .await
    }

    async fn work_present(&self, target: &str, head: &str) -> Result<bool, crate::EvalError> {
        let log = git(
            &["log", "--format=%s", &format!("{target}..{head}")],
            Some(&self.remote),
        )
        .await?;
        Ok(log
            .lines()
            .any(|message| !message.starts_with("anvil: begin")))
    }

    async fn mergeable(&self, target: &str, head: &str) -> Result<bool, crate::EvalError> {
        let merged = git(
            &["merge-base", "--is-ancestor", target, head],
            Some(&self.remote),
        )
        .await;
        Ok(merged.is_ok())
    }
}

impl Forge for LocalGitForge {
    fn installation_token<'a>(&'a self) -> ForgeOperation<'a, String> {
        Box::pin(async { Ok("eval-local".to_owned()) })
    }

    fn provision<'a>(
        &'a self,
        repo: &'a str,
        campaign_slug: &'a str,
        commission_slug: &'a str,
        target_ref: &'a str,
        _title: &'a str,
        _body: &'a str,
    ) -> ForgeOperation<'a, Provisioned> {
        Box::pin(async move {
            if repo != self.remote.display().to_string() {
                return Err(ForgeError::Git(format!(
                    "local forge serves only its own rollout remote: {repo}"
                )));
            }
            provision(
                &self.snapshot,
                &self.remote,
                campaign_slug,
                commission_slug,
                target_ref,
            )
            .await
            .map_err(Self::git_error)?;
            let branch = format!("anvil/{campaign_slug}/{commission_slug}");
            let provisioned = Provisioned {
                target_sha: git(&["rev-parse", "refs/heads/main"], Some(&self.remote))
                    .await
                    .map_err(Self::git_error)?,
                branch: branch.clone(),
                pr_number: 1,
            };
            *self.provisioned.lock().unwrap() = Some(provisioned.clone());
            Ok(provisioned)
        })
    }

    fn external_state<'a>(
        &'a self,
        repo: &'a str,
        _pr_number: i64,
        target_ref: &'a str,
        admitted_target_sha: &'a str,
    ) -> ForgeOperation<'a, ExternalState> {
        Box::pin(async move {
            if repo != self.remote.display().to_string() {
                return Err(ForgeError::Git(format!(
                    "local forge serves only its own rollout remote: {repo}"
                )));
            }
            let Some(provisioned) = self.provisioned.lock().unwrap().clone() else {
                return Err(ForgeError::Git(
                    "external state requested before provisioning".to_owned(),
                ));
            };
            self.observe(&provisioned.branch, target_ref, admitted_target_sha)
                .await
                .map_err(Self::git_error)
        })
    }

    fn pull_merged<'a>(&'a self, _repo: &'a str, _pr_number: i64) -> ForgeOperation<'a, bool> {
        Box::pin(async { Ok(false) })
    }

    fn repo_url(&self, _repo: &str) -> String {
        "/workspace/remote.git".to_owned()
    }
}

/// (Re)create the rollout's isolated bare remote from the snapshot and cut
/// the work branch with the `anvil: begin` seed commit — mirroring the
/// GitHub provisioning flow so work-presence detection behaves identically.
async fn provision(
    snapshot: &Path,
    remote: &Path,
    campaign_slug: &str,
    commission_slug: &str,
    target_ref: &str,
) -> Result<(), crate::EvalError> {
    if remote.exists() {
        std::fs::remove_dir_all(remote)?;
    }
    git(
        &["init", "--quiet", "--bare", &remote.display().to_string()],
        None,
    )
    .await?;
    git(
        &["symbolic-ref", "HEAD", &format!("refs/heads/{target_ref}")],
        Some(remote),
    )
    .await?;
    let remote_path = remote.display().to_string();
    git(
        &[
            "push",
            &remote_path,
            &format!("HEAD:refs/heads/{target_ref}"),
        ],
        Some(snapshot),
    )
    .await?;
    let target = git(&["rev-parse", "HEAD"], Some(snapshot)).await?;
    // The seed commit: an empty commit on top of the target so that
    // "anything beyond the seed" is exactly the agent's work, and an empty
    // diff at the seed records a no-patch rollout.
    let seed = git(
        &[
            "-c",
            "user.name=anvil",
            "-c",
            "user.email=eval@anvil.invalid",
            "commit-tree",
            &format!("{target}^{{tree}}"),
            "-p",
            &target,
            "-m",
            "anvil: begin",
        ],
        Some(remote),
    )
    .await?;
    git(
        &[
            "update-ref",
            &format!("refs/heads/anvil/{campaign_slug}/{commission_slug}"),
            &seed,
        ],
        Some(remote),
    )
    .await?;
    Ok(())
}
