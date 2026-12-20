//! Async tools (spec 3.8 §7.6 step 7): the model goes on while an application tool runs, and
//! the tool's result arrives in a later request on the call's original `call_id`.
//!
//! | Request | Sent |
//! |---------|------|
//! | A function tool whose declaration sets [`LONG_RUNNING_KEY`] | `async: true`, when the model's capability row offers async tools |
//! | A call to such a tool in the history | The `function_call` with `async: true` |
//! | Its pending answer ([`PendingToolResult`]) | Nothing: the call is still running |
//! | Its result, a later function response with the same call ID | A `function_call_output` where it stands |
//!
//! A model without async tools gets the long-running tool as an ordinary function tool and
//! the pending answer as its output, as before.
//!
//! The Responses API takes no immediate answer: an output on the call's ID is its result, so
//! the pending answer's handle never reaches the model. A tool the model checks on takes the
//! handle in its arguments, as OpenAI's `task_handle` pattern does.

use std::collections::HashSet;

use adk_core::{LlmRequest, Part, PendingToolResult};
use serde_json::Value;

use crate::catalog::{CapabilitySupport, ModelCapabilities};

/// The declaration key that marks a long-running tool; `adk-agent`'s `LlmAgent` sets it for
/// each tool whose `Tool::is_long_running` is true.
pub(super) const LONG_RUNNING_KEY: &str = "x-adk-long-running";

/// The request's long-running tools the model runs asynchronously.
#[derive(Debug, Default)]
pub(super) struct AsyncTools {
    names: HashSet<String>,
}

impl AsyncTools {
    /// The long-running function tools of `request`, when `capabilities` offers async tools,
    /// generally or in beta; none otherwise.
    pub(super) fn of(request: &LlmRequest, capabilities: Option<&ModelCapabilities>) -> Self {
        let names: HashSet<String> = request
            .tools
            .iter()
            .filter(|(_, declaration)| {
                declaration.get(LONG_RUNNING_KEY).and_then(Value::as_bool) == Some(true)
                    // Hosted tools cannot be async.
                    && declaration.get("x-adk-openai-tool").is_none()
            })
            .map(|(name, _)| name.clone())
            .collect();
        if !names.is_empty()
            && !capabilities.is_some_and(|row| {
                matches!(row.async_tools, CapabilitySupport::Supported | CapabilitySupport::Beta)
            })
        {
            tracing::debug!(
                tools.count = names.len(),
                "the model offers no async tools; long-running tools are sent as function tools"
            );
            return Self::default();
        }
        Self { names }
    }

    /// Sets `async: true` on each of the body's function tools that runs asynchronously.
    pub(super) fn declare(&self, body: &mut Value) {
        if self.names.is_empty() {
            return;
        }
        let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else { return };
        for tool in tools {
            if tool.get("type").and_then(Value::as_str) == Some("function")
                && tool
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| self.names.contains(name))
            {
                tool["async"] = Value::Bool(true);
            }
        }
    }

    /// Whether a call to the tool `name` was made asynchronously.
    pub(super) fn is_async(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    /// Whether `part` is the pending answer of an async call, which the request leaves out.
    pub(super) fn is_pending_answer(&self, part: &Part) -> bool {
        PendingToolResult::from_part(part).is_some_and(|pending| self.names.contains(&pending.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::Content;
    use serde_json::json;

    fn request(contents: Vec<Content>) -> LlmRequest {
        let mut request = LlmRequest::new("gpt-6.3-astra", contents);
        request.tools.insert(
            "render".into(),
            json!({ "name": "render", "description": "Renders", LONG_RUNNING_KEY: true }),
        );
        request.tools.insert("lookup".into(), json!({ "name": "lookup", "description": "Looks" }));
        request
    }

    #[test]
    fn only_a_model_with_async_tools_gets_them() {
        let astra = crate::catalog::capabilities("openai", "gpt-6.3-astra");
        assert!(AsyncTools::of(&request(Vec::new()), astra.as_ref()).is_async("render"));
        assert!(!AsyncTools::of(&request(Vec::new()), astra.as_ref()).is_async("lookup"));
        assert!(!AsyncTools::of(&request(Vec::new()), None).is_async("render"));
    }

    #[test]
    fn a_pending_answer_is_left_out_and_the_result_is_not() {
        let pending = PendingToolResult::new("call_7", "render", "task-1");
        let contents = vec![Content { role: "function".into(), parts: vec![pending.to_part()] }];
        let astra = crate::catalog::capabilities("openai", "gpt-6.3-astra");
        let tools = AsyncTools::of(&request(contents), astra.as_ref());
        assert!(tools.is_pending_answer(&pending.to_part()));
        assert!(!tools.is_pending_answer(&pending.complete(json!({ "url": "https://x" }))));

        let mut body = json!({ "tools": [
            { "type": "function", "name": "render" },
            { "type": "function", "name": "lookup" },
        ] });
        tools.declare(&mut body);
        assert_eq!(
            body["tools"],
            json!([
                { "type": "function", "name": "render", "async": true },
                { "type": "function", "name": "lookup" },
            ])
        );
    }
}
