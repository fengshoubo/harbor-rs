use crate::docker_client::DockerClient;
use crate::{EnvironmentCapabilities, ExecResult, SandboxEnvironment};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use harbor_core::security::extract_tar_data_filtered;
use harbor_core::{NetworkMode, NetworkPolicy, TaskEnvironmentConfig, SHARED_DOCKER_NETWORK};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;
use uuid::Uuid;

fn image_pull_locks() -> &'static parking_lot::Mutex<HashMap<String, Arc<Mutex<()>>>> {
    static LOCKS: OnceLock<parking_lot::Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
}

fn lock_for_image(image: &str) -> Arc<Mutex<()>> {
    let mut map = image_pull_locks().lock();
    map.entry(image.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// High-density direct Docker/Podman environment using Unix socket Engine API.
/// Zero `docker compose` dependency; breaks the 28-31 bridge network ceiling.
pub struct DirectDockerEnvironment {
    client: DockerClient,
    task_env: TaskEnvironmentConfig,
    container_id: Arc<Mutex<Option<String>>>,
    network_policy: Arc<Mutex<NetworkPolicy>>,
    shared_network: String,
    labels: HashMap<String, String>,
    image: String,
}

impl DirectDockerEnvironment {
    pub fn new(
        client: DockerClient,
        task_env: TaskEnvironmentConfig,
        session_id: String,
        labels: HashMap<String, String>,
    ) -> Self {
        let policy = task_env.effective_network_policy();
        let image = task_env
            .docker_image
            .clone()
            .unwrap_or_else(|| "debian:trixie".to_string());
        let mut all_labels = labels;
        all_labels
            .entry("harbor.session".to_string())
            .or_insert(session_id);
        all_labels.insert("harbor.managed".to_string(), "true".to_string());
        Self {
            client,
            task_env,
            container_id: Arc::new(Mutex::new(None)),
            network_policy: Arc::new(Mutex::new(policy)),
            shared_network: SHARED_DOCKER_NETWORK.to_string(),
            labels: all_labels,
            image,
        }
    }

    pub fn with_shared_network(mut self, net: impl Into<String>) -> Self {
        self.shared_network = net.into();
        self
    }

    async fn require_container(&self) -> Result<String> {
        self.container_id
            .lock()
            .await
            .clone()
            .ok_or_else(|| anyhow!("container not started"))
    }
}

#[async_trait]
impl SandboxEnvironment for DirectDockerEnvironment {
    fn env_type(&self) -> &str {
        "docker"
    }

    fn capabilities(&self) -> EnvironmentCapabilities {
        EnvironmentCapabilities {
            ssh: false,
            disable_internet: true,
            network_allowlist: true,
            dynamic_network_policy: false,
            gpus: true,
            mounted: true,
            docker_compose: false,
        }
    }

    async fn start(&self, _force_build: bool) -> Result<()> {
        let policy = self.network_policy.lock().await.clone();
        let network_mode = match policy.network_mode {
            NetworkMode::NoNetwork => "none".to_string(),
            NetworkMode::Public | NetworkMode::Allowlist => {
                // Default to Docker's existing `bridge` unless a custom shared net is configured
                if self.shared_network == "bridge" || self.shared_network == "default" {
                    "bridge".to_string()
                } else {
                    self.client
                        .ensure_shared_network(&self.shared_network)
                        .await?;
                    self.shared_network.clone()
                }
            }
        };
        let cname = format!("harbor-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let cid = match self
            .client
            .create_container(
                Some(&cname),
                &self.image,
                &["sh", "-c", "sleep infinity"],
                &network_mode,
                &self.task_env.env,
                &self.labels,
                self.task_env.cpus,
                self.task_env.memory_mb,
            )
            .await
        {
            Ok(id) => id,
            Err(e) if e.to_string().contains("HTTP 404") => {
                // Fresh DinD sidecar (emptyDir /var/lib/docker): pull once per image, then retry.
                let img_lock = lock_for_image(&self.image);
                let _guard = img_lock.lock().await;
                if !self.client.has_image(&self.image).await.unwrap_or(false) {
                    self.client.pull_image(&self.image).await?;
                }
                self.client
                    .create_container(
                        Some(&cname),
                        &self.image,
                        &["sh", "-c", "sleep infinity"],
                        &network_mode,
                        &self.task_env.env,
                        &self.labels,
                        self.task_env.cpus,
                        self.task_env.memory_mb,
                    )
                    .await?
            }
            Err(e) => return Err(e),
        };
        self.client.start_container(&cid).await?;
        *self.container_id.lock().await = Some(cid);
        Ok(())
    }

    async fn stop(&self, delete: bool) -> Result<()> {
        let cid = self.container_id.lock().await.take();
        if let Some(id) = cid {
            if delete {
                self.client.remove_container(&id, true).await?;
            }
        }
        Ok(())
    }

    async fn exec(
        &self,
        command: &str,
        cwd: Option<&str>,
        env: Option<&HashMap<String, String>>,
        timeout_sec: Option<f64>,
    ) -> Result<ExecResult> {
        let id = self.require_container().await?;
        let fut = self.client.exec_command(&id, command, cwd, env);
        let (stdout, stderr, return_code) = if let Some(t) = timeout_sec {
            tokio::time::timeout(std::time::Duration::from_secs_f64(t.max(0.01)), fut)
                .await
                .map_err(|_| anyhow!("exec timed out after {t}s"))??
        } else {
            fut.await?
        };
        Ok(ExecResult {
            stdout,
            stderr,
            return_code,
        })
    }

    async fn upload_file(&self, source_path: &Path, target_path: &str) -> Result<()> {
        let id = self.require_container().await?;
        let src = source_path.to_path_buf();
        let tp_str = target_path.trim_start_matches('/').to_string();
        if tp_str.is_empty() {
            return Err(anyhow!("target_path missing filename: {target_path}"));
        }
        let tar_buf = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
            let content = std::fs::read(&src)
                .with_context(|| format!("read upload file {}", src.display()))?;
            let mut tar_buf = Vec::with_capacity(content.len() + 2048);
            {
                let mut builder = tar::Builder::new(&mut tar_buf);
                let tp = Path::new(&tp_str);
                if let Some(parent) = tp.parent() {
                    let mut cur = std::path::PathBuf::new();
                    for comp in parent.components() {
                        cur.push(comp);
                        let mut dh = tar::Header::new_gnu();
                        dh.set_entry_type(tar::EntryType::Directory);
                        dh.set_size(0);
                        dh.set_mode(0o755);
                        dh.set_cksum();
                        builder.append_data(&mut dh, &cur, std::io::empty())?;
                    }
                }
                let mut header = tar::Header::new_gnu();
                header.set_size(content.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder.append_data(&mut header, tp, content.as_slice())?;
                builder.finish()?;
            }
            Ok(tar_buf)
        })
        .await??;
        self.client.put_archive(&id, "/", &tar_buf).await
    }

    async fn upload_dir(&self, source_dir: &Path, target_dir: &str) -> Result<()> {
        let id = self.require_container().await?;
        let src = source_dir.to_path_buf();
        let td_str = target_dir.trim_matches('/').to_string();
        let tar_buf = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
            let mut tar_buf = Vec::with_capacity(4096);
            {
                let mut builder = tar::Builder::new(&mut tar_buf);
                builder.follow_symlinks(false);
                if td_str.is_empty() {
                    builder.append_dir_all(".", &src)?;
                } else {
                    let mut cur = std::path::PathBuf::new();
                    for part in td_str.split('/') {
                        if part.is_empty() {
                            continue;
                        }
                        cur.push(part);
                        let mut dh = tar::Header::new_gnu();
                        dh.set_entry_type(tar::EntryType::Directory);
                        dh.set_size(0);
                        dh.set_mode(0o755);
                        dh.set_cksum();
                        builder.append_data(&mut dh, &cur, std::io::empty())?;
                    }
                    builder.append_dir_all(&td_str, &src)?;
                }
                builder.finish()?;
            }
            Ok(tar_buf)
        })
        .await??;
        self.client.put_archive(&id, "/", &tar_buf).await
    }

    async fn download_file(&self, source_path: &str, target_path: &Path) -> Result<()> {
        let id = self.require_container().await?;
        let bytes = self.client.get_archive(&id, source_path).await?;
        let dest = target_path.to_path_buf();
        let sp = source_path.to_string();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut archive = tar::Archive::new(std::io::Cursor::new(&bytes));
            for entry in archive.entries()? {
                let mut entry = entry?;
                if entry.header().entry_type().is_file() {
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let mut data = Vec::new();
                    entry.read_to_end(&mut data)?;
                    std::fs::write(&dest, data)?;
                    return Ok(());
                }
            }
            Err(anyhow!("file not found in docker archive: {sp}"))
        })
        .await?
    }

    async fn download_dir(&self, source_dir: &str, target_dir: &Path) -> Result<()> {
        let id = self.require_container().await?;
        let bytes = self.client.get_archive(&id, source_dir).await?;
        let dest = target_dir.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<()> {
            extract_tar_data_filtered(&bytes, &dest)?;
            Ok(())
        })
        .await?
    }

    async fn set_network_policy(&self, policy: &NetworkPolicy) -> Result<()> {
        *self.network_policy.lock().await = policy.clone();
        Ok(())
    }
}
