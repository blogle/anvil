//! anvil-eval — the internal comparative eval instrument (spec §6, amended).
//!
//! Drives the production engine, strategy, sandbox, and signal path against
//! pinned SWE-bench-Live fixtures through a local-git `Forge`: each rollout
//! gets an isolated bare remote and a declared set of public checks verified
//! by the runner in a clean checkout; the final pushed SHA is graded once by
//! an independent hidden-test harness whose results never feed the loop.
//! This is eval-only tooling at its own seam: production commissions keep
//! GitHub PRs (N1/N5/N6 intact), and there is no backend selector in the
//! daemon.

pub mod checks;
pub mod fixtures;
pub mod forge;
pub mod grader;
pub mod report;
pub mod rollout;

#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    #[error("git: {0}")]
    Git(String),
    #[error("command failed: {0}")]
    Exec(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("store: {0}")]
    Store(#[from] anvild::store::StoreError),
    #[error("fixture {id}: {message}")]
    Fixture { id: String, message: String },
    #[error("{0}")]
    Message(String),
}
