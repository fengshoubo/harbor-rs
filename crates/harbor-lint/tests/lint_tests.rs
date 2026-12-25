use harbor_lint::{discover_tasks, lint_path, lint_task};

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

#[test]
fn test_lint_clean_task_and_discover_and_errors() {
    let root = tempfile::tempdir().unwrap();

    // Missing task.toml
    let missing = root.path().join("no_toml");
    std::fs::create_dir_all(&missing).unwrap();
    assert_eq!(lint_task(&missing)[0].rule, "invalid-task-config");

    // Invalid task.toml + missing tests/test.sh
    let bad = root.path().join("bad_toml");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(bad.join("task.toml"), "not = [valid\n").unwrap();
    std::fs::write(bad.join("instruction.md"), "hi\n").unwrap();
    let bad_rules: Vec<_> = lint_task(&bad).into_iter().map(|f| f.rule).collect();
    assert!(bad_rules.contains(&"invalid-task-config".to_string()));
    assert!(bad_rules.contains(&"invalid-task-files".to_string()));

    // Clean task with pinned image & pinned pip install
    let clean = root.path().join("clean");
    std::fs::create_dir_all(clean.join("environment")).unwrap();
    std::fs::create_dir_all(clean.join("tests")).unwrap();
    std::fs::write(clean.join("task.toml"), "version = \"1.0\"\n").unwrap();
    std::fs::write(clean.join("instruction.md"), "do it\n").unwrap();
    std::fs::write(
        clean.join("environment/Dockerfile"),
        "FROM debian@sha256:deadbeef\nRUN pip install requests==2.32.0\nRUN pip install -r req.txt\n",
    )
    .unwrap();
    std::fs::write(clean.join("tests/test.sh"), "#!/bin/sh\necho 1\n").unwrap();
    assert!(lint_task(&clean).is_empty());

    // discover_tasks on single task vs multi-task root vs empty
    assert_eq!(discover_tasks(&clean), vec![clean.clone()]);
    assert_eq!(discover_tasks(root.path()).len(), 2);
    let empty = tempfile::tempdir().unwrap();
    assert!(discover_tasks(empty.path()).is_empty());

    // Parallel lint_path returns sorted deterministic findings
    let all = lint_path(root.path());
    assert!(all.len() >= 2);
    let mut sorted = all.clone();
    sorted.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.line.unwrap_or(0).cmp(&b.line.unwrap_or(0)))
            .then(a.rule.cmp(&b.rule))
            .then(a.message.cmp(&b.message))
    });
    assert_eq!(all, sorted);
}
