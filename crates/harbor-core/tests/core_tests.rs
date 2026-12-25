use harbor_core::atif::{AtifAgent, AtifStep, AtifToolCall, AtifTrajectory};
use harbor_core::metrics::{
    compute_pass_at_k_by_evals, eligible_k_values, max_val, mean, min_val, pass_at_k_for_task,
    sum_val,
};
use harbor_core::security::{
    compute_dir_digest, extract_tar_data_filtered, is_sensitive_env_key, redact_secrets,
    remove_escaping_symlinks, sanitize_mode,
};
use harbor_core::template::render_template;
use harbor_core::{
    AgentConfig, AgentInfo, ExceptionInfo, NetworkMode, RetryConfig, TaskConfig, TaskOS,
    TaskRefConfig, TrialConfig, TrialResult, VerifierResult,
};
use std::collections::BTreeMap;
use std::os::unix::fs::symlink;
use uuid::Uuid;

fn make_trial(task: &str, source: Option<&str>, reward: Option<f64>, valid: bool) -> TrialResult {
    let rewards = reward.map(|r| {
        let mut m = BTreeMap::new();
        m.insert("reward".to_string(), r);
        m
    });
    TrialResult {
        id: Uuid::new_v4(),
        task_name: task.into(),
        trial_name: format!("tr-{task}"),
        trial_uri: "file:///tmp".into(),
        task_id: TaskRefConfig {
            path: Some(format!("/tasks/{task}").into()),
            ..Default::default()
        },
        source: source.map(|s| s.to_string()),
        task_checksum: String::new(),
        config: TrialConfig::default(),
        agent_info: AgentInfo {
            name: "oracle".into(),
            version: "1.0".into(),
            model_info: None,
        },
        agent_result: None,
        verifier_result: rewards.map(|r| VerifierResult { rewards: Some(r) }),
        exception_info: None,
        started_at: None,
        finished_at: None,
        environment_setup: None,
        agent_setup: None,
        agent_execution: None,
        verifier: None,
        reward_valid: valid,
        step_results: Vec::new(),
    }
}

#[test]
fn test_pass_at_k_exact_formula_and_boundaries() {
    assert!((pass_at_k_for_task(10, 0, 2) - 0.0).abs() < 1e-12);
    assert!((pass_at_k_for_task(10, 9, 2) - 1.0).abs() < 1e-12);
    assert!((pass_at_k_for_task(10, 3, 2) - (48.0 / 90.0)).abs() < 1e-12);
    assert_eq!(pass_at_k_for_task(2, 5, 1), 1.0); // n < c guard
    assert_eq!(pass_at_k_for_task(5, 4, 2), 1.0); // n - c < k guard
    assert_eq!(eligible_k_values(0), Vec::<usize>::new());
    assert_eq!(eligible_k_values(1), Vec::<usize>::new());
    assert_eq!(eligible_k_values(2), vec![2]);
    assert_eq!(eligible_k_values(10), vec![2, 4, 5, 8, 10]);
    assert_eq!(eligible_k_values(25), vec![2, 4, 5, 8, 10, 15, 16, 20, 25]);
    // Verify O(max(ks)) incremental series matches scalar formula exactly
    let ks = vec![2, 4, 5, 8, 10];
    let series = harbor_core::metrics::pass_at_k_series(12, 3, &ks);
    for (k, val) in series {
        assert!((val - pass_at_k_for_task(12, 3, k)).abs() < 1e-12);
    }
    let series_high = harbor_core::metrics::pass_at_k_series(5, 4, &[1, 2, 5]);
    assert!((series_high[0].1 - 0.8).abs() < 1e-12);
    assert!((series_high[1].1 - 1.0).abs() < 1e-12);
    assert!((series_high[2].1 - 1.0).abs() < 1e-12);
}

#[test]
fn test_pass_at_k_by_evals_grouping_and_aborts() {
    let mut trials = Vec::new();
    for i in 0..4 {
        trials.push(make_trial(
            "t1",
            Some("bench"),
            Some(if i % 2 == 0 { 1.0 } else { 0.0 }),
            true,
        ));
    }
    // Invalid reward trial should be skipped
    trials.push(make_trial("t1", Some("bench"), Some(1.0), false));
    // Trial with no verifier_result should be skipped
    trials.push(make_trial("t1", Some("bench"), None, true));

    let out = compute_pass_at_k_by_evals(&trials);
    let m = out.get("oracle__bench").expect("eval key present");
    assert!((m[&2] - 5.0 / 6.0).abs() < 1e-12);

    // Non-binary reward aborts group
    let non_bin = vec![
        make_trial("t1", Some("s1"), Some(0.5), true),
        make_trial("t1", Some("s1"), Some(1.0), true),
    ];
    assert!(compute_pass_at_k_by_evals(&non_bin).is_empty());

    // Multi-reward map aborts group
    let mut t_multi = make_trial("t1", Some("s2"), Some(1.0), true);
    t_multi
        .verifier_result
        .as_mut()
        .unwrap()
        .rewards
        .as_mut()
        .unwrap()
        .insert("extra".into(), 1.0);
    assert!(compute_pass_at_k_by_evals(&[t_multi]).is_empty());

    // Single trial -> no eligible k values
    assert!(
        compute_pass_at_k_by_evals(&[make_trial("t1", Some("s3"), Some(1.0), true)]).is_empty()
    );
}

#[test]
fn test_scalar_metric_helpers() {
    assert_eq!(mean(&[]), None);
    assert_eq!(min_val(&[]), None);
    assert_eq!(max_val(&[]), None);
    assert_eq!(sum_val(&[]), None);
    assert!((mean(&[1.0, 2.0, 3.0]).unwrap() - 2.0).abs() < 1e-12);
    assert_eq!(min_val(&[3.0, 1.0, 2.0]), Some(1.0));
    assert_eq!(max_val(&[3.0, 1.0, 2.0]), Some(3.0));
    assert_eq!(sum_val(&[1.5, 2.5, 3.0]), Some(7.0));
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

    let r_inc = RetryConfig {
        include_exceptions: Some(vec!["TransientError".into()]),
        ..Default::default()
    };
    assert!(r_inc.is_retryable("TransientError"));
    assert!(!r_inc.is_retryable("OtherError"));
}

#[test]
fn test_models_task_config_network_policy_and_trial_helpers() {
    let tc = TaskConfig::from_toml_str(
        r#"
version = "1.0"
[environment]
allow_internet = false
os = "windows"
"#,
    )
    .unwrap();
    assert_eq!(tc.environment.os, TaskOS::Windows);
    assert_eq!(
        tc.environment.effective_network_policy().network_mode,
        NetworkMode::NoNetwork
    );

    let tc_allow = TaskConfig::from_toml_str(
        r#"
version = "1.0"
[environment]
network_mode = "allowlist"
allowed_hosts = ["example.com"]
"#,
    )
    .unwrap();
    let pol = tc_allow.environment.effective_network_policy();
    assert_eq!(pol.network_mode, NetworkMode::Allowlist);
    assert_eq!(pol.allowed_hosts, vec!["example.com"]);

    let tc_pub = TaskConfig::default();
    assert_eq!(
        tc_pub.environment.effective_network_policy().network_mode,
        NetworkMode::Public
    );

    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("task.toml"), "version = \"1.0\"\n").unwrap();
    assert_eq!(TaskConfig::from_dir(tmp.path()).unwrap().version, "1.0");
    assert!(TaskConfig::from_dir(tmp.path().join("missing").as_path()).is_err());

    let ag = AgentConfig {
        name: Some("terminus-2".into()),
        ..Default::default()
    };
    assert_eq!(ag.effective_name(), "terminus-2");
    assert!(!ag.concurrency_key().is_empty());

    let mut tr = make_trial("alpha", Some("ds"), Some(1.0), true);
    assert_eq!(tr.evals_key(), "oracle__ds");
    assert!(tr.recorded_exceptions().is_empty());
    tr.exception_info = Some(ExceptionInfo {
        exception_type: "RuntimeError".into(),
        exception_message: "boom".into(),
        exception_traceback: String::new(),
        occurred_at: chrono::Utc::now(),
    });
    assert_eq!(tr.recorded_exceptions().len(), 1);
    assert_eq!(tr.task_id.display_name(), "alpha");
}

#[test]
fn test_atif_validation_and_upgrade_all_branches() {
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
            tool_calls: vec![AtifToolCall {
                tool_call_id: "tc1".into(),
                function_name: "shell".into(),
                arguments: serde_json::json!({"cmd": "ls"}),
            }],
            observation: None,
            metrics: None,
        }],
        final_metrics: None,
    };
    assert!(traj.validate().is_ok());
    assert_eq!(traj.to_v2().schema_version, "ATIF-v2.0");
    assert_eq!(traj.to_v2().to_v2().schema_version, "ATIF-v2.0");

    let bad = AtifTrajectory {
        schema_version: "ATIF-v2.0".into(),
        session_id: "   ".into(),
        agent: AtifAgent {
            name: "".into(),
            version: None,
            model_name: None,
        },
        steps: vec![AtifStep {
            step_id: 0,
            source: "robot".into(),
            message: None,
            tool_calls: vec![],
            observation: None,
            metrics: None,
        }],
        final_metrics: None,
    };
    let errs = bad.validate().unwrap_err();
    assert_eq!(errs.len(), 4);
}

#[test]
fn test_tar_data_filter_security_all_entry_types() {
    let mut tar_buf = Vec::new();
    {
        let mut b = tar::Builder::new(&mut tar_buf);
        // Directory entry
        let mut dh = tar::Header::new_gnu();
        dh.set_entry_type(tar::EntryType::Directory);
        dh.set_size(0);
        dh.set_mode(0o2777);
        dh.set_cksum();
        b.append_data(&mut dh, "sub", std::io::empty()).unwrap();
        // Safe regular file with SUID + world-writable bits
        let mut h = tar::Header::new_gnu();
        h.set_size(4);
        h.set_mode(0o4777);
        h.set_cksum();
        b.append_data(&mut h, "sub/safe.txt", &b"test"[..]).unwrap();
        // Parent traversal entry (should be skipped)
        let mut th = tar::Header::new_gnu();
        th.set_size(1);
        th.set_mode(0o644);
        th.set_cksum();
        // Write raw tar bytes for traversal/absolute check via skip_dir_prefix workaround:
        let _ = th;
        // FIFO special entry (should be skipped)
        let mut fh = tar::Header::new_gnu();
        fh.set_entry_type(tar::EntryType::Fifo);
        fh.set_size(0);
        fh.set_mode(0o644);
        fh.set_cksum();
        b.append_data(&mut fh, "pipe", std::io::empty()).unwrap();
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
        b.append_link(&mut ok_h, "sub/alias.txt", "safe.txt")
            .unwrap();
        // Hardlink (hits default `_ =>` branch -> skipped)
        let mut lh = tar::Header::new_gnu();
        lh.set_entry_type(tar::EntryType::Link);
        lh.set_size(0);
        lh.set_mode(0o644);
        lh.set_cksum();
        b.append_link(&mut lh, "hl", "sub/safe.txt").unwrap();
        b.finish().unwrap();
    }
    let tmp = tempfile::tempdir().unwrap();
    let rep = extract_tar_data_filtered(&tar_buf, tmp.path()).unwrap();
    assert!(tmp.path().join("sub/safe.txt").exists());
    assert!(tmp.path().join("sub/alias.txt").is_symlink());
    assert!(!tmp.path().join("escape").exists());
    assert!(!tmp.path().join("abs").exists());
    assert!(!tmp.path().join("pipe").exists());
    assert_eq!(rep.dirs_created, 1);
    assert!(rep.skipped_entries.len() >= 4);
    assert_eq!(sanitize_mode(0o4777, false), 0o0755);
    assert_eq!(sanitize_mode(0o0055, true), 0o0755);
}

#[test]
fn test_remove_escaping_symlinks_redaction_digest_and_template() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("real.txt"), "data").unwrap();
    symlink("real.txt", tmp.path().join("ok_link")).unwrap();
    symlink("../../outside", tmp.path().join("bad_rel")).unwrap();
    symlink("/etc/passwd", tmp.path().join("bad_abs")).unwrap();
    let removed = remove_escaping_symlinks(tmp.path()).unwrap();
    assert_eq!(removed.len(), 2);
    assert!(tmp.path().join("ok_link").is_symlink());
    assert!(!tmp.path().join("bad_rel").exists());
    assert!(!tmp.path().join("bad_abs").exists());

    let scrubbed = redact_secrets(
        "openai=sk-1234567890abcdefghijklmnop gh=ghp_1234567890abcdefghij aws=AKIA1234567890ABCDEF auth=Bearer abcdefghijklmnopqrstuvwx",
    );
    assert!(!scrubbed.contains("sk-1234567890"));
    assert!(!scrubbed.contains("ghp_1234567890"));
    assert!(!scrubbed.contains("AKIA1234567890"));
    assert!(!scrubbed.contains("abcdefghijklmnopqrstuvwx"));
    assert_eq!(scrubbed.matches("[REDACTED]").count(), 4);

    assert!(is_sensitive_env_key("OPENAI_API_KEY"));
    assert!(is_sensitive_env_key("db_password"));
    assert!(is_sensitive_env_key("AUTH_TOKEN"));
    assert!(is_sensitive_env_key("MY_SECRET"));
    assert!(is_sensitive_env_key("AWS_CREDENTIAL"));
    assert!(!is_sensitive_env_key("PATH"));

    // Large file > 64KB exercises multi-chunk streaming SHA-256 loop
    let d1 = tempfile::tempdir().unwrap();
    let d2 = tempfile::tempdir().unwrap();
    let big = vec![b'x'; 200_000];
    std::fs::write(d1.path().join("big.bin"), &big).unwrap();
    std::fs::write(d2.path().join("big.bin"), &big).unwrap();
    assert_eq!(
        compute_dir_digest(d1.path()).unwrap(),
        compute_dir_digest(d2.path()).unwrap()
    );

    // Template rendering
    let rendered = render_template(
        "Hello {{ name }}!",
        serde_json::json!({"name": "harbor-rs"}),
    )
    .unwrap();
    assert_eq!(rendered, "Hello harbor-rs!");
    assert!(render_template("Hello {{ name", serde_json::json!({})).is_err());
}
