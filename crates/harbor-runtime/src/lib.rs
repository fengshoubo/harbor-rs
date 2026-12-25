pub mod bwrap_env;
pub mod docker_client;
pub mod docker_env;
pub mod mock;
pub mod registry;

pub use bwrap_env::BubblewrapEnvironment;
pub use docker_client::{DockerClient, DockerEndpoint};
pub use docker_env::DirectDockerEnvironment;
pub use mock::MockEnvironment;
pub use registry::{environment_options_schema, list_environments};

use anyhow::Result;
use async_trait::async_trait;
use harbor_core::{NetworkPolicy, TaskEnvironmentConfig};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecResult {
    pub stdout: String,
    pub stderr: String,
    pub return_code: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EnvironmentCapabilities {
    pub ssh: bool,
    pub disable_internet: bool,
    pub network_allowlist: bool,
    pub dynamic_network_policy: bool,
    pub gpus: bool,
    pub mounted: bool,
    pub docker_compose: bool,
}

#[async_trait]
pub trait SandboxEnvironment: Send + Sync {
    fn env_type(&self) -> &str;
    fn capabilities(&self) -> EnvironmentCapabilities {
        EnvironmentCapabilities::default()
    }
    async fn start(&self, force_build: bool) -> Result<()>;
    async fn stop(&self, delete: bool) -> Result<()>;
    async fn exec(
        &self,
        command: &str,
        cwd: Option<&str>,
        env: Option<&HashMap<String, String>>,
        timeout_sec: Option<f64>,
    ) -> Result<ExecResult>;
    async fn upload_file(&self, source_path: &Path, target_path: &str) -> Result<()>;
    async fn upload_dir(&self, source_dir: &Path, target_dir: &str) -> Result<()>;
    async fn download_file(&self, source_path: &str, target_path: &Path) -> Result<()>;
    async fn download_dir(&self, source_dir: &str, target_dir: &Path) -> Result<()>;
    async fn set_network_policy(&self, _policy: &NetworkPolicy) -> Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct EnvironmentSpec {
    pub task_env: TaskEnvironmentConfig,
    pub env_type: String,
    pub session_id: String,
    pub environment_dir: std::path::PathBuf,
    pub shared_network: Option<String>,
    pub pool_enabled: bool,
}
