use serde_json::Value;
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::Duration;

fn harbor_bin() -> &'static str {
    env!("CARGO_BIN_EXE_harbor")
}

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

#[test]
fn test_cli_core_subcommands() {
    // --version
    let v = Command::new(harbor_bin())
        .arg("--version")
        .output()
        .unwrap();
    assert!(v.status.success());
    assert!(String::from_utf8_lossy(&v.stdout).contains("0.31.0"));

    // agent list / schema & environment list / schema
    let al = Command::new(harbor_bin())
        .args(["agent", "list"])
        .output()
        .unwrap();
    assert!(al.status.success());
    assert!(String::from_utf8_lossy(&al.stdout).contains("terminus-2"));

    let as_ok = Command::new(harbor_bin())
        .args(["agent", "schema", "terminus-2"])
        .output()
        .unwrap();
    assert!(as_ok.status.success());

    let el = Command::new(harbor_bin())
        .args(["environment", "list"])
        .output()
        .unwrap();
    assert!(el.status.success());
    assert!(String::from_utf8_lossy(&el.stdout).contains("docker"));

    let es = Command::new(harbor_bin())
        .args(["environment", "schema", "docker"])
        .output()
        .unwrap();
    assert!(es.status.success());

    // init + lint (json + text) + run (mock env) + job list
    let tmp = tempfile::tempdir().unwrap();
    let init = Command::new(harbor_bin())
        .args(["init", "demo", "--dir", tmp.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(init.status.success());
    let task_dir = tmp.path().join("demo");
    assert!(task_dir.join("task.toml").exists());

    let lint_json = Command::new(harbor_bin())
        .args(["lint", task_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(lint_json.status.success() || !lint_json.stdout.is_empty());
    let _: Value = serde_json::from_slice(&lint_json.stdout).unwrap();

    let jobs_dir = tmp.path().join("jobs");
    let run = Command::new(harbor_bin())
        .args([
            "run",
            "--path",
            task_dir.to_str().unwrap(),
            "--agent",
            "oracle",
            "--env",
            "mock",
            "--mock-delay-ms",
            "0",
            "--jobs-dir",
            jobs_dir.to_str().unwrap(),
            "--job-name",
            "j1",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let jr: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(jr["n_total_trials"], 1);
    assert_eq!(jr["stats"]["n_errors"], 0);

    let jl = Command::new(harbor_bin())
        .args(["job", "list", "--jobs-dir", jobs_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(jl.status.success());
    assert!(String::from_utf8_lossy(&jl.stdout).contains("j1"));

    // view guard & serve guard
    let view_bad = Command::new(harbor_bin())
        .args(["view", "--host", "0.0.0.0"])
        .output()
        .unwrap();
    assert!(!view_bad.status.success());

    let serve_bad = Command::new(harbor_bin())
        .args(["serve", "--host", "0.0.0.0"])
        .env_remove("HARBOR_API_KEY")
        .output()
        .unwrap();
    assert!(!serve_bad.status.success());

    // bench-orchestrator smoke
    let bo = Command::new(harbor_bin())
        .args([
            "bench-orchestrator",
            "--n-concurrent",
            "10",
            "--total-trials",
            "20",
            "--delay-ms",
            "1",
        ])
        .output()
        .unwrap();
    assert!(bo.status.success());

    // view loopback, job start, lint text output, quiet run, placeholder subcommands
    let view_ok = Command::new(harbor_bin())
        .args(["view", jobs_dir.to_str().unwrap(), "--host", "127.0.0.1"])
        .output()
        .unwrap();
    assert!(view_ok.status.success());

    let lint_txt = Command::new(harbor_bin())
        .args(["lint", task_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(lint_txt.status.success() || !lint_txt.stdout.is_empty());

    let job_start = Command::new(harbor_bin())
        .args([
            "job",
            "start",
            "--path",
            task_dir.to_str().unwrap(),
            "--agent",
            "nop",
            "--env",
            "mock",
            "--mock-delay-ms",
            "0",
            "--jobs-dir",
            jobs_dir.to_str().unwrap(),
            "--job-name",
            "j2",
            "--quiet",
        ])
        .output()
        .unwrap();
    assert!(job_start.status.success());

    let run_bad_env = Command::new(harbor_bin())
        .args([
            "run",
            "--path",
            task_dir.to_str().unwrap(),
            "--env",
            "modal",
        ])
        .output()
        .unwrap();
    assert!(!run_bad_env.status.success());

    let run_no_path = Command::new(harbor_bin()).args(["run"]).output().unwrap();
    assert!(!run_no_path.status.success());

    let bad_agent_schema = Command::new(harbor_bin())
        .args(["agent", "schema", "no-such-agent"])
        .output()
        .unwrap();
    assert!(!bad_agent_schema.status.success());

    let bad_env_schema = Command::new(harbor_bin())
        .args(["environment", "schema", "no-such-env"])
        .output()
        .unwrap();
    assert!(!bad_env_schema.status.success());

    for sub in ["trial", "task", "dataset", "version", "cache"] {
        let _ = Command::new(harbor_bin()).arg(sub).output().unwrap();
    }
}

#[tokio::test]
async fn test_cli_mock_llm_and_terminus2_e2e() {
    let port = free_port();
    let mut mock_child = Command::new(harbor_bin())
        .args([
            "mock-llm",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--turns",
            "3",
            "--latency-ms",
            "0",
            "--payload-bytes",
            "256",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..50 {
        if client.get(format!("{base}/health")).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Invalid JSON -> 400
    let bad = client
        .post(format!("{base}/v1/chat/completions"))
        .header("content-type", "application/json")
        .body("not-json")
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status().as_u16(), 400);

    // Run terminus-2 with --llm-http2 against mock-llm
    let tmp = tempfile::tempdir().unwrap();
    Command::new(harbor_bin())
        .args(["init", "t_llm", "--dir", tmp.path().to_str().unwrap()])
        .output()
        .unwrap();
    let run = Command::new(harbor_bin())
        .args([
            "run",
            "--path",
            tmp.path().join("t_llm").to_str().unwrap(),
            "--agent",
            "terminus-2",
            "--model",
            "mock/terminus-2",
            "--env",
            "mock",
            "--api-base",
            &format!("{base}/v1"),
            "--max-episodes",
            "5",
            "--mock-delay-ms",
            "0",
            "--llm-http2",
            "--jobs-dir",
            tmp.path().join("jobs").to_str().unwrap(),
            "--job-name",
            "j_llm",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let jr: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(jr["stats"]["n_errors"], 0);

    let stats: Value = client
        .get(format!("{base}/stats"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats["total_requests"], 3);

    let reset: Value = client
        .post(format!("{base}/stats/reset"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reset["reset"], true);

    let _ = mock_child.kill();
    let _ = mock_child.wait();
}
