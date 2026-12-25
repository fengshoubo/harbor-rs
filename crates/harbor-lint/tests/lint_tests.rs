use harbor_lint::lint_task;

#[test]
fn test_lint_catches_common_issues() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("environment")).unwrap();
    std::fs::create_dir_all(tmp.path().join("tests")).unwrap();
    std::fs::write(tmp.path().join("task.toml"), "version = \"1.0\"\n").unwrap();
    std::fs::write(
        tmp.path().join("environment/Dockerfile"),
        "FROM debian:trixie\nRUN pip install requests\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("environment/docker-compose.yaml"),
        "services:\n  main:\n    image: debian:trixie\n    privileged: true\n    cap_add:\n      - NET_ADMIN\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("tests/test.sh"),
        "#!/bin/sh\ncurl https://example.com/a\npip install pytest\n",
    )
    .unwrap();
    let findings = lint_task(tmp.path());
    let rules: Vec<_> = findings.iter().map(|f| f.rule.as_str()).collect();
    assert!(rules.contains(&"invalid-task-files")); // missing instruction.md
    assert!(rules.contains(&"unpinned-image"));
    assert!(rules.contains(&"unpinned-python-dependency"));
    assert!(rules.contains(&"compose-privileged"));
    assert!(rules.contains(&"compose-additional-capabilities"));
    assert!(rules.contains(&"verifier-network-download"));
    assert!(rules.contains(&"verifier-runtime-install"));
}
