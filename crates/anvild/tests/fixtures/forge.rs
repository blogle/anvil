use anvil_api::ExternalState;
use anvild::forge::{Forge, ForgeOperation, Provisioned};

/// The deterministic-engine-test forge: reproduces the pre-port no-forge
/// behavior (work always present, no checks) behind an explicit seam. The
/// engine itself no longer synthesizes external state — tests that need
/// vacuous convergence inject it deliberately.
#[derive(Clone, Default)]
pub struct SyntheticForge;

impl Forge for SyntheticForge {
    fn installation_token<'a>(&'a self) -> ForgeOperation<'a, String> {
        Box::pin(async { Ok("synthetic".to_owned()) })
    }

    fn provision<'a>(
        &'a self,
        _repo: &'a str,
        campaign_slug: &'a str,
        commission_slug: &'a str,
        _target_ref: &'a str,
        _title: &'a str,
        _body: &'a str,
    ) -> ForgeOperation<'a, Provisioned> {
        Box::pin(async move {
            Ok(Provisioned {
                target_sha: "base".to_owned(),
                branch: format!("anvil/{campaign_slug}/{commission_slug}"),
                pr_number: 1,
            })
        })
    }

    fn external_state<'a>(
        &'a self,
        _repo: &'a str,
        _pr_number: i64,
        _target_ref: &'a str,
        _admitted_target_sha: &'a str,
    ) -> ForgeOperation<'a, ExternalState> {
        Box::pin(async {
            Ok(ExternalState {
                checks: Vec::new(),
                mergeable: true,
                head_moved: false,
                work_present: true,
            })
        })
    }

    fn pull_merged<'a>(&'a self, _repo: &'a str, _pr_number: i64) -> ForgeOperation<'a, bool> {
        Box::pin(async { Ok(false) })
    }

    fn repo_url(&self, _repo: &str) -> String {
        "synthetic".to_owned()
    }
}
