use axum::body::Body;
use axum::http::{Request, StatusCode};
use harbor_core::HARBOR_API_VERSION;
use harbor_server::build_router;
use harbor_server::store::ServerStore;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn authed(builder: axum::http::request::Builder) -> axum::http::request::Builder {
    builder
        .header("authorization", "Bearer secret-1")
        .header("harbor-api-version", HARBOR_API_VERSION)
}

#[tokio::test]
async fn test_server_all_routes_and_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let app = build_router(tmp.path(), Some("secret-1".into())).unwrap();

    // /health
    let rh = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rh.status(), StatusCode::OK);
    assert_eq!(body_json(rh).await["status"], "ok");

    // Missing auth -> 401 RFC 9457
    let r = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/agents")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(r).await["_tag"], "Unauthorized");

    // Wrong API version -> 400 RFC 9457
    let r = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/agents")
                .header("authorization", "Bearer secret-1")
                .header("harbor-api-version", "2000-01-01")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(r).await["_tag"], "BadRequest");

    // /agents, /agents/{name}/options (200 & 404), /sandboxes, /sandboxes/{name}/options (200 & 404)
    for (uri, expected) in [
        ("/agents", StatusCode::OK),
        ("/agents/terminus-2/options", StatusCode::OK),
        ("/agents/no-such-agent/options", StatusCode::NOT_FOUND),
        ("/sandboxes", StatusCode::OK),
        ("/sandboxes/docker/options", StatusCode::OK),
        ("/sandboxes/no-such-sbx/options", StatusCode::NOT_FOUND),
        ("/jobs/filters", StatusCode::OK),
        ("/rollouts/filters", StatusCode::OK),
        ("/query/schema", StatusCode::OK),
    ] {
        let rr = app
            .clone()
            .oneshot(
                authed(Request::builder().uri(uri))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rr.status(), expected, "route {uri}");
    }

    // Submit dry_run
    let payload = json!({
        "config": {
            "tasks": [{"path": "/tmp/t1"}],
            "agents": [{"name": "nop"}],
            "environment": {"type": "docker"}
        },
        "dry_run": true
    });
    let r = app
        .clone()
        .oneshot(
            authed(Request::builder().method("POST").uri("/jobs/submit"))
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["n_trials"], 1);

    // Real submit with Idempotency-Key (2 tasks)
    let sub_payload = json!({
        "config": {
            "tasks": [{"path": "/tmp/t1"}, {"path": "/tmp/t2"}],
            "agents": [{"name": "nop"}],
            "environment": {"type": "docker"}
        }
    });
    let r1 = app
        .clone()
        .oneshot(
            authed(Request::builder().method("POST").uri("/jobs/submit"))
                .header("idempotency-key", "ik-1")
                .header("content-type", "application/json")
                .body(Body::from(sub_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::ACCEPTED);
    let jid = body_json(r1).await["job_id"].as_str().unwrap().to_string();

    let r2 = app
        .clone()
        .oneshot(
            authed(Request::builder().method("POST").uri("/jobs/submit"))
                .header("idempotency-key", "ik-1")
                .header("content-type", "application/json")
                .body(Body::from(sub_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(body_json(r2).await["job_id"].as_str().unwrap(), jid);

    // List jobs & get job (200 & 404)
    let lj = body_json(
        app.clone()
            .oneshot(
                authed(Request::builder().uri("/jobs"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(lj["total"], 1);
    let gj = app
        .clone()
        .oneshot(
            authed(Request::builder().uri(format!("/jobs/{jid}")))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(gj.status(), StatusCode::OK);
    let missing_id = Uuid::new_v4();
    let gj_404 = app
        .clone()
        .oneshot(
            authed(Request::builder().uri(format!("/jobs/{missing_id}")))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(gj_404.status(), StatusCode::NOT_FOUND);

    // Job pause / resume / cancel (+ 404)
    for (act, expected_state) in [
        ("pause", "paused"),
        ("resume", "queued"),
        ("cancel", "cancelled"),
    ] {
        let rr = app
            .clone()
            .oneshot(
                authed(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/jobs/{jid}/{act}")),
                )
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rr.status(), StatusCode::OK);
        assert_eq!(body_json(rr).await["job"]["state"], expected_state);

        let r404 = app
            .clone()
            .oneshot(
                authed(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/jobs/{missing_id}/{act}")),
                )
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r404.status(), StatusCode::NOT_FOUND);
    }

    // List rollouts (unfiltered & filtered by job_ids), get, pause, resume, cancel, retry (+ 404)
    let lr = body_json(
        app.clone()
            .oneshot(
                authed(Request::builder().uri(format!("/rollouts?job_ids={jid}&limit=10")))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(lr["total"], 2);
    let rid = lr["items"][0]["id"].as_str().unwrap().to_string();

    let gr = app
        .clone()
        .oneshot(
            authed(Request::builder().uri(format!("/rollouts/{rid}")))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(gr.status(), StatusCode::OK);
    let gr_404 = app
        .clone()
        .oneshot(
            authed(Request::builder().uri(format!("/rollouts/{missing_id}")))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(gr_404.status(), StatusCode::NOT_FOUND);

    for (act, expected_state) in [
        ("pause", "paused"),
        ("resume", "queued"),
        ("cancel", "cancelled"),
    ] {
        let rr = app
            .clone()
            .oneshot(
                authed(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/rollouts/{rid}/{act}")),
                )
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rr.status(), StatusCode::OK);
        assert_eq!(body_json(rr).await["rollout"]["state"], expected_state);
    }
    let retry_r = app
        .clone()
        .oneshot(
            authed(
                Request::builder()
                    .method("POST")
                    .uri(format!("/rollouts/{rid}/retry")),
            )
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(retry_r.status(), StatusCode::OK);
    assert!(body_json(retry_r).await["rollout_id"].is_string());
    let retry_404 = app
        .clone()
        .oneshot(
            authed(
                Request::builder()
                    .method("POST")
                    .uri(format!("/rollouts/{missing_id}/retry")),
            )
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(retry_404.status(), StatusCode::NOT_FOUND);

    // Read-only /query: SELECT, WITH, DROP rejected, invalid SQL error
    let rq = app
        .clone()
        .oneshot(
            authed(Request::builder().method("POST").uri("/query"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "statements": [
                            "SELECT id FROM job",
                            {"sql": "WITH x AS (SELECT 1 AS n) SELECT n FROM x"},
                            "DROP TABLE internal_job",
                            "SELECT * FROM nonexistent_table"
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let qv = body_json(rq).await;
    assert_eq!(qv["results"][0]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(qv["results"][1]["rows"][0][0], 1);
    assert!(qv["results"][2]["error_v2"].is_object());
    assert!(qv["results"][3]["error_v2"].is_object());

    // MCP tools/list, all tools/call variants, unknown tool, unknown method
    for req_body in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "list_agents", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_sandboxes", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "get_agent_options", "arguments": {"name": "terminus-2"}}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "get_sandbox_options", "arguments": {"name": "docker"}}}),
        json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "unknown", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 7, "method": "ping"}),
    ] {
        let rm = app
            .clone()
            .oneshot(
                authed(Request::builder().method("POST").uri("/mcp"))
                    .header("content-type", "application/json")
                    .body(Body::from(req_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rm.status(), StatusCode::OK);
    }

    // Reopen existing store
    let reopened = ServerStore::open(tmp.path()).unwrap();
    assert!(reopened.db_path().exists());
    assert_eq!(reopened.list_jobs(10).unwrap().len(), 1);
}
