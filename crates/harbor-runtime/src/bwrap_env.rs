//! Native Linux namespace sandbox using `bubblewrap` (`bwrap`).
//! Provides real mount, PID, and optional network namespace isolation per trial
//! with ~3–10 ms cold start and zero Docker daemon overhead.

use crate::{EnvironmentCapabilities, ExecResult, SandboxEnvironment};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use harbor_core::{NetworkMode, NetworkPolicy, TaskEnvironmentConfig};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::Command;
use tokio::sync::Mutex;
use uuid::Uuid;

pub struct BubblewrapEnvironment {
    task_env: TaskEnvironmentConfig,
    root: Arc<Mutex<Option<PathBuf>>>,
    network_policy: Arc<Mutex<NetworkPolicy>>,
    session_id: String,
    bwrap_bin: String,
}

impl BubblewrapEnvironment {
    pub fn new(task_env: TaskEnvironmentConfig, session_id: String) -> Self {
        let policy = task_env.effective_network_policy();
        Self {
            task_env,
            root: Arc::new(Mutex::new(None)),
            network_policy: Arc::new(Mutex::new(policy)),
            session_id,
            bwrap_bin: std::env::var("HARBOR_BWRAP_BIN").unwrap_or_else(|_| "bwrap".to_string()),
        }
    }

    async fn require_root(&self) -> Result<PathBuf> {
        self.root
            .lock()
            .await
            .clone()
            .ok_or_else(|| anyhow!("bwrap sandbox not started"))
    }

    fn resolve_guest_path(root: &Path, guest_path: &str) -> Result<PathBuf> {
        let trimmed = guest_path.trim_start_matches('/');
        let rel = Path::new(trimmed);
        if rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(anyhow!("unsafe guest path escapes sandbox: {guest_path}"));
        }
        Ok(root.join(rel))
    }

    fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            let sp = entry.path();
            let dp = dst.join(entry.file_name());
            if ft.is_dir() {
                Self::copy_dir_recursive(&sp, &dp)?;
            } else if ft.is_file() {
                std::fs::copy(&sp, &dp)?;
                if let Ok(meta) = std::fs::metadata(&sp) {
                    let _ = std::fs::set_permissions(&dp, meta.permissions());
                }
            }
            // Intentionally skip symlinks inside copy to prevent host escapes
        }
        Ok(())
    }
}

#[async_trait]
impl SandboxEnvironment for BubblewrapEnvironment {
    fn env_type(&self) -> &str {
        "bwrap"
    }

    fn capabilities(&self) -> EnvironmentCapabilities {
        EnvironmentCapabilities {
            ssh: false,
            disable_internet: true,
            network_allowlist: false,
            dynamic_network_policy: true,
            gpus: false,
            mounted: true,
            docker_compose: false,
        }
    }

    async fn start(&self, _force_build: bool) -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "hb_bwrap_{}_{}",
            &self
                .session_id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(8)
                .collect::<String>(),
            &Uuid::new_v4().simple().to_string()[..10]
        ));
        let dir_clone = dir.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            std::fs::create_dir_all(dir_clone.join("app"))?;
            std::fs::create_dir_all(dir_clone.join("tests"))?;
            std::fs::create_dir_all(dir_clone.join("solution"))?;
            std::fs::create_dir_all(dir_clone.join("logs/verifier"))?;
            Ok(())
        })
        .await??;
        *self.root.lock().await = Some(dir);
        Ok(())
    }

    async fn stop(&self, delete: bool) -> Result<()> {
        let dir = self.root.lock().await.take();
        if delete {
            if let Some(d) = dir {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = std::fs::remove_dir_all(d);
                })
                .await;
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
        let root = self.require_root().await?;
        let policy = self.network_policy.lock().await.clone();

        let mut cmd = Command::new(&self.bwrap_bin);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        cmd.args(["--ro-bind", "/usr", "/usr"]);
        cmd.args(["--ro-bind", "/lib", "/lib"]);
        if Path::new("/lib64").exists() {
            cmd.args(["--ro-bind", "/lib64", "/lib64"]);
        }
        if Path::new("/etc").exists() {
            cmd.args(["--ro-bind", "/etc", "/etc"]);
        }
        cmd.args([
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/sbin",
            "/sbin",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--unshare-pid",
            "--die-with-parent",
        ]);
        if policy.network_mode == NetworkMode::NoNetwork {
            cmd.arg("--unshare-net");
        }
        for sub in ["app", "tests", "solution", "logs"] {
            let host_sub = root.join(sub);
            let guest_sub = format!("/{sub}");
            cmd.arg("--bind").arg(&host_sub).arg(&guest_sub);
        }
        cmd.args(["--chdir", cwd.unwrap_or("/app")]);
        for (k, v) in &self.task_env.env {
            cmd.args(["--setenv", k, v]);
        }
        if let Some(m) = env {
            for (k, v) in m {
                cmd.args(["--setenv", k, v]);
            }
        }
        cmd.args(["--", "/bin/sh", "-c", command]);

        let fut = cmd.output();
        let output = if let Some(t) = timeout_sec {
            tokio::time::timeout(std::time::Duration::from_secs_f64(t.max(0.05)), fut)
                .await
                .map_err(|_| anyhow!("bwrap exec timed out after {t}s"))?
                .with_context(|| format!("failed to spawn {}", self.bwrap_bin))?
        } else {
            fut.await
                .with_context(|| format!("failed to spawn {}", self.bwrap_bin))?
        };

        Ok(ExecResult {
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            return_code: output.status.code().unwrap_or(-1),
        })
    }

    async fn upload_file(&self, source_path: &Path, target_path: &str) -> Result<()> {
        let root = self.require_root().await?;
        let dst = Self::resolve_guest_path(&root, target_path)?;
        let src = source_path.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<()> {
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&src, &dst)
                .with_context(|| format!("copy {} -> {}", src.display(), dst.display()))?;
            if let Ok(meta) = std::fs::metadata(&src) {
                let mut perms = meta.permissions();
                if dst.extension().and_then(|e| e.to_str()) == Some("sh") {
                    perms.set_mode(perms.mode() | 0o111);
                }
                let _ = std::fs::set_permissions(&dst, perms);
            }
            Ok(())
        })
        .await?
    }

    async fn upload_dir(&self, source_dir: &Path, target_dir: &str) -> Result<()> {
        let root = self.require_root().await?;
        let dst = Self::resolve_guest_path(&root, target_dir)?;
        let src = source_dir.to_path_buf();
        tokio::task::spawn_blocking(move || Self::copy_dir_recursive(&src, &dst)).await?
    }

    async fn download_file(&self, source_path: &str, target_path: &Path) -> Result<()> {
        let root = self.require_root().await?;
        let src = Self::resolve_guest_path(&root, source_path)?;
        let dst = target_path.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<()> {
            if !src.exists() {
                return Err(anyhow!(
                    "file not found in bwrap sandbox: {}",
                    src.display()
                ));
            }
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&src, &dst)?;
            Ok(())
        })
        .await?
    }

    async fn download_dir(&self, source_dir: &str, target_dir: &Path) -> Result<()> {
        let root = self.require_root().await?;
        let src = Self::resolve_guest_path(&root, source_dir)?;
        let dst = target_dir.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<()> {
            if !src.exists() {
                std::fs::create_dir_all(&dst)?;
                return Ok(());
            }
            Self::copy_dir_recursive(&src, &dst)
        })
        .await?
    }

    async fn set_network_policy(&self, policy: &NetworkPolicy) -> Result<()> {
        *self.network_policy.lock().await = policy.clone();
        Ok(())
    }
}
