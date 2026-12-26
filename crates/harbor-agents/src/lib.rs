use anyhow::{anyhow, Result};
use async_trait::async_trait;
use bytes::{BufMut, Bytes, BytesMut};
use harbor_core::atif::{AtifAgent, AtifStep, ATIF_V2_FILENAME};
use harbor_core::{AgentContext, AGENT_NAMES, HARBOR_VERSION};
use harbor_runtime::SandboxEnvironment;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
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
                "api_base": { "type": "string", "description": "Optional OpenAI-compatible base URL" },
                "http2": { "type": "boolean", "default": false, "description": "Use HTTP/2 prior-knowledge (h2c) sharded connection pool" },
                "max_context_messages": { "type": "integer", "default": 0, "description": "Sliding window message limit (0 = full history)" },
                "stateful": { "type": "boolean", "default": false, "description": "Use O(T) previous_response_id delta protocol when supported by the endpoint" }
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
static SHARED_LLM_H2_POOL: OnceLock<Vec<reqwest::Client>> = OnceLock::new();
static H2_ROUND_ROBIN: AtomicUsize = AtomicUsize::new(0);
const H2_POOL_SHARDS: usize = 64;

pub fn shared_llm_client() -> &'static reqwest::Client {
    SHARED_LLM_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .tcp_nodelay(true)
            .pool_max_idle_per_host(16384)
            .pool_idle_timeout(Duration::from_secs(90))
            .timeout(Duration::from_secs(120))
            .build()
            .expect("build shared reqwest LLM client")
    })
}

pub fn shared_llm_h2_client() -> &'static reqwest::Client {
    let pool = SHARED_LLM_H2_POOL.get_or_init(|| {
        (0..H2_POOL_SHARDS)
            .map(|_| {
                reqwest::Client::builder()
                    .no_proxy()
                    .http2_prior_knowledge()
                    .http2_adaptive_window(true)
                    .tcp_nodelay(true)
                    .timeout(Duration::from_secs(120))
                    .build()
                    .expect("build sharded h2c reqwest LLM client")
            })
            .collect()
    });
    let idx = H2_ROUND_ROBIN.fetch_add(1, Ordering::Relaxed) % pool.len();
    &pool[idx]
}

#[derive(Debug, Deserialize)]
struct ChatCompletionResp {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    choices: Vec<ChatChoice>,
    #[serde(default)]
    usage: Option<ChatUsage>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    #[serde(default)]
    message: ChatChoiceMsg,
}

#[derive(Debug, Default, Deserialize)]
struct ChatChoiceMsg {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ChatUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

#[derive(Serialize)]
struct BorrowedMsg<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Serialize)]
struct BorrowedChatReq<'a> {
    model: &'a str,
    temperature: f32,
    messages: Vec<BorrowedMsg<'a>>,
}

#[derive(Serialize)]
struct StatefulChatReq<'a> {
    model: &'a str,
    temperature: f32,
    previous_response_id: &'a str,
    messages: [BorrowedMsg<'a>; 1],
}

#[inline]
fn append_json_msg(buf: &mut Vec<u8>, role: &str, content: &str) -> Result<()> {
    buf.extend_from_slice(b",{\"role\":");
    serde_json::to_writer(&mut *buf, role)?;
    buf.extend_from_slice(b",\"content\":");
    serde_json::to_writer(&mut *buf, content)?;
    buf.push(b'}');
    Ok(())
}

#[derive(Serialize)]
struct ObsEntry<'a> {
    command: &'a str,
    stdout: String,
    stderr: String,
    return_code: i32,
}

#[derive(Serialize)]
struct ToolCallArgsRef<'a> {
    keystrokes: &'a str,
    duration: f64,
}

#[derive(Serialize)]
struct ToolCallRef<'a> {
    tool_call_id: String,
    function_name: &'static str,
    arguments: ToolCallArgsRef<'a>,
}

#[derive(Serialize)]
struct ObsWrap<'a> {
    results: &'a [ObsEntry<'a>],
}

#[derive(Serialize)]
struct StepMetrics {
    prompt_tokens: u64,
    completion_tokens: u64,
}

#[derive(Serialize)]
struct AtifStepRef<'a> {
    step_id: u64,
    source: &'static str,
    message: &'a str,
    tool_calls: &'a [ToolCallRef<'a>],
    observation: ObsWrap<'a>,
    metrics: StepMetrics,
}

const SYSTEM_PROMPT: &str = "You are an AI assistant solving command-line tasks. Respond strictly with JSON: {\"analysis\": \"...\", \"plan\": \"...\", \"commands\": [{\"keystrokes\": \"cmd\\n\", \"duration\": 1.0}], \"task_complete\": false}.";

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

#[inline]
fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
}

#[inline]
fn is_retryable_reqwest_err(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_body() || err.is_request()
}

fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let val = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    let secs = val.parse::<f64>().ok()?;
    if secs.is_finite() && secs >= 0.0 {
        Some((secs * 1000.0).min(30_000.0) as u64)
    } else {
        None
    }
}

pub struct Terminus2Agent {
    agent_name: String,
    model_name: Option<String>,
    api_base: Option<String>,
    max_episodes: usize,
    use_http2: bool,
    max_context_messages: usize,
    stateful: bool,
    api_max_retries: usize,
    api_retry_base_ms: u64,
}

impl Terminus2Agent {
    pub fn new(
        name: impl Into<String>,
        model_name: Option<String>,
        api_base: Option<String>,
        max_episodes: usize,
    ) -> Self {
        Self::new_with_opts(name, model_name, api_base, max_episodes, false, 0)
    }

    pub fn new_with_opts(
        name: impl Into<String>,
        model_name: Option<String>,
        api_base: Option<String>,
        max_episodes: usize,
        use_http2: bool,
        max_context_messages: usize,
    ) -> Self {
        Self::new_full(
            name,
            model_name,
            api_base,
            max_episodes,
            use_http2,
            max_context_messages,
            false,
        )
    }

    pub fn new_full(
        name: impl Into<String>,
        model_name: Option<String>,
        api_base: Option<String>,
        max_episodes: usize,
        use_http2: bool,
        max_context_messages: usize,
        stateful: bool,
    ) -> Self {
        Self {
            agent_name: name.into(),
            model_name,
            api_base,
            max_episodes: max_episodes.max(1),
            use_http2,
            max_context_messages,
            stateful,
            api_max_retries: 5,
            api_retry_base_ms: 500,
        }
    }

    pub fn with_api_retry(mut self, max_retries: usize, base_ms: u64) -> Self {
        self.api_max_retries = max_retries;
        self.api_retry_base_ms = base_ms;
        self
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
        let model_id = model.split('/').next_back().unwrap_or(&model);

        let enable_h2 =
            self.use_http2 || std::env::var("HARBOR_LLM_H2C").ok().as_deref() == Some("1");
        let client = if enable_h2 {
            shared_llm_h2_client()
        } else {
            shared_llm_client()
        };
        let url = format!("{base}/chat/completions");
        let auth_header = format!("Bearer {api_key}");

        // 3 protocol modes:
        //   1) stateful (previous_response_id delta): O(T) CPU, wire bytes, and RAM
        //   2) windowed (max_context_messages > 0): bounded O(W) per turn
        //   3) full-history incremental JSON buffer: O(T) CPU, full OpenAI wire compatibility
        let use_stateful = self.stateful;
        let use_window = !use_stateful && self.max_context_messages > 0;
        let mut req_buf: Vec<u8> =
            Vec::with_capacity(if use_stateful || use_window { 0 } else { 8192 });
        let mut tx_buf = BytesMut::with_capacity(if use_stateful || use_window { 4096 } else { 0 });
        let mut window_msgs: VecDeque<(String, String)> = if use_window {
            VecDeque::with_capacity(self.max_context_messages + 2)
        } else {
            VecDeque::new()
        };
        let mut prev_response_id: Option<String> = None;
        let mut last_user_obs = String::new();
        if !use_stateful && !use_window {
            req_buf.extend_from_slice(b"{\"model\":");
            serde_json::to_writer(&mut req_buf, model_id)?;
            req_buf.extend_from_slice(
                b",\"temperature\":0.0,\"messages\":[{\"role\":\"system\",\"content\":",
            );
            serde_json::to_writer(&mut req_buf, SYSTEM_PROMPT)?;
            req_buf.extend_from_slice(b"},{\"role\":\"user\",\"content\":");
            serde_json::to_writer(&mut req_buf, instruction)?;
            req_buf.push(b'}');
        }

        // Incremental ATIF-v2.0 JSON buffer so steps are dropped immediately each turn
        let mut atif_buf: Option<Vec<u8>> = if trial_dir.is_some() {
            let mut b = Vec::with_capacity(8192);
            b.extend_from_slice(b"{\"schema_version\":\"ATIF-v2.0\",\"session_id\":");
            serde_json::to_writer(&mut b, session_id)?;
            b.extend_from_slice(b",\"agent\":");
            let ag = AtifAgent {
                name: self.agent_name.clone(),
                version: Some(HARBOR_VERSION.to_string()),
                model_name: self.model_name.clone(),
            };
            serde_json::to_writer(&mut b, &ag)?;
            b.extend_from_slice(b",\"steps\":[");
            let user_step = AtifStep {
                step_id: 1,
                source: "user".to_string(),
                message: Some(json!(instruction)),
                tool_calls: Vec::new(),
                observation: None,
                metrics: None,
            };
            serde_json::to_writer(&mut b, &user_step)?;
            Some(b)
        } else {
            None
        };

        let mut total_input_tokens: u64 = 0;
        let mut total_output_tokens: u64 = 0;
        let mut total_cost_usd: f64 = 0.0;
        let mut total_api_retries: usize = 0;
        let mut step_id: u64 = 2;
        let mut obs_buf: Vec<u8> = Vec::with_capacity(512);
        let mut msg_buf: String = String::with_capacity(256);

        for ep in 0..self.max_episodes {
            let body_bytes: Bytes = if use_stateful {
                let mut w = (&mut tx_buf).writer();
                if let Some(ref prev_id) = prev_response_id {
                    let req = StatefulChatReq {
                        model: model_id,
                        temperature: 0.0,
                        previous_response_id: prev_id.as_str(),
                        messages: [BorrowedMsg {
                            role: "user",
                            content: last_user_obs.as_str(),
                        }],
                    };
                    serde_json::to_writer(&mut w, &req)?;
                } else {
                    let req = BorrowedChatReq {
                        model: model_id,
                        temperature: 0.0,
                        messages: vec![
                            BorrowedMsg {
                                role: "system",
                                content: SYSTEM_PROMPT,
                            },
                            BorrowedMsg {
                                role: "user",
                                content: instruction,
                            },
                        ],
                    };
                    serde_json::to_writer(&mut w, &req)?;
                }
                tx_buf.split().freeze()
            } else if use_window {
                let mut msgs = Vec::with_capacity(2 + window_msgs.len());
                msgs.push(BorrowedMsg {
                    role: "system",
                    content: SYSTEM_PROMPT,
                });
                msgs.push(BorrowedMsg {
                    role: "user",
                    content: instruction,
                });
                for (r, c) in &window_msgs {
                    msgs.push(BorrowedMsg {
                        role: r.as_str(),
                        content: c.as_str(),
                    });
                }
                let req = BorrowedChatReq {
                    model: model_id,
                    temperature: 0.0,
                    messages: msgs,
                };
                serde_json::to_writer((&mut tx_buf).writer(), &req)?;
                tx_buf.split().freeze()
            } else {
                req_buf.extend_from_slice(b"]}");
                let b = Bytes::copy_from_slice(&req_buf);
                req_buf.truncate(req_buf.len() - 2);
                b
            };

            let mut resp_bytes_opt: Option<Bytes> = None;
            let mut last_err: Option<anyhow::Error> = None;
            for attempt in 0..=self.api_max_retries {
                let send_res = client
                    .post(&url)
                    .header(reqwest::header::AUTHORIZATION, &auth_header)
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(body_bytes.clone())
                    .send()
                    .await;
                let resp = match send_res {
                    Ok(r) => r,
                    Err(e) => {
                        let retryable = is_retryable_reqwest_err(&e);
                        last_err = Some(anyhow!(
                            "LLM request to {url} failed on episode {ep} (attempt {}/{}): {e}",
                            attempt + 1,
                            self.api_max_retries + 1
                        ));
                        if retryable && attempt < self.api_max_retries {
                            let shift = attempt.min(16) as u32;
                            let delay_ms = self
                                .api_retry_base_ms
                                .saturating_mul(1u64 << shift)
                                .min(30_000);
                            total_api_retries += 1;
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            continue;
                        }
                        return Err(last_err.unwrap());
                    }
                };

                if !resp.status().is_success() {
                    let st = resp.status();
                    let retry_after_ms = parse_retry_after_ms(resp.headers());
                    let txt = resp.text().await.unwrap_or_default();
                    let err = anyhow!("LLM endpoint returned HTTP {st}: {txt}");
                    if is_retryable_status(st) && attempt < self.api_max_retries {
                        let shift = attempt.min(16) as u32;
                        let delay_ms = retry_after_ms.unwrap_or_else(|| {
                            self.api_retry_base_ms
                                .saturating_mul(1u64 << shift)
                                .min(30_000)
                        });
                        total_api_retries += 1;
                        last_err = Some(err);
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    return Err(err);
                }

                match resp.bytes().await {
                    Ok(b) => {
                        resp_bytes_opt = Some(b);
                        break;
                    }
                    Err(e) => {
                        let retryable = is_retryable_reqwest_err(&e);
                        last_err = Some(anyhow!(
                            "LLM response body read failed on episode {ep} (attempt {}/{}): {e}",
                            attempt + 1,
                            self.api_max_retries + 1
                        ));
                        if retryable && attempt < self.api_max_retries {
                            let shift = attempt.min(16) as u32;
                            let delay_ms = self
                                .api_retry_base_ms
                                .saturating_mul(1u64 << shift)
                                .min(30_000);
                            total_api_retries += 1;
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            continue;
                        }
                        return Err(last_err.unwrap());
                    }
                }
            }
            let resp_bytes = resp_bytes_opt
                .ok_or_else(|| last_err.unwrap_or_else(|| anyhow!("LLM request exhausted retries")))?;
            let body: ChatCompletionResp = serde_json::from_slice(&resp_bytes)?;
            if use_stateful {
                prev_response_id = body.id.clone();
            }
            let (pt, ct) = body
                .usage
                .as_ref()
                .map(|u| (u.prompt_tokens, u.completion_tokens))
                .unwrap_or((0, 0));
            total_input_tokens += pt;
            total_output_tokens += ct;
            total_cost_usd += (pt as f64) * 0.000001 + (ct as f64) * 0.000004;

            let content = body
                .choices
                .first()
                .and_then(|c| c.message.content.as_deref())
                .unwrap_or("{}");

            let parsed: TerminusResponse =
                serde_json::from_str(content).unwrap_or(TerminusResponse {
                    analysis: content.to_string(),
                    plan: String::new(),
                    commands: Vec::new(),
                    task_complete: true,
                });

            let mut observations: Vec<ObsEntry<'_>> = Vec::with_capacity(parsed.commands.len());
            for cmd in &parsed.commands {
                let trimmed = cmd.keystrokes.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let exec_res = env.exec(trimmed, None, None, Some(30.0)).await?;
                observations.push(ObsEntry {
                    command: trimmed,
                    stdout: exec_res.stdout,
                    stderr: exec_res.stderr,
                    return_code: exec_res.return_code,
                });
            }

            if let Some(ref mut abuf) = atif_buf {
                let tool_calls: Vec<ToolCallRef<'_>> = parsed
                    .commands
                    .iter()
                    .enumerate()
                    .map(|(i, c)| ToolCallRef {
                        tool_call_id: format!("ep{ep}_cmd{i}"),
                        function_name: "shell_exec",
                        arguments: ToolCallArgsRef {
                            keystrokes: c.keystrokes.as_str(),
                            duration: c.duration,
                        },
                    })
                    .collect();
                msg_buf.clear();
                msg_buf.push_str("Analysis: ");
                msg_buf.push_str(&parsed.analysis);
                msg_buf.push_str("\nPlan: ");
                msg_buf.push_str(&parsed.plan);
                let step = AtifStepRef {
                    step_id,
                    source: "agent",
                    message: &msg_buf,
                    tool_calls: &tool_calls,
                    observation: ObsWrap {
                        results: &observations,
                    },
                    metrics: StepMetrics {
                        prompt_tokens: pt,
                        completion_tokens: ct,
                    },
                };
                abuf.push(b',');
                serde_json::to_writer(&mut *abuf, &step)?;
            }
            step_id += 1;

            if parsed.task_complete {
                break;
            }

            obs_buf.clear();
            obs_buf.extend_from_slice(b"Command output:\n");
            let _ = serde_json::to_writer(&mut obs_buf, &observations);
            let user_obs = std::str::from_utf8(&obs_buf).unwrap_or("Command output:\n[]");
            if use_stateful {
                last_user_obs.clear();
                last_user_obs.push_str(user_obs);
            } else if use_window {
                window_msgs.push_back(("assistant".to_string(), content.to_string()));
                window_msgs.push_back(("user".to_string(), user_obs.to_string()));
                while window_msgs.len() > self.max_context_messages {
                    window_msgs.pop_front();
                }
            } else {
                append_json_msg(&mut req_buf, "assistant", content)?;
                append_json_msg(&mut req_buf, "user", user_obs)?;
            }
        }

        // Write real ATIF-v2.0 trajectory.json to disk when running inside a trial directory
        if let (Some(tdir), Some(mut abuf)) = (trial_dir, atif_buf) {
            abuf.extend_from_slice(b"],\"final_metrics\":");
            let fm = json!({
                "total_prompt_tokens": total_input_tokens,
                "total_completion_tokens": total_output_tokens,
                "total_cached_tokens": 0,
                "total_cost_usd": total_cost_usd,
            });
            serde_json::to_writer(&mut abuf, &fm)?;
            abuf.push(b'}');

            let agent_dir = tdir.join("agent");
            let path = agent_dir.join(ATIF_V2_FILENAME);
            tokio::task::spawn_blocking(move || -> Result<()> {
                std::fs::create_dir_all(&agent_dir)?;
                std::fs::write(&path, abuf)?;
                Ok(())
            })
            .await??;
        }

        Ok(AgentContext {
            n_input_tokens: Some(total_input_tokens),
            n_cache_tokens: Some(0),
            n_output_tokens: Some(total_output_tokens),
            cost_usd: Some(total_cost_usd),
            metadata: Some(json!({
                "episodes": step_id - 2,
                "api_retries": total_api_retries,
            })),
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
            let use_http2 = kwargs
                .and_then(|k| k.get("http2"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let max_context_messages = kwargs
                .and_then(|k| k.get("max_context_messages"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let stateful = kwargs
                .and_then(|k| k.get("stateful"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Box::new(Terminus2Agent::new_full(
                name,
                model_name,
                api_base,
                max_episodes,
                use_http2,
                max_context_messages,
                stateful,
            ))
        }
        other => Box::new(GenericAgent::new(other, model_name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harbor_core::atif::AtifTrajectory;
    use harbor_runtime::MockEnvironment;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_test_llm(turns: usize) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = Vec::with_capacity(8192);
                    let mut tmp = [0u8; 4096];
                    loop {
                        buf.clear();
                        // Read headers
                        let header_end = loop {
                            let n = match sock.read(&mut tmp).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => n,
                            };
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        };
                        let hdr = String::from_utf8_lossy(&buf[..header_end]).to_string();
                        let content_len: usize = hdr
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                if k.eq_ignore_ascii_case("content-length") {
                                    v.trim().parse().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        while buf.len() < header_end + content_len {
                            let n = match sock.read(&mut tmp).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => n,
                            };
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        let body = &buf[header_end..header_end + content_len];
                        let parsed: Value = serde_json::from_slice(body).unwrap();
                        let asst_turns = parsed["messages"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter(|m| m["role"].as_str() == Some("assistant"))
                            .count();
                        let done = asst_turns + 1 >= turns;
                        let inner = json!({
                            "analysis": format!("turn {}", asst_turns + 1),
                            "plan": "continue",
                            "commands": if done { json!([]) } else { json!([{"keystrokes": "echo hi\n", "duration": 0.1}]) },
                            "task_complete": done
                        });
                        let resp_body = json!({
                            "id": "mock",
                            "object": "chat.completion",
                            "model": "mock/terminus-2",
                            "choices": [{"index": 0, "message": {"role": "assistant", "content": inner.to_string()}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120}
                        }).to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                            resp_body.len(),
                            resp_body
                        );
                        if sock.write_all(resp.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (format!("http://{addr}/v1"), handle)
    }

    #[tokio::test]
    async fn test_incremental_atif_and_req_buf_multi_turn() {
        let turns = 12;
        let (api_base, handle) = spawn_test_llm(turns).await;
        let tmp = std::env::temp_dir().join(format!("harbor_agent_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let env = MockEnvironment {
            start_delay: Duration::ZERO,
            exec_delay: Duration::ZERO,
            stop_delay: Duration::ZERO,
            reward_value: "1".to_string(),
        };

        let agent = Terminus2Agent::new_with_opts(
            "terminus-2",
            Some("mock/terminus-2".to_string()),
            Some(api_base),
            turns + 2,
            false,
            0,
        );
        let ctx = agent
            .run_in_trial(
                "Test instruction \"with quotes\"",
                &env,
                &tmp,
                &tmp,
                "sess-123",
            )
            .await
            .unwrap();
        assert_eq!(ctx.n_input_tokens, Some(100 * turns as u64));
        assert_eq!(ctx.n_output_tokens, Some(20 * turns as u64));

        let traj_bytes = std::fs::read(tmp.join("agent").join(ATIF_V2_FILENAME)).unwrap();
        let traj: AtifTrajectory = serde_json::from_slice(&traj_bytes).unwrap();
        assert_eq!(traj.schema_version, "ATIF-v2.0");
        assert_eq!(traj.steps.len(), turns + 1);
        assert!(traj.validate().is_ok());

        let _ = std::fs::remove_dir_all(&tmp);
        handle.abort();
    }

    #[tokio::test]
    async fn test_api_retry_recovers_from_503_and_429() {
        use std::sync::Arc;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits_conn = Arc::clone(&hits_srv);
                tokio::spawn(async move {
                    let mut buf = Vec::with_capacity(8192);
                    let mut tmp = [0u8; 4096];
                    loop {
                        buf.clear();
                        let header_end = loop {
                            let n = match sock.read(&mut tmp).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => n,
                            };
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        };
                        let hdr = String::from_utf8_lossy(&buf[..header_end]).to_string();
                        let content_len: usize = hdr
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                if k.eq_ignore_ascii_case("content-length") {
                                    v.trim().parse().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        while buf.len() < header_end + content_len {
                            let n = match sock.read(&mut tmp).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => n,
                            };
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        let attempt = hits_conn.fetch_add(1, Ordering::SeqCst);
                        let resp = if attempt == 0 {
                            let body = "{\"error\":\"temporary overload\"}";
                            format!(
                                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        } else if attempt == 1 {
                            let body = "{\"error\":\"rate limited\"}";
                            format!(
                                "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        } else {
                            let inner = json!({
                                "analysis": "recovered",
                                "plan": "finish",
                                "commands": [],
                                "task_complete": true
                            });
                            let resp_body = json!({
                                "id": "mock-retry",
                                "object": "chat.completion",
                                "model": "mock/terminus-2",
                                "choices": [{"index": 0, "message": {"role": "assistant", "content": inner.to_string()}, "finish_reason": "stop"}],
                                "usage": {"prompt_tokens": 50, "completion_tokens": 10, "total_tokens": 60}
                            })
                            .to_string();
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                resp_body.len(),
                                resp_body
                            )
                        };
                        let _ = sock.write_all(resp.as_bytes()).await;
                        return;
                    }
                });
            }
        });

        let env = MockEnvironment {
            start_delay: Duration::ZERO,
            exec_delay: Duration::ZERO,
            stop_delay: Duration::ZERO,
            reward_value: "1".to_string(),
        };
        let agent = Terminus2Agent::new_with_opts(
            "terminus-2",
            Some("mock/terminus-2".to_string()),
            Some(format!("http://{addr}/v1")),
            3,
            false,
            0,
        )
        .with_api_retry(5, 10);

        let ctx = agent
            .run("Verify retry recovery", &env, Path::new("/tmp"))
            .await
            .expect("agent should recover from 503 and 429");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert_eq!(ctx.n_input_tokens, Some(50));
        assert_eq!(ctx.n_output_tokens, Some(10));
        let md = ctx.metadata.unwrap();
        assert_eq!(md["episodes"], 1);
        assert_eq!(md["api_retries"], 2);
        handle.abort();
    }
}
