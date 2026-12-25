use crate::{EnvironmentCapabilities, ExecResult, SandboxEnvironment};
use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// Ultra-lightweight async mock environment for deterministic tests & 100k+ concurrency benchmarks.
pub struct MockEnvironment {
    pub start_delay: Duration,
    pub exec_delay: Duration,
    pub stop_delay: Duration,
    pub reward_value: String,
}

impl Default for MockEnvironment {
    fn default() -> Self {
        Self {
            start_delay: Duration::from_millis(50),
            exec_delay: Duration::from_millis(10),
            stop_delay: Duration::from_millis(5),
            reward_value: "1".to_string(),
        }
    }
}

#[async_trait]
impl SandboxEnvironment for MockEnvironment {
    fn env_type(&self) -> &str {
        "mock"
    }

    fn capabilities(&self) -> EnvironmentCapabilities {
        EnvironmentCapabilities {
            disable_internet: true,
            network_allowlist: true,
            dynamic_network_policy: true,
            ..Default::default()
        }
    }

    async fn start(&self, _force_build: bool) -> Result<()> {
        if !self.start_delay.is_zero() {
            tokio::time::sleep(self.start_delay).await;
        }
        Ok(())
    }

    async fn stop(&self, _delete: bool) -> Result<()> {
        if !self.stop_delay.is_zero() {
            tokio::time::sleep(self.stop_delay).await;
        }
        Ok(())
    }

    async fn exec(
        &self,
        _command: &str,
        _cwd: Option<&str>,
        _env: Option<&HashMap<String, String>>,
        _timeout_sec: Option<f64>,
    ) -> Result<ExecResult> {
        if !self.exec_delay.is_zero() {
            tokio::time::sleep(self.exec_delay).await;
        }
        Ok(ExecResult {
            stdout: "ok\n".to_string(),
            stderr: String::new(),
            return_code: 0,
        })
    }

    async fn upload_file(&self, _source_path: &Path, _target_path: &str) -> Result<()> {
        Ok(())
    }

    async fn upload_dir(&self, _source_dir: &Path, _target_dir: &str) -> Result<()> {
        Ok(())
    }

    async fn download_file(&self, _source_path: &str, target_path: &Path) -> Result<()> {
        if let Some(parent) = target_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(target_path, format!("{}\n", self.reward_value)).await?;
        Ok(())
    }

    async fn download_dir(&self, _source_dir: &str, target_dir: &Path) -> Result<()> {
        tokio::fs::create_dir_all(target_dir).await?;
        tokio::fs::write(
            target_dir.join("reward.txt"),
            format!("{}\n", self.reward_value),
        )
        .await?;
        Ok(())
    }
}
