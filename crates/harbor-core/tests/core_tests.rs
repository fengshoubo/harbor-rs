use harbor_core::atif::{AtifAgent, AtifStep, AtifTrajectory};
use harbor_core::metrics::{compute_pass_at_k_by_evals, eligible_k_values, pass_at_k_for_task};
use harbor_core::security::{
    compute_dir_digest, extract_tar_data_filtered, redact_secrets, sanitize_mode,
};
use harbor_core::{
    AgentInfo, RetryConfig, TaskConfig, TaskRefConfig, TrialConfig, TrialResult, VerifierResult,
};
use std::collections::BTreeMap;
use uuid::Uuid;

#[test]
fn test_pass_at_k_exact_formula() {
    assert!((pass_at_k_for_task(10, 0, 2) - 0.0).abs() < 1e-12);
    assert!((pass_at_k_for_task(10, 9, 2) - 1.0).abs() < 1e-12);
    // 1 - (7/10)*(6/9) = 1 - 42/90 = 48/90
    assert!((pass_at_k_for_task(10, 3, 2) - (48.0 / 90.0)).abs() < 1e-12);
    assert_eq!(eligible_k_values(10), vec![2, 4, 5, 8, 10]);
    assert_eq!(eligible_k_values(1), Vec::<usize>::new());
}

#[test]
fn test_pass_at_k_by_evals_grouping() {
    let mut trials = Vec::new();
    for i in 0..4 {
        let mut rewards = BTreeMap::new();
        rewards.insert("reward".to_string(), if i % 2 == 0 { 1.0 } else { 0.0 });
        trials.push(TrialResult {
            id: Uuid::new_v4(),
            task_name: "t1".into(),
            trial_name: format!("tr-{i}"),
            trial_uri: "file:///tmp".into(),
            task_id: TaskRefConfig::default(),
            source: Some("bench".into()),
            task_checksum: String::new(),
            config: TrialConfig::default(),
            agent_info: AgentInfo {
                name: "oracle".into(),
                version: "1.0".into(),
                model_info: None,
            },
            agent_result: None,
            verifier_result: Some(VerifierResult {
                rewards: Some(rewards),
            }),
            exception_info: None,
            started_at: None,
            finished_at: None,
            environment_setup: None,
            agent_setup: None,
            agent_execution: None,
            verifier: None,
            reward_valid: true,
            step_results: Vec::new(),
        });
    }
    let out = compute_pass_at_k_by_evals(&trials);
    let m = out.get("oracle__bench").expect("eval key present");
    // n=4, c=2, k=2 => 1 - (2/4)*(1/3) = 5/6
    assert!((m[&2] - 5.0 / 6.0).abs() < 1e-12);
}

#[test]
fn test_retry_policy_and_backoff() {
    let r = RetryConfig {
        max_retries: 3,
        wait_multiplier: 2.0,
        min_wait_sec: 1.5,
        max_wait_sec: 5.0,
        ..Default::default()
    };
    assert!(!r.is_retryable("CancelledError"));
    assert!(!r.is_retryable("AgentTimeoutError"));
    assert!(r.is_retryable("RuntimeError"));
    assert_eq!(r.backoff_delay_sec(0), 1.5);
    assert_eq!(r.backoff_delay_sec(1), 3.0);
    assert_eq!(r.backoff_delay_sec(2), 5.0);
}

#[test]
fn test_task_config_network_policy() {
    let tc = TaskConfig::from_toml_str(
        r#"
version = "1.0"
[environment]
allow_internet = false
"#,
    )
    .unwrap();
    assert_eq!(
        tc.environment.effective_network_policy().network_mode,
        harbor_core::NetworkMode::NoNetwork
    );
}

#[test]
fn test_atif_validation_and_upgrade() {
    let traj = AtifTrajectory {
        schema_version: "ATIF-v1.0".into(),
        session_id: "sess-1".into(),
        agent: AtifAgent {
            name: "oracle".into(),
            version: None,
            model_name: None,
        },
        steps: vec![AtifStep {
            step_id: 1,
            source: "agent".into(),
            message: Some(serde_json::json!("hi")),
            tool_calls: vec![],
            observation: None,
            metrics: None,
        }],
        final_metrics: None,
    };
    assert!(traj.validate().is_ok());
    assert_eq!(traj.to_v2().schema_version, "ATIF-v2.0");
}

#[test]
fn test_tar_data_filter_security() {
    let mut tar_buf = Vec::new();
    {
        let mut b = tar::Builder::new(&mut tar_buf);
        // Safe regular file with SUID + world-writable bits (should be stripped)
        let mut h = tar::Header::new_gnu();
        h.set_size(4);
        h.set_mode(0o4777);
        h.set_cksum();
        b.append_data(&mut h, "safe.txt", &b"test"[..]).unwrap();
        // Escaping symlink (should be dropped)
        let mut sh = tar::Header::new_gnu();
        sh.set_entry_type(tar::EntryType::Symlink);
        sh.set_size(0);
        sh.set_mode(0o777);
        sh.set_cksum();
        b.append_link(&mut sh, "escape", "../../etc/passwd")
            .unwrap();
        // Absolute symlink (should be dropped)
        let mut ah = tar::Header::new_gnu();
        ah.set_entry_type(tar::EntryType::Symlink);
        ah.set_size(0);
        ah.set_mode(0o777);
        ah.set_cksum();
        b.append_link(&mut ah, "abs", "/etc/shadow").unwrap();
        // Safe relative symlink (should be kept)
        let mut ok_h = tar::Header::new_gnu();
        ok_h.set_entry_type(tar::EntryType::Symlink);
        ok_h.set_size(0);
        ok_h.set_mode(0o777);
        ok_h.set_cksum();
        b.append_link(&mut ok_h, "alias.txt", "safe.txt").unwrap();
        b.finish().unwrap();
    }
    let tmp = tempfile::tempdir().unwrap();
    let rep = extract_tar_data_filtered(&tar_buf, tmp.path()).unwrap();
    assert!(tmp.path().join("safe.txt").exists());
    assert!(tmp.path().join("alias.txt").is_symlink());
    assert!(!tmp.path().join("escape").exists());
    assert!(!tmp.path().join("abs").exists());
    assert_eq!(rep.skipped_entries.len(), 2);
    assert_eq!(sanitize_mode(0o4777, false), 0o0755);
}

#[test]
fn test_redaction_and_digest() {
    let scrubbed = redact_secrets("token=sk-1234567890abcdefghijklmnop");
    assert!(!scrubbed.contains("sk-1234567890"));
    assert!(scrubbed.contains("[REDACTED]"));

    let d1 = tempfile::tempdir().unwrap();
    let d2 = tempfile::tempdir().unwrap();
    std::fs::write(d1.path().join("a.txt"), "hello").unwrap();
    std::fs::write(d2.path().join("a.txt"), "hello").unwrap();
    assert_eq!(
        compute_dir_digest(d1.path()).unwrap(),
        compute_dir_digest(d2.path()).unwrap()
    );
}
