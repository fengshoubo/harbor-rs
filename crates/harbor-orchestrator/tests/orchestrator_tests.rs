use harbor_core::{
    AgentConfig, EnvironmentConfig, JobConfig, RetryConfig, TaskRefConfig, TrialConfig,
    VerifierConfig,
};
use harbor_orchestrator::{
    count_open_fds, discover_task_dirs, raise_nofile_limit, read_rss_mb, run_job,
    run_orchestrator_scale_bench, BoundedLogActor, EnvironmentBackend, TrialQueue,
};
use harbor_runtime::MockEnvironment;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn write_sample_task(dir: &Path, with_solution: bool) {
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(dir.join("task.toml"), "version = \"1.0\"\n").unwrap();
    std::fs::write(dir.join("instruction.md"), "Solve it.\n").unwrap();
    std::fs::write(dir.join("tests/test.sh"), "#!/bin/sh\nexit 0\n").unwrap();
    if with_solution {
        std::fs::create_dir_all(dir.join("solution")).unwrap();
        std::fs::write(dir.join("solution/solve.sh"), "#!/bin/sh\necho ok\n").unwrap();
    }
}

#[test]
fn test_system_helpers_and_bounded_log_actor() {
    let (soft, hard) = raise_nofile_limit();
    assert!(soft > 0 && hard >= soft);
    assert!(count_open_fds() > 0);
    assert!(read_rss_mb() > 0.0);

    let tmp = tempfile::tempdir().unwrap();
    let actor = BoundedLogActor::spawn(8);
    for i in 0..12 {
        let p = tmp.path().join(format!("d{i}/trial.log"));
        actor.write(p, format!("line {i}\n"));
    }
    // Write again to trigger LRU cache hit
    actor.write(tmp.path().join("d11/trial.log"), "second\n".into());
    std::thread::sleep(Duration::from_millis(50));
    assert!(tmp.path().join("d0/trial.log").exists());
    let content = std::fs::read_to_string(tmp.path().join("d11/trial.log")).unwrap();
    assert!(content.contains("line 11") && content.contains("second"));
}

#[test]
fn test_discover_task_dirs_single_nested_and_limit() {
    let root = tempfile::tempdir().unwrap();
    let t1 = root.path().join("group/t1");
    let t2 = root.path().join("group/t2");
    let t3 = root.path().join("t3");
    write_sample_task(&t1, true);
    write_sample_task(&t2, true);
    write_sample_task(&t3, true);

    assert_eq!(discover_task_dirs(&t1, None), vec![t1.clone()]);
    assert_eq!(discover_task_dirs(root.path(), None).len(), 3);
    assert_eq!(discover_task_dirs(root.path(), Some(2)).len(), 2);
}

#[tokio::test]
async fn test_trial_queue_batch_retry_and_run_job() {
    let tmp = tempfile::tempdir().unwrap();
    let t1 = tmp.path().join("tasks/t1");
    let t2 = tmp.path().join("tasks/t2");
    write_sample_task(&t1, true);
    write_sample_task(&t2, false); // missing solve.sh triggers AgentExecutionError for oracle

    let backend = EnvironmentBackend::Mock(Arc::new(MockEnvironment {
        start_delay: Duration::ZERO,
        exec_delay: Duration::ZERO,
        stop_delay: Duration::ZERO,
        reward_value: "1".into(),
    }));

    // Run full job with 2 tasks x 2 attempts (4 trials, 2 ok, 2 errors)
    let job_cfg = JobConfig {
        job_name: Some("unit-job".into()),
        jobs_dir: tmp.path().join("jobs"),
        n_attempts: 2,
        n_concurrent_trials: 2,
        retry: RetryConfig {
            max_retries: 1,
            min_wait_sec: 0.0,
            max_wait_sec: 0.01,
            ..Default::default()
        },
        environment: EnvironmentConfig {
            env_type: "mock".into(),
            ..Default::default()
        },
        agents: vec![AgentConfig {
            name: Some("oracle".into()),
            n_concurrent: Some(2),
            ..Default::default()
        }],
        tasks: vec![
            TaskRefConfig {
                path: Some(t1.clone()),
                source: Some("local".into()),
                ..Default::default()
            },
            TaskRefConfig {
                path: Some(t2.clone()),
                source: Some("local".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let (job_dir, jr) = run_job(job_cfg, backend.clone()).await.unwrap();
    assert!(job_dir.join("job.lock").exists());
    assert!(job_dir.join("result.json").exists());
    assert_eq!(jr.n_total_trials, 4);
    assert_eq!(jr.stats.n_errors, 2);

    // Direct TrialQueue tests: n_concurrent, ordering, task_cache hit, verifier disabled, regrade
    let q = TrialQueue::new(4, RetryConfig::default(), backend);
    assert_eq!(q.n_concurrent(), 4);
    let tc = TrialConfig {
        task: TaskRefConfig {
            path: Some(t1.clone()),
            ..Default::default()
        },
        trials_dir: tmp.path().join("direct"),
        agent: AgentConfig {
            name: Some("nop".into()),
            model_name: Some("openai/gpt-test".into()),
            ..Default::default()
        },
        verifier: VerifierConfig {
            disable: true,
            ..Default::default()
        },
        is_regrade: false,
        ..Default::default()
    };
    let r1 = q.run_trial(tc.clone()).await.unwrap();
    let r2 = q.run_trial(tc).await.unwrap(); // hits task_cache
    assert!(r1.exception_info.is_none());
    assert!(r2.exception_info.is_none());
}

#[tokio::test]
async fn test_orchestrator_scale_bench_smoke() {
    let rep = run_orchestrator_scale_bench(10, 20, 1).await;
    assert_eq!(rep.succeeded, 20);
    assert_eq!(rep.failed, 0);
    assert!(rep.throughput_trials_per_sec > 0.0);
}
