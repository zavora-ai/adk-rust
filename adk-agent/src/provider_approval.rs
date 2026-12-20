//! A provider's request to approve a call it runs itself (spec 3.8 §7.6 step 5).
//!
//! A model client turns such a request, such as an OpenAI `mcp_approval_request`, into a
//! `Part::FunctionCall` to the built-in tool that makes the call, with [`PROVIDER_APPROVAL_KEY`]
//! set in its arguments. The agent authorizes it on the governed tool path like any other call,
//! and answers an authorized one with `{"approve": true}` instead of running the built-in tool;
//! a refused or held call is answered as any other is, and the client writes its answer from
//! that. A request is authorized only by a run policy that allows it or by a confirmation
//! decision: with no policy the agent requires confirmation for it, so it waits for a person.

use serde_json::Value;

/// The argument that marks a call as a provider's approval request; `adk-model`'s OpenAI
/// Responses client sets it on each `mcp_approval_request` it exposes.
const PROVIDER_APPROVAL_KEY: &str = "x-adk-provider-approval";

/// Whether a call with `args` asks to approve a call the provider runs.
pub(crate) fn is_request(args: &Value) -> bool {
    args.get(PROVIDER_APPROVAL_KEY).and_then(Value::as_bool) == Some(true)
}

/// The answer to an authorized approval request.
pub(crate) fn approved() -> Value {
    serde_json::json!({ "approve": true })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_marked_call_is_an_approval_request() {
        assert!(is_request(&json!({ "name": "search", PROVIDER_APPROVAL_KEY: true })));
        assert!(!is_request(&json!({ PROVIDER_APPROVAL_KEY: "true" })));
        assert!(!is_request(&json!({ "name": "search" })));
        assert_eq!(approved(), json!({ "approve": true }));
    }
}
