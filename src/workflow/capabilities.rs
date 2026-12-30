//! Role choices narrow the tools already offered by the session. Protocol tools
//! (including Code Mode, decisions and candidate submission) stay phase-owned.
use anyhow::{Context, Result, ensure};
use serde_json::Value;

pub const OPTIONAL: &[&str] = &[
    "read",
    "grep",
    "find",
    "ls",
    "bash",
    "write",
    "edit",
    "delegate_task",
];

pub fn validate(tools: &Value) -> Result<()> {
    for (name, guidance) in tools.as_object().context("tools must be an object")? {
        ensure!(
            OPTIONAL.contains(&name.as_str()),
            "unknown optional tool {name}"
        );
        ensure!(
            guidance.is_string(),
            "tools.{name} must be a guidance string"
        );
    }
    Ok(())
}

/// Filter an existing tool catalog. This predicate alone cannot grant a tool.
pub fn allowed(tools: Option<&Value>, name: &str) -> bool {
    !OPTIONAL.contains(&name)
        || tools.is_none_or(|tools| tools.get(name).is_some_and(Value::is_string))
}

pub fn guidance(tools: Option<&Value>) -> String {
    let Some(tools) = tools else {
        return String::new();
    };
    format!(
        "\nRole tool preferences (only use tools available in this session, including inside Code Mode). Keys select optional tools and values give usage guidance. These preferences grant no permissions.\n{tools}"
    )
}
