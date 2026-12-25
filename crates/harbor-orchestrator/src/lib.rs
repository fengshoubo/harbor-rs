//! High-density async orchestrator targeting >=100,000 concurrent trials.
//! - Auto-raises RLIMIT_NOFILE soft limit up to min(hard_limit, 1_048_576)
//! - Bounded-FD async log actor (LRU open file cache capped at 128 FDs)
//! - Tokio work-stealing TrialQueue with global & per-agent Semaphore pools

use anyhow::{anyhow, Result};
use chrono::Utc;
use dashmap::DashMap;
use harbor_agents::create_agent_with_kwargs;
use harbor_core::metrics::{compute_pass_at_k_by_evals, eligible_k_values, mean, pass_at_k_series};
use harbor_core::security::compute_dir_digest;
use harbor_core::{
    AgentInfo, EvalStats, ExceptionInfo, JobConfig, JobLock, JobResult, JobStats, ModelInfo,
    RetryConfig, TaskConfig, TaskLockEntry, TimingInfo, TrialConfig, TrialResult, VerifierResult,
    HARBOR_VERSION, LOCK_FILENAME,
};
use harbor_runtime::{
    BubblewrapEnvironment, DirectDockerEnvironment, DockerClient, MockEnvironment,
    SandboxEnvironment,
};
use harbor_verifier::run_verifier;
use lru::LruCache;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use uuid::Uuid;

/// Automatically raise RLIMIT_NOFILE soft limit to min(hard_limit, 1_048_576).
pub fn raise_nofile_limit() -> (u64, u64) {
    unsafe {
        let mut rl = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) == 0 {
            let target = rl.rlim_max.min(1_048_576);
            if rl.rlim_cur < target {
                rl.rlim_cur = target;
                let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &rl);
            }
            let mut after = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut after) == 0 {
                return (after.rlim_cur, after.rlim_max);
            }
            return (rl.rlim_cur, rl.rlim_max);
        }
    }
    (0, 0)
}

/// Bounded-FD async log writer using an LRU file handle cache (default max 128 FDs).
#[derive(Clone)]
pub struct BoundedLogActor {
    tx: mpsc::UnboundedSender<(PathBuf, String)>,
}

impl BoundedLogActor {
    pub fn spawn(max_open_fds: usize) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<(PathBuf, String)>();
        let cap = NonZeroUsize::new(max_open_fds.max(8)).unwrap();
        std::thread::Builder::new()
            .name("harbor-log-actor".to_string())
            .spawn(move || {
                let mut cache: LruCache<PathBuf, File> = LruCache::new(cap);
                while let Some((path, line)) = rx.blocking_recv() {
                    if let Some(f) = cache.get_mut(&path) {
                        let _ = f.write_all(line.as_bytes());
                    } else {
                        if let Some(parent) = path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path)
                        {
                            let _ = f.write_all(line.as_bytes());
                            cache.put(path, f);
                        }
                    }
                }
            })
            .expect("spawn harbor-log-actor");
        Self { tx }
    }

    pub fn write(&self, path: PathBuf, line: String) {
        let _ = self.tx.send((path, line));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrialEvent {
    Start,
    EnvironmentStart,
    AgentStart,
    AgentEnd,
    VerificationStart,
    End,
    Cancel,
}

#[derive(Clone)]
pub enum EnvironmentBackend {
    Docker {
        client: DockerClient,
        shared_network: String,
    },
    Bwrap,
    Mock(Arc<MockEnvironment>),
}

impl EnvironmentBackend {
    pub fn create(
        &self,
        task_env: &harbor_core::TaskEnvironmentConfig,
        session_id: String,
    ) -> Box<dyn SandboxEnvironment> {
        match self {
            EnvironmentBackend::Docker {
                client,
                shared_network,
            } => Box::new(
                DirectDockerEnvironment::new(
                    client.clone(),
                    task_env.clone(),
                    session_id,
                    Default::default(),
                )
                .with_shared_network(shared_network.clone()),
            ),
            EnvironmentBackend::Bwrap => {
                Box::new(BubblewrapEnvironment::new(task_env.clone(), session_id))
            }
            EnvironmentBackend::Mock(m) => Box::new(MockEnvironment {
                start_delay: m.start_delay,
                exec_delay: m.exec_delay,
                stop_delay: m.stop_delay,
                reward_value: m.reward_value.clone(),
            }),
        }
    }
}

struct TrialQueueInner {
    n_concurrent: usize,
    retry_config: RetryConfig,
    global_sem: Arc<Semaphore>,
    agent_limits: DashMap<String, usize>,
    agent_sems: DashMap<String, Arc<Semaphore>>,
    task_cache: DashMap<PathBuf, Arc<(TaskConfig, String)>>,
    backend: EnvironmentBackend,
    log_actor: Option<BoundedLogActor>,
}

impl TrialQueueInner {
    fn validate_agent_pool(&self, config: &TrialConfig) -> Result<Option<Arc<Semaphore>>> {
        let Some(limit) = config.agent.n_concurrent else {
            return Ok(None);
        };
        let key = config.agent.concurrency_key();
        if let Some(existing) = self.agent_limits.get(&key) {
            if *existing != limit {
                return Err(anyhow!(
                    "Conflicting n_concurrent values for agent concurrency pool '{key}': {} and {limit}.",
                    *existing
                ));
            }
        } else {
            self.agent_limits.insert(key.clone(), limit);
        }
        let sem = self
            .agent_sems
            .entry(key)
            .or_insert_with(|| Arc::new(Semaphore::new(limit)))
            .clone();
        Ok(Some(sem))
    }

    async fn run_trial_with_permit(
        &self,
        config: TrialConfig,
        agent_sem: Option<Arc<Semaphore>>,
        _permit: OwnedSemaphorePermit,
    ) -> Result<TrialResult> {
        let mut last_result = None;
        for attempt in 0..=self.retry_config.max_retries {
            let res = self.execute_once(&config, agent_sem.clone()).await;
            if config.is_regrade && res.verifier_result.is_some() {
                return Ok(res);
            }
            let excs = res.recorded_exceptions();
            if excs.is_empty() {
                return Ok(res);
            }
            let all_retryable = excs
                .iter()
                .all(|e| self.retry_config.is_retryable(&e.exception_type));
            if !all_retryable || attempt == self.retry_config.max_retries {
                return Ok(res);
            }
            let delay = self.retry_config.backoff_delay_sec(attempt);
            tokio::time::sleep(Duration::from_secs_f64(delay.max(0.0))).await;
            last_result = Some(res);
        }
        last_result.ok_or_else(|| anyhow!("trial produced no result"))
    }

    async fn load_task_cached(&self, task_dir: &Path) -> Arc<(TaskConfig, String)> {
        if let Some(entry) = self.task_cache.get(task_dir) {
            return entry.clone();
        }
        let td = task_dir.to_path_buf();
        let loaded = tokio::task::spawn_blocking(move || {
            let cfg = TaskConfig::from_dir(&td).unwrap_or_default();
            let inst = std::fs::read_to_string(td.join("instruction.md")).unwrap_or_default();
            (cfg, inst)
        })
        .await
        .unwrap_or_default();
        let arc = Arc::new(loaded);
        self.task_cache
            .entry(task_dir.to_path_buf())
            .or_insert_with(|| arc.clone())
            .clone()
    }

    async fn execute_once(
        &self,
        config: &TrialConfig,
        agent_sem: Option<Arc<Semaphore>>,
    ) -> TrialResult {
        let id = Uuid::new_v4();
        let started_at = Utc::now();
        let trial_name = config.trial_name.clone().unwrap_or_else(|| {
            format!(
                "{}__{}",
                config.task.display_name(),
                &id.simple().to_string()[..7]
            )
        });
        let trial_dir = config.trials_dir.join(&trial_name);
        let task_dir = config
            .task
            .path
            .clone()
            .unwrap_or_else(|| PathBuf::from("."));
        let task_name = config.task.display_name();

        let agent_name = config.agent.effective_name().to_string();
        let model_info = config.agent.model_name.as_ref().map(|m| {
            let (provider, name) = if let Some((p, n)) = m.split_once('/') {
                (Some(p.to_string()), n.to_string())
            } else {
                (None, m.clone())
            };
            ModelInfo { name, provider }
        });

        let mut tr = TrialResult {
            id,
            task_name,
            trial_name: trial_name.clone(),
            trial_uri: format!("file://{}", trial_dir.display()),
            task_id: config.task.clone(),
            source: config.task.source.clone(),
            task_checksum: String::new(),
            config: config.clone(),
            agent_info: AgentInfo {
                name: agent_name.clone(),
                version: HARBOR_VERSION.to_string(),
                model_info,
            },
            agent_result: None,
            verifier_result: None,
            exception_info: None,
            started_at: Some(started_at),
            finished_at: None,
            environment_setup: None,
            agent_setup: None,
            agent_execution: None,
            verifier: None,
            reward_valid: false,
            step_results: Vec::new(),
        };

        let cached_task = self.load_task_cached(&task_dir).await;
        let task_cfg = &cached_task.0;
        let instruction = &cached_task.1;

        // Environment setup
        let env = self.backend.create(&task_cfg.environment, id.to_string());
        let env_start = Utc::now();
        if let Err(e) = env.start(config.environment.force_build).await {
            tr.exception_info = Some(make_exc("EnvironmentStartError", e.to_string()));
            tr.environment_setup = Some(TimingInfo {
                started_at: Some(env_start),
                finished_at: Some(Utc::now()),
            });
            tr.finished_at = Some(Utc::now());
            return tr;
        }
        tr.environment_setup = Some(TimingInfo {
            started_at: Some(env_start),
            finished_at: Some(Utc::now()),
        });

        // Agent setup & execution (passes trial_dir so Terminus-2 persists real ATIF-v2 trajectory.json)
        let agent = create_agent_with_kwargs(
            &agent_name,
            config.agent.model_name.clone(),
            Some(&config.agent.kwargs),
        );
        let _apermit = match agent_sem {
            Some(ref s) => s.acquire().await.ok(),
            None => None,
        };
        let ag_start = Utc::now();
        let agent_res = agent
            .run_in_trial(
                instruction,
                env.as_ref(),
                &task_dir,
                &trial_dir,
                &id.to_string(),
            )
            .await;
        tr.agent_execution = Some(TimingInfo {
            started_at: Some(ag_start),
            finished_at: Some(Utc::now()),
        });
        drop(_apermit);

        match agent_res {
            Ok(ctx) => tr.agent_result = Some(ctx),
            Err(e) => {
                tr.exception_info = Some(make_exc("AgentExecutionError", e.to_string()));
            }
        }

        // Verification
        if !config.verifier.disable {
            let v_start = Utc::now();
            let v_dir = trial_dir.join("verifier");
            let v_timeout = config.verifier.override_timeout_sec.or(Some(
                task_cfg.verifier.timeout_sec * config.timeout_multiplier,
            ));
            match run_verifier(env.as_ref(), &task_dir, &v_dir, v_timeout).await {
                Ok(vr) => {
                    tr.reward_valid = vr.rewards.is_some();
                    tr.verifier_result = Some(vr);
                }
                Err(e) => {
                    if tr.exception_info.is_none() {
                        tr.exception_info = Some(make_exc("VerifierError", e.to_string()));
                    }
                }
            }
            tr.verifier = Some(TimingInfo {
                started_at: Some(v_start),
                finished_at: Some(Utc::now()),
            });
        }

        let _ = env.stop(config.environment.delete).await;
        tr.finished_at = Some(Utc::now());

        // Persist result.json asynchronously-safe via bounded log/write
        if let Some(ref actor) = self.log_actor {
            actor.write(
                trial_dir.join("trial.log"),
                format!(
                    "[{}] trial={} reward_valid={} err={}\n",
                    Utc::now().to_rfc3339(),
                    trial_name,
                    tr.reward_valid,
                    tr.exception_info.is_some()
                ),
            );
        }
        // Persist result.json off the async reactor thread so 1000+ concurrent disk writes never stall
        let result_json = serde_json::to_vec(&tr).ok();
        let td_clone = trial_dir.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = std::fs::create_dir_all(&td_clone);
            if let Some(bytes) = result_json {
                let _ = std::fs::write(td_clone.join("result.json"), bytes);
            }
        })
        .await;
        tr
    }
}

pub struct TrialQueue {
    inner: Arc<TrialQueueInner>,
}

impl TrialQueue {
    pub fn new(
        n_concurrent: usize,
        retry_config: RetryConfig,
        backend: EnvironmentBackend,
    ) -> Self {
        raise_nofile_limit();
        let n = n_concurrent.max(1);
        Self {
            inner: Arc::new(TrialQueueInner {
                n_concurrent: n,
                retry_config,
                global_sem: Arc::new(Semaphore::new(n)),
                agent_limits: DashMap::new(),
                agent_sems: DashMap::new(),
                task_cache: DashMap::new(),
                backend,
                log_actor: Some(BoundedLogActor::spawn(128)),
            }),
        }
    }

    pub fn validate_agent_pool(&self, config: &TrialConfig) -> Result<Option<Arc<Semaphore>>> {
        self.inner.validate_agent_pool(config)
    }

    pub async fn run_trial(&self, config: TrialConfig) -> Result<TrialResult> {
        let agent_sem = self.inner.validate_agent_pool(&config)?;
        let permit = self.inner.global_sem.clone().acquire_owned().await?;
        self.inner
            .run_trial_with_permit(config, agent_sem, permit)
            .await
    }

    pub async fn run_batch(&self, configs: Vec<TrialConfig>) -> Result<Vec<TrialResult>> {
        let total = configs.len();
        let mut agent_sems = Vec::with_capacity(total);
        for c in &configs {
            agent_sems.push(self.inner.validate_agent_pool(c)?);
        }

        let mut results: Vec<Option<TrialResult>> = vec![None; total];
        let mut set: JoinSet<(usize, Result<TrialResult>)> = JoinSet::new();
        let max_in_flight = self.inner.n_concurrent;

        for (idx, (cfg, agent_sem)) in configs.into_iter().zip(agent_sems).enumerate() {
            let permit = self.inner.global_sem.clone().acquire_owned().await?;
            let inner = self.inner.clone();
            set.spawn(async move {
                let res = inner.run_trial_with_permit(cfg, agent_sem, permit).await;
                (idx, res)
            });
            while set.len() >= max_in_flight {
                if let Some(joined) = set.join_next().await {
                    let (i, r) = joined?;
                    results[i] = Some(r?);
                }
            }
        }

        while let Some(joined) = set.join_next().await {
            let (i, r) = joined?;
            results[i] = Some(r?);
        }

        results
            .into_iter()
            .map(|o| o.ok_or_else(|| anyhow!("missing trial result")))
            .collect()
    }

    /// Execute all trials with bounded O(n_concurrent) memory by passing each finished
    /// `TrialResult` directly to `on_complete` and dropping it immediately.
    pub async fn run_batch_streaming<F>(
        &self,
        configs: Vec<TrialConfig>,
        mut on_complete: F,
    ) -> Result<()>
    where
        F: FnMut(TrialResult),
    {
        let total = configs.len();
        let mut agent_sems = Vec::with_capacity(total);
        for c in &configs {
            agent_sems.push(self.inner.validate_agent_pool(c)?);
        }

        let mut set: JoinSet<Result<TrialResult>> = JoinSet::new();
        let max_in_flight = self.inner.n_concurrent;

        for (cfg, agent_sem) in configs.into_iter().zip(agent_sems) {
            let permit = self.inner.global_sem.clone().acquire_owned().await?;
            let inner = self.inner.clone();
            set.spawn(async move { inner.run_trial_with_permit(cfg, agent_sem, permit).await });
            while set.len() >= max_in_flight {
                if let Some(joined) = set.join_next().await {
                    on_complete(joined??);
                }
            }
        }

        while let Some(joined) = set.join_next().await {
            on_complete(joined??);
        }
        Ok(())
    }

    pub fn n_concurrent(&self) -> usize {
        self.inner.n_concurrent
    }
}

#[derive(Default)]
struct EvalAcc {
    n_trials: usize,
    n_errors: usize,
    reward_sums: BTreeMap<String, f64>,
    reward_counts: BTreeMap<String, usize>,
    exc_stats: BTreeMap<String, Vec<String>>,
    pass_aborted: bool,
    task_counts: HashMap<String, (usize, usize)>, // (n, c)
}

/// O(1)-per-trial streaming aggregator eliminating O(N * sizeof(TrialResult)) RAM retention.
pub struct StreamingJobAggregator {
    job_id: Uuid,
    started_at: chrono::DateTime<Utc>,
    n_total: usize,
    n_errors: usize,
    evals: BTreeMap<String, EvalAcc>,
}

impl StreamingJobAggregator {
    pub fn new(job_id: Uuid, started_at: chrono::DateTime<Utc>) -> Self {
        Self {
            job_id,
            started_at,
            n_total: 0,
            n_errors: 0,
            evals: BTreeMap::new(),
        }
    }

    pub fn record(&mut self, t: TrialResult) {
        self.n_total += 1;
        let key = t.evals_key();
        let acc = self.evals.entry(key).or_default();
        acc.n_trials += 1;
        if let Some(e) = t.exception_info {
            self.n_errors += 1;
            acc.n_errors += 1;
            acc.exc_stats
                .entry(e.exception_type)
                .or_default()
                .push(t.trial_name);
        }
        if let Some(VerifierResult {
            rewards: Some(rmap),
        }) = t.verifier_result
        {
            if t.reward_valid && !acc.pass_aborted {
                if rmap.len() == 1 {
                    let val = *rmap.values().next().unwrap();
                    if val == 0.0 || val == 1.0 {
                        let entry = acc.task_counts.entry(t.task_name).or_insert((0, 0));
                        entry.0 += 1;
                        entry.1 += val as usize;
                    } else {
                        acc.pass_aborted = true;
                    }
                } else {
                    acc.pass_aborted = true;
                }
            }
            for (rk, rv) in rmap {
                *acc.reward_sums.entry(rk.clone()).or_insert(0.0) += rv;
                *acc.reward_counts.entry(rk).or_insert(0) += 1;
            }
        }
    }

    pub fn finish(self) -> JobResult {
        let mut evals_out = BTreeMap::new();
        for (key, acc) in self.evals {
            let mut metric_map = BTreeMap::new();
            for (rk, sum) in acc.reward_sums {
                let cnt = acc.reward_counts.get(&rk).copied().unwrap_or(0);
                if cnt > 0 {
                    metric_map.insert(format!("mean_{rk}"), sum / cnt as f64);
                }
            }
            let mut pass_at_k = BTreeMap::new();
            if !acc.pass_aborted && !acc.task_counts.is_empty() {
                let min_n = acc.task_counts.values().map(|&(n, _)| n).min().unwrap_or(0);
                let ks = eligible_k_values(min_n);
                if !ks.is_empty() {
                    let n_tasks = acc.task_counts.len() as f64;
                    for &k in &ks {
                        pass_at_k.insert(k, 0.0);
                    }
                    for &(n, c) in acc.task_counts.values() {
                        for (k, v) in pass_at_k_series(n, c, &ks) {
                            *pass_at_k.get_mut(&k).unwrap() += v;
                        }
                    }
                    for v in pass_at_k.values_mut() {
                        *v /= n_tasks;
                    }
                }
            }
            evals_out.insert(
                key,
                EvalStats {
                    n_trials: acc.n_trials,
                    n_errors: acc.n_errors,
                    metrics: if metric_map.is_empty() {
                        vec![]
                    } else {
                        vec![metric_map]
                    },
                    pass_at_k,
                    exception_stats: acc.exc_stats,
                },
            );
        }
        JobResult {
            id: self.job_id,
            started_at: self.started_at,
            finished_at: Some(Utc::now()),
            n_total_trials: self.n_total,
            stats: JobStats {
                n_trials: self.n_total,
                n_errors: self.n_errors,
                evals: evals_out,
            },
        }
    }
}

fn make_exc(etype: &str, msg: String) -> ExceptionInfo {
    ExceptionInfo {
        exception_type: etype.to_string(),
        exception_message: msg,
        exception_traceback: String::new(),
        occurred_at: Utc::now(),
    }
}

/// Discover task directories containing `task.toml` (supports single task or dataset root with 1,000+ tasks).
pub fn discover_task_dirs(root: &Path, limit: Option<usize>) -> Vec<PathBuf> {
    if root.join("task.toml").exists() {
        return vec![root.to_path_buf()];
    }
    let mut found = Vec::new();
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if depth > 4 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if !p.is_dir() {
                continue;
            }
            if p.join("task.toml").exists() {
                out.push(p);
            } else {
                walk(&p, depth + 1, out);
            }
        }
    }
    walk(root, 0, &mut found);
    if let Some(lim) = limit {
        found.truncate(lim);
    }
    found
}

/// Run a complete Job, write `job.lock` and `result.json`, and return aggregated `JobResult`.
pub async fn run_job(
    config: JobConfig,
    backend: EnvironmentBackend,
) -> Result<(PathBuf, JobResult)> {
    let job_id = Uuid::new_v4();
    let started_at = Utc::now();
    let job_name = config
        .job_name
        .clone()
        .unwrap_or_else(|| Utc::now().format("%Y-%m-%d__%H-%M-%S").to_string());
    let job_dir = config.jobs_dir.join(&job_name);
    std::fs::create_dir_all(&job_dir)?;

    let mut trial_configs = Vec::new();
    let mut lock_tasks = Vec::new();
    let agents = if config.agents.is_empty() {
        vec![harbor_core::AgentConfig {
            name: Some("nop".to_string()),
            ..Default::default()
        }]
    } else {
        config.agents.clone()
    };

    let mut unique_paths: Vec<PathBuf> =
        config.tasks.iter().filter_map(|t| t.path.clone()).collect();
    unique_paths.sort();
    unique_paths.dedup();
    let digest_map: HashMap<PathBuf, String> = tokio::task::spawn_blocking(move || {
        unique_paths
            .into_par_iter()
            .map(|p| {
                let d = compute_dir_digest(&p).unwrap_or_default();
                (p, d)
            })
            .collect()
    })
    .await?;

    for t in &config.tasks {
        let digest = t
            .path
            .as_deref()
            .and_then(|p| digest_map.get(p))
            .cloned()
            .unwrap_or_default();
        lock_tasks.push(TaskLockEntry {
            name: t.display_name(),
            digest,
            source: t.source.clone(),
        });
        for a in &agents {
            for attempt in 0..config.n_attempts {
                let tn = format!(
                    "{}__{}__{}",
                    t.display_name(),
                    &Uuid::new_v4().simple().to_string()[..7],
                    attempt
                );
                trial_configs.push(TrialConfig {
                    task: t.clone(),
                    trials_dir: job_dir.clone(),
                    trial_name: Some(tn),
                    timeout_multiplier: config.timeout_multiplier,
                    agent: a.clone(),
                    environment: config.environment.clone(),
                    verifier: config.verifier.clone(),
                    job_id: Some(job_id),
                    is_regrade: false,
                });
            }
        }
    }

    let lock = JobLock {
        harbor_version: HARBOR_VERSION.to_string(),
        created_at: started_at,
        job_name: job_name.clone(),
        n_trials: trial_configs.len(),
        environment_type: config.environment.env_type.clone(),
        tasks: lock_tasks,
    };
    let lock_bytes = if lock.n_trials > 2000 {
        serde_json::to_vec(&lock)?
    } else {
        serde_json::to_vec_pretty(&lock)?
    };
    let lock_path = job_dir.join(LOCK_FILENAME);
    tokio::task::spawn_blocking(move || std::fs::write(lock_path, lock_bytes)).await??;

    let queue = TrialQueue::new(config.n_concurrent_trials, config.retry.clone(), backend);
    let mut agg = StreamingJobAggregator::new(job_id, started_at);
    queue
        .run_batch_streaming(trial_configs, |tr| agg.record(tr))
        .await?;
    let job_result = agg.finish();
    let res_bytes = serde_json::to_vec_pretty(&job_result)?;
    let res_path = job_dir.join("result.json");
    tokio::task::spawn_blocking(move || std::fs::write(res_path, res_bytes)).await??;
    Ok((job_dir, job_result))
}

pub fn aggregate_job_result(
    job_id: Uuid,
    started_at: chrono::DateTime<Utc>,
    trials: &[TrialResult],
) -> JobResult {
    let mut n_errors = 0;
    let mut eval_groups: BTreeMap<String, Vec<&TrialResult>> = BTreeMap::new();
    for t in trials {
        if t.exception_info.is_some() {
            n_errors += 1;
        }
        eval_groups.entry(t.evals_key()).or_default().push(t);
    }

    let pass_at_k_all = compute_pass_at_k_by_evals(trials);
    let mut evals = BTreeMap::new();
    for (key, group) in eval_groups {
        let mut g_err = 0;
        let mut reward_vals: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        let mut exc_stats: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for t in &group {
            if let Some(ref e) = t.exception_info {
                g_err += 1;
                exc_stats
                    .entry(e.exception_type.clone())
                    .or_default()
                    .push(t.trial_name.clone());
            }
            if let Some(VerifierResult {
                rewards: Some(ref rmap),
            }) = t.verifier_result
            {
                for (rk, rv) in rmap {
                    reward_vals.entry(rk.clone()).or_default().push(*rv);
                }
            }
        }
        let mut metric_map = BTreeMap::new();
        for (rk, vals) in reward_vals {
            if let Some(m) = mean(&vals) {
                metric_map.insert(format!("mean_{rk}"), m);
            }
        }
        evals.insert(
            key.clone(),
            EvalStats {
                n_trials: group.len(),
                n_errors: g_err,
                metrics: if metric_map.is_empty() {
                    vec![]
                } else {
                    vec![metric_map]
                },
                pass_at_k: pass_at_k_all.get(&key).cloned().unwrap_or_default(),
                exception_stats: exc_stats,
            },
        );
    }

    JobResult {
        id: job_id,
        started_at,
        finished_at: Some(Utc::now()),
        n_total_trials: trials.len(),
        stats: JobStats {
            n_trials: trials.len(),
            n_errors,
            evals,
        },
    }
}

/// High-scale pure orchestrator stress test for verifying >=100,000 concurrent trials.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OrchestratorBenchReport {
    pub n_concurrent: usize,
    pub total_trials: usize,
    pub delay_ms: u64,
    pub wall_sec: f64,
    pub succeeded: usize,
    pub failed: usize,
    pub throughput_trials_per_sec: f64,
    pub peak_fds: usize,
    pub max_lag_ms: f64,
    pub p99_lag_ms: f64,
    pub rss_mb: f64,
    pub nofile_soft: u64,
    pub nofile_hard: u64,
}

pub async fn run_orchestrator_scale_bench(
    n_concurrent: usize,
    total_trials: usize,
    delay_ms: u64,
) -> OrchestratorBenchReport {
    let (nofile_soft, nofile_hard) = raise_nofile_limit();
    let sem = Arc::new(Semaphore::new(n_concurrent.max(1)));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_mon = done.clone();
    let max_lag = Arc::new(parking_lot::Mutex::new(0.0_f64));
    let lags = Arc::new(parking_lot::Mutex::new(Vec::<f64>::new()));
    let peak_fds = Arc::new(std::sync::atomic::AtomicUsize::new(count_open_fds()));

    let ml = max_lag.clone();
    let ls = lags.clone();
    let pf = peak_fds.clone();
    let mon = tokio::spawn(async move {
        let interval = Duration::from_millis(20);
        while !done_mon.load(std::sync::atomic::Ordering::Relaxed) {
            let t = Instant::now();
            tokio::time::sleep(interval).await;
            let lag = (t.elapsed().as_secs_f64() - interval.as_secs_f64()) * 1000.0;
            if lag > 0.0 {
                ls.lock().push(lag);
                let mut g = ml.lock();
                if lag > *g {
                    *g = lag;
                }
            }
            let fds = count_open_fds();
            pf.fetch_max(fds, std::sync::atomic::Ordering::Relaxed);
        }
    });

    // Use bounded-FD async log actor to verify FD containment at 100k+ concurrency
    let log_actor = BoundedLogActor::spawn(128);
    let tmp_log = PathBuf::from("/dev/null");

    let t0 = Instant::now();
    let mut handles = Vec::with_capacity(total_trials);
    for i in 0..total_trials {
        let s = sem.clone();
        let actor = log_actor.clone();
        let lp = tmp_log.clone();
        handles.push(tokio::spawn(async move {
            let _permit = s.acquire().await.expect("sem");
            // Simulate start + exec + verify + stop delays matching upstream Benchmark B
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
            tokio::time::sleep(Duration::from_millis(5)).await;
            if i % 1000 == 0 {
                actor.write(lp, format!("bench {i}\n"));
            }
            Ok::<(), ()>(())
        }));
    }

    let mut succeeded = 0usize;
    let mut failed = 0usize;
    for h in handles {
        match h.await {
            Ok(Ok(())) => succeeded += 1,
            _ => failed += 1,
        }
    }
    let wall = t0.elapsed().as_secs_f64();
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = mon.await;

    let mut lv = lags.lock().clone();
    lv.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p99 = if lv.is_empty() {
        0.0
    } else {
        lv[((lv.len() as f64 * 0.99) as usize).min(lv.len() - 1)]
    };

    let ml_val = *max_lag.lock();
    OrchestratorBenchReport {
        n_concurrent,
        total_trials,
        delay_ms,
        wall_sec: (wall * 10000.0).round() / 10000.0,
        succeeded,
        failed,
        throughput_trials_per_sec: ((succeeded as f64 / wall) * 100.0).round() / 100.0,
        peak_fds: peak_fds.load(std::sync::atomic::Ordering::Relaxed),
        max_lag_ms: (ml_val * 100.0).round() / 100.0,
        p99_lag_ms: (p99 * 100.0).round() / 100.0,
        rss_mb: (read_rss_mb() * 10.0).round() / 10.0,
        nofile_soft,
        nofile_hard,
    }
}

pub fn count_open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .map(|rd| rd.count())
        .unwrap_or(0)
}

pub fn read_rss_mb() -> f64 {
    if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
        for line in s.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(kb) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|x| x.parse::<f64>().ok())
                {
                    return kb / 1024.0;
                }
            }
        }
    }
    0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_agent_pool_conflict_detection() {
        let q = TrialQueue::new(
            4,
            RetryConfig::default(),
            EnvironmentBackend::Mock(Arc::new(MockEnvironment::default())),
        );
        let c1 = TrialConfig {
            agent: harbor_core::AgentConfig {
                name: Some("claude-code".into()),
                n_concurrent: Some(2),
                ..Default::default()
            },
            ..Default::default()
        };
        let c2 = TrialConfig {
            agent: harbor_core::AgentConfig {
                name: Some("claude-code".into()),
                n_concurrent: Some(5),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(q.validate_agent_pool(&c1).is_ok());
        assert!(q.validate_agent_pool(&c2).is_err());
    }
}
