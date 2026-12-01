use std::future::Future;
use std::pin::Pin;

use anvil_api::ExternalState;

/// The repository boundary behind the engine's convergence gate: where the
/// work branch, its pull-request identity, and its check results live. GitHub
/// is the production implementation; the eval harness drives the same engine
/// through a local-git implementation. There is deliberately no config-level
/// backend selector — production always constructs the GitHub client, and the
/// only other constructor lives in eval tooling.
pub trait Forge: Send + Sync {
    fn installation_token<'a>(&'a self) -> ForgeOperation<'a, String>;
    fn provision<'a>(
        &'a self,
        repo: &'a str,
        campaign_slug: &'a str,
        commission_slug: &'a str,
        target_ref: &'a str,
        title: &'a str,
        body: &'a str,
    ) -> ForgeOperation<'a, Provisioned>;
    fn external_state<'a>(
        &'a self,
        repo: &'a str,
        pr_number: i64,
        target_ref: &'a str,
        admitted_target_sha: &'a str,
    ) -> ForgeOperation<'a, ExternalState>;
    fn pull_merged<'a>(&'a self, repo: &'a str, pr_number: i64) -> ForgeOperation<'a, bool>;
    /// The clone URL the sandbox uses for this repository.
    fn repo_url(&self, repo: &str) -> String;
}

pub type ForgeOperation<'a, T> = Pin<Box<dyn Future<Output = Result<T, ForgeError>> + Send + 'a>>;

#[derive(Debug, thiserror::Error)]
pub enum ForgeError {
    #[error("{0}")]
    Remote(String),
    #[error("git: {0}")]
    Git(String),
}

/// What provisioning a commission yields: the deref'd target, the work branch
/// (owned by the agent from here on), and the pull-request identity that pins
/// external state to this commission.
#[derive(Debug, Clone, PartialEq)]
pub struct Provisioned {
    pub target_sha: String,
    pub branch: String,
    pub pr_number: i64,
}
