use anyhow::{anyhow, Result};
use async_trait::async_trait;
use harbor_core::{AgentContext, AGENT_NAMES, HARBOR_VERSION};
use harbor_runtime::SandboxEnvironment;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

pub fn list_agents() -> Vec<String> {
    let mut out: Vec<String> = AGENT_NAMES.iter().map(|s| s.to_string()).collect();
    out.sort();
    out
}

pub fn agent_options_schema(name: &str) -> Option<Value> {
    if !AGENT_NAMES.contains(&name) {
        return None;
    }
    match name {
        "nop" | "oracle" => Some(json!({
            "type": "object",
            "title": format!("{name}Options"),
            "properties": {},
            "additionalProperties": true
        })),
        "terminus-2" | "terminus-1" | "terminus" => Some(json!({
            "type": "object",
            "title": "TerminusOptions",
            "properties": {
                "max_episodes": { "type": "integer", "default": 50 },
                "temperature": { "type": "number", "default": 0.7 },
                "api_base": { "type": "string", "description": "Optional OpenAI-compatible base URL" }
            },
            "additionalProperties": false
        })),
        _ => Some(json!({
            "type": "object",
            "title": format!("{name}Options"),
            "properties": {
                "version": { "type": "string" },
                "reasoning_effort": { "type": "string", "enum": ["low", "medium", "high"] },
                "thinking": { "type": "string" }
            },
            "additionalProperties": false
        })),
    }
}

pub fn validate_agent_kwargs(name: &str, kwargs: &BTreeMap<String, Value>) -> Result<()> {
    if name == "nop" || name == "oracle" {
        return Ok(());
    }
    let schema =
        agent_options_schema(name).ok_or_else(|| anyhow!("unknown built-in agent: {name}"))?;
    let props = schema
        .get("properties")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let allow_extra = schema
        .get("additionalProperties")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !allow_extra {
        for k in kwargs.keys() {
            if !props.contains_key(k) {
                return Err(anyhow!("unknown kwarg '{k}' for agent '{name}'"));
            }
        }
    }
    Ok(())
}

#[async_trait]
pub trait HarborAgent: Send + Sync {
    fn name(&self) -> &str;
    fn version(&self) -> &str {
        HARBOR_VERSION
    }
    async fn setup(&self, _env: &dyn SandboxEnvironment) -> Result<()> {
        Ok(())
    }
    async fn run(
        &self,
        instruction: &str,
        env: &dyn SandboxEnvironment,
        task_dir: &Path,
    ) -> Result<AgentContext>;
}

pub struct NopAgent;

#[async_trait]
impl HarborAgent for NopAgent {
    fn name(&self) -> &str {
        "nop"
    }

    async fn run(
        &self,
        _instruction: &str,
        _env: &dyn SandboxEnvironment,
        _task_dir: &Path,
    ) -> Result<AgentContext> {
        Ok(AgentContext::default())
    }
}

pub struct OracleAgent;

#[async_trait]
impl HarborAgent for OracleAgent {
    fn name(&self) -> &str {
        "oracle"
    }

    async fn run(
        &self,
        _instruction: &str,
        env: &dyn SandboxEnvironment,
        task_dir: &Path,
    ) -> Result<AgentContext> {
        let sol_dir = task_dir.join("solution");
        let solve_sh = sol_dir.join("solve.sh");
        if !solve_sh.exists() {
            return Err(anyhow!(
                "oracle solution script not found: {}",
                solve_sh.display()
            ));
        }
        env.upload_dir(&sol_dir, "/solution").await?;
        let res = env
            .exec(
                "chmod +x /solution/solve.sh && /solution/solve.sh",
                None,
                None,
                None,
            )
            .await?;
        if res.return_code != 0 {
            return Err(anyhow!(
                "oracle solve.sh exited with {}: {}",
                res.return_code,
                res.stderr
            ));
        }
        Ok(AgentContext {
            metadata: Some(json!({ "stdout": res.stdout })),
            ..Default::default()
        })
    }
}

pub struct GenericAgent {
    agent_name: String,
    model_name: Option<String>,
}

impl GenericAgent {
    pub fn new(name: impl Into<String>, model_name: Option<String>) -> Self {
        Self {
            agent_name: name.into(),
            model_name,
        }
    }
}

#[async_trait]
impl HarborAgent for GenericAgent {
    fn name(&self) -> &str {
        &self.agent_name
    }

    async fn run(
        &self,
        instruction: &str,
        env: &dyn SandboxEnvironment,
        _task_dir: &Path,
    ) -> Result<AgentContext> {
        // Check for OpenAI-compatible API endpoint for native terminus-2 execution
        if self.agent_name == "terminus-2" || self.agent_name == "terminus" {
            if let (Ok(api_key), Some(model)) = (std::env::var("OPENAI_API_KEY"), &self.model_name)
            {
                let base = std::env::var("OPENAI_BASE_URL")
                    .unwrap_or_else(|_| "https://api.openai.com/v1".to_string());
                let client = reqwest::Client::new();
                let resp = client
                    .post(format!("{base}/chat/completions"))
                    .bearer_auth(api_key)
                    .json(&json!({
                        "model": model.split('/').last().unwrap_or(model),
                        "messages": [
                            {"role": "system", "content": "Output a single POSIX shell command to solve the task. No markdown fences."},
                            {"role": "user", "content": instruction}
                        ]
                    }))
                    .send()
                    .await?;
                if resp.status().is_success() {
                    let body: Value = resp.json().await?;
                    let cmd = body["choices"][0]["message"]["content"]
                        .as_str()
                        .unwrap_or("true");
                    let _ = env.exec(cmd, None, None, None).await?;
                    let pt = body["usage"]["prompt_tokens"].as_u64();
                    let ct = body["usage"]["completion_tokens"].as_u64();
                    return Ok(AgentContext {
                        n_input_tokens: pt,
                        n_output_tokens: ct,
                        ..Default::default()
                    });
                }
            }
        }
        Err(anyhow!(
            "agent '{}' requires an external CLI runtime or API key in container; native built-ins are 'nop', 'oracle', and 'terminus-2'",
            self.agent_name
        ))
    }
}

pub fn create_agent(name: &str, model_name: Option<String>) -> Box<dyn HarborAgent> {
    match name {
        "nop" => Box::new(NopAgent),
        "oracle" => Box::new(OracleAgent),
        other => Box::new(GenericAgent::new(other, model_name)),
    }
}
