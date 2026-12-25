use harbor_agents::{agent_options_schema, list_agents, validate_agent_kwargs};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn test_agent_registry_and_validation() {
    let agents = list_agents();
    assert!(agents.len() >= 52);
    assert!(agents.contains(&"nop".to_string()));
    assert!(agents.contains(&"oracle".to_string()));
    assert!(agents.contains(&"claude-code".to_string()));
    assert!(agents.contains(&"terminus-2".to_string()));
    assert!(agent_options_schema("terminus-2").is_some());
    assert!(agent_options_schema("nonexistent-agent").is_none());

    let mut bad = BTreeMap::new();
    bad.insert("totally_unknown_flag".to_string(), json!(true));
    assert!(validate_agent_kwargs("claude-code", &bad).is_err());
    assert!(validate_agent_kwargs("nop", &bad).is_ok());
    assert!(validate_agent_kwargs("oracle", &bad).is_ok());
}
