use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::grader::{Grade, GradeReport};
use crate::EvalError;

/// One rollout's full record: what ran, what the loop did, what it cost,
/// and the independent verdict. Everything on this path is attributable —
/// the resolved strategy (model and thinking variant included) rides on
/// every attempt row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RolloutRecord {
    pub schema: String,
    pub campaign: String,
    pub task: TaskIdentity,
    pub config: ConfigIdentity,
    pub repeat: u32,
    pub code_revision: String,
    pub grader_revision: String,
    pub outcome: Outcome,
    pub grade: GradeReport,
    pub spend: Spend,
    pub budget: BudgetConfig,
    pub artifacts: Artifacts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskIdentity {
    pub instance_id: String,
    pub repo: String,
    pub base_commit: String,
    pub dataset_revision: String,
    pub calibrated: bool,
    #[serde(default)]
    pub environment_lock_sha256: String,
    #[serde(default)]
    pub snapshot_sha: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigIdentity {
    pub name: String,
    pub lever: String,
    pub strategy: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Outcome {
    /// needs-review | escalated | failed | cancelled | deadline
    pub anvil_state: String,
    pub stop_reason: String,
    pub failure_category: String,
    pub public_review_ready: bool,
    pub public_checks_final: Vec<PublicCheckOutcome>,
    /// Attention items raised during the rollout: every budget stop,
    /// escalation, and environment failure the loop surfaced.
    pub attention: Vec<AttentionRecord>,
    /// Operator actions taken mid-rollout (always zero for automated runs;
    /// present so manual campaign runs stay honest).
    pub operator_interventions: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicCheckOutcome {
    pub name: String,
    pub conclusion: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionRecord {
    pub kind: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Spend {
    pub turns: u64,
    pub attempts: u64,
    pub tokens: i64,
    pub duration_secs: u64,
    #[serde(default)]
    pub attempts_detail: Vec<AttemptSpend>,
    /// Gap sequences exactly as the loop saw them, in order.
    pub gap_sequence: Vec<GapEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptSpend {
    pub n: i64,
    pub model: String,
    pub opencode_auth: Option<String>,
    pub turns: u64,
    pub tokens: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GapEvent {
    pub via: String,
    pub gaps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetConfig {
    pub turns: Option<u64>,
    pub tokens: Option<i64>,
    pub deadline_mins: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifacts {
    pub rollout_dir: String,
    pub patch: Option<String>,
}

impl RolloutRecord {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn write(&self, dir: &Path) -> Result<(), EvalError> {
        crate::fixtures::write_file(&dir.join("result.json"), &self.to_json())
    }
}

/// The paired, interleaved comparison over tasks x repeats x two
/// configurations, plus aggregate rates. Small deltas are leads, not proof —
/// the report records incompleteness rather than hiding it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignReport {
    pub schema: String,
    pub campaign: String,
    pub code_revision: String,
    pub lever: String,
    pub configs: Vec<ConfigIdentity>,
    pub runs: Vec<RolloutRecord>,
    pub unrun: Vec<UnrunPair>,
    pub aggregate: BTreeMap<String, ConfigAggregate>,
    pub ceiling_tokens: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnrunPair {
    pub task: String,
    pub config: String,
    pub repeat: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigAggregate {
    pub runs: u64,
    pub public_review_ready: u64,
    pub hidden_pass: u64,
    pub hidden_fail: u64,
    pub no_patch: u64,
    pub grade_errors: u64,
    pub escalated: u64,
    pub failed: u64,
    pub deadline_stops: u64,
    pub infra_failures: u64,
    pub total_turns: u64,
    pub total_tokens: i64,
    pub total_duration_secs: u64,
    /// Per-task hidden outcomes for the paired table.
    pub per_task: BTreeMap<String, TaskOutcome>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskOutcome {
    pub hidden_pass: u64,
    pub hidden_fail: u64,
    pub no_patch: u64,
    pub review_ready: u64,
    pub runs: u64,
}

impl ConfigAggregate {
    pub fn record(&mut self, record: &RolloutRecord) {
        self.runs += 1;
        if record.outcome.public_review_ready {
            self.public_review_ready += 1;
        }
        match record.grade.grade {
            Grade::Pass => self.hidden_pass += 1,
            Grade::Fail => self.hidden_fail += 1,
            Grade::NoPatch => self.no_patch += 1,
            Grade::Error { .. } => self.grade_errors += 1,
        }
        let task = self
            .per_task
            .entry(record.task.instance_id.clone())
            .or_default();
        task.runs += 1;
        match record.grade.grade {
            Grade::Pass => task.hidden_pass += 1,
            Grade::Fail | Grade::Error { .. } => task.hidden_fail += 1,
            Grade::NoPatch => task.no_patch += 1,
        }
        if record.outcome.public_review_ready {
            task.review_ready += 1;
        }
        match record.outcome.stop_reason.as_str() {
            "escalated" => self.escalated += 1,
            "failed" => {
                self.failed += 1;
                self.infra_failures += 1;
            }
            "deadline" => self.deadline_stops += 1,
            _ => {}
        }
        self.total_turns += record.spend.turns;
        self.total_tokens += record.spend.tokens;
        self.total_duration_secs += record.spend.duration_secs;
    }

    pub fn review_ready_rate(&self) -> Option<f64> {
        (self.runs > 0).then(|| self.public_review_ready as f64 / self.runs as f64)
    }

    pub fn hidden_pass_rate(&self) -> Option<f64> {
        (self.runs > 0).then(|| self.hidden_pass as f64 / self.runs as f64)
    }

    pub fn mean_turns(&self) -> Option<f64> {
        (self.runs > 0).then(|| self.total_turns as f64 / self.runs as f64)
    }

    pub fn mean_tokens(&self) -> Option<f64> {
        (self.runs > 0).then(|| self.total_tokens as f64 / self.runs as f64)
    }
}
