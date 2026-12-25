//! Native async pooled Docker/Podman Engine API client over Unix socket.
//! Eliminates all `docker compose` / `docker` CLI subprocess forks!

use anyhow::{anyhow, Context, Result};
use bytes::{Bytes, BytesMut};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

#[derive(Debug, Clone)]
pub struct DockerResponse {
    pub status: u16,
    pub body: Bytes,
}

/// Persistent Unix-socket HTTP/1.1 connection pool for Docker/Podman daemons.
#[derive(Clone)]
pub struct DockerClient {
    socket_path: PathBuf,
    pool: Arc<Mutex<Vec<UnixStream>>>,
    max_idle: usize,
}

impl DockerClient {
    pub fn from_env() -> Result<Self> {
        let path = Self::detect_socket()?;
        Ok(Self::new(path))
    }

    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            pool: Arc::new(Mutex::new(Vec::with_capacity(64))),
            max_idle: 128,
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn detect_socket() -> Result<PathBuf> {
        if let Ok(host) = std::env::var("DOCKER_HOST") {
            if let Some(p) = host.strip_prefix("unix://") {
                let pb = PathBuf::from(p);
                if pb.exists() {
                    return Ok(pb);
                }
            }
        }
        let default_docker = PathBuf::from("/var/run/docker.sock");
        if default_docker.exists() {
            return Ok(default_docker);
        }
        if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
            let podman = PathBuf::from(xdg).join("podman/podman.sock");
            if podman.exists() {
                return Ok(podman);
            }
        }
        let root_podman = PathBuf::from("/run/podman/podman.sock");
        if root_podman.exists() {
            return Ok(root_podman);
        }
        Ok(default_docker)
    }

    async fn checkout(&self) -> Result<UnixStream> {
        if let Some(stream) = self.pool.lock().pop() {
            return Ok(stream);
        }
        UnixStream::connect(&self.socket_path)
            .await
            .with_context(|| {
                format!(
                    "failed to connect to docker socket {}",
                    self.socket_path.display()
                )
            })
    }

    fn checkin(&self, stream: UnixStream) {
        let mut pool = self.pool.lock();
        if pool.len() < self.max_idle {
            pool.push(stream);
        }
    }

    /// Issue a raw HTTP/1.1 request over the Unix socket with keep-alive reuse.
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<DockerResponse> {
        let mut attempt = 0;
        loop {
            let mut stream = self.checkout().await?;
            match Self::send_once(&mut stream, method, path, content_type, body).await {
                Ok((resp, keep_alive)) => {
                    if keep_alive {
                        self.checkin(stream);
                    }
                    return Ok(resp);
                }
                Err(e) if attempt == 0 => {
                    // Retry once in case a pooled idle connection was closed by the daemon.
                    attempt += 1;
                    let _ = e;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn send_once(
        stream: &mut UnixStream,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
    ) -> Result<(DockerResponse, bool)> {
        let payload = body.unwrap_or(&[]);
        let mut req =
            format!("{method} {path} HTTP/1.1\r\nHost: docker\r\nConnection: keep-alive\r\n");
        if let Some(ct) = content_type {
            req.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        if !payload.is_empty() || method == "POST" || method == "PUT" {
            req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await?;
        if !payload.is_empty() {
            stream.write_all(payload).await?;
        }
        stream.flush().await?;

        // Read headers in O(n) using scan_offset cursor (no quadratic rescanning)
        let mut buf = BytesMut::with_capacity(4096);
        let mut scan_offset = 0usize;
        let header_end = loop {
            let n = stream.read_buf(&mut buf).await?;
            if n == 0 {
                return Err(anyhow!("docker socket closed before headers"));
            }
            if let Some(rel) = find_double_crlf(&buf[scan_offset..]) {
                break scan_offset + rel;
            }
            scan_offset = buf.len().saturating_sub(3);
        };

        let header_bytes = buf.split_to(header_end + 4);
        let header_str = std::str::from_utf8(&header_bytes[..header_end])?;
        let mut lines = header_str.split("\r\n");
        let status_line = lines
            .next()
            .ok_or_else(|| anyhow!("missing HTTP status line"))?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .ok_or_else(|| anyhow!("invalid status line: {status_line}"))?
            .parse()?;

        let mut content_length: Option<usize> = None;
        let mut chunked = false;
        let mut keep_alive = true;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let k_low = k.trim().to_ascii_lowercase();
                let v_trim = v.trim();
                match k_low.as_str() {
                    "content-length" => content_length = v_trim.parse().ok(),
                    "transfer-encoding" if v_trim.to_ascii_lowercase().contains("chunked") => {
                        chunked = true;
                    }
                    "connection" if v_trim.to_ascii_lowercase().contains("close") => {
                        keep_alive = false;
                    }
                    _ => {}
                }
            }
        }

        let resp_body = if status == 204 || status == 304 || method == "HEAD" {
            Bytes::new()
        } else if chunked {
            read_chunked(stream, buf).await?
        } else if let Some(len) = content_length {
            while buf.len() < len {
                let n = stream.read_buf(&mut buf).await?;
                if n == 0 {
                    break;
                }
            }
            buf.split_to(len.min(buf.len())).freeze()
        } else {
            keep_alive = false;
            stream.read_to_end(&mut Vec::new()).await.ok();
            buf.freeze()
        };

        Ok((
            DockerResponse {
                status,
                body: resp_body,
            },
            keep_alive,
        ))
    }

    pub async fn ping(&self) -> Result<()> {
        let r = self.request("GET", "/_ping", None, None).await?;
        if r.status != 200 {
            return Err(anyhow!("docker ping failed: HTTP {}", r.status));
        }
        Ok(())
    }

    pub async fn ensure_shared_network(&self, name: &str) -> Result<()> {
        let r = self
            .request("GET", &format!("/networks/{name}"), None, None)
            .await?;
        if r.status == 200 {
            return Ok(());
        }
        let body = serde_json::to_vec(&json!({
            "Name": name,
            "CheckDuplicate": true,
            "Driver": "bridge",
            "Labels": { "harbor.managed": "true" },
            "IPAM": {
                "Config": [{
                    "Subnet": "10.200.0.0/16",
                    "Gateway": "10.200.0.1"
                }]
            }
        }))?;
        let cr = self
            .request(
                "POST",
                "/networks/create",
                Some("application/json"),
                Some(&body),
            )
            .await?;
        if cr.status == 201 || cr.status == 200 || cr.status == 409 {
            return Ok(());
        }
        Err(anyhow!(
            "failed to create shared network {name}: HTTP {} {}",
            cr.status,
            String::from_utf8_lossy(&cr.body)
        ))
    }

    pub async fn create_container(
        &self,
        name: Option<&str>,
        image: &str,
        cmd: &[&str],
        network_mode: &str,
        env: &HashMap<String, String>,
        labels: &HashMap<String, String>,
        cpus: Option<f64>,
        memory_mb: Option<u64>,
    ) -> Result<String> {
        let env_list: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let mut host_config = json!({
            "NetworkMode": network_mode,
        });
        if let Some(c) = cpus {
            if c > 0.0 {
                host_config["NanoCpus"] = json!((c * 1_000_000_000.0) as i64);
            }
        }
        if let Some(m) = memory_mb {
            if m > 0 {
                host_config["Memory"] = json!((m as i64) * 1024 * 1024);
            }
        }
        let body = serde_json::to_vec(&json!({
            "Image": image,
            "Cmd": cmd,
            "Env": env_list,
            "Labels": labels,
            "Tty": false,
            "OpenStdin": false,
            "HostConfig": host_config,
        }))?;
        let path = match name {
            Some(n) => format!("/containers/create?name={n}"),
            None => "/containers/create".to_string(),
        };
        let r = self
            .request("POST", &path, Some("application/json"), Some(&body))
            .await?;
        if r.status != 201 && r.status != 200 {
            return Err(anyhow!(
                "container create failed (HTTP {}): {}",
                r.status,
                String::from_utf8_lossy(&r.body)
            ));
        }
        let v: Value = serde_json::from_slice(&r.body)?;
        v.get("Id")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("missing Id in container create response"))
    }

    pub async fn start_container(&self, id: &str) -> Result<()> {
        let r = self
            .request("POST", &format!("/containers/{id}/start"), None, None)
            .await?;
        if r.status == 204 || r.status == 304 || r.status == 200 {
            return Ok(());
        }
        Err(anyhow!(
            "container start failed (HTTP {}): {}",
            r.status,
            String::from_utf8_lossy(&r.body)
        ))
    }

    pub async fn remove_container(&self, id: &str, force: bool) -> Result<()> {
        let q = if force { "?force=1&v=1" } else { "?v=1" };
        let r = self
            .request("DELETE", &format!("/containers/{id}{q}"), None, None)
            .await?;
        if r.status == 204 || r.status == 404 || r.status == 200 {
            return Ok(());
        }
        Err(anyhow!(
            "container remove failed (HTTP {}): {}",
            r.status,
            String::from_utf8_lossy(&r.body)
        ))
    }

    pub async fn exec_command(
        &self,
        id: &str,
        command: &str,
        cwd: Option<&str>,
        env: Option<&HashMap<String, String>>,
    ) -> Result<(String, String, i32)> {
        let env_list: Vec<String> = env
            .map(|m| m.iter().map(|(k, v)| format!("{k}={v}")).collect())
            .unwrap_or_default();
        let mut cfg = json!({
            "AttachStdout": true,
            "AttachStderr": true,
            "Tty": false,
            "Cmd": ["sh", "-c", command],
        });
        if !env_list.is_empty() {
            cfg["Env"] = json!(env_list);
        }
        if let Some(dir) = cwd {
            cfg["WorkingDir"] = json!(dir);
        }
        let body = serde_json::to_vec(&cfg)?;
        let cr = self
            .request(
                "POST",
                &format!("/containers/{id}/exec"),
                Some("application/json"),
                Some(&body),
            )
            .await?;
        if cr.status != 201 {
            return Err(anyhow!(
                "exec create failed (HTTP {}): {}",
                cr.status,
                String::from_utf8_lossy(&cr.body)
            ));
        }
        let exec_id = serde_json::from_slice::<Value>(&cr.body)?
            .get("Id")
            .and_then(|x| x.as_str())
            .ok_or_else(|| anyhow!("missing exec Id"))?
            .to_string();

        let start_body = serde_json::to_vec(&json!({ "Detach": false, "Tty": false }))?;
        let sr = self
            .request(
                "POST",
                &format!("/exec/{exec_id}/start"),
                Some("application/json"),
                Some(&start_body),
            )
            .await?;
        if sr.status != 200 {
            return Err(anyhow!(
                "exec start failed (HTTP {}): {}",
                sr.status,
                String::from_utf8_lossy(&sr.body)
            ));
        }
        let (stdout, stderr) = demux_docker_stream(&sr.body);

        let ir = self
            .request("GET", &format!("/exec/{exec_id}/json"), None, None)
            .await?;
        let exit_code = if ir.status == 200 {
            serde_json::from_slice::<Value>(&ir.body)?
                .get("ExitCode")
                .and_then(|x| x.as_i64())
                .unwrap_or(0) as i32
        } else {
            -1
        };
        Ok((stdout, stderr, exit_code))
    }

    pub async fn put_archive(&self, id: &str, target_dir: &str, tar_bytes: &[u8]) -> Result<()> {
        let encoded = url_encode_path(target_dir);
        let r = self
            .request(
                "PUT",
                &format!("/containers/{id}/archive?path={encoded}"),
                Some("application/x-tar"),
                Some(tar_bytes),
            )
            .await?;
        if r.status == 200 {
            return Ok(());
        }
        Err(anyhow!(
            "put_archive failed (HTTP {}): {}",
            r.status,
            String::from_utf8_lossy(&r.body)
        ))
    }

    pub async fn get_archive(&self, id: &str, source_path: &str) -> Result<Bytes> {
        let encoded = url_encode_path(source_path);
        let r = self
            .request(
                "GET",
                &format!("/containers/{id}/archive?path={encoded}"),
                None,
                None,
            )
            .await?;
        if r.status == 200 {
            return Ok(r.body);
        }
        Err(anyhow!(
            "get_archive failed (HTTP {}): {}",
            r.status,
            String::from_utf8_lossy(&r.body)
        ))
    }
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn read_chunked(stream: &mut UnixStream, mut buf: BytesMut) -> Result<Bytes> {
    let mut out = BytesMut::new();
    loop {
        let mut scan_offset = 0usize;
        let line_end = loop {
            if let Some(rel) = buf[scan_offset..].windows(2).position(|w| w == b"\r\n") {
                break scan_offset + rel;
            }
            scan_offset = buf.len().saturating_sub(1);
            let n = stream.read_buf(&mut buf).await?;
            if n == 0 {
                return Ok(out.freeze());
            }
        };
        let size_line = buf.split_to(line_end + 2);
        let size_str = std::str::from_utf8(&size_line[..line_end])?
            .split(';')
            .next()
            .unwrap_or("0")
            .trim();
        let chunk_len = usize::from_str_radix(size_str, 16)
            .with_context(|| format!("invalid chunk size: {size_str:?}"))?;
        if chunk_len == 0 {
            // Drain trailing CRLF
            while buf.len() < 2 {
                let n = stream.read_buf(&mut buf).await?;
                if n == 0 {
                    break;
                }
            }
            break;
        }
        let needed = chunk_len + 2;
        while buf.len() < needed {
            let n = stream.read_buf(&mut buf).await?;
            if n == 0 {
                return Err(anyhow!("unexpected EOF in chunked body"));
            }
        }
        out.extend_from_slice(&buf.split_to(chunk_len));
        let _ = buf.split_to(2); // CRLF
    }
    Ok(out.freeze())
}

/// Decode Docker Engine multiplexed stream: `[stream_type: 1, 0, 0, 0, len: u32be, payload...]`.
pub fn demux_docker_stream(data: &[u8]) -> (String, String) {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut pos = 0;
    while pos + 8 <= data.len() {
        let stype = data[pos];
        let len = u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        pos += 8;
        if pos + len > data.len() {
            break;
        }
        let slice = &data[pos..pos + len];
        match stype {
            1 => stdout.extend_from_slice(slice),
            2 => stderr.extend_from_slice(slice),
            _ => stdout.extend_from_slice(slice),
        }
        pos += len;
    }
    // Fallback if server sent raw non-multiplexed bytes
    if pos == 0 && !data.is_empty() {
        return (String::from_utf8_lossy(data).to_string(), String::new());
    }
    (
        String::from_utf8_lossy(&stdout).to_string(),
        String::from_utf8_lossy(&stderr).to_string(),
    )
}

fn url_encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_demux_stream() {
        let mut frame = Vec::new();
        frame.extend_from_slice(&[1, 0, 0, 0]);
        frame.extend_from_slice(&(5u32).to_be_bytes());
        frame.extend_from_slice(b"hello");
        frame.extend_from_slice(&[2, 0, 0, 0]);
        frame.extend_from_slice(&(3u32).to_be_bytes());
        frame.extend_from_slice(b"err");
        let (out, err) = demux_docker_stream(&frame);
        assert_eq!(out, "hello");
        assert_eq!(err, "err");
    }
}
