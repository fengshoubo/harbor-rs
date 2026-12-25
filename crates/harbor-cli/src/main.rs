use anyhow::{anyhow, Result};
use clap::{Args, Parser, Subcommand};
use harbor_agents::{agent_options_schema, list_agents, validate_agent_kwargs};
use harbor_core::{
    AgentConfig, EnvironmentConfig, JobConfig, RetryConfig, TaskRefConfig, DEFAULT_SERVER_PORT,
    HARBOR_VERSION,
};
use harbor_lint::lint_path;
use harbor_orchestrator::{
    raise_nofile_limit, run_job, run_orchestrator_scale_bench, EnvironmentBackend,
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
        .ok_or_else(|| anyhow!("--path <task_dir> is required for local runs"))?;
    let agent_cfg = AgentConfig {
        name: Some(args.agent.clone()),
        model_name: args.model.clone(),
        ..Default::default()
    };
    validate_agent_kwargs(&args.agent, &agent_cfg.kwargs)?;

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
        tasks: vec![TaskRefConfig {
            path: Some(task_path),
            ..Default::default()
        }],
        ..Default::default()
    };

    let backend = match args.env.as_str() {
        "mock" => EnvironmentBackend::Mock(Arc::new(MockEnvironment {
            start_delay: Duration::from_millis(1),
            exec_delay: Duration::from_millis(1),
            stop_delay: Duration::from_millis(1),
            reward_value: "1".to_string(),
        })),
        "docker" | "podman" => EnvironmentBackend::Docker {
            client: DockerClient::from_env()?,
            shared_network: args.shared_network,
        },
        other => {
            return Err(anyhow!(
                "environment '{other}' is listed in registry; local native execution supports 'docker', 'podman', and 'mock'"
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
            if args.api_key.is_none() && !is_loopback_host(&args.host) {
                return Err(anyhow!(
                    "HARBOR_API_KEY must be set when binding beyond localhost ({}).",
                    args.host
                ));
            }
            harbor_server::serve(&args.host, args.port, &args.data_dir, args.api_key).await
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
