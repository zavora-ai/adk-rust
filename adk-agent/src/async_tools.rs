//! Long-running tools as async tools (spec 3.8 §7.6 step 7).
//!
//! A long-running tool ([`Tool::is_long_running`]) may answer at once that its call is running,
//! with [`PendingToolResult::running_answer`](adk_core::PendingToolResult::running_answer)
//! (`{"status": "pending", "handle": handle}`), and deliver its result later under the same
//! call ID. The agent tells the model client which tools are long-running, with
//! [`LONG_RUNNING_KEY`] in their declarations, so a provider with async tools runs them
//! asynchronously, and records a pending answer as a
//! [`PendingToolResult`](adk_core::PendingToolResult), which the client leaves out of a request
//! to such a provider and the session history replaces with the result when it arrives. Any
//! other answer of a long-running tool is its final result, as in 3.0.

use adk_core::{Content, Part, PendingToolResult, Tool};
use serde_json::{Value, json};

/// The declaration key that marks a long-running tool; `adk-model`'s OpenAI Responses client
/// declares such a tool `async: true` to a model with async tools.
const LONG_RUNNING_KEY: &str = "x-adk-long-running";

/// The declaration `tool` is offered to the model with.
pub(crate) fn declaration(tool: &dyn Tool) -> Value {
    let mut declaration = tool.declaration();
    if tool.is_long_running()
        && let Some(fields) = declaration.as_object_mut()
    {
        fields.insert(LONG_RUNNING_KEY.to_string(), Value::Bool(true));
    }
    declaration
}

/// Marks the answer in `content` to a long-running call as pending when the tool says its call
/// is still running ([`PendingToolResult::handle_in`]), keeping the tool's answer. Any other
/// answer is final and is left as it is, as in 3.0. Returns whether it marked one.
pub(crate) fn mark_pending(content: &mut Content) -> bool {
    let mut marked = false;
    for part in &mut content.parts {
        let Part::FunctionResponse { function_response, annotations, .. } = part else { continue };
        let Some(handle) =
            PendingToolResult::handle_in(&function_response.response).map(str::to_string)
        else {
            continue;
        };
        // Annotations that are not an object are kept under `value`, as tool statuses keep them.
        let mut fields = match annotations.take() {
            Some(Value::Object(fields)) => fields,
            Some(other) => serde_json::Map::from_iter([("value".to_string(), other)]),
            None => serde_json::Map::new(),
        };
        fields.insert("adk".to_string(), json!({ "pending": true, "handle": handle }));
        *annotations = Some(Value::Object(fields));
        marked = true;
    }
    marked
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::{FunctionResponseData, Result, ToolContext};
    use async_trait::async_trait;
    use std::sync::Arc;

    struct Render;

    #[async_trait]
    impl Tool for Render {
        fn name(&self) -> &str {
            "render"
        }
        fn description(&self) -> &str {
            "Renders a video"
        }
        fn is_long_running(&self) -> bool {
            true
        }
        async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
            Ok(PendingToolResult::running_answer("task-9"))
        }
    }

    #[test]
    fn a_long_running_tool_is_declared_as_one() {
        assert_eq!(
            declaration(&Render),
            json!({ "name": "render", "description": "Renders a video", LONG_RUNNING_KEY: true })
        );
    }

    #[test]
    fn the_immediate_answer_is_recorded_as_pending_with_its_task() {
        let mut content = Content {
            role: "function".into(),
            parts: vec![Part::FunctionResponse {
                function_response: FunctionResponseData::new(
                    "render",
                    PendingToolResult::running_answer("task-9"),
                ),
                id: Some("call_1".into()),
                annotations: None,
            }],
        };
        assert!(mark_pending(&mut content));
        assert_eq!(
            PendingToolResult::from_part(&content.parts[0]),
            Some(PendingToolResult::new("call_1", "render", "task-9"))
        );
        // The tool's own answer stays, for a model without async tools.
        let Part::FunctionResponse { function_response, .. } = &content.parts[0] else {
            unreachable!()
        };
        assert_eq!(function_response.response["handle"], "task-9");
    }

    /// C-AGT-1: a long-running tool that returns its final result at once is not pending, nor is
    /// a 3.0-style answer that names a task without the pending contract.
    #[test]
    fn a_final_answer_of_a_long_running_tool_is_not_marked_pending() {
        let answer = |response: Value| Content {
            role: "function".into(),
            parts: vec![Part::FunctionResponse {
                function_response: FunctionResponseData::new("sandbox", response),
                id: Some("call_1".into()),
                annotations: None,
            }],
        };
        for response in [
            json!({ "stdout": "42" }),
            json!({ "status": "done", "handle": "task-9" }),
            json!({ "status": "pending", "task_id": "task-9" }),
            json!({ "task_id": "task_1", "status": "processing" }),
            json!("ok"),
        ] {
            let mut content = answer(response.clone());
            assert!(!mark_pending(&mut content));
            assert_eq!(content, answer(response), "a final answer is left as it is");
        }
    }
}
