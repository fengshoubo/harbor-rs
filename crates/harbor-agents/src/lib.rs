use anyhow::{anyhow, Result};
use async_trait::async_trait;
use harbor_core::atif::{AtifAgent, AtifStep, AtifTrajectory, ATIF_V2_FILENAME};
use harbor_core::{AgentContext, AGENT_NAMES, HARBOR_VERSION};
use harbor_runtime::SandboxEnvironment;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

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

    async fn run_in_trial(
        &self,
        instruction: &str,
        env: &dyn SandboxEnvironment,
        task_dir: &Path,
        _trial_dir: &Path,
        _session_id: &str,
    ) -> Result<AgentContext> {
        self.run(instruction, env, task_dir).await
    }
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

static SHARED_LLM_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

pub fn shared_llm_client() -> &'static reqwest::Client {
    SHARED_LLM_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(4096)
            .pool_idle_timeout(Duration::from_secs(90))
            .timeout(Duration::from_secs(120))
            .build()
            .expect("build shared reqwest LLM client")
    })
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct TerminusCommand {
    #[serde(default)]
    keystrokes: String,
    #[serde(default)]
    duration: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct TerminusResponse {
    #[serde(default)]
    analysis: String,
    #[serde(default)]
    plan: String,
    #[serde(default)]
    commands: Vec<TerminusCommand>,
    #[serde(default)]
    task_complete: bool,
}

pub struct Terminus2Agent {
    agent_name: String,
    model_name: Option<String>,
    api_base: Option<String>,
    max_episodes: usize,
}

impl Terminus2Agent {
    pub fn new(
        name: impl Into<String>,
        model_name: Option<String>,
        api_base: Option<String>,
        max_episodes: usize,
    ) -> Self {
        Self {
            agent_name: name.into(),
            model_name,
            api_base,
            max_episodes: max_episodes.max(1),
        }
    }

    async fn run_multi_turn(
        &self,
        instruction: &str,
        env: &dyn SandboxEnvironment,
        trial_dir: Option<&Path>,
        session_id: &str,
    ) -> Result<AgentContext> {
        let base = self
            .api_base
            .clone()
            .or_else(|| std::env::var("OPENAI_BASE_URL").ok())
            .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
        let base = base.trim_end_matches('/');
        let api_key = std::env::var("OPENAI_API_KEY").unwrap_or_else(|_| "mock-key".to_string());
        let model = self
            .model_name
            .clone()
            .unwrap_or_else(|| "terminus-2".to_string());
        let model_id = model.split('/').next_back().unwrap_or(&model).to_string();

        let client = shared_llm_client();
        let url = format!("{base}/chat/completions");

        let mut messages = vec![
            json!({
                "role": "system",
                "content": "You are an AI assistant solving command-line tasks. Respond strictly with JSON: {\"analysis\": \"...\", \"plan\": \"...\", \"commands\": [{\"keystrokes\": \"cmd\\n\", \"duration\": 1.0}], \"task_complete\": false}."
            }),
            json!({
                "role": "user",
                "content": instruction
            }),
        ];

        let mut steps = vec![AtifStep {
            step_id: 1,
            source: "user".to_string(),
            message: Some(json!(instruction)),
            tool_calls: Vec::new(),
            observation: None,
            metrics: None,
        }];

        let mut total_input_tokens: u64 = 0;
        let mut total_output_tokens: u64 = 0;
        let mut total_cost_usd: f64 = 0.0;
        let mut step_id: u64 = 2;

        for ep in 0..self.max_episodes {
            let req_body = json!({
                "model": model_id,
                "messages": messages,
                "temperature": 0.0,
            });
            let resp = client
                .post(&url)
                .bearer_auth(&api_key)
                .json(&req_body)
                .send()
                .await
                .map_err(|e| anyhow!("LLM request to {url} failed on episode {ep}: {e}"))?;

            if !resp.status().is_success() {
                let st = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Err(anyhow!("LLM endpoint returned HTTP {st}: {txt}"));
            }
            let body: Value = resp.json().await?;
            let pt = body["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
            let ct = body["usage"]["completion_tokens"].as_u64().unwrap_or(0);
            total_input_tokens += pt;
            total_output_tokens += ct;
            total_cost_usd += (pt as f64) * 0.000001 + (ct as f64) * 0.000004;

            let content = body["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("{}");
            messages.push(json!({ "role": "assistant", "content": content }));

            let parsed: TerminusResponse =
                serde_json::from_str(content).unwrap_or(TerminusResponse {
                    analysis: content.to_string(),
                    plan: String::new(),
                    commands: Vec::new(),
                    task_complete: true,
                });

            let mut observations = Vec::new();
            for cmd in &parsed.commands {
                let trimmed = cmd.keystrokes.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let exec_res = env.exec(trimmed, None, None, Some(30.0)).await?;
                observations.push(json!({
                    "command": trimmed,
                    "stdout": exec_res.stdout,
                    "stderr": exec_res.stderr,
                    "return_code": exec_res.return_code,
                }));
            }

            let tool_calls = parsed
                .commands
                .iter()
                .enumerate()
                .map(|(i, c)| harbor_core::atif::AtifToolCall {
                    tool_call_id: format!("ep{ep}_cmd{i}"),
                    function_name: "shell_exec".to_string(),
                    arguments: json!({ "keystrokes": c.keystrokes, "duration": c.duration }),
                })
                .collect();

            steps.push(AtifStep {
                step_id,
                source: "agent".to_string(),
                message: Some(json!(format!(
                    "Analysis: {}\nPlan: {}",
                    parsed.analysis, parsed.plan
                ))),
                tool_calls,
                observation: Some(json!({ "results": observations })),
                metrics: Some(json!({
                    "prompt_tokens": pt,
                    "completion_tokens": ct,
                })),
            });
            step_id += 1;

            if parsed.task_complete {
                break;
            }
            let obs_summary = serde_json::to_string(&observations).unwrap_or_default();
            messages.push(json!({
                "role": "user",
                "content": format!("Command output:\n{obs_summary}")
            }));
        }

        // Write real ATIF-v2.0 trajectory.json to disk when running inside a trial directory
        if let Some(tdir) = trial_dir {
            let agent_dir = tdir.join("agent");
            let traj = AtifTrajectory {
                schema_version: "ATIF-v2.0".to_string(),
                session_id: session_id.to_string(),
                agent: AtifAgent {
                    name: self.agent_name.clone(),
                    version: Some(HARBOR_VERSION.to_string()),
                    model_name: self.model_name.clone(),
                },
                steps,
                final_metrics: Some(json!({
                    "total_prompt_tokens": total_input_tokens,
                    "total_completion_tokens": total_output_tokens,
                    "total_cached_tokens": 0,
                    "total_cost_usd": total_cost_usd,
                })),
            };
            let json_bytes = serde_json::to_vec(&traj)?;
            let path = agent_dir.join(ATIF_V2_FILENAME);
            tokio::task::spawn_blocking(move || -> Result<()> {
                std::fs::create_dir_all(&agent_dir)?;
                std::fs::write(&path, json_bytes)?;
                Ok(())
            })
            .await??;
        }

        Ok(AgentContext {
            n_input_tokens: Some(total_input_tokens),
            n_cache_tokens: Some(0),
            n_output_tokens: Some(total_output_tokens),
            cost_usd: Some(total_cost_usd),
            metadata: Some(json!({ "episodes": step_id - 2 })),
        })
    }
}

#[async_trait]
impl HarborAgent for Terminus2Agent {
    fn name(&self) -> &str {
        &self.agent_name
    }

    async fn run(
        &self,
        instruction: &str,
        env: &dyn SandboxEnvironment,
        _task_dir: &Path,
    ) -> Result<AgentContext> {
        self.run_multi_turn(instruction, env, None, "adhoc").await
    }

    async fn run_in_trial(
        &self,
        instruction: &str,
        env: &dyn SandboxEnvironment,
        _task_dir: &Path,
        trial_dir: &Path,
        session_id: &str,
    ) -> Result<AgentContext> {
        self.run_multi_turn(instruction, env, Some(trial_dir), session_id)
            .await
    }
}

pub struct GenericAgent {
    agent_name: String,
}

impl GenericAgent {
    pub fn new(name: impl Into<String>, _model_name: Option<String>) -> Self {
        Self {
            agent_name: name.into(),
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
        _instruction: &str,
        _env: &dyn SandboxEnvironment,
        _task_dir: &Path,
    ) -> Result<AgentContext> {
        Err(anyhow!(
            "agent '{}' requires an external CLI runtime inside the container; native built-ins are 'nop', 'oracle', and 'terminus-2'",
            self.agent_name
        ))
    }
}

pub fn create_agent(name: &str, model_name: Option<String>) -> Box<dyn HarborAgent> {
    create_agent_with_kwargs(name, model_name, None)
}

pub fn create_agent_with_kwargs(
    name: &str,
    model_name: Option<String>,
    kwargs: Option<&BTreeMap<String, Value>>,
) -> Box<dyn HarborAgent> {
    match name {
        "nop" => Box::new(NopAgent),
        "oracle" => Box::new(OracleAgent),
        "terminus-2" | "terminus-1" | "terminus" => {
            let api_base = kwargs
                .and_then(|k| k.get("api_base"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let max_episodes = kwargs
                .and_then(|k| k.get("max_episodes"))
                .and_then(|v| v.as_u64())
                .unwrap_or(10) as usize;
            Box::new(Terminus2Agent::new(
                name,
                model_name,
                api_base,
                max_episodes,
            ))
        }
        other => Box::new(GenericAgent::new(other, model_name)),
    }
}
