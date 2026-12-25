use harbor_core::ENVIRONMENT_TYPES;
use serde_json::{json, Value};

pub fn list_environments() -> Vec<String> {
    let mut list: Vec<String> = ENVIRONMENT_TYPES.iter().map(|s| s.to_string()).collect();
    list.sort();
    list
}

pub fn environment_options_schema(name: &str) -> Option<Value> {
    if !ENVIRONMENT_TYPES.contains(&name) {
        return None;
    }
    match name {
        "docker" | "podman" => Some(json!({
            "type": "object",
            "title": format!("{}Options", if name == "docker" { "Docker" } else { "Podman" }),
            "properties": {
                "keep_containers": {
                    "type": "boolean",
                    "default": false,
                    "description": "Keep containers after trial completes."
                },
                "shared_network": {
                    "type": "string",
                    "default": "harbor-shared-net",
                    "description": "Shared /16 bridge network (eliminates 28-network ceiling)."
                },
                "pool_size": {
                    "type": "integer",
                    "default": 0,
                    "description": "Optional pre-warmed container pool size."
                }
            },
            "additionalProperties": false
        })),
        _ => Some(json!({
            "type": "object",
            "title": format!("{name}Options"),
            "properties": {},
            "additionalProperties": true
        })),
    }
}
