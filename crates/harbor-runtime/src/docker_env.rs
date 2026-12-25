use crate::docker_client::DockerClient;
use crate::{EnvironmentCapabilities, ExecResult, SandboxEnvironment};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use harbor_core::security::extract_tar_data_filtered;
use harbor_core::{NetworkMode, NetworkPolicy, TaskEnvironmentConfig, SHARED_DOCKER_NETWORK};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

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
        let cid = self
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
            .await?;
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
        let content = std::fs::read(source_path)
            .with_context(|| format!("read upload file {}", source_path.display()))?;
        let tp = Path::new(target_path);
        let target_dir = tp
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/".to_string());
        let file_name = tp
            .file_name()
            .ok_or_else(|| anyhow!("target_path missing filename: {target_path}"))?
            .to_string_lossy()
            .to_string();

        // Ensure target dir exists
        let _ = self
            .client
            .exec_command(&id, &format!("mkdir -p '{target_dir}'"), None, None)
            .await?;

        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, &file_name, content.as_slice())?;
            builder.finish()?;
        }
        self.client.put_archive(&id, &target_dir, &tar_buf).await
    }

    async fn upload_dir(&self, source_dir: &Path, target_dir: &str) -> Result<()> {
        let id = self.require_container().await?;
        let _ = self
            .client
            .exec_command(&id, &format!("mkdir -p '{target_dir}'"), None, None)
            .await?;
        let mut tar_buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_buf);
            builder.follow_symlinks(false);
            builder.append_dir_all(".", source_dir)?;
            builder.finish()?;
        }
        self.client.put_archive(&id, target_dir, &tar_buf).await
    }

    async fn download_file(&self, source_path: &str, target_path: &Path) -> Result<()> {
        let id = self.require_container().await?;
        let bytes = self.client.get_archive(&id, source_path).await?;
        let mut archive = tar::Archive::new(std::io::Cursor::new(&bytes));
        for entry in archive.entries()? {
            let mut entry = entry?;
            if entry.header().entry_type().is_file() {
                if let Some(parent) = target_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut data = Vec::new();
                entry.read_to_end(&mut data)?;
                std::fs::write(target_path, data)?;
                return Ok(());
            }
        }
        Err(anyhow!("file not found in docker archive: {source_path}"))
    }

    async fn download_dir(&self, source_dir: &str, target_dir: &Path) -> Result<()> {
        let id = self.require_container().await?;
        let bytes = self.client.get_archive(&id, source_dir).await?;
        extract_tar_data_filtered(&bytes, target_dir)?;
        Ok(())
    }

    async fn set_network_policy(&self, policy: &NetworkPolicy) -> Result<()> {
        *self.network_policy.lock().await = policy.clone();
        Ok(())
    }
}
