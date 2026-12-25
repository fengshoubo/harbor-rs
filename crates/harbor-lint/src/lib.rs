use harbor_core::TaskConfig;
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintFinding {
    pub rule: String,
    pub path: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
}

static UNPINNED_FROM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*FROM\s+([^\s]+)").expect("valid regex"));

static PIP_UNPINNED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"pip3?\s+install\s+([a-zA-Z0-9._-]+)(?:\s|$)").expect("valid regex")
});

static NET_DL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(curl|wget)\s+https?://").expect("valid regex"));

pub fn discover_tasks(root: &Path) -> Vec<PathBuf> {
    if root.join("task.toml").exists() {
        return vec![root.to_path_buf()];
    }
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if depth > 4 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if !p.is_dir() {
                continue;
            }
            if p.join("task.toml").exists() {
                out.push(p);
            } else {
                walk(&p, depth + 1, out);
            }
        }
    }
    let mut tasks = Vec::new();
    walk(root, 0, &mut tasks);
    tasks
}

/// Lint all tasks under `root` in parallel using rayon.
pub fn lint_path(root: &Path) -> Vec<LintFinding> {
    let tasks = discover_tasks(root);
    let mut findings: Vec<LintFinding> = tasks.par_iter().flat_map(|t| lint_task(t)).collect();
    findings.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.line.unwrap_or(0).cmp(&b.line.unwrap_or(0)))
            .then(a.rule.cmp(&b.rule))
            .then(a.message.cmp(&b.message))
    });
    findings
}

pub fn lint_task(task_dir: &Path) -> Vec<LintFinding> {
    let mut out = Vec::new();
    let cfg_path = task_dir.join("task.toml");
    let display_cfg = cfg_path.to_string_lossy().to_string();

    let cfg_text = match std::fs::read_to_string(&cfg_path) {
        Ok(s) => s,
        Err(e) => {
            out.push(LintFinding {
                rule: "invalid-task-config".to_string(),
                path: display_cfg,
                message: format!("Cannot read task.toml: {e}"),
                line: None,
                column: None,
            });
            return out;
        }
    };

    match TaskConfig::from_toml_str(&cfg_text) {
        Ok(_) => {}
        Err(e) => {
            out.push(LintFinding {
                rule: "invalid-task-config".to_string(),
                path: display_cfg.clone(),
                message: format!("Invalid task.toml: {e}"),
                line: None,
                column: None,
            });
        }
    }

    if !task_dir.join("instruction.md").exists() {
        out.push(LintFinding {
            rule: "invalid-task-files".to_string(),
            path: task_dir.to_string_lossy().to_string(),
            message: "Missing required file: instruction.md".to_string(),
            line: None,
            column: None,
        });
    }

    let test_sh = task_dir.join("tests/test.sh");
    match std::fs::read_to_string(&test_sh) {
        Ok(content) => {
            let p = test_sh.to_string_lossy().to_string();
            for (idx, line) in content.lines().enumerate() {
                if NET_DL_RE.is_match(line) {
                    out.push(LintFinding {
                        rule: "verifier-network-download".to_string(),
                        path: p.clone(),
                        message: "Verifier script downloads from the network at runtime."
                            .to_string(),
                        line: Some(idx + 1),
                        column: None,
                    });
                }
                if PIP_UNPINNED_RE.is_match(line) {
                    out.push(LintFinding {
                        rule: "verifier-runtime-install".to_string(),
                        path: p.clone(),
                        message: "Verifier script installs Python packages at runtime.".to_string(),
                        line: Some(idx + 1),
                        column: None,
                    });
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            out.push(LintFinding {
                rule: "invalid-task-files".to_string(),
                path: task_dir.to_string_lossy().to_string(),
                message: "Missing required file: tests/test.sh".to_string(),
                line: None,
                column: None,
            });
        }
        Err(_) => {}
    }

    let dockerfile = task_dir.join("environment/Dockerfile");
    if let Ok(content) = std::fs::read_to_string(&dockerfile) {
        let p = dockerfile.to_string_lossy().to_string();
        for (idx, line) in content.lines().enumerate() {
            if let Some(caps) = UNPINNED_FROM_RE.captures(line) {
                let img = &caps[1];
                if img != "scratch" && !img.contains("@sha256:") {
                    out.push(LintFinding {
                        rule: "unpinned-image".to_string(),
                        path: p.clone(),
                        message: format!(
                            "Base image '{img}' is not pinned by digest (@sha256:...)."
                        ),
                        line: Some(idx + 1),
                        column: None,
                    });
                }
            }
            if let Some(caps) = PIP_UNPINNED_RE.captures(line) {
                let pkg = &caps[1];
                if !pkg.starts_with('-') && !pkg.contains("==") {
                    out.push(LintFinding {
                        rule: "unpinned-python-dependency".to_string(),
                        path: p.clone(),
                        message: format!("Unpinned pip install dependency '{pkg}'."),
                        line: Some(idx + 1),
                        column: None,
                    });
                }
            }
        }
    }

    let compose = task_dir.join("environment/docker-compose.yaml");
    if let Ok(content) = std::fs::read_to_string(&compose) {
        let p = compose.to_string_lossy().to_string();
        if let Ok(val) = serde_yaml::from_str::<serde_yaml::Value>(&content) {
            if let Some(svcs) = val.get("services").and_then(|s| s.as_mapping()) {
                for (sname, svc) in svcs {
                    if svc.get("privileged").and_then(|v| v.as_bool()) == Some(true) {
                        out.push(LintFinding {
                            rule: "compose-privileged".to_string(),
                            path: p.clone(),
                            message: format!(
                                "Service '{}' runs privileged.",
                                sname.as_str().unwrap_or("?")
                            ),
                            line: None,
                            column: None,
                        });
                    }
                    if svc.get("cap_add").is_some() {
                        out.push(LintFinding {
                            rule: "compose-additional-capabilities".to_string(),
                            path: p.clone(),
                            message: format!(
                                "Service '{}' adds extra Linux capabilities.",
                                sname.as_str().unwrap_or("?")
                            ),
                            line: None,
                            column: None,
                        });
                    }
                }
            }
        }
    }

    out
}
