pub mod store;

use crate::store::{JobRow, RolloutRow, ServerStore};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use harbor_agents::{agent_options_schema, list_agents};
use harbor_core::{JobConfig, HARBOR_API_VERSION};
use harbor_runtime::{environment_options_schema, list_environments};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub store: ServerStore,
    pub api_key: Option<String>,
    pub agents_bytes: Arc<bytes::Bytes>,
    pub sandboxes_bytes: Arc<bytes::Bytes>,
    pub agent_options_bytes: Arc<HashMap<String, bytes::Bytes>>,
    pub sandbox_options_bytes: Arc<HashMap<String, bytes::Bytes>>,
}

fn problem(status: StatusCode, tag: &str, detail: impl Into<String>) -> Response {
    let title = status.canonical_reason().unwrap_or("HTTP Error");
    let body = json!({
        "type": "about:blank",
        "title": title,
        "status": status.as_u16(),
        "detail": detail.into(),
        "_tag": tag,
    });
    (
        status,
        [("content-type", "application/problem+json")],
        Json(body),
    )
        .into_response()
}

fn check_auth_and_version(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    if let Some(v) = headers.get("harbor-api-version") {
        let s = v.to_str().unwrap_or("");
        if s != HARBOR_API_VERSION {
            return Err(problem(
                StatusCode::BAD_REQUEST,
                "BadRequest",
                format!("Harbor-API-Version must be {HARBOR_API_VERSION}."),
            ));
        }
    }
    if let Some(ref key) = state.api_key {
        let expected = format!("Bearer {key}");
        let got = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !constant_time_eq(got.as_bytes(), expected.as_bytes()) {
            return Err((
                StatusCode::UNAUTHORIZED,
                [
                    ("content-type", "application/problem+json"),
                    ("www-authenticate", "Bearer"),
                ],
                Json(json!({
                    "type": "about:blank",
                    "title": "Unauthorized",
                    "status": 401,
                    "detail": "A valid bearer token is required.",
                    "_tag": "Unauthorized",
                })),
            )
                .into_response());
        }
    }
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn job_summary_json(j: &JobRow) -> Value {
    json!({
        "id": j.id,
        "name": j.name,
        "state": j.state,
        "created_at": j.created_at,
        "updated_at": j.updated_at,
        "started_at": j.started_at,
        "finished_at": j.finished_at,
        "rollouts": {
            "n_total": j.n_total,
            "n_queued": j.n_queued,
            "n_running": j.n_running,
            "n_paused": j.n_paused,
            "n_cancelling": j.n_cancelling,
            "n_cancelled": j.n_cancelled,
            "n_finished": j.n_finished,
        },
        "n_retries": 0,
        "n_errors": 0,
        "agent_names": [],
        "model_names": [],
        "model_providers": [],
        "reasoning_efforts": [],
        "sources": [],
        "rewards": {},
        "usage": {
            "n_input_tokens": {"sum": null, "count": 0},
            "n_cached_input_tokens": {"sum": null, "count": 0},
            "n_output_tokens": {"sum": null, "count": 0},
            "cost_usd": {"sum": null, "count": 0},
        }
    })
}

fn job_detail_json(j: &JobRow) -> Value {
    let mut v = job_summary_json(j);
    let mut cfg = j.config.clone();
    if cfg.get("job_name").is_none_or(|x| x.is_null()) {
        cfg["job_name"] = json!(j.name);
    }
    v["lock_uri"] = json!(j.lock_uri);
    v["config"] = cfg;
    v["session_id"] = json!(j.session_id);
    v
}

fn rollout_summary_json(r: &RolloutRow) -> Value {
    json!({
        "id": r.id,
        "job_id": r.job_id,
        "name": r.name,
        "state": r.state,
        "retry_ids": [r.id],
        "retry_index": r.retry_index,
        "is_latest_attempt": true,
        "task": {
            "name": r.task_name,
            "digest": r.task_digest,
            "source": r.task_source,
        },
        "agent": {
            "name": r.agent_name,
            "version": r.agent_version,
        },
        "model": {
            "name": r.model_name,
            "provider": r.model_provider,
            "reasoning_effort": null,
        },
        "environment_type": r.environment_type,
        "phase": r.phase,
        "error_type": r.error_type,
        "storage_error_type": null,
        "rewards": null,
        "usage": {
            "n_input_tokens": null,
            "n_cached_input_tokens": null,
            "n_output_tokens": null,
            "cost_usd": null,
        },
        "created_at": r.created_at,
        "updated_at": r.updated_at,
        "started_at": r.started_at,
        "finished_at": r.finished_at,
    })
}

pub fn build_router(data_dir: &Path, api_key: Option<String>) -> anyhow::Result<Router> {
    harbor_orchestrator::raise_nofile_limit();
    let store = ServerStore::open(data_dir)?;
    let agent_names = list_agents();
    let sandbox_names = list_environments();
    let mut agent_options_map = HashMap::with_capacity(agent_names.len());
    for name in &agent_names {
        if let Some(schema) = agent_options_schema(name) {
            agent_options_map.insert(
                name.clone(),
                bytes::Bytes::from(serde_json::to_vec(&schema)?),
            );
        }
    }
    let mut sandbox_options_map = HashMap::with_capacity(sandbox_names.len());
    for name in &sandbox_names {
        if let Some(schema) = environment_options_schema(name) {
            sandbox_options_map.insert(
                name.clone(),
                bytes::Bytes::from(serde_json::to_vec(&schema)?),
            );
        }
    }
    let state = AppState {
        store,
        api_key,
        agents_bytes: Arc::new(bytes::Bytes::from(serde_json::to_vec(
            &json!({ "agents": agent_names }),
        )?)),
        sandboxes_bytes: Arc::new(bytes::Bytes::from(serde_json::to_vec(
            &json!({ "sandboxes": sandbox_names }),
        )?)),
        agent_options_bytes: Arc::new(agent_options_map),
        sandbox_options_bytes: Arc::new(sandbox_options_map),
    };

    Ok(Router::new()
        .route("/health", get(health))
        .route("/agents", get(get_agents))
        .route("/agents/{name}/options", get(get_agent_options))
        .route("/sandboxes", get(get_sandboxes))
        .route("/sandboxes/{name}/options", get(get_sandbox_options))
        .route("/jobs/submit", post(submit_job))
        .route("/jobs/filters", get(empty_filters))
        .route("/jobs", get(list_jobs_handler))
        .route("/jobs/{job_id}", get(get_job_handler))
        .route("/jobs/{job_id}/pause", post(pause_job))
        .route("/jobs/{job_id}/resume", post(resume_job))
        .route("/jobs/{job_id}/cancel", post(cancel_job))
        .route("/rollouts/filters", get(empty_filters))
        .route("/rollouts", get(list_rollouts_handler))
        .route("/rollouts/{rollout_id}", get(get_rollout_handler))
        .route("/rollouts/{rollout_id}/pause", post(pause_rollout))
        .route("/rollouts/{rollout_id}/resume", post(resume_rollout))
        .route("/rollouts/{rollout_id}/cancel", post(cancel_rollout))
        .route("/rollouts/{rollout_id}/retry", post(retry_rollout))
        .route("/query", post(query_handler))
        .route("/query/schema", get(query_schema))
        .route("/mcp", post(mcp_handler))
        .with_state(state))
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "engine": "harbor-rs", "api_version": HARBOR_API_VERSION }))
}

async fn get_agents(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    (
        StatusCode::OK,
        [("content-type", "application/json")],
        (*st.agents_bytes).clone(),
    )
        .into_response()
}

async fn get_agent_options(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    match st.agent_options_bytes.get(&name) {
        Some(raw) => (
            StatusCode::OK,
            [("content-type", "application/json")],
            raw.clone(),
        )
            .into_response(),
        None => problem(
            StatusCode::NOT_FOUND,
            "NotFound",
            format!("Unknown built-in agent: {name}"),
        ),
    }
}

async fn get_sandboxes(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    (
        StatusCode::OK,
        [("content-type", "application/json")],
        (*st.sandboxes_bytes).clone(),
    )
        .into_response()
}

async fn get_sandbox_options(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    match st.sandbox_options_bytes.get(&name) {
        Some(raw) => (
            StatusCode::OK,
            [("content-type", "application/json")],
            raw.clone(),
        )
            .into_response(),
        None => problem(
            StatusCode::NOT_FOUND,
            "NotFound",
            format!("Unknown built-in sandbox: {name}"),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct SubmitBody {
    config: JobConfig,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    session_id: Option<String>,
}

async fn submit_job(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SubmitBody>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    let agents_len = body.config.agents.len().max(1);
    let n_trials = body.config.tasks.len() * agents_len * body.config.n_attempts.max(1);
    if body.dry_run {
        return Json(json!({ "n_trials": n_trials })).into_response();
    }
    let idem_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let job_id = Uuid::new_v4();
    let name = body
        .config
        .job_name
        .clone()
        .unwrap_or_else(|| chrono::Utc::now().format("%Y-%m-%d__%H-%M-%S").to_string());
    match st
        .store
        .insert_job(job_id, name, &body.config, body.session_id, idem_key)
        .await
    {
        Ok(resp) => (StatusCode::ACCEPTED, Json(resp)).into_response(),
        Err(e) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServerError",
            e.to_string(),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct ListParams {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    job_ids: Option<String>,
}

async fn list_jobs_handler(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(p): Query<ListParams>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    let limit = p.limit.unwrap_or(50).min(100);
    match st.store.list_jobs(limit) {
        Ok(jobs) => {
            let total = jobs.len();
            let items: Vec<Value> = jobs.iter().map(job_summary_json).collect();
            Json(json!({
                "items": items,
                "total": total,
                "next_cursor": null,
            }))
            .into_response()
        }
        Err(e) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServerError",
            e.to_string(),
        ),
    }
}

async fn get_job_handler(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<Uuid>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    match st.store.get_job(job_id) {
        Ok(Some(j)) => Json(json!({ "job": job_detail_json(&j) })).into_response(),
        Ok(None) => problem(StatusCode::NOT_FOUND, "NotFound", "Job not found."),
        Err(e) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServerError",
            e.to_string(),
        ),
    }
}

async fn pause_job(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<Uuid>,
) -> Response {
    update_job_state(st, headers, job_id, "paused", None).await
}

async fn resume_job(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<Uuid>,
) -> Response {
    update_job_state(st, headers, job_id, "queued", None).await
}

async fn cancel_job(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(job_id): AxumPath<Uuid>,
) -> Response {
    update_job_state(st, headers, job_id, "cancelled", Some("soft".to_string())).await
}

async fn update_job_state(
    st: AppState,
    headers: HeaderMap,
    job_id: Uuid,
    state: &str,
    cancel_mode: Option<String>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    match st.store.set_job_state(job_id, state, cancel_mode).await {
        Ok(true) => match st.store.get_job(job_id) {
            Ok(Some(j)) => Json(json!({ "job": job_detail_json(&j) })).into_response(),
            _ => problem(StatusCode::NOT_FOUND, "NotFound", "Job not found."),
        },
        Ok(false) => problem(StatusCode::NOT_FOUND, "NotFound", "Job not found."),
        Err(e) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServerError",
            e.to_string(),
        ),
    }
}

async fn list_rollouts_handler(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(p): Query<ListParams>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    let jid = p
        .job_ids
        .and_then(|s| Uuid::parse_str(s.split(',').next().unwrap_or("")).ok());
    let limit = p.limit.unwrap_or(50).min(100);
    match st.store.list_rollouts(jid, limit) {
        Ok(rows) => {
            let total = rows.len();
            let items: Vec<Value> = rows.iter().map(rollout_summary_json).collect();
            Json(json!({ "items": items, "total": total, "next_cursor": null })).into_response()
        }
        Err(e) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServerError",
            e.to_string(),
        ),
    }
}

async fn get_rollout_handler(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(rollout_id): AxumPath<Uuid>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    match st.store.get_rollout(rollout_id) {
        Ok(Some(r)) => Json(json!({ "rollout": rollout_summary_json(&r) })).into_response(),
        Ok(None) => problem(StatusCode::NOT_FOUND, "NotFound", "Rollout not found."),
        Err(e) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServerError",
            e.to_string(),
        ),
    }
}

async fn pause_rollout(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> Response {
    update_rollout_state(st, headers, id, "paused").await
}

async fn resume_rollout(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> Response {
    update_rollout_state(st, headers, id, "queued").await
}

async fn cancel_rollout(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> Response {
    update_rollout_state(st, headers, id, "cancelled").await
}

async fn update_rollout_state(st: AppState, headers: HeaderMap, id: Uuid, state: &str) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    match st.store.set_rollout_state(id, state).await {
        Ok(true) => match st.store.get_rollout(id) {
            Ok(Some(r)) => Json(json!({ "rollout": rollout_summary_json(&r) })).into_response(),
            _ => problem(StatusCode::NOT_FOUND, "NotFound", "Rollout not found."),
        },
        Ok(false) => problem(StatusCode::NOT_FOUND, "NotFound", "Rollout not found."),
        Err(e) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServerError",
            e.to_string(),
        ),
    }
}

async fn retry_rollout(
    State(st): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    match st.store.retry_rollout(id).await {
        Ok(Some(new_id)) => Json(json!({ "rollout_id": new_id })).into_response(),
        Ok(None) => problem(StatusCode::NOT_FOUND, "NotFound", "Rollout not found."),
        Err(e) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalServerError",
            e.to_string(),
        ),
    }
}

async fn empty_filters(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    Json(json!({ "values": [] })).into_response()
}

#[derive(Debug, Deserialize)]
struct QueryReq {
    statements: Vec<Value>,
}

async fn query_handler(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<QueryReq>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    let mut results = Vec::new();
    for stmt in body.statements {
        let sql = stmt
            .as_str()
            .or_else(|| stmt.get("sql").and_then(|v| v.as_str()))
            .unwrap_or("");
        let trimmed = sql.trim_start().to_ascii_uppercase();
        if !trimmed.starts_with("SELECT") && !trimmed.starts_with("WITH") {
            results.push(json!({ "error_v2": { "message": "Only read-only SELECT statements are permitted." } }));
            continue;
        }
        let store = st.store.clone();
        let sql_owned = sql.to_string();
        let qres = tokio::task::spawn_blocking(move || store.query_readonly(&sql_owned)).await;
        match qres {
            Ok(Ok((columns, rows))) => results.push(json!({ "columns": columns, "rows": rows })),
            Ok(Err(e)) => results.push(json!({ "error_v2": { "message": e.to_string() } })),
            Err(e) => results.push(json!({ "error_v2": { "message": e.to_string() } })),
        }
    }
    Json(json!({ "results": results })).into_response()
}

async fn query_schema(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    Json(json!({
        "views": [
            { "name": "job", "columns": [] },
            { "name": "rollout", "columns": [] },
            { "name": "rollout_reward", "columns": [] },
        ]
    }))
    .into_response()
}

async fn mcp_handler(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> Response {
    if let Err(r) = check_auth_and_version(&st, &headers) {
        return r;
    }
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let result = match method {
        "tools/list" => json!({
            "tools": [
                { "name": "list_agents", "description": "List built-in agents" },
                { "name": "get_agent_options", "description": "Get JSON Schema for agent options" },
                { "name": "list_sandboxes", "description": "List built-in sandboxes" },
                { "name": "get_sandbox_options", "description": "Get JSON Schema for sandbox options" },
            ]
        }),
        "tools/call" => {
            let name = req["params"]["name"].as_str().unwrap_or("");
            let args = &req["params"]["arguments"];
            let payload = match name {
                "list_agents" => json!({ "agents": list_agents() }),
                "list_sandboxes" => json!({ "sandboxes": list_environments() }),
                "get_agent_options" => agent_options_schema(args["name"].as_str().unwrap_or(""))
                    .unwrap_or(json!({"error": "not found"})),
                "get_sandbox_options" => {
                    environment_options_schema(args["name"].as_str().unwrap_or(""))
                        .unwrap_or(json!({"error": "not found"}))
                }
                _ => json!({"error": "unknown tool"}),
            };
            json!({ "content": [{ "type": "text", "text": serde_json::to_string(&payload).unwrap_or_default() }] })
        }
        _ => json!({}),
    };
    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

pub async fn serve(
    host: &str,
    port: u16,
    data_dir: &Path,
    api_key: Option<String>,
) -> anyhow::Result<()> {
    let app = build_router(data_dir, api_key)?;
    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("harbor-rs server listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}
