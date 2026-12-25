use harbor_core::{NetworkMode, NetworkPolicy, TaskEnvironmentConfig};
use harbor_runtime::docker_client::demux_docker_stream;
use harbor_runtime::{
    environment_options_schema, list_environments, DirectDockerEnvironment, DockerClient,
    MockEnvironment, SandboxEnvironment,
};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;

#[test]
fn test_registry_and_schemas() {
    let envs = list_environments();
    assert!(envs.len() >= 41);
    assert!(envs.contains(&"docker".to_string()));
    assert!(envs.contains(&"podman".to_string()));
    for name in ["docker", "podman", "modal", "daytona", "e2b"] {
        assert!(environment_options_schema(name).is_some());
    }
    assert!(environment_options_schema("does-not-exist").is_none());
}

#[tokio::test]
async fn test_mock_environment_full_trait() {
    let m = MockEnvironment {
        start_delay: Duration::from_millis(1),
        exec_delay: Duration::from_millis(1),
        stop_delay: Duration::from_millis(1),
        reward_value: "1".to_string(),
    };
    assert_eq!(m.env_type(), "mock");
    let caps = m.capabilities();
    assert!(caps.disable_internet && caps.network_allowlist && caps.dynamic_network_policy);
    m.start(false).await.unwrap();
    let res = m.exec("echo hi", None, None, None).await.unwrap();
    assert_eq!(res.return_code, 0);
    assert_eq!(res.stdout, "ok\n");
    let tmp = tempfile::tempdir().unwrap();
    m.upload_file(Path::new("/dev/null"), "/x").await.unwrap();
    m.upload_dir(tmp.path(), "/d").await.unwrap();
    let dl_file = tmp.path().join("sub/r.txt");
    m.download_file("/logs/r.txt", &dl_file).await.unwrap();
    assert_eq!(std::fs::read_to_string(&dl_file).unwrap().trim(), "1");
    let dl_dir = tmp.path().join("out");
    m.download_dir("/logs", &dl_dir).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dl_dir.join("reward.txt"))
            .unwrap()
            .trim(),
        "1"
    );
    m.stop(true).await.unwrap();
}

fn make_sample_tar() -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut b = tar::Builder::new(&mut buf);
        let mut h = tar::Header::new_gnu();
        h.set_size(2);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, "reward.txt", &b"1\n"[..]).unwrap();
        b.finish().unwrap();
    }
    buf
}

fn make_demuxed(stdout: &[u8], stderr: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if !stdout.is_empty() {
        out.push(1);
        out.extend_from_slice(&[0, 0, 0]);
        out.extend_from_slice(&(stdout.len() as u32).to_be_bytes());
        out.extend_from_slice(stdout);
    }
    if !stderr.is_empty() {
        out.push(2);
        out.extend_from_slice(&[0, 0, 0]);
        out.extend_from_slice(&(stderr.len() as u32).to_be_bytes());
        out.extend_from_slice(stderr);
    }
    out
}

async fn spawn_mock_docker_socket(sock_path: std::path::PathBuf) -> tokio::task::JoinHandle<()> {
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path).unwrap();
    let sample_tar = make_sample_tar();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let tar_bytes = sample_tar.clone();
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(8192);
                let mut tmp = [0u8; 4096];
                loop {
                    buf.clear();
                    let header_end = loop {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let hdr = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let first = hdr.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");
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
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let (status, ct, body): (u16, &str, Vec<u8>) = if path == "/_ping" {
                        (200, "text/plain", b"OK".to_vec())
                    } else if method == "GET" && path == "/networks/existing" {
                        (200, "application/json", b"{}".to_vec())
                    } else if method == "GET" && path.starts_with("/networks/") {
                        (404, "application/json", b"{}".to_vec())
                    } else if method == "POST" && path == "/networks/create" {
                        (201, "application/json", b"{\"Id\":\"net1\"}".to_vec())
                    } else if method == "POST" && path.starts_with("/containers/create") {
                        (201, "application/json", b"{\"Id\":\"cid123\"}".to_vec())
                    } else if method == "POST"
                        && path.ends_with("/start")
                        && !path.contains("/exec/")
                    {
                        (204, "text/plain", Vec::new())
                    } else if method == "POST" && path.ends_with("/exec") {
                        (201, "application/json", b"{\"Id\":\"ex1\"}".to_vec())
                    } else if method == "POST" && path == "/exec/ex1/start" {
                        let dm = make_demuxed(b"hello\n", b"warn\n");
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n{:x}\r\n",
                            dm.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.write_all(&dm).await;
                        let _ = stream.write_all(b"\r\n0\r\n\r\n").await;
                        continue;
                    } else if method == "GET" && path == "/exec/ex1/json" {
                        (200, "application/json", b"{\"ExitCode\":0}".to_vec())
                    } else if method == "PUT" && path.contains("/archive") {
                        (200, "text/plain", Vec::new())
                    } else if method == "GET" && path.contains("/archive") {
                        (200, "application/x-tar", tar_bytes.clone())
                    } else if method == "DELETE" && path.starts_with("/containers/") {
                        (204, "text/plain", Vec::new())
                    } else if method == "POST" && path == "/err_test" {
                        (500, "text/plain", b"boom".to_vec())
                    } else {
                        (404, "text/plain", b"not found".to_vec())
                    };
                    let head = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        body.len()
                    );
                    if stream.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    if !body.is_empty() && stream.write_all(&body).await.is_err() {
                        return;
                    }
                }
            });
        }
    })
}

#[tokio::test]
async fn test_docker_client_and_env_against_mock_unix_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("docker.sock");
    let handle = spawn_mock_docker_socket(sock.clone()).await;

    let client = DockerClient::new(&sock);
    assert_eq!(client.socket_path(), sock.as_path());
    assert!(DockerClient::detect_socket().is_ok());

    client.ping().await.unwrap();
    client.ensure_shared_network("existing").await.unwrap();
    client.ensure_shared_network("harbor-shared").await.unwrap();

    // DirectDockerEnvironment full lifecycle
    let task_env = TaskEnvironmentConfig {
        docker_image: Some("debian:trixie".into()),
        network_mode: Some(NetworkMode::Public),
        ..Default::default()
    };
    let env = DirectDockerEnvironment::new(client.clone(), task_env, "s1".into(), HashMap::new())
        .with_shared_network("harbor-shared");
    assert_eq!(env.env_type(), "docker");
    assert!(!env.capabilities().docker_compose);
    assert!(env.exec("echo nope", None, None, None).await.is_err());

    env.start(false).await.unwrap();
    let ex = env
        .exec("echo hello", Some("/app"), None, Some(5.0))
        .await
        .unwrap();
    assert_eq!(ex.return_code, 0);
    assert_eq!(ex.stdout, "hello\n");
    assert_eq!(ex.stderr, "warn\n");

    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src_file = src_dir.join("a.sh");
    std::fs::write(&src_file, "#!/bin/sh\necho ok\n").unwrap();
    env.upload_file(&src_file, "/app/sub/a.sh").await.unwrap();
    env.upload_dir(&src_dir, "/tests").await.unwrap();

    let dl_file = tmp.path().join("dl/reward.txt");
    env.download_file("/logs/verifier/reward.txt", &dl_file)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&dl_file).unwrap().trim(), "1");
    let dl_dir = tmp.path().join("dl_dir");
    env.download_dir("/logs/verifier", &dl_dir).await.unwrap();
    assert!(dl_dir.join("reward.txt").exists());

    env.set_network_policy(&NetworkPolicy {
        network_mode: NetworkMode::NoNetwork,
        allowed_hosts: vec![],
    })
    .await
    .unwrap();
    env.stop(false).await.unwrap();
    env.start(false).await.unwrap();
    env.stop(true).await.unwrap();

    let (o, e) = demux_docker_stream(&make_demuxed(b"out", b"err"));
    assert_eq!(o, "out");
    assert_eq!(e, "err");
    let (raw_o, raw_e) = demux_docker_stream(b"plain");
    assert_eq!(raw_o, "plain");
    assert_eq!(raw_e, "");

    handle.abort();
}

#[tokio::test]
async fn test_bwrap_sandbox_isolation_and_lifecycle() {
    use harbor_runtime::BubblewrapEnvironment;

    let env = BubblewrapEnvironment::new(
        TaskEnvironmentConfig {
            network_mode: Some(NetworkMode::NoNetwork),
            ..Default::default()
        },
        "sess-bw".into(),
    );
    assert_eq!(env.env_type(), "bwrap");
    assert!(env.exec("echo nope", None, None, None).await.is_err());

    env.start(false).await.unwrap();
    let res = env
        .exec("echo ok > /app/hello.txt && echo $$", None, None, Some(5.0))
        .await
        .unwrap();
    assert_eq!(res.return_code, 0);
    assert_eq!(res.stdout.trim(), "2"); // unshared PID namespace

    let tmp = tempfile::tempdir().unwrap();
    let sh = tmp.path().join("run.sh");
    std::fs::write(&sh, "#!/bin/sh\ncat /app/hello.txt\n").unwrap();
    env.upload_file(&sh, "/tests/run.sh").await.unwrap();
    let run_res = env
        .exec("/tests/run.sh", None, None, Some(5.0))
        .await
        .unwrap();
    assert_eq!(run_res.stdout.trim(), "ok");

    // Path traversal rejected
    assert!(env.upload_file(&sh, "../escape.sh").await.is_err());

    // Download file & dir
    let dl = tmp.path().join("hello.txt");
    env.download_file("/app/hello.txt", &dl).await.unwrap();
    assert_eq!(std::fs::read_to_string(&dl).unwrap().trim(), "ok");

    // Timeout enforcement
    assert!(env.exec("sleep 5", None, None, Some(0.15)).await.is_err());

    env.stop(true).await.unwrap();
}
