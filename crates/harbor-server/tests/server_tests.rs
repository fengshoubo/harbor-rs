use axum::body::Body;
use axum::http::{Request, StatusCode};
use harbor_core::HARBOR_API_VERSION;
use harbor_server::build_router;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn test_server_full_contract() {
    let tmp = tempfile::tempdir().unwrap();
    let app = build_router(tmp.path(), Some("secret-1".into())).unwrap();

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
            Request::builder()
                .method("POST")
                .uri("/jobs/submit")
                .header("authorization", "Bearer secret-1")
                .header("harbor-api-version", HARBOR_API_VERSION)
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["n_trials"], 1);

    // Real submit with Idempotency-Key
    let sub_payload = json!({
        "config": {
            "tasks": [{"path": "/tmp/t1"}],
            "agents": [{"name": "nop"}],
            "environment": {"type": "docker"}
        }
    });
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/jobs/submit")
                .header("authorization", "Bearer secret-1")
                .header("harbor-api-version", HARBOR_API_VERSION)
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
            Request::builder()
                .method("POST")
                .uri("/jobs/submit")
                .header("authorization", "Bearer secret-1")
                .header("harbor-api-version", HARBOR_API_VERSION)
                .header("idempotency-key", "ik-1")
                .header("content-type", "application/json")
                .body(Body::from(sub_payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(body_json(r2).await["job_id"].as_str().unwrap(), jid);

    // Read-only query rejects DROP
    let rq = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/query")
                .header("authorization", "Bearer secret-1")
                .header("harbor-api-version", HARBOR_API_VERSION)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"statements": ["SELECT id FROM job", "DROP TABLE internal_job"]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let qv = body_json(rq).await;
    assert_eq!(qv["results"][0]["rows"].as_array().unwrap().len(), 1);
    assert!(qv["results"][1]["error_v2"].is_object());

    // MCP tools/list
    let rm = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("authorization", "Bearer secret-1")
                .header("harbor-api-version", HARBOR_API_VERSION)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rm.status(), StatusCode::OK);
    assert!(
        body_json(rm).await["result"]["tools"]
            .as_array()
            .unwrap()
            .len()
            >= 4
    );
}
