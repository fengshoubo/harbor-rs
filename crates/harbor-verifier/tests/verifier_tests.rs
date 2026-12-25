use harbor_runtime::MockEnvironment;
use harbor_verifier::{aggregate_scores, parse_verifier_rewards, run_verifier, Aggregation};
use std::time::Duration;

#[tokio::test]
async fn test_run_verifier_success_and_missing_script() {
    let task = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let env = MockEnvironment {
        start_delay: Duration::ZERO,
        exec_delay: Duration::ZERO,
        stop_delay: Duration::ZERO,
        reward_value: "1".to_string(),
    };
    assert!(run_verifier(&env, task.path(), out.path(), Some(5.0))
        .await
        .is_err());

    std::fs::create_dir_all(task.path().join("tests")).unwrap();
    std::fs::write(task.path().join("tests/test.sh"), "#!/bin/sh\nexit 0\n").unwrap();
    let vr = run_verifier(&env, task.path(), out.path(), Some(5.0))
        .await
        .unwrap();
    assert_eq!(vr.rewards.unwrap()["reward"], 1.0);
}

#[test]
fn test_parse_verifier_rewards_variants() {
    let d_json = tempfile::tempdir().unwrap();
    std::fs::write(d_json.path().join("reward.json"), r#"{"acc": 0.75}"#).unwrap();
    assert_eq!(
        parse_verifier_rewards(d_json.path())
            .unwrap()
            .rewards
            .unwrap()["acc"],
        0.75
    );

    let d_nested = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d_nested.path().join("verifier")).unwrap();
    std::fs::write(d_nested.path().join("verifier/reward.txt"), "0.5\n").unwrap();
    assert_eq!(
        parse_verifier_rewards(d_nested.path())
            .unwrap()
            .rewards
            .unwrap()["reward"],
        0.5
    );

    let d_bad = tempfile::tempdir().unwrap();
    std::fs::write(d_bad.path().join("reward.txt"), "not-a-number").unwrap();
    assert!(parse_verifier_rewards(d_bad.path()).is_err());

    let d_empty = tempfile::tempdir().unwrap();
    assert!(parse_verifier_rewards(d_empty.path()).is_err());
}

#[test]
fn test_aggregate_scores_all_modes() {
    assert_eq!(aggregate_scores(Aggregation::AllPass, &[], None, 0.0), 0.0);
    assert_eq!(
        aggregate_scores(Aggregation::RequiredPass, &[1.0, 1.0], None, 0.0),
        1.0
    );
    assert_eq!(
        aggregate_scores(Aggregation::RequiredPass, &[1.0, 0.5], None, 0.0),
        0.0
    );
    assert_eq!(
        aggregate_scores(Aggregation::AnyPass, &[0.0, 1.0], None, 0.0),
        1.0
    );
    assert_eq!(
        aggregate_scores(Aggregation::AnyPass, &[0.0, 0.9], None, 0.0),
        0.0
    );
    assert!(
        (aggregate_scores(
            Aggregation::WeightedMean,
            &[0.0, 1.0],
            Some(&[1.0, 3.0]),
            0.0
        ) - 0.75)
            .abs()
            < 1e-12
    );
    assert_eq!(
        aggregate_scores(
            Aggregation::WeightedMean,
            &[1.0, 1.0],
            Some(&[0.0, 0.0]),
            0.0
        ),
        0.0
    );
    assert!(
        (aggregate_scores(Aggregation::WeightedMean, &[0.2, 0.8], None, 0.0) - 0.5).abs() < 1e-12
    );
    assert_eq!(
        aggregate_scores(Aggregation::Threshold, &[0.2, 0.4], None, 0.5),
        0.0
    );
    assert_eq!(
        aggregate_scores(Aggregation::Threshold, &[0.5, 1.0], None, 0.75),
        1.0
    );
}
