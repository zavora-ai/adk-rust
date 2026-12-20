//! Definitions of server and client tool versions that [`ToolUnionParam`](crate::ToolUnionParam)
//! does not model.
//!
//! Each function returns the tool's JSON definition with the name the API expects. Add options
//! by setting keys on the returned value, and send it through
//! [`Anthropic::send_raw`](crate::Anthropic::send_raw) or
//! [`Anthropic::stream_raw`](crate::Anthropic::stream_raw), or through `adk-model`'s Anthropic
//! client, which sends a tool its typed parameters cannot hold unchanged.
//!
//! # Example
//!
//! ```
//! use adk_anthropic::tools;
//! use serde_json::json;
//!
//! let mut search = tools::web_search_20260318();
//! search["allowed_domains"] = json!(["docs.rs"]);
//!
//! let body = json!({
//!     "model": "claude-sonnet-5-5",
//!     "max_tokens": 1024,
//!     "tools": [search, tools::web_fetch_20260318()],
//!     "messages": [{"role": "user", "content": "What changed in tokio 2?"}],
//! });
//! assert_eq!(body["tools"][0]["type"], "web_search_20260318");
//! ```

use serde_json::{Value, json};

/// The `web_search_20260318` server tool, named `web_search`.
///
/// Takes the options of earlier versions, such as `allowed_domains`, `blocked_domains`,
/// `max_uses` and `user_location`, as keys on the returned value.
///
/// # Example
///
/// ```
/// let tool = adk_anthropic::tools::web_search_20260318();
/// assert_eq!(tool["name"], "web_search");
/// ```
pub fn web_search_20260318() -> Value {
    json!({"type": "web_search_20260318", "name": "web_search"})
}

/// The `web_fetch_20260318` server tool, named `web_fetch`.
///
/// Takes options such as `allowed_domains`, `max_uses` and `max_content_tokens` as keys on the
/// returned value.
///
/// # Example
///
/// ```
/// let tool = adk_anthropic::tools::web_fetch_20260318();
/// assert_eq!(tool["name"], "web_fetch");
/// ```
pub fn web_fetch_20260318() -> Value {
    json!({"type": "web_fetch_20260318", "name": "web_fetch"})
}

/// The `wait_20261101` tool, named `wait`, which async tools need.
///
/// A request that carries a running or late tool result must declare it. Set
/// `max_wait_seconds` on the returned value to bound one wait; the field's range is
/// unverified against the live API, so the client sends any value.
///
/// # Example
///
/// ```
/// let mut tool = adk_anthropic::tools::wait_20261101();
/// tool["max_wait_seconds"] = serde_json::json!(600);
/// assert_eq!(tool["name"], "wait");
/// ```
pub fn wait_20261101() -> Value {
    json!({"type": "wait_20261101", "name": "wait"})
}

/// The `code_execution_20260521` server tool, named `code_execution`.
///
/// # Example
///
/// ```
/// let tool = adk_anthropic::tools::code_execution_20260521();
/// assert_eq!(tool["type"], "code_execution_20260521");
/// ```
pub fn code_execution_20260521() -> Value {
    json!({"type": "code_execution_20260521", "name": "code_execution"})
}

/// The `memory_20250818` client tool, named `memory`.
///
/// The model calls it with file commands (`view`, `create`, `str_replace`, `insert`,
/// `delete`, `rename`) under `/memories`; the application executes them.
///
/// # Example
///
/// ```
/// let tool = adk_anthropic::tools::memory_20250818();
/// assert_eq!(tool["name"], "memory");
/// ```
pub fn memory_20250818() -> Value {
    json!({"type": "memory_20250818", "name": "memory"})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_constructor_names_its_version_and_tool() {
        let expected = [
            (web_search_20260318(), "web_search_20260318", "web_search"),
            (web_fetch_20260318(), "web_fetch_20260318", "web_fetch"),
            (wait_20261101(), "wait_20261101", "wait"),
            (code_execution_20260521(), "code_execution_20260521", "code_execution"),
            (memory_20250818(), "memory_20250818", "memory"),
        ];
        for (tool, tool_type, name) in expected {
            assert_eq!(tool, json!({"type": tool_type, "name": name}));
        }
    }
}
