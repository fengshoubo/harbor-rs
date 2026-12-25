//! Exact upstream `SCHEMA_VERSION = 1` SQLite schema & WAL high-throughput store.
//! Cross-compatible with Python `harbor serve` data directories.

use anyhow::Result;
use chrono::Utc;
use harbor_core::{JobConfig, SCHEMA_VERSION};
use rusqlite::{functions::FunctionFlags, params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

pub const INIT_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS internal_job (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT UNIQUE NOT NULL,
    owner_id TEXT NOT NULL,
    name TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'paused', 'cancelling', 'finished', 'cancelled')),
    config TEXT NOT NULL CHECK (json_valid(config)),
    concurrency INTEGER NOT NULL CHECK (concurrency > 0),
    retry_policy TEXT NOT NULL CHECK (json_valid(retry_policy)),
    lock_uri TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')),
    updated_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    cancel_mode TEXT CHECK (cancel_mode IN ('soft', 'hard')),
    session_id TEXT,
    telemetry TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(telemetry))
);
CREATE TABLE IF NOT EXISTS internal_rollout_request (
    id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES internal_job(id),
    config TEXT NOT NULL CHECK (json_valid(config)),
    runtime_env BLOB CHECK (runtime_env IS NULL OR typeof(runtime_env) = 'blob'),
    lock TEXT NOT NULL CHECK (json_valid(lock)),
    latest_rollout_id TEXT UNIQUE,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')),
    UNIQUE(id, job_id)
);
CREATE INDEX IF NOT EXISTS internal_rollout_request_job ON internal_rollout_request(job_id);
CREATE TABLE IF NOT EXISTS internal_rollout (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT UNIQUE NOT NULL,
    owner_id TEXT NOT NULL,
    job_id TEXT NOT NULL REFERENCES internal_job(id),
    name TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'paused', 'cancelling', 'finished', 'cancelled')),
    rollout_request_id TEXT NOT NULL,
    uri TEXT NOT NULL,
    artifacts TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(artifacts)),
    storage_error TEXT CHECK (storage_error IS NULL OR json_valid(storage_error)),
    retry_of TEXT REFERENCES internal_rollout(id),
    retry_index INTEGER NOT NULL DEFAULT 0 CHECK (retry_index >= 0),
    auto_retries INTEGER NOT NULL DEFAULT 0 CHECK (auto_retries >= 0),
    available_at REAL NOT NULL DEFAULT 0,
    retry_disabled INTEGER NOT NULL DEFAULT 0 CHECK (retry_disabled IN (0, 1)),
    result TEXT CHECK (result IS NULL OR json_valid(result)),
    cancel_mode TEXT CHECK (cancel_mode IN ('soft', 'hard')),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')),
    started_at TEXT,
    finished_at TEXT,
    error_type TEXT,
    task_name TEXT NOT NULL,
    task_digest TEXT NOT NULL,
    task_source TEXT,
    agent_name TEXT,
    agent_version TEXT,
    model_name TEXT,
    model_provider TEXT,
    reasoning_effort TEXT,
    environment_type TEXT NOT NULL,
    phase TEXT CHECK (phase IN ('environment_setup', 'agent_setup', 'agent_execution', 'verifier', 'collection', 'cleanup')),
    n_errors INTEGER NOT NULL DEFAULT 0 CHECK (n_errors IN (0, 1)),
    reward_valid INTEGER NOT NULL DEFAULT 0 CHECK (reward_valid IN (0, 1)),
    n_input_tokens INTEGER,
    n_cached_input_tokens INTEGER,
    n_output_tokens INTEGER,
    cost_usd REAL,
    duration_seconds REAL,
    exception_types TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(exception_types)),
    inference_request_count INTEGER NOT NULL DEFAULT 0,
    rewards TEXT CHECK (rewards IS NULL OR json_valid(rewards)),
    FOREIGN KEY (rollout_request_id, job_id) REFERENCES internal_rollout_request(id, job_id),
    UNIQUE (rollout_request_id, retry_index)
);
CREATE TABLE IF NOT EXISTS internal_idempotency (
    key TEXT PRIMARY KEY,
    response_json TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now'))
);
CREATE INDEX IF NOT EXISTS internal_job_created ON internal_job(owner_id, created_at DESC, seq DESC);
CREATE INDEX IF NOT EXISTS internal_rollout_job_state ON internal_rollout(job_id, state, seq);
CREATE INDEX IF NOT EXISTS internal_rollout_owner_created ON internal_rollout(owner_id, created_at, seq);

DROP VIEW IF EXISTS job;
DROP VIEW IF EXISTS internal_visible_rollout;
DROP VIEW IF EXISTS rollout;
DROP VIEW IF EXISTS rollout_reward;
CREATE VIEW job AS
SELECT id, name, state, concurrency, retry_policy, lock_uri, created_at, updated_at, started_at, finished_at, session_id, config
FROM internal_job WHERE owner_id = current_owner_id();
CREATE VIEW internal_visible_rollout AS
SELECT * FROM internal_rollout WHERE owner_id = current_owner_id();
CREATE VIEW rollout AS
SELECT r.id, r.job_id, r.name, r.state, r.phase, r.created_at, r.updated_at, r.started_at, r.finished_at,
       r.retry_index, r.task_name, r.task_digest, r.task_source, r.agent_name, r.agent_version,
       r.model_name, r.model_provider, r.reasoning_effort, r.environment_type, r.error_type,
       r.n_input_tokens, r.n_cached_input_tokens, r.n_output_tokens, r.cost_usd
FROM internal_visible_rollout r;
CREATE VIEW rollout_reward AS
SELECT r.id AS rollout_id, reward.key AS reward_key,
       CASE WHEN r.state = 'finished' AND r.reward_valid THEN reward.value END AS value
FROM internal_visible_rollout r, json_each(r.rewards) reward;
"#;

pub fn configure_conn(conn: &Connection, owner_id: &str) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA mmap_size=268435456;
         PRAGMA temp_store=MEMORY;
         PRAGMA cache_size=-65536;
         PRAGMA busy_timeout=5000;
         PRAGMA foreign_keys=ON;",
    )?;
    let owner = owner_id.to_string();
    conn.create_scalar_function(
        "current_owner_id",
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        move |_| Ok(owner.clone()),
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRow {
    pub id: Uuid,
    pub name: String,
    pub state: String,
    pub config: Value,
    pub lock_uri: String,
    pub session_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub n_total: i64,
    pub n_queued: i64,
    pub n_running: i64,
    pub n_paused: i64,
    pub n_cancelling: i64,
    pub n_cancelled: i64,
    pub n_finished: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RolloutRow {
    pub id: Uuid,
    pub job_id: Uuid,
    pub name: String,
    pub state: String,
    pub task_name: String,
    pub task_digest: String,
    pub task_source: Option<String>,
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub model_name: Option<String>,
    pub model_provider: Option<String>,
    pub environment_type: String,
    pub created_at: String,
    pub updated_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub retry_index: i64,
    pub phase: Option<String>,
    pub error_type: Option<String>,
}

enum WriteCmd {
    InsertJob {
        id: Uuid,
        owner_id: String,
        name: String,
        config_json: String,
        concurrency: usize,
        retry_json: String,
        lock_uri: String,
        session_id: Option<String>,
        idempotency_key: Option<String>,
        rollouts: Vec<(Uuid, String, String, String, String, String)>, // (id, name, task_name, agent, env, config_json)
        reply: oneshot::Sender<Result<Value>>,
    },
    SetJobState {
        id: Uuid,
        new_state: String,
        cancel_mode: Option<String>,
        reply: oneshot::Sender<Result<bool>>,
    },
    SetRolloutState {
        id: Uuid,
        new_state: String,
        reply: oneshot::Sender<Result<bool>>,
    },
    RetryRollout {
        rollout_id: Uuid,
        new_rollout_id: Uuid,
        reply: oneshot::Sender<Result<bool>>,
    },
}

/// Write-coalesced SQLite WAL store + concurrent read pool.
#[derive(Clone)]
pub struct ServerStore {
    db_path: PathBuf,
    writer_tx: mpsc::UnboundedSender<WriteCmd>,
    readers: Arc<Vec<Mutex<Connection>>>,
    reader_idx: Arc<std::sync::atomic::AtomicUsize>,
}

impl ServerStore {
    pub fn open(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        // Match upstream filename `harbor.db` or `server.sqlite` — check existing first
        let db_path = if data_dir.join("server.db").exists() {
            data_dir.join("server.db")
        } else if data_dir.join("harbor.db").exists() {
            data_dir.join("harbor.db")
        } else {
            data_dir.join("harbor.db")
        };

        // Initialize schema synchronously once
        {
            let conn = Connection::open(&db_path)?;
            configure_conn(&conn, "local")?;
            conn.execute_batch(INIT_SCHEMA_SQL)?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }

        // Open pool of 32 concurrent read-only connections matching 32-core hosts
        let mut reader_vec = Vec::with_capacity(32);
        for _ in 0..32 {
            let conn = Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            configure_conn(&conn, "local")?;
            reader_vec.push(Mutex::new(conn));
        }

        // Spawn dedicated write-coalescing batcher thread
        let (tx, mut rx) = mpsc::unbounded_channel::<WriteCmd>();
        let wp = db_path.clone();
        std::thread::Builder::new()
            .name("harbor-sqlite-writer".to_string())
            .spawn(move || {
                let mut conn = Connection::open(&wp).expect("open writer sqlite");
                let _ = configure_conn(&conn, "local");
                let mut batch = Vec::with_capacity(64);
                while let Some(first) = rx.blocking_recv() {
                    batch.push(first);
                    // Drain any immediately queued writes for transaction coalescing
                    while batch.len() < 64 {
                        match rx.try_recv() {
                            Ok(cmd) => batch.push(cmd),
                            Err(_) => break,
                        }
                    }
                    let tx_sql = match conn.transaction() {
                        Ok(t) => t,
                        Err(e) => {
                            for cmd in batch.drain(..) {
                                fail_cmd(cmd, anyhow::anyhow!("sqlite tx error: {e}"));
                            }
                            continue;
                        }
                    };
                    let mut replies: Vec<(WriteCmd, Result<bool>, Option<Value>)> = Vec::with_capacity(batch.len());
                    for cmd in batch.drain(..) {
                        match cmd {
                            WriteCmd::InsertJob {
                                id,
                                ref owner_id,
                                ref name,
                                ref config_json,
                                concurrency,
                                ref retry_json,
                                ref lock_uri,
                                ref session_id,
                                ref idempotency_key,
                                ref rollouts,
                                ..
                            } => {
                                let res = (|| -> Result<Value> {
                                    if let Some(ref ik) = idempotency_key {
                                        let existing: Option<String> = tx_sql
                                            .query_row(
                                                "SELECT response_json FROM internal_idempotency WHERE key = ?1",
                                                params![ik],
                                                |r| r.get(0),
                                            )
                                            .ok();
                                        if let Some(ej) = existing {
                                            return Ok(serde_json::from_str(&ej)?);
                                        }
                                    }
                                    let now = Utc::now().to_rfc3339();
                                    tx_sql.execute(
                                        "INSERT INTO internal_job (id, owner_id, name, state, config, concurrency, retry_policy, lock_uri, created_at, updated_at, session_id)
                                         VALUES (?1, ?2, ?3, 'queued', ?4, ?5, ?6, ?7, ?8, ?8, ?9)",
                                        params![
                                            id.to_string(),
                                            owner_id,
                                            name,
                                            config_json,
                                            concurrency as i64,
                                            retry_json,
                                            lock_uri,
                                            now,
                                            session_id
                                        ],
                                    )?;
                                    let mut stmt_req = tx_sql.prepare_cached(
                                        "INSERT INTO internal_rollout_request (id, job_id, config, lock, latest_rollout_id, created_at)
                                         VALUES (?1, ?2, ?3, '{}', ?4, ?5)",
                                    )?;
                                    let mut stmt_roll = tx_sql.prepare_cached(
                                        "INSERT INTO internal_rollout (id, owner_id, job_id, name, state, rollout_request_id, uri, task_name, task_digest, agent_name, environment_type, created_at, updated_at)
                                         VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6, ?7, '', ?8, ?9, ?10, ?10)",
                                    )?;
                                    let jid_str = id.to_string();
                                    for (rid, rname, tname, aname, etype, rcfg) in rollouts {
                                        let req_id = Uuid::new_v4().to_string();
                                        let rid_str = rid.to_string();
                                        stmt_req.execute(params![req_id, jid_str, rcfg, rid_str, now])?;
                                        stmt_roll.execute(params![
                                            rid_str,
                                            owner_id,
                                            jid_str,
                                            rname,
                                            req_id,
                                            format!("file://rollouts/{rid_str}"),
                                            tname,
                                            aname,
                                            etype,
                                            now
                                        ])?;
                                    }
                                    let resp = json!({
                                        "job_id": id.to_string(),
                                        "n_trials": rollouts.len(),
                                        "state": "queued"
                                    });
                                    if let Some(ref ik) = idempotency_key {
                                        tx_sql.execute(
                                            "INSERT OR IGNORE INTO internal_idempotency (key, response_json) VALUES (?1, ?2)",
                                            params![ik, serde_json::to_string(&resp)?],
                                        )?;
                                    }
                                    Ok(resp)
                                })();
                                match res {
                                    Ok(v) => replies.push((cmd, Ok(true), Some(v))),
                                    Err(e) => replies.push((cmd, Err(e), None)),
                                }
                            }
                            WriteCmd::SetJobState { id, ref new_state, ref cancel_mode, .. } => {
                                let now = Utc::now().to_rfc3339();
                                let r = tx_sql.execute(
                                    "UPDATE internal_job SET state = ?1, cancel_mode = COALESCE(?2, cancel_mode), updated_at = ?3 WHERE id = ?4",
                                    params![new_state, cancel_mode, now, id.to_string()],
                                );
                                match r {
                                    Ok(n) => {
                                        let _ = tx_sql.execute(
                                            "UPDATE internal_rollout SET state = ?1, updated_at = ?2 WHERE job_id = ?3 AND state NOT IN ('finished', 'cancelled')",
                                            params![new_state, now, id.to_string()],
                                        );
                                        replies.push((cmd, Ok(n > 0), None));
                                    }
                                    Err(e) => replies.push((cmd, Err(anyhow::anyhow!("{e}")), None)),
                                }
                            }
                            WriteCmd::SetRolloutState { id, ref new_state, .. } => {
                                let now = Utc::now().to_rfc3339();
                                let r = tx_sql.execute(
                                    "UPDATE internal_rollout SET state = ?1, updated_at = ?2 WHERE id = ?3",
                                    params![new_state, now, id.to_string()],
                                );
                                match r {
                                    Ok(n) => replies.push((cmd, Ok(n > 0), None)),
                                    Err(e) => replies.push((cmd, Err(anyhow::anyhow!("{e}")), None)),
                                }
                            }
                            WriteCmd::RetryRollout { rollout_id, new_rollout_id, .. } => {
                                let res = (|| -> Result<bool> {
                                    let row: Option<(String, String, String, String, String, Option<String>, String, i64)> = tx_sql
                                        .query_row(
                                            "SELECT owner_id, job_id, name, rollout_request_id, task_name, agent_name, environment_type, retry_index FROM internal_rollout WHERE id = ?1",
                                            params![rollout_id.to_string()],
                                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
                                        )
                                        .ok();
                                    let Some((owner, jid, name, req_id, tname, aname, etype, ridx)) = row else {
                                        return Ok(false);
                                    };
                                    let now = Utc::now().to_rfc3339();
                                    tx_sql.execute(
                                        "INSERT INTO internal_rollout (id, owner_id, job_id, name, state, rollout_request_id, uri, retry_of, retry_index, task_name, task_digest, agent_name, environment_type, created_at, updated_at)
                                         VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6, ?7, ?8, ?9, '', ?10, ?11, ?12, ?12)",
                                        params![
                                            new_rollout_id.to_string(),
                                            owner,
                                            jid,
                                            name,
                                            req_id,
                                            format!("file://rollouts/{new_rollout_id}"),
                                            rollout_id.to_string(),
                                            ridx + 1,
                                            tname,
                                            aname,
                                            etype,
                                            now
                                        ],
                                    )?;
                                    tx_sql.execute(
                                        "UPDATE internal_rollout_request SET latest_rollout_id = ?1 WHERE id = ?2",
                                        params![new_rollout_id.to_string(), req_id],
                                    )?;
                                    Ok(true)
                                })();
                                replies.push((cmd, res, None));
                            }
                        }
                    }
                    let commit_res = tx_sql.commit();
                    for (cmd, res, val) in replies {
                        match cmd {
                            WriteCmd::InsertJob { reply, .. } => {
                                if let Err(ref ce) = commit_res {
                                    let _ = reply.send(Err(anyhow::anyhow!("commit failed: {ce}")));
                                } else {
                                    let _ = reply.send(res.map(|_| val.unwrap_or(Value::Null)));
                                }
                            }
                            WriteCmd::SetJobState { reply, .. }
                            | WriteCmd::SetRolloutState { reply, .. }
                            | WriteCmd::RetryRollout { reply, .. } => {
                                if let Err(ref ce) = commit_res {
                                    let _ = reply.send(Err(anyhow::anyhow!("commit failed: {ce}")));
                                } else {
                                    let _ = reply.send(res);
                                }
                            }
                        }
                    }
                }
            })?;

        Ok(Self {
            db_path,
            writer_tx: tx,
            readers: Arc::new(reader_vec),
            reader_idx: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn reader(&self) -> std::sync::MutexGuard<'_, Connection> {
        let idx = self
            .reader_idx
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            % self.readers.len();
        self.readers[idx].lock().expect("reader lock")
    }

    pub async fn insert_job(
        &self,
        job_id: Uuid,
        name: String,
        cfg: &JobConfig,
        session_id: Option<String>,
        idempotency_key: Option<String>,
    ) -> Result<Value> {
        let config_json = serde_json::to_string(cfg)?;
        let retry_json = serde_json::to_string(&cfg.retry)?;
        let mut rollouts = Vec::new();
        let agents = if cfg.agents.is_empty() {
            vec![harbor_core::AgentConfig {
                name: Some("nop".into()),
                ..Default::default()
            }]
        } else {
            cfg.agents.clone()
        };
        for t in &cfg.tasks {
            for a in &agents {
                for attempt in 0..cfg.n_attempts {
                    let rid = Uuid::new_v4();
                    let tname = t.display_name();
                    let rname = format!("{tname}__{attempt}");
                    let aname = a.effective_name().to_string();
                    let etype = cfg.environment.env_type.clone();
                    let rcfg = serde_json::to_string(&json!({
                        "task": t,
                        "agent": a,
                        "environment": cfg.environment,
                        "verifier": cfg.verifier,
                        "job_id": job_id,
                    }))?;
                    rollouts.push((rid, rname, tname, aname, etype, rcfg));
                }
            }
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        self.writer_tx.send(WriteCmd::InsertJob {
            id: job_id,
            owner_id: "local".to_string(),
            name,
            config_json,
            concurrency: cfg.n_concurrent_trials.max(1),
            retry_json,
            lock_uri: format!("file://jobs/{job_id}/job.lock"),
            session_id,
            idempotency_key,
            rollouts,
            reply: reply_tx,
        })?;
        reply_rx.await?
    }

    pub async fn set_job_state(
        &self,
        id: Uuid,
        new_state: &str,
        cancel_mode: Option<String>,
    ) -> Result<bool> {
        let (tx, rx) = oneshot::channel();
        self.writer_tx.send(WriteCmd::SetJobState {
            id,
            new_state: new_state.to_string(),
            cancel_mode,
            reply: tx,
        })?;
        rx.await?
    }

    pub async fn set_rollout_state(&self, id: Uuid, new_state: &str) -> Result<bool> {
        let (tx, rx) = oneshot::channel();
        self.writer_tx.send(WriteCmd::SetRolloutState {
            id,
            new_state: new_state.to_string(),
            reply: tx,
        })?;
        rx.await?
    }

    pub async fn retry_rollout(&self, rollout_id: Uuid) -> Result<Option<Uuid>> {
        let new_id = Uuid::new_v4();
        let (tx, rx) = oneshot::channel();
        self.writer_tx.send(WriteCmd::RetryRollout {
            rollout_id,
            new_rollout_id: new_id,
            reply: tx,
        })?;
        if rx.await?? {
            Ok(Some(new_id))
        } else {
            Ok(None)
        }
    }

    pub fn get_job(&self, id: Uuid) -> Result<Option<JobRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(
            "SELECT j.id, j.name, j.state, j.config, j.lock_uri, j.session_id,
                    j.created_at, j.updated_at, j.started_at, j.finished_at,
                    COUNT(r.id),
                    SUM(CASE WHEN r.state='queued' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.state='running' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.state='paused' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.state='cancelling' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.state='cancelled' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.state='finished' THEN 1 ELSE 0 END)
             FROM internal_job j
             LEFT JOIN internal_rollout r ON r.job_id = j.id
             WHERE j.id = ?1
             GROUP BY j.id",
        )?;
        let mut rows = stmt.query(params![id.to_string()])?;
        if let Some(r) = rows.next()? {
            Ok(Some(row_to_job(r)?))
        } else {
            Ok(None)
        }
    }

    pub fn list_jobs(&self, limit: usize) -> Result<Vec<JobRow>> {
        let conn = self.reader();
        // Select top N jobs FIRST before joining rollouts so listing stays O(limit * rollouts_per_job)
        // instead of scanning all historical rollouts across the entire table.
        let mut stmt = conn.prepare_cached(
            "WITH top_jobs AS (
                 SELECT seq, id, name, state, config, lock_uri, session_id,
                        created_at, updated_at, started_at, finished_at
                 FROM internal_job
                 ORDER BY created_at DESC, seq DESC
                 LIMIT ?1
             )
             SELECT j.id, j.name, j.state, j.config, j.lock_uri, j.session_id,
                    j.created_at, j.updated_at, j.started_at, j.finished_at,
                    COUNT(r.id),
                    SUM(CASE WHEN r.state='queued' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.state='running' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.state='paused' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.state='cancelling' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.state='cancelled' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.state='finished' THEN 1 ELSE 0 END)
             FROM top_jobs j
             LEFT JOIN internal_rollout r ON r.job_id = j.id
             GROUP BY j.id
             ORDER BY j.created_at DESC, j.seq DESC",
        )?;
        let mut out = Vec::new();
        let mut rows = stmt.query(params![limit as i64])?;
        while let Some(r) = rows.next()? {
            out.push(row_to_job(r)?);
        }
        Ok(out)
    }

    pub fn get_rollout(&self, id: Uuid) -> Result<Option<RolloutRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(
            "SELECT id, job_id, name, state, task_name, task_digest, task_source,
                    agent_name, agent_version, model_name, model_provider, environment_type,
                    created_at, updated_at, started_at, finished_at, retry_index, phase, error_type
             FROM internal_rollout WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![id.to_string()])?;
        if let Some(r) = rows.next()? {
            Ok(Some(row_to_rollout(r)?))
        } else {
            Ok(None)
        }
    }

    pub fn list_rollouts(&self, job_id: Option<Uuid>, limit: usize) -> Result<Vec<RolloutRow>> {
        let conn = self.reader();
        let mut out = Vec::new();
        if let Some(jid) = job_id {
            let mut stmt = conn.prepare_cached(
                "SELECT id, job_id, name, state, task_name, task_digest, task_source,
                        agent_name, agent_version, model_name, model_provider, environment_type,
                        created_at, updated_at, started_at, finished_at, retry_index, phase, error_type
                 FROM internal_rollout WHERE job_id = ?1 ORDER BY seq DESC LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![jid.to_string(), limit as i64])?;
            while let Some(r) = rows.next()? {
                out.push(row_to_rollout(r)?);
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT id, job_id, name, state, task_name, task_digest, task_source,
                        agent_name, agent_version, model_name, model_provider, environment_type,
                        created_at, updated_at, started_at, finished_at, retry_index, phase, error_type
                 FROM internal_rollout ORDER BY seq DESC LIMIT ?1",
            )?;
            let mut rows = stmt.query(params![limit as i64])?;
            while let Some(r) = rows.next()? {
                out.push(row_to_rollout(r)?);
            }
        }
        Ok(out)
    }

    pub fn query_readonly(&self, sql: &str) -> Result<(Vec<String>, Vec<Vec<Value>>)> {
        let conn = self.reader();
        let mut stmt = conn.prepare(sql)?;
        let cols: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        let n_cols = cols.len();
        let mut out_rows = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let mut vals = Vec::with_capacity(n_cols);
            for i in 0..n_cols {
                let v = match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => Value::Null,
                    rusqlite::types::ValueRef::Integer(x) => json!(x),
                    rusqlite::types::ValueRef::Real(x) => json!(x),
                    rusqlite::types::ValueRef::Text(s) => {
                        json!(String::from_utf8_lossy(s).to_string())
                    }
                    rusqlite::types::ValueRef::Blob(b) => json!(b.len()),
                };
                vals.push(v);
            }
            out_rows.push(vals);
        }
        Ok((cols, out_rows))
    }
}

fn row_to_job(r: &rusqlite::Row<'_>) -> Result<JobRow> {
    let id_s: String = r.get(0)?;
    let cfg_s: String = r.get(3)?;
    Ok(JobRow {
        id: Uuid::parse_str(&id_s)?,
        name: r.get(1)?,
        state: r.get(2)?,
        config: serde_json::from_str(&cfg_s).unwrap_or(json!({})),
        lock_uri: r.get(4)?,
        session_id: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
        started_at: r.get(8)?,
        finished_at: r.get(9)?,
        n_total: r.get(10)?,
        n_queued: r.get::<_, Option<i64>>(11)?.unwrap_or(0),
        n_running: r.get::<_, Option<i64>>(12)?.unwrap_or(0),
        n_paused: r.get::<_, Option<i64>>(13)?.unwrap_or(0),
        n_cancelling: r.get::<_, Option<i64>>(14)?.unwrap_or(0),
        n_cancelled: r.get::<_, Option<i64>>(15)?.unwrap_or(0),
        n_finished: r.get::<_, Option<i64>>(16)?.unwrap_or(0),
    })
}

fn row_to_rollout(r: &rusqlite::Row<'_>) -> Result<RolloutRow> {
    let id_s: String = r.get(0)?;
    let jid_s: String = r.get(1)?;
    Ok(RolloutRow {
        id: Uuid::parse_str(&id_s)?,
        job_id: Uuid::parse_str(&jid_s)?,
        name: r.get(2)?,
        state: r.get(3)?,
        task_name: r.get(4)?,
        task_digest: r.get(5)?,
        task_source: r.get(6)?,
        agent_name: r.get(7)?,
        agent_version: r.get(8)?,
        model_name: r.get(9)?,
        model_provider: r.get(10)?,
        environment_type: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        started_at: r.get(14)?,
        finished_at: r.get(15)?,
        retry_index: r.get(16)?,
        phase: r.get(17)?,
        error_type: r.get(18)?,
    })
}

fn fail_cmd(cmd: WriteCmd, err: anyhow::Error) {
    match cmd {
        WriteCmd::InsertJob { reply, .. } => {
            let _ = reply.send(Err(err));
        }
        WriteCmd::SetJobState { reply, .. }
        | WriteCmd::SetRolloutState { reply, .. }
        | WriteCmd::RetryRollout { reply, .. } => {
            let _ = reply.send(Err(err));
        }
    }
}
