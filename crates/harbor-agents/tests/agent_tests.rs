use anyhow::Result;
use async_trait::async_trait;
use harbor_agents::{
    agent_options_schema, create_agent, create_agent_with_kwargs, list_agents,
    validate_agent_kwargs, HarborAgent, Terminus2Agent,
};
use harbor_core::atif::{AtifTrajectory, ATIF_V2_FILENAME};
use harbor_runtime::{ExecResult, MockEnvironment, SandboxEnvironment};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct FailExecEnv;

#[async_trait]
impl SandboxEnvironment for FailExecEnv {
    fn env_type(&self) -> &str {
        "fail"
    }
    async fn start(&self, _force_build: bool) -> Result<()> {
        Ok(())
    }
    async fn stop(&self, _delete: bool) -> Result<()> {
        Ok(())
    }
    async fn exec(
        &self,
        _command: &str,
        _cwd: Option<&str>,
        _env: Option<&HashMap<String, String>>,
        _timeout_sec: Option<f64>,
    ) -> Result<ExecResult> {
        Ok(ExecResult {
            stdout: String::new(),
            stderr: "boom".into(),
            return_code: 2,
        })
    }
    async fn upload_file(&self, _s: &Path, _t: &str) -> Result<()> {
        Ok(())
    }
    async fn upload_dir(&self, _s: &Path, _t: &str) -> Result<()> {
        Ok(())
    }
    async fn download_file(&self, _s: &str, _t: &Path) -> Result<()> {
        Ok(())
    }
    async fn download_dir(&self, _s: &str, _t: &Path) -> Result<()> {
        Ok(())
    }
}

async fn spawn_http_llm(mode: &'static str, turns: usize) -> (String, tokio::task::JoinHandle<()>) {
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
                    if mode == "error500" {
                        let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail";
                        let _ = sock.write_all(resp.as_bytes()).await;
                        return;
                    }
                    let resp_body = if mode == "bad_json" {
                        json!({
                            "choices": [{"message": {"content": "not-json-at-all"}}],
                            "usage": {"prompt_tokens": 10, "completion_tokens": 5}
                        })
                        .to_string()
                    } else {
                        let parsed: serde_json::Value =
                            serde_json::from_slice(&buf[header_end..header_end + content_len])
                                .unwrap();
                        let asst_turns = if let Some(prev) = parsed["previous_response_id"].as_str()
                        {
                            // Stateful delta mode sends only 1 user message after turn 0
                            assert_eq!(parsed["messages"].as_array().unwrap().len(), 1);
                            prev.strip_prefix("resp-")
                                .unwrap()
                                .parse::<usize>()
                                .unwrap()
                        } else {
                            parsed["messages"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .filter(|m| m["role"].as_str() == Some("assistant"))
                                .count()
                        };
                        let done = asst_turns + 1 >= turns;
                        let inner = json!({
                            "analysis": format!("turn {}", asst_turns + 1),
                            "plan": "step",
                            "commands": if done { json!([]) } else { json!([{"keystrokes": "echo ok\n", "duration": 0.1}, {"keystrokes": "   ", "duration": 0.0}]) },
                            "task_complete": done
                        });
                        json!({
                            "id": format!("resp-{}", asst_turns + 1),
                            "choices": [{"message": {"role": "assistant", "content": inner.to_string()}}],
                            "usage": {"prompt_tokens": 100, "completion_tokens": 25}
                        })
                        .to_string()
                    };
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

#[test]
fn test_agent_registry_and_validation() {
    let agents = list_agents();
    assert!(agents.len() >= 52);
    assert!(agents.contains(&"nop".to_string()));
    assert!(agents.contains(&"oracle".to_string()));
    assert!(agents.contains(&"claude-code".to_string()));
    assert!(agents.contains(&"terminus-2".to_string()));
    assert!(agent_options_schema("nop").is_some());
    assert!(agent_options_schema("terminus-2").is_some());
    assert!(agent_options_schema("claude-code").is_some());
    assert!(agent_options_schema("nonexistent-agent").is_none());

    let mut bad = BTreeMap::new();
    bad.insert("totally_unknown_flag".to_string(), json!(true));
    assert!(validate_agent_kwargs("claude-code", &bad).is_err());
    assert!(validate_agent_kwargs("unknown-agent", &BTreeMap::new()).is_err());
    assert!(validate_agent_kwargs("nop", &bad).is_ok());
    assert!(validate_agent_kwargs("oracle", &bad).is_ok());

    let mut good_t2 = BTreeMap::new();
    good_t2.insert("http2".to_string(), json!(true));
    good_t2.insert("max_context_messages".to_string(), json!(10));
    assert!(validate_agent_kwargs("terminus-2", &good_t2).is_ok());
}

#[tokio::test]
async fn test_nop_oracle_and_generic_agents() {
    let env = MockEnvironment {
        start_delay: Duration::ZERO,
        exec_delay: Duration::ZERO,
        stop_delay: Duration::ZERO,
        reward_value: "1".into(),
    };
    let tmp = tempfile::tempdir().unwrap();

    let nop = create_agent("nop", None);
    assert_eq!(nop.name(), "nop");
    nop.setup(&env).await.unwrap();
    assert!(nop.run("hi", &env, tmp.path()).await.is_ok());

    let oracle = create_agent("oracle", None);
    assert_eq!(oracle.name(), "oracle");
    // Missing solve.sh
    assert!(oracle.run("hi", &env, tmp.path()).await.is_err());
    // Valid solve.sh
    std::fs::create_dir_all(tmp.path().join("solution")).unwrap();
    std::fs::write(tmp.path().join("solution/solve.sh"), "#!/bin/sh\necho ok\n").unwrap();
    assert!(oracle.run("hi", &env, tmp.path()).await.is_ok());
    // Non-zero exit from sandbox
    assert!(oracle.run("hi", &FailExecEnv, tmp.path()).await.is_err());

    let gen = create_agent("claude-code", Some("anthropic/claude".into()));
    assert_eq!(gen.name(), "claude-code");
    assert!(gen.run("hi", &env, tmp.path()).await.is_err());
}

#[tokio::test]
async fn test_terminus2_full_window_badjson_and_http_error() {
    let env = MockEnvironment {
        start_delay: Duration::ZERO,
        exec_delay: Duration::ZERO,
        stop_delay: Duration::ZERO,
        reward_value: "1".into(),
    };

    // 1) Full history + ATIF-v2.0 disk validation via create_agent_with_kwargs
    let (url, h1) = spawn_http_llm("ok", 6).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut kwargs = BTreeMap::new();
    kwargs.insert("api_base".into(), json!(url));
    kwargs.insert("max_episodes".into(), json!(10));
    let ag = create_agent_with_kwargs("terminus-2", Some("mock/t2".into()), Some(&kwargs));
    let ctx = ag
        .run_in_trial("Solve task", &env, tmp.path(), tmp.path(), "sess-full")
        .await
        .unwrap();
    assert_eq!(ctx.n_input_tokens, Some(600));
    assert_eq!(ctx.n_output_tokens, Some(150));
    let traj: AtifTrajectory = serde_json::from_slice(
        &std::fs::read(tmp.path().join("agent").join(ATIF_V2_FILENAME)).unwrap(),
    )
    .unwrap();
    assert_eq!(traj.schema_version, "ATIF-v2.0");
    assert_eq!(traj.steps.len(), 7);
    assert!(traj.validate().is_ok());
    // Also test run() without trial_dir
    assert!(ag.run("No disk", &env, tmp.path()).await.is_ok());
    h1.abort();

    // 2) Windowed context mode (max_context_messages = 2)
    let (url_w, h2) = spawn_http_llm("ok", 5).await;
    let ag_w = Terminus2Agent::new_with_opts(
        "terminus-2",
        Some("mock/t2".into()),
        Some(url_w),
        5,
        false,
        2,
    );
    let tmp_w = tempfile::tempdir().unwrap();
    let ctx_w = ag_w
        .run_in_trial("Windowed", &env, tmp_w.path(), tmp_w.path(), "sess-win")
        .await
        .unwrap();
    assert_eq!(ctx_w.n_input_tokens, Some(500));
    h2.abort();

    // 3) Malformed JSON content fallback (should stop cleanly with task_complete=true)
    let (url_b, h3) = spawn_http_llm("bad_json", 3).await;
    let ag_b = Terminus2Agent::new("terminus-2", Some("m".into()), Some(url_b), 3);
    let ctx_b = ag_b.run("Bad JSON", &env, tmp.path()).await.unwrap();
    assert_eq!(ctx_b.n_input_tokens, Some(10));
    h3.abort();

    // 4) Stateful O(T) delta mode (previous_response_id)
    let (url_s, h_s) = spawn_http_llm("ok", 6).await;
    let ag_s = Terminus2Agent::new_full(
        "terminus-2",
        Some("mock/t2".into()),
        Some(url_s),
        10,
        false,
        0,
        true,
    );
    let tmp_s = tempfile::tempdir().unwrap();
    let ctx_s = ag_s
        .run_in_trial("Stateful", &env, tmp_s.path(), tmp_s.path(), "sess-state")
        .await
        .unwrap();
    assert_eq!(ctx_s.n_input_tokens, Some(600));
    h_s.abort();

    // 5) Non-200 HTTP error propagates cleanly
    let (url_e, h4) = spawn_http_llm("error500", 3).await;
    let ag_e = Terminus2Agent::new("terminus-2", Some("m".into()), Some(url_e), 3);
    assert!(ag_e.run("Err 500", &env, tmp.path()).await.is_err());
    h4.abort();
}
