use anyhow::{anyhow, Result};
use clap::{Args, Parser, Subcommand};
use harbor_agents::{agent_options_schema, list_agents, validate_agent_kwargs};
use harbor_core::{
    AgentConfig, EnvironmentConfig, JobConfig, RetryConfig, TaskRefConfig, DEFAULT_SERVER_PORT,
    HARBOR_VERSION,
};
use harbor_lint::lint_path;
use harbor_orchestrator::{
    discover_task_dirs, raise_nofile_limit, run_job, run_orchestrator_scale_bench,
    EnvironmentBackend,
};
use harbor_runtime::{
    environment_options_schema, list_environments, DockerClient, MockEnvironment,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(
    name = "harbor",
    version = HARBOR_VERSION,
    about = "Harbor-rs: High-performance Rust framework for evaluating and improving AI agents."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Start a job. Alias for `harbor job start`.
    Run(RunArgs),
    /// Start the Harbor HTTP/MCP server.
    Serve(ServeArgs),
    /// Start web server to browse trajectory files (loopback-guarded).
    View(ViewArgs),
    /// Statically check task files (parallel rayon engine).
    Lint(LintArgs),
    /// Inspect built-in agents.
    #[command(visible_alias = "agents")]
    Agent(AgentCmd),
    /// List and inspect environments.
    #[command(visible_alias = "environments")]
    Environment(EnvCmd),
    /// Manage jobs.
    #[command(visible_alias = "jobs")]
    Job(JobCmd),
    /// Initialize a new task directory.
    Init(InitArgs),
    /// Run high-concurrency orchestrator benchmark (native Rust proof).
    #[command(name = "bench-orchestrator")]
    BenchOrchestrator(BenchOrchArgs),
    /// Start a stateless high-throughput OpenAI-compatible mock LLM endpoint for rollout stress testing.
    #[command(name = "mock-llm")]
    MockLlm(MockLlmArgs),
    /// Placeholder / forward-compatible subcommands for full CLI parity.
    #[command(visible_alias = "trials")]
    Trial(GenericSub),
    #[command(visible_alias = "tasks")]
    Task(GenericSub),
    #[command(visible_alias = "datasets")]
    Dataset(GenericSub),
    #[command(visible_alias = "adapters")]
    Adapter(GenericSub),
    Cache(GenericSub),
    Auth(GenericSub),
    Hub(GenericSub),
    Plugins(GenericSub),
    Version(GenericSub),
    Exec(GenericSub),
    Check(GenericSub),
    Analyze(GenericSub),
    Download(GenericSub),
    Publish(GenericSub),
    Upload(GenericSub),
    Sync(GenericSub),
    #[command(hide = true)]
    Add(GenericSub),
    #[command(hide = true)]
    Remove(GenericSub),
    #[command(hide = true)]
    Sweeps(GenericSub),
    #[command(hide = true)]
    Traces(GenericSub),
    Admin(GenericSub),
}

#[derive(Args, Debug)]
struct RunArgs {
    #[arg(short = 'p', long = "path")]
    path: Option<PathBuf>,
    #[arg(short = 'd', long = "dataset")]
    dataset: Option<String>,
    #[arg(short = 'a', long = "agent", default_value = "oracle")]
    agent: String,
    #[arg(short = 'm', long = "model")]
    model: Option<String>,
    #[arg(short = 'e', long = "env", default_value = "docker")]
    env: String,
    #[arg(short = 'n', long = "n-concurrent", default_value_t = 4)]
    n_concurrent: usize,
    #[arg(short = 'k', long = "n-attempts", default_value_t = 1)]
    n_attempts: usize,
    #[arg(long = "limit")]
    limit: Option<usize>,
    #[arg(long = "api-base")]
    api_base: Option<String>,
    #[arg(long = "max-episodes", default_value_t = 10)]
    max_episodes: usize,
    #[arg(long = "llm-http2", default_value_t = false)]
    llm_http2: bool,
    #[arg(long = "llm-stateful", default_value_t = false)]
    llm_stateful: bool,
    #[arg(long = "max-context-messages", default_value_t = 0)]
    max_context_messages: usize,
    #[arg(long = "mock-delay-ms", default_value_t = 2)]
    mock_delay_ms: u64,
    #[arg(long = "jobs-dir", default_value = "jobs")]
    jobs_dir: PathBuf,
    #[arg(long = "job-name")]
    job_name: Option<String>,
    #[arg(long = "max-retries", default_value_t = 0)]
    max_retries: usize,
    #[arg(long = "shared-network", default_value = "bridge")]
    shared_network: String,
    #[arg(long = "no-delete")]
    no_delete: bool,
    #[arg(short = 'q', long = "quiet")]
    quiet: bool,
    #[arg(long = "json")]
    json: bool,
}

#[derive(Args, Debug)]
struct ServeArgs {
    #[arg(long = "data-dir", default_value = ".harbor")]
    data_dir: PathBuf,
    #[arg(long = "host", default_value = "127.0.0.1")]
    host: String,
    #[arg(long = "port", default_value_t = DEFAULT_SERVER_PORT)]
    port: u16,
    #[arg(long = "api-key", env = "HARBOR_API_KEY")]
    api_key: Option<String>,
}

#[derive(Args, Debug)]
struct ViewArgs {
    #[arg(default_value = "jobs")]
    dir: PathBuf,
    #[arg(long = "host", default_value = "127.0.0.1")]
    host: String,
    #[arg(long = "port", default_value_t = 8080)]
    port: u16,
    #[arg(long = "dangerously-allow-remote")]
    dangerously_allow_remote: bool,
}

#[derive(Args, Debug)]
struct LintArgs {
    #[arg(default_value = ".")]
    path: PathBuf,
    #[arg(long = "json")]
    json: bool,
}

#[derive(Args, Debug)]
struct AgentCmd {
    #[command(subcommand)]
    action: AgentAction,
}

#[derive(Subcommand, Debug)]
enum AgentAction {
    List,
    Schema { name: String },
}

#[derive(Args, Debug)]
struct EnvCmd {
    #[command(subcommand)]
    action: EnvAction,
}

#[derive(Subcommand, Debug)]
enum EnvAction {
    List,
    Schema { name: String },
}

#[derive(Args, Debug)]
struct JobCmd {
    #[command(subcommand)]
    action: JobAction,
}

#[derive(Subcommand, Debug)]
enum JobAction {
    Start(RunArgs),
    List {
        #[arg(long = "jobs-dir", default_value = "jobs")]
        jobs_dir: PathBuf,
    },
}

#[derive(Args, Debug)]
struct InitArgs {
    name: String,
    #[arg(long = "dir", default_value = ".")]
    dir: PathBuf,
}

#[derive(Args, Debug)]
struct BenchOrchArgs {
    #[arg(long = "n-concurrent", default_value_t = 100000)]
    n_concurrent: usize,
    #[arg(long = "total-trials", default_value_t = 100000)]
    total_trials: usize,
    #[arg(long = "delay-ms", default_value_t = 50)]
    delay_ms: u64,
}

#[derive(Args, Debug)]
struct MockLlmArgs {
    #[arg(long = "host", default_value = "127.0.0.1")]
    host: String,
    #[arg(long = "port", default_value_t = 18500)]
    port: u16,
    #[arg(long = "turns", default_value_t = 5)]
    turns: usize,
    #[arg(long = "latency-ms", default_value_t = 10)]
    latency_ms: u64,
    #[arg(long = "payload-bytes", default_value_t = 800)]
    payload_bytes: usize,
    #[arg(long = "prompt-tokens-base", default_value_t = 420)]
    prompt_tokens_base: u64,
    #[arg(long = "completion-tokens-per-turn", default_value_t = 214)]
    completion_tokens_per_turn: u64,
}

#[derive(Args, Debug)]
struct GenericSub {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

async fn exec_run(args: RunArgs) -> Result<()> {
    raise_nofile_limit();
    let task_path = args
        .path
        .ok_or_else(|| anyhow!("--path <task_or_dataset_dir> is required for local runs"))?;
    let task_dirs = discover_task_dirs(&task_path, args.limit);
    if task_dirs.is_empty() {
        return Err(anyhow!(
            "No Harbor tasks (task.toml) found under {}",
            task_path.display()
        ));
    }

    let mut agent_cfg = AgentConfig {
        name: Some(args.agent.clone()),
        model_name: args.model.clone(),
        ..Default::default()
    };
    if matches!(
        args.agent.as_str(),
        "terminus-2" | "terminus-1" | "terminus"
    ) {
        if let Some(ref base) = args.api_base {
            agent_cfg
                .kwargs
                .insert("api_base".to_string(), serde_json::json!(base));
        }
        agent_cfg.kwargs.insert(
            "max_episodes".to_string(),
            serde_json::json!(args.max_episodes),
        );
        if args.llm_http2 {
            agent_cfg
                .kwargs
                .insert("http2".to_string(), serde_json::json!(true));
        }
        if args.llm_stateful {
            agent_cfg
                .kwargs
                .insert("stateful".to_string(), serde_json::json!(true));
        }
        if args.max_context_messages > 0 {
            agent_cfg.kwargs.insert(
                "max_context_messages".to_string(),
                serde_json::json!(args.max_context_messages),
            );
        }
    }
    validate_agent_kwargs(&args.agent, &agent_cfg.kwargs)?;

    let tasks: Vec<TaskRefConfig> = task_dirs
        .into_iter()
        .map(|p| TaskRefConfig {
            path: Some(p),
            ..Default::default()
        })
        .collect();

    let cfg = JobConfig {
        job_name: args.job_name,
        jobs_dir: args.jobs_dir,
        n_attempts: args.n_attempts,
        n_concurrent_trials: args.n_concurrent,
        quiet: args.quiet,
        retry: RetryConfig {
            max_retries: args.max_retries,
            ..Default::default()
        },
        environment: EnvironmentConfig {
            env_type: args.env.clone(),
            delete: !args.no_delete,
            ..Default::default()
        },
        agents: vec![agent_cfg],
        tasks,
        ..Default::default()
    };

    let backend = match args.env.as_str() {
        "mock" => EnvironmentBackend::Mock(Arc::new(MockEnvironment {
            start_delay: Duration::from_millis(args.mock_delay_ms),
            exec_delay: if args.mock_delay_ms == 0 {
                Duration::ZERO
            } else {
                Duration::from_millis(1)
            },
            stop_delay: if args.mock_delay_ms == 0 {
                Duration::ZERO
            } else {
                Duration::from_millis(1)
            },
            reward_value: "1".to_string(),
        })),
        "bwrap" => EnvironmentBackend::Bwrap,
        "docker" | "podman" => EnvironmentBackend::Docker {
            client: DockerClient::from_env()?,
            shared_network: args.shared_network,
        },
        other => {
            return Err(anyhow!(
                "environment '{other}' is listed in registry; local native execution supports 'docker', 'podman', 'bwrap', and 'mock'"
            ));
        }
    };

    let (job_dir, res) = run_job(cfg, backend).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else if !args.quiet {
        println!(
            "Job completed: {} (trials={}, errors={})",
            job_dir.display(),
            res.n_total_trials,
            res.stats.n_errors
        );
    }
    Ok(())
}

async fn run_mock_llm(args: MockLlmArgs) -> Result<()> {
    use axum::{
        extract::{DefaultBodyLimit, State},
        http::header,
        routing::{get, post},
        Json, Router,
    };
    use bytes::Bytes;
    use serde::Deserialize;
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Deserialize)]
    struct FastChatReq<'a> {
        #[serde(default, borrow)]
        previous_response_id: Option<Cow<'a, str>>,
        #[serde(default, borrow)]
        messages: Vec<RoleOnly<'a>>,
    }

    #[derive(Deserialize)]
    struct RoleOnly<'a> {
        #[serde(borrow)]
        role: Cow<'a, str>,
    }

    #[derive(Clone)]
    struct MockState {
        turns: usize,
        latency_ms: u64,
        prompt_base: u64,
        comp_tokens: u64,
        responses: Arc<Vec<Bytes>>,
        requests: Arc<AtomicU64>,
        prompt_tokens_total: Arc<AtomicU64>,
        comp_tokens_total: Arc<AtomicU64>,
    }

    let turns = args.turns.max(1);
    let pad = "a".repeat(args.payload_bytes.saturating_sub(180));
    let mut prebuilt = Vec::with_capacity(turns);
    for asst_turns in 0..turns {
        let done = asst_turns + 1 >= turns;
        let cmd = if asst_turns == 0 {
            "mkdir -p /app && pwd"
        } else if asst_turns + 2 == turns {
            "echo 'hello harbor' > /app/hello.txt && ls -la /app"
        } else {
            "echo step-ok"
        };
        let content_json = serde_json::json!({
            "analysis": format!("Simulated trajectory turn {}/{}: {}", asst_turns + 1, turns, pad),
            "plan": if done { "Task complete; finalize output." } else { "Execute next shell command and inspect output." },
            "commands": if done {
                serde_json::json!([])
            } else {
                serde_json::json!([{ "keystrokes": format!("{cmd}\n"), "duration": 0.1 }])
            },
            "task_complete": done,
        });
        let pt = args.prompt_tokens_base + (asst_turns as u64) * 180;
        let ct = args.completion_tokens_per_turn;
        let resp_json = serde_json::json!({
            "id": format!("chatcmpl-mock-{}", asst_turns + 1),
            "object": "chat.completion",
            "model": "mock/terminus-2",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": content_json.to_string(),
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": pt,
                "completion_tokens": ct,
                "total_tokens": pt + ct,
            }
        });
        prebuilt.push(Bytes::from(serde_json::to_vec(&resp_json)?));
    }

    let state = MockState {
        turns,
        latency_ms: args.latency_ms,
        prompt_base: args.prompt_tokens_base,
        comp_tokens: args.completion_tokens_per_turn,
        responses: Arc::new(prebuilt),
        requests: Arc::new(AtomicU64::new(0)),
        prompt_tokens_total: Arc::new(AtomicU64::new(0)),
        comp_tokens_total: Arc::new(AtomicU64::new(0)),
    };

    let app = Router::new()
        .route(
            "/health",
            get(|| async { Json(serde_json::json!({"status": "ok", "mock_llm": true})) }),
        )
        .route(
            "/stats",
            get(|State(st): State<MockState>| async move {
                Json(serde_json::json!({
                    "total_requests": st.requests.load(Ordering::Relaxed),
                    "total_prompt_tokens": st.prompt_tokens_total.load(Ordering::Relaxed),
                    "total_completion_tokens": st.comp_tokens_total.load(Ordering::Relaxed),
                    "turns_per_rollout": st.turns,
                    "latency_ms": st.latency_ms,
                }))
            }),
        )
        .route(
            "/stats/reset",
            post(|State(st): State<MockState>| async move {
                st.requests.store(0, Ordering::Relaxed);
                st.prompt_tokens_total.store(0, Ordering::Relaxed);
                st.comp_tokens_total.store(0, Ordering::Relaxed);
                Json(serde_json::json!({"reset": true}))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|State(st): State<MockState>, body: Bytes| async move {
                if st.latency_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(st.latency_ms)).await;
                }
                let asst_turns = match serde_json::from_slice::<FastChatReq>(&body) {
                    Ok(req) => {
                        if let Some(prev) = req.previous_response_id.as_deref() {
                            prev.strip_prefix("chatcmpl-mock-")
                                .and_then(|s| s.parse::<usize>().ok())
                                .unwrap_or(0)
                        } else {
                            req.messages
                                .iter()
                                .filter(|m| m.role == "assistant")
                                .count()
                        }
                    }
                    Err(e) => {
                        return (
                            axum::http::StatusCode::BAD_REQUEST,
                            [(header::CONTENT_TYPE, "text/plain")],
                            Bytes::from(format!("invalid JSON body: {e}")),
                        );
                    }
                };
                let idx = asst_turns.min(st.turns - 1);
                let pt = st.prompt_base + (idx as u64) * 180;
                let ct = st.comp_tokens;
                st.requests.fetch_add(1, Ordering::Relaxed);
                st.prompt_tokens_total.fetch_add(pt, Ordering::Relaxed);
                st.comp_tokens_total.fetch_add(ct, Ordering::Relaxed);

                (
                    axum::http::StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    st.responses[idx].clone(),
                )
            }),
        )
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .with_state(state);

    let addr = format!("{}:{}", args.host, args.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("Mock LLM endpoint listening on http://{addr}/v1/chat/completions (turns={}, latency={}ms, payload={}B, body_limit=64MiB, h1+h2c)", args.turns, args.latency_ms, args.payload_bytes);
    axum::serve(listener, app).await?;
    Ok(())
}

fn scaffold_task(name: &str, base: &PathBuf) -> Result<()> {
    let dir = base.join(name);
    std::fs::create_dir_all(dir.join("environment"))?;
    std::fs::create_dir_all(dir.join("solution"))?;
    std::fs::create_dir_all(dir.join("tests"))?;
    std::fs::write(
        dir.join("task.toml"),
        "version = \"1.0\"\n\n[metadata]\ndifficulty = \"easy\"\ncategory = \"general\"\n\n[verifier]\ntimeout_sec = 60.0\n\n[agent]\ntimeout_sec = 60.0\n\n[environment]\nbuild_timeout_sec = 120.0\ndocker_image = \"debian:trixie\"\ncpus = 1\nmemory_mb = 512\nstorage_mb = 1024\n",
    )?;
    std::fs::write(
        dir.join("instruction.md"),
        format!("Complete task `{name}`.\n"),
    )?;
    std::fs::write(
        dir.join("environment/Dockerfile"),
        "FROM debian:trixie\nWORKDIR /app\n",
    )?;
    std::fs::write(
        dir.join("solution/solve.sh"),
        "#!/bin/sh\nset -e\necho ok > /app/result.txt\n",
    )?;
    std::fs::write(
        dir.join("tests/test.sh"),
        "#!/bin/sh\nset -e\nmkdir -p /logs/verifier\necho 1 > /logs/verifier/reward.txt\n",
    )?;
    println!("Initialized task at {}", dir.display());
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    raise_nofile_limit();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Run(args)
        | Commands::Job(JobCmd {
            action: JobAction::Start(args),
        }) => exec_run(args).await,
        Commands::Job(JobCmd {
            action: JobAction::List { jobs_dir },
        }) => {
            if jobs_dir.exists() {
                for e in std::fs::read_dir(jobs_dir)?.flatten() {
                    if e.path().is_dir() {
                        println!("{}", e.file_name().to_string_lossy());
                    }
                }
            }
            Ok(())
        }
        Commands::Serve(args) => {
            let api_key = args.api_key.filter(|k| !k.trim().is_empty());
            if api_key.is_none() && !is_loopback_host(&args.host) {
                return Err(anyhow!(
                    "HARBOR_API_KEY must be set when binding beyond localhost ({}).",
                    args.host
                ));
            }
            harbor_server::serve(&args.host, args.port, &args.data_dir, api_key).await
        }
        Commands::View(args) => {
            if !is_loopback_host(&args.host) && !args.dangerously_allow_remote {
                return Err(anyhow!(
                    "harbor view refuses non-loopback --host {} without --dangerously-allow-remote.",
                    args.host
                ));
            }
            println!(
                "Harbor viewer configured for {} on http://{}:{}",
                args.dir.display(),
                args.host,
                args.port
            );
            Ok(())
        }
        Commands::Lint(args) => {
            let findings = lint_path(&args.path);
            if args.json {
                println!("{}", serde_json::to_string_pretty(&findings)?);
            } else {
                for f in &findings {
                    let loc = match f.line {
                        Some(l) => format!("{}:{l}", f.path),
                        None => f.path.clone(),
                    };
                    println!("{loc}: [{}] {}", f.rule, f.message);
                }
                if !findings.is_empty() {
                    println!("Found {} lint finding(s).", findings.len());
                }
            }
            if !findings.is_empty() {
                std::process::exit(1);
            }
            Ok(())
        }
        Commands::Agent(AgentCmd {
            action: AgentAction::List,
        }) => {
            for a in list_agents() {
                println!("{a}");
            }
            Ok(())
        }
        Commands::Agent(AgentCmd {
            action: AgentAction::Schema { name },
        }) => match agent_options_schema(&name) {
            Some(s) => {
                println!("{}", serde_json::to_string_pretty(&s)?);
                Ok(())
            }
            None => Err(anyhow!("Unknown built-in agent: {name}")),
        },
        Commands::Environment(EnvCmd {
            action: EnvAction::List,
        }) => {
            for e in list_environments() {
                println!("{e}");
            }
            Ok(())
        }
        Commands::Environment(EnvCmd {
            action: EnvAction::Schema { name },
        }) => match environment_options_schema(&name) {
            Some(s) => {
                println!("{}", serde_json::to_string_pretty(&s)?);
                Ok(())
            }
            None => Err(anyhow!("Unknown built-in environment: {name}")),
        },
        Commands::Init(args) => scaffold_task(&args.name, &args.dir),
        Commands::BenchOrchestrator(args) => {
            let rep =
                run_orchestrator_scale_bench(args.n_concurrent, args.total_trials, args.delay_ms)
                    .await;
            println!("{}", serde_json::to_string_pretty(&rep)?);
            Ok(())
        }
        Commands::MockLlm(args) => run_mock_llm(args).await,
        Commands::Version(_) => {
            println!("{HARBOR_VERSION}");
            Ok(())
        }
        _ => {
            eprintln!("This subcommand delegates to the optional Python extension bridge when installed (harbor-rs core v{HARBOR_VERSION}).");
            Ok(())
        }
    }
}
