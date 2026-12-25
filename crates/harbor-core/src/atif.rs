use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const ATIF_V2_FILENAME: &str = "trajectory.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AtifAgent {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub model_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AtifToolCall {
    pub tool_call_id: String,
    pub function_name: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AtifStep {
    pub step_id: u64,
    pub source: String,
    #[serde(default)]
    pub message: Option<serde_json::Value>,
    #[serde(default)]
    pub tool_calls: Vec<AtifToolCall>,
    #[serde(default)]
    pub observation: Option<serde_json::Value>,
    #[serde(default)]
    pub metrics: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AtifTrajectory {
    #[serde(default = "default_atif_v2")]
    pub schema_version: String,
    pub session_id: String,
    pub agent: AtifAgent,
    #[serde(default)]
    pub steps: Vec<AtifStep>,
    #[serde(default)]
    pub final_metrics: Option<serde_json::Value>,
}

fn default_atif_v2() -> String {
    "ATIF-v2.0".to_string()
}

impl AtifTrajectory {
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errs = Vec::new();
        if self.session_id.trim().is_empty() {
            errs.push("session_id must not be empty".to_string());
        }
        if self.agent.name.trim().is_empty() {
            errs.push("agent.name must not be empty".to_string());
        }
        for (idx, s) in self.steps.iter().enumerate() {
            if s.step_id == 0 {
                errs.push(format!("steps[{idx}].step_id must be >= 1"));
            }
            if !matches!(s.source.as_str(), "system" | "user" | "agent") {
                errs.push(format!(
                    "steps[{idx}].source must be system|user|agent, got {}",
                    s.source
                ));
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs)
        }
    }

    /// Upgrade ATIF v1.x trajectories losslessly to v2.0.
    pub fn to_v2(&self) -> Self {
        let mut out = self.clone();
        if !out.schema_version.starts_with("ATIF-v2") {
            out.schema_version = default_atif_v2();
        }
        out
    }
}
