use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkMode {
    #[default]
    Public,
    NoNetwork,
    Allowlist,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct NetworkPolicy {
    #[serde(default)]
    pub network_mode: NetworkMode,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "lowercase")]
pub enum TaskOS {
    #[default]
    Linux,
    Windows,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct TaskMetadata {
    #[serde(default)]
    pub author_name: Option<String>,
    #[serde(default)]
    pub author_email: Option<String>,
    #[serde(default)]
    pub difficulty: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskVerifierConfig {
    #[serde(default = "default_timeout")]
    pub timeout_sec: f64,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub collect: Vec<serde_json::Value>,
}

impl Default for TaskVerifierConfig {
    fn default() -> Self {
        Self {
            timeout_sec: default_timeout(),
            env: HashMap::new(),
            collect: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskAgentConfig {
    #[serde(default = "default_timeout")]
    pub timeout_sec: f64,
    #[serde(default)]
    pub setup_timeout_sec: Option<f64>,
}

impl Default for TaskAgentConfig {
    fn default() -> Self {
        Self {
            timeout_sec: default_timeout(),
            setup_timeout_sec: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskEnvironmentConfig {
    #[serde(default = "default_build_timeout")]
    pub build_timeout_sec: f64,
    #[serde(default)]
    pub docker_image: Option<String>,
    #[serde(default)]
    pub cpus: Option<f64>,
    #[serde(default)]
    pub memory_mb: Option<u64>,
    #[serde(default)]
    pub storage_mb: Option<u64>,
    #[serde(default)]
    pub gpus: Option<u32>,
    #[serde(default)]
    pub allow_internet: Option<bool>,
    #[serde(default)]
    pub network_mode: Option<NetworkMode>,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub os: TaskOS,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

impl Default for TaskEnvironmentConfig {
    fn default() -> Self {
        Self {
            build_timeout_sec: default_build_timeout(),
            docker_image: None,
            cpus: Some(1.0),
            memory_mb: Some(2048),
            storage_mb: Some(10240),
            gpus: None,
            allow_internet: Some(true),
            network_mode: None,
            allowed_hosts: Vec::new(),
            os: TaskOS::Linux,
            env: HashMap::new(),
        }
    }
}

impl TaskEnvironmentConfig {
    pub fn effective_network_policy(&self) -> NetworkPolicy {
        if let Some(mode) = self.network_mode {
            NetworkPolicy {
                network_mode: mode,
                allowed_hosts: self.allowed_hosts.clone(),
            }
        } else if self.allow_internet == Some(false) {
            NetworkPolicy {
                network_mode: NetworkMode::NoNetwork,
                allowed_hosts: Vec::new(),
            }
        } else {
            NetworkPolicy {
                network_mode: NetworkMode::Public,
                allowed_hosts: self.allowed_hosts.clone(),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskConfig {
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub metadata: TaskMetadata,
    #[serde(default)]
    pub verifier: TaskVerifierConfig,
    #[serde(default)]
    pub agent: TaskAgentConfig,
    #[serde(default)]
    pub environment: TaskEnvironmentConfig,
    #[serde(default)]
    pub source: Option<String>,
}

impl Default for TaskConfig {
    fn default() -> Self {
        Self {
            version: default_version(),
            metadata: TaskMetadata::default(),
            verifier: TaskVerifierConfig::default(),
            agent: TaskAgentConfig::default(),
            environment: TaskEnvironmentConfig::default(),
            source: None,
        }
    }
}

impl TaskConfig {
    pub fn from_toml_str(s: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(s)
    }

    pub fn from_dir(dir: &Path) -> anyhow::Result<Self> {
        let p = dir.join("task.toml");
        let content = std::fs::read_to_string(&p)?;
        Ok(Self::from_toml_str(&content)?)
    }
}

fn default_timeout() -> f64 {
    600.0
}
fn default_build_timeout() -> f64 {
    600.0
}
fn default_version() -> String {
    "1.0".to_string()
}
fn default_one_usize() -> usize {
    1
}
fn default_wait_multiplier() -> f64 {
    1.0
}
fn default_min_wait() -> f64 {
    1.0
}
fn default_max_wait() -> f64 {
    60.0
}
fn default_true() -> bool {
    true
}
fn default_env_type() -> String {
    "docker".to_string()
}
fn default_trials_dir() -> PathBuf {
    PathBuf::from("trials")
}
fn default_jobs_dir() -> PathBuf {
    PathBuf::from("jobs")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RetryConfig {
    #[serde(default)]
    pub max_retries: usize,
    #[serde(default)]
    pub include_exceptions: Option<Vec<String>>,
    #[serde(default = "default_exclude_exceptions")]
    pub exclude_exceptions: Vec<String>,
    #[serde(default = "default_wait_multiplier")]
    pub wait_multiplier: f64,
    #[serde(default = "default_min_wait")]
    pub min_wait_sec: f64,
    #[serde(default = "default_max_wait")]
    pub max_wait_sec: f64,
}

fn default_exclude_exceptions() -> Vec<String> {
    crate::constants::NON_RETRYABLE_DEFAULT_EXCEPTIONS
        .iter()
        .map(|s| s.to_string())
        .collect()
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: 0,
            include_exceptions: None,
            exclude_exceptions: default_exclude_exceptions(),
            wait_multiplier: 1.0,
            min_wait_sec: 1.0,
            max_wait_sec: 60.0,
        }
    }
}

impl RetryConfig {
    pub fn is_retryable(&self, exception_type: &str) -> bool {
        if let Some(ref inc) = self.include_exceptions {
            if !inc.iter().any(|x| x == exception_type) {
                return false;
            }
        }
        !self.exclude_exceptions.iter().any(|x| x == exception_type)
    }

    pub fn backoff_delay_sec(&self, attempt: usize) -> f64 {
        let d = self.min_wait_sec * self.wait_multiplier.powi(attempt as i32);
        d.min(self.max_wait_sec)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct AgentConfig {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub import_path: Option<String>,
    #[serde(default)]
    pub model_name: Option<String>,
    #[serde(default)]
    pub override_timeout_sec: Option<f64>,
    #[serde(default)]
    pub override_setup_timeout_sec: Option<f64>,
    #[serde(default)]
    pub max_timeout_sec: Option<f64>,
    #[serde(default)]
    pub kwargs: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub n_concurrent: Option<usize>,
}

impl AgentConfig {
    pub fn concurrency_key(&self) -> String {
        let base = self
            .name
            .as_deref()
            .or(self.import_path.as_deref())
            .unwrap_or("unknown");
        match &self.model_name {
            Some(m) => format!("{base}::{m}"),
            None => base.to_string(),
        }
    }

    pub fn effective_name(&self) -> &str {
        self.name
            .as_deref()
            .or(self.import_path.as_deref())
            .unwrap_or("nop")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EnvironmentConfig {
    #[serde(default = "default_env_type", rename = "type")]
    pub env_type: String,
    #[serde(default)]
    pub import_path: Option<String>,
    #[serde(default)]
    pub force_build: bool,
    #[serde(default = "default_true")]
    pub delete: bool,
    #[serde(default)]
    pub override_cpus: Option<f64>,
    #[serde(default)]
    pub override_memory_mb: Option<u64>,
    #[serde(default)]
    pub override_storage_mb: Option<u64>,
    #[serde(default)]
    pub override_gpus: Option<u32>,
    #[serde(default)]
    pub kwargs: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub record: bool,
}

impl Default for EnvironmentConfig {
    fn default() -> Self {
        Self {
            env_type: default_env_type(),
            import_path: None,
            force_build: false,
            delete: true,
            override_cpus: None,
            override_memory_mb: None,
            override_storage_mb: None,
            override_gpus: None,
            kwargs: BTreeMap::new(),
            env: BTreeMap::new(),
            record: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct VerifierConfig {
    #[serde(default)]
    pub override_timeout_sec: Option<f64>,
    #[serde(default)]
    pub max_timeout_sec: Option<f64>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub disable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct TaskRefConfig {
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub git_url: Option<String>,
    #[serde(default)]
    pub git_commit_id: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub overwrite: bool,
}

impl TaskRefConfig {
    pub fn display_name(&self) -> String {
        if let Some(ref n) = self.name {
            return n.clone();
        }
        if let Some(ref p) = self.path {
            return p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| p.to_string_lossy().to_string());
        }
        self.git_url.clone().unwrap_or_else(|| "task".to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TrialConfig {
    pub task: TaskRefConfig,
    #[serde(default = "default_trials_dir")]
    pub trials_dir: PathBuf,
    #[serde(default)]
    pub trial_name: Option<String>,
    #[serde(default)]
    pub timeout_multiplier: f64,
    #[serde(default)]
    pub agent: AgentConfig,
    #[serde(default)]
    pub environment: EnvironmentConfig,
    #[serde(default)]
    pub verifier: VerifierConfig,
    #[serde(default)]
    pub job_id: Option<Uuid>,
    #[serde(default)]
    pub is_regrade: bool,
}

impl Default for TrialConfig {
    fn default() -> Self {
        Self {
            task: TaskRefConfig::default(),
            trials_dir: default_trials_dir(),
            trial_name: None,
            timeout_multiplier: 1.0,
            agent: AgentConfig::default(),
            environment: EnvironmentConfig::default(),
            verifier: VerifierConfig::default(),
            job_id: None,
            is_regrade: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct JobConfig {
    #[serde(default)]
    pub job_name: Option<String>,
    #[serde(default = "default_jobs_dir")]
    pub jobs_dir: PathBuf,
    #[serde(default = "default_one_usize")]
    pub n_attempts: usize,
    #[serde(default = "default_timeout_mult")]
    pub timeout_multiplier: f64,
    #[serde(default = "default_one_usize")]
    pub n_concurrent_trials: usize,
    #[serde(default)]
    pub quiet: bool,
    #[serde(default)]
    pub retry: RetryConfig,
    #[serde(default)]
    pub environment: EnvironmentConfig,
    #[serde(default)]
    pub verifier: VerifierConfig,
    #[serde(default)]
    pub agents: Vec<AgentConfig>,
    #[serde(default)]
    pub tasks: Vec<TaskRefConfig>,
    #[serde(default)]
    pub datasets: Vec<serde_json::Value>,
    #[serde(default)]
    pub metrics: Vec<serde_json::Value>,
}

fn default_timeout_mult() -> f64 {
    1.0
}

impl Default for JobConfig {
    fn default() -> Self {
        Self {
            job_name: None,
            jobs_dir: default_jobs_dir(),
            n_attempts: 1,
            timeout_multiplier: 1.0,
            n_concurrent_trials: 4,
            quiet: false,
            retry: RetryConfig::default(),
            environment: EnvironmentConfig::default(),
            verifier: VerifierConfig::default(),
            agents: Vec::new(),
            tasks: Vec::new(),
            datasets: Vec::new(),
            metrics: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExceptionInfo {
    pub exception_type: String,
    pub exception_message: String,
    #[serde(default)]
    pub exception_traceback: String,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct TimingInfo {
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct ModelInfo {
    pub name: String,
    #[serde(default)]
    pub provider: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentInfo {
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub model_info: Option<ModelInfo>,
}

impl Default for AgentInfo {
    fn default() -> Self {
        Self {
            name: "nop".to_string(),
            version: crate::constants::HARBOR_VERSION.to_string(),
            model_info: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct AgentContext {
    #[serde(default)]
    pub n_input_tokens: Option<u64>,
    #[serde(default)]
    pub n_cache_tokens: Option<u64>,
    #[serde(default)]
    pub n_output_tokens: Option<u64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct VerifierResult {
    #[serde(default)]
    pub rewards: Option<BTreeMap<String, f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StepResult {
    pub step_name: String,
    #[serde(default)]
    pub agent_execution: Option<TimingInfo>,
    #[serde(default)]
    pub verifier: Option<TimingInfo>,
    #[serde(default)]
    pub agent_result: Option<AgentContext>,
    #[serde(default)]
    pub verifier_result: Option<VerifierResult>,
    #[serde(default)]
    pub exception_info: Option<ExceptionInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TrialResult {
    pub id: Uuid,
    pub task_name: String,
    pub trial_name: String,
    pub trial_uri: String,
    pub task_id: TaskRefConfig,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub task_checksum: String,
    pub config: TrialConfig,
    pub agent_info: AgentInfo,
    #[serde(default)]
    pub agent_result: Option<AgentContext>,
    #[serde(default)]
    pub verifier_result: Option<VerifierResult>,
    #[serde(default)]
    pub exception_info: Option<ExceptionInfo>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub environment_setup: Option<TimingInfo>,
    #[serde(default)]
    pub agent_setup: Option<TimingInfo>,
    #[serde(default)]
    pub agent_execution: Option<TimingInfo>,
    #[serde(default)]
    pub verifier: Option<TimingInfo>,
    #[serde(default = "default_true")]
    pub reward_valid: bool,
    #[serde(default)]
    pub step_results: Vec<StepResult>,
}

impl TrialResult {
    pub fn recorded_exceptions(&self) -> Vec<&ExceptionInfo> {
        let mut out = Vec::new();
        if let Some(ref e) = self.exception_info {
            out.push(e);
        }
        for s in &self.step_results {
            if let Some(ref e) = s.exception_info {
                out.push(e);
            }
        }
        out
    }

    pub fn evals_key(&self) -> String {
        format_agent_evals_key(
            &self.agent_info.name,
            self.agent_info.model_info.as_ref().map(|m| m.name.as_str()),
            self.source.as_deref().unwrap_or("adhoc"),
        )
    }
}

pub fn format_agent_evals_key(agent_name: &str, model_name: Option<&str>, dataset: &str) -> String {
    match model_name {
        Some(m) if !m.is_empty() => format!("{agent_name}__{m}__{dataset}"),
        _ => format!("{agent_name}__{dataset}"),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct JobStats {
    pub n_trials: usize,
    pub n_errors: usize,
    #[serde(default)]
    pub evals: BTreeMap<String, EvalStats>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct EvalStats {
    pub n_trials: usize,
    pub n_errors: usize,
    #[serde(default)]
    pub metrics: Vec<BTreeMap<String, f64>>,
    #[serde(default)]
    pub pass_at_k: BTreeMap<usize, f64>,
    #[serde(default)]
    pub exception_stats: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct JobResult {
    pub id: Uuid,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
    pub n_total_trials: usize,
    pub stats: JobStats,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct JobLock {
    pub harbor_version: String,
    pub created_at: DateTime<Utc>,
    pub job_name: String,
    pub n_trials: usize,
    pub environment_type: String,
    #[serde(default)]
    pub tasks: Vec<TaskLockEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskLockEntry {
    pub name: String,
    pub digest: String,
    #[serde(default)]
    pub source: Option<String>,
}
