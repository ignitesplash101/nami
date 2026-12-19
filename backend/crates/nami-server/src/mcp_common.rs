//! Shared MCP tool envelope and annotation helpers used across all embedded MCP modules
//! (`mcp`, `mcp_wealth`, `mcp_analysis`, `mcp_personal_wealth`, `mcp_predictive_stress`).

use serde_json::{json, Value};

/// Standard MCP tool annotations object describing read-only, destructive, idempotent, and open-world hints.
pub(crate) fn tool_annotations(
    title: &str,
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    open_world: bool,
) -> Value {
    json!({
        "title": title,
        "readOnlyHint": read_only,
        "destructiveHint": destructive,
        "idempotentHint": idempotent,
        "openWorldHint": open_world,
    })
}

/// Build a successful MCP `tools/call` result envelope with text summary and structured payload.
pub(crate) fn tool_ok(summary: String, structured: Value) -> Value {
    let mut result = json!({
        "content": [{ "type": "text", "text": summary }],
        "isError": false,
    });
    result["structuredContent"] = structured;
    result
}

/// Build an MCP `tools/call` error envelope (`isError: true`).
pub(crate) fn tool_err(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true,
    })
}
