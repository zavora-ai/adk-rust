//! Async tools: a pending tool answer goes out as a running result, the request declares the
//! wait tool, and a wait call ends the model's turn until a late result or a user message
//! answers it.
//!
//! Everything this module writes into a request derives from the history alone, so a history
//! renders to the same messages on every request and keeps its prompt-cache prefix.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use adk_anthropic::{
    ContentBlock, MessageCreateParams, MessageParam, MessageParamContent, MessageRole,
    ToolResultBlock, ToolResultBlockContent,
};
use adk_core::{
    AdkError, ErrorCategory, ErrorComponent, LlmRequest, LlmResponse, OpaqueItem, Part,
    PendingToolResult,
};
use serde_json::{Value, json};

use super::request::RequestAdapter;
use crate::catalog::CapabilitySupport;

/// The name the wait tool always has.
const WAIT: &str = "wait";
/// The type of the wait tool's definition.
const WAIT_TYPE: &str = "wait_20261101";
/// The opaque item that holds a wait call the model made.
const WAIT_CALL: &str = "wait_call";
/// Added to a wait answer when the user's message follows it and a call stays running.
const USER_FOLLOWS: &str = "If a message from the user follows that you have not answered and \
     it needs a tool call, make that call now. Otherwise write your reply in a response with no \
     call, even if you can only say that the work is still running. Do not call wait in that \
     response.";

/// The async tool state of one request: the pending calls, by call ID, with the handle each
/// runs as, and those of them whose final result the history already holds.
#[derive(Debug, Default)]
pub(super) struct AsyncTools {
    running: HashMap<String, String>,
    finished: HashSet<String>,
}

/// Whether `model` takes async tools under `setting`: automatically where its capability row
/// says supported, only on request where the row is unknown, never where it says unsupported.
fn enabled(model: &str, setting: Option<bool>) -> bool {
    match crate::catalog::capabilities("anthropic", model).map(|row| row.async_tools) {
        Some(CapabilitySupport::Supported | CapabilitySupport::Beta) => setting != Some(false),
        Some(CapabilitySupport::Unknown) | None => setting == Some(true),
        Some(CapabilitySupport::Unsupported) => {
            if setting == Some(true) {
                tracing::warn!(
                    model.name = %model,
                    "the capability table lists no async tools for this model; they stay off"
                );
            }
            false
        }
    }
}

/// The text a running result starts with, ahead of the tool's own pending answer.
fn running_text(handle: &str) -> String {
    format!("The call is still running as {handle}.")
}

/// The content of a running result: the running text, then the tool's pending answer, so a
/// status URL or an estimate the tool returned reaches the model.
fn running_content(handle: &str, answer: Option<ToolResultBlockContent>) -> ToolResultBlockContent {
    let running = running_text(handle);
    match answer {
        Some(ToolResultBlockContent::String(text)) if !text.trim().is_empty() => {
            ToolResultBlockContent::String(format!("{running}\n{text}"))
        }
        Some(ToolResultBlockContent::Array(mut blocks)) if !blocks.is_empty() => {
            blocks.insert(0, adk_anthropic::Content::Text(adk_anthropic::TextBlock::new(running)));
            ToolResultBlockContent::Array(blocks)
        }
        Some(ToolResultBlockContent::String(_) | ToolResultBlockContent::Array(_)) | None => {
            ToolResultBlockContent::String(running)
        }
    }
}

/// Whether `content`, a serialized `tool_result` content, starts with `running`.
fn starts_running(content: &Value, running: &str) -> bool {
    match content {
        Value::String(text) => text.starts_with(running),
        Value::Array(blocks) => blocks.first().is_some_and(|block| {
            block["type"] == "text" && block["text"].as_str() == Some(running)
        }),
        _ => false,
    }
}

/// The wait call `part` holds, as its call ID and input.
fn wait_call(part: &Part) -> Option<(String, Value)> {
    let item = OpaqueItem::from_part(part)?;
    if item.provider != "anthropic" || item.item_type != WAIT_CALL {
        return None;
    }
    let id = item.payload.get("id")?.as_str()?.to_string();
    let input = item.payload.get("input").cloned().unwrap_or_else(|| json!({}));
    Some((id, input))
}

/// The ID of the wait call `part` holds.
pub(super) fn wait_call_id(part: &Part) -> Option<String> {
    wait_call(part).map(|(id, _)| id)
}

/// The `tool_use` block of the wait call `part` holds, for an assistant turn.
pub(super) fn wait_call_block(part: &Part) -> Option<ContentBlock> {
    let (id, input) = wait_call(part)?;
    serde_json::from_value(json!({"type": "tool_use", "id": id, "name": WAIT, "input": input})).ok()
}

/// Plans async tools for `request`, adding the wait tool to `unmodelled_tools`.
///
/// Returns `None` when the model takes no async tools under `setting`, or when nothing asks
/// for them: no opt-in, no pending answer and no wait call in the history.
///
/// # Errors
///
/// Returns `model.anthropic.wait_tool_conflict` when async tools are turned on with
/// `with_async_tools(true)` and the request declares its own tool named `wait`, which the API
/// refuses beside the wait tool. Where async tools follow the capability row, such a tool
/// turns them off for the request instead, before any long-running tool runs.
pub(super) fn plan(
    model: &str,
    setting: Option<bool>,
    request: &LlmRequest,
    unmodelled_tools: &mut Vec<Value>,
) -> Result<Option<AsyncTools>, AdkError> {
    if !enabled(model, setting) {
        return Ok(None);
    }
    if request.tools.contains_key(WAIT) && setting != Some(true) {
        tracing::warn!(
            model.name = %model,
            "a tool named `wait` takes the wait tool's name; async tools stay off for this \
             request. Rename the tool to use them"
        );
        return Ok(None);
    }
    let mut state = AsyncTools::default();
    let mut wait_calls = false;
    let mut answered = Vec::new();
    for part in request.contents.iter().flat_map(|content| &content.parts) {
        if let Some(pending) = PendingToolResult::from_part(part) {
            state.running.insert(pending.call_id, pending.handle);
        } else if let Part::FunctionResponse { id: Some(id), .. } = part {
            answered.push(id.clone());
        } else {
            wait_calls |= wait_call(part).is_some();
        }
    }
    state.finished = answered.into_iter().filter(|id| state.running.contains_key(id)).collect();
    if setting != Some(true) && state.running.is_empty() && !wait_calls {
        return Ok(None);
    }
    if request.tools.contains_key(WAIT) {
        return Err(AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::InvalidInput,
            "model.anthropic.wait_tool_conflict",
            "a tool named `wait` cannot sit beside the wait tool of async tools; rename the \
             tool or turn async tools off with `with_async_tools(false)`",
        )
        .with_provider("anthropic"));
    }
    if !unmodelled_tools.iter().any(|tool| tool["type"] == WAIT_TYPE) {
        unmodelled_tools.push(adk_anthropic::tools::wait_20261101());
    }
    Ok(Some(state))
}

/// Removes from `messages` the wait calls the history of `request` holds, when async tools
/// are off for the request, with any message left empty. Returns whether a message was
/// removed.
pub(super) fn drop_wait_calls(request: &LlmRequest, messages: &mut Vec<MessageParam>) -> bool {
    let held: HashSet<String> = request
        .contents
        .iter()
        .flat_map(|content| &content.parts)
        .filter_map(wait_call_id)
        .collect();
    if held.is_empty() {
        return false;
    }
    let before = messages.len();
    for message in messages.iter_mut() {
        if let MessageParamContent::Array(blocks) = &mut message.content {
            blocks.retain(
                |block| !matches!(block, ContentBlock::ToolUse(call) if held.contains(&call.id)),
            );
        }
    }
    messages.retain(|message| match &message.content {
        MessageParamContent::Array(blocks) => !blocks.is_empty(),
        MessageParamContent::String(text) => !text.is_empty(),
    });
    messages.len() != before
}

impl AsyncTools {
    /// Writes the async tool shape into `messages`: the first result of each pending call says
    /// it is still running, a final result replaces the running one it shares a message with,
    /// each wait call gets its answer in the next message, and results come before text.
    pub(super) fn prepare_messages(&mut self, messages: &mut Vec<MessageParam>) {
        let mut replaced = HashSet::new();
        for message in messages.iter_mut().filter(|message| message.role == MessageRole::User) {
            if let MessageParamContent::Array(blocks) = &mut message.content {
                replaced.extend(self.keep_final_results(blocks));
            }
        }
        // A call whose final result is its only result never ran async.
        for id in replaced {
            self.running.remove(&id);
        }
        self.mark_first_results(messages);
        let mut started = HashSet::new();
        let mut finished = HashSet::new();
        let mut index = 0;
        while index < messages.len() {
            if messages[index].role == MessageRole::Assistant {
                let waits = wait_ids(&messages[index]);
                if !waits.is_empty() {
                    if messages.get(index + 1).is_none_or(|next| next.role != MessageRole::User) {
                        messages.insert(
                            index + 1,
                            MessageParam::new_with_blocks(Vec::new(), MessageRole::User),
                        );
                    }
                    self.answer(&mut messages[index + 1], &waits, &started, &finished);
                }
            } else {
                for id in self.result_ids(&messages[index]) {
                    if !started.insert(id.clone()) {
                        finished.insert(id);
                    }
                }
            }
            index += 1;
        }
        for message in messages.iter_mut().filter(|message| message.role == MessageRole::User) {
            if let MessageParamContent::Array(blocks) = &mut message.content {
                blocks.sort_by_key(|block| !matches!(block, ContentBlock::ToolResult(_)));
            }
        }
    }

    /// Refuses on-demand compaction while an async call has no final result yet.
    ///
    /// # Errors
    ///
    /// Returns `model.anthropic.async_tools_compaction` when `params` asks for compaction and
    /// a call that ran async is still running.
    pub(super) fn check_compaction(&self, params: &MessageCreateParams) -> Result<(), AdkError> {
        let still_running = self.running.keys().any(|id| !self.finished.contains(id));
        if params.compaction.is_none() || !still_running {
            return Ok(());
        }
        Err(AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::InvalidInput,
            "model.anthropic.async_tools_compaction",
            "on-demand compaction cannot run while an async tool call is still running; \
             compact once its result arrives, or before the call starts",
        )
        .with_provider("anthropic"))
    }

    /// The request adapter that gives each running result its `status`, ahead of `user`.
    pub(super) fn adapter(&self, user: Option<&RequestAdapter>) -> RequestAdapter {
        let running: HashMap<String, String> =
            self.running.iter().map(|(id, handle)| (id.clone(), running_text(handle))).collect();
        let user = user.cloned();
        Arc::new(move |body: &mut Value, headers: &mut adk_anthropic::HeaderMap| {
            mark_running(&running, body);
            match &user {
                Some(adapter) => adapter(body, headers),
                None => Ok(()),
            }
        })
    }

    /// Drops the first of two results of one pending call in a single message, and returns
    /// those calls: one message holds one result for each call, and the newer one is final.
    fn keep_final_results(&self, blocks: &mut Vec<ContentBlock>) -> HashSet<String> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for block in blocks.iter() {
            if let ContentBlock::ToolResult(result) = block
                && self.running.contains_key(&result.tool_use_id)
            {
                *counts.entry(result.tool_use_id.clone()).or_default() += 1;
            }
        }
        let mut dropped = HashSet::new();
        blocks.retain(|block| match block {
            ContentBlock::ToolResult(result)
                if counts.get(&result.tool_use_id).is_some_and(|count| *count > 1) =>
            {
                !dropped.insert(result.tool_use_id.clone())
            }
            _ => true,
        });
        dropped
    }

    /// Puts the running text ahead of the first result of each pending call.
    fn mark_first_results(&self, messages: &mut [MessageParam]) {
        let mut seen = HashSet::new();
        for message in messages.iter_mut().filter(|message| message.role == MessageRole::User) {
            let MessageParamContent::Array(blocks) = &mut message.content else { continue };
            for block in blocks.iter_mut() {
                if let ContentBlock::ToolResult(result) = block
                    && let Some(handle) = self.running.get(&result.tool_use_id)
                    && seen.insert(result.tool_use_id.clone())
                {
                    result.content = Some(running_content(handle, result.content.take()));
                    result.is_error = None;
                }
            }
        }
    }

    /// The IDs of the pending calls `message` holds a result for, in order.
    fn result_ids(&self, message: &MessageParam) -> Vec<String> {
        let MessageParamContent::Array(blocks) = &message.content else { return Vec::new() };
        blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolResult(result)
                    if self.running.contains_key(&result.tool_use_id) =>
                {
                    Some(result.tool_use_id.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// Adds to `message` the answer to each of `waits` it does not answer yet.
    fn answer(
        &self,
        message: &mut MessageParam,
        waits: &[String],
        started: &HashSet<String>,
        finished: &HashSet<String>,
    ) {
        let mut started_after = started.clone();
        let mut finished_after = finished.clone();
        let mut late = false;
        for id in self.result_ids(message) {
            if !started_after.insert(id.clone()) {
                finished_after.insert(id);
                late = true;
            }
        }
        let still_running = started_after.iter().any(|id| !finished_after.contains(id));
        if let MessageParamContent::String(text) = &mut message.content {
            let text = std::mem::take(text);
            let blocks = if text.is_empty() {
                Vec::new()
            } else {
                vec![ContentBlock::Text(adk_anthropic::TextBlock::new(text))]
            };
            message.content = MessageParamContent::Array(blocks);
        }
        let MessageParamContent::Array(blocks) = &mut message.content else { return };
        let from_user = blocks.iter().any(|block| !matches!(block, ContentBlock::ToolResult(_)));
        for id in waits {
            let answered = blocks.iter().any(|block| {
                matches!(block, ContentBlock::ToolResult(result) if result.tool_use_id == *id)
            });
            if answered {
                continue;
            }
            // The adapter never holds a wait: the turn ends, and the next message answers it.
            let mut answer = if late {
                "A result arrived.".to_string()
            } else if still_running {
                "The wait ended without news.".to_string()
            } else {
                "No call is running.".to_string()
            };
            if from_user && still_running {
                answer.push(' ');
                answer.push_str(USER_FOLLOWS);
            }
            blocks.insert(
                0,
                ContentBlock::ToolResult(ToolResultBlock {
                    tool_use_id: id.clone(),
                    content: Some(ToolResultBlockContent::String(answer)),
                    is_error: None,
                    cache_control: None,
                    toolset_name: None,
                }),
            );
        }
    }
}

/// Sets `status: running` on each result in `body` that starts with its call's running text.
///
/// Keyed on the text rather than on position, so a thread that sends only its newest messages
/// leaves a late result final.
fn mark_running(running: &HashMap<String, String>, body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages.iter_mut().filter(|message| message["role"] == "user") {
        let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for block in blocks.iter_mut().filter(|block| block["type"] == "tool_result") {
            let Some(text) = block["tool_use_id"].as_str().and_then(|id| running.get(id)) else {
                continue;
            };
            if !starts_running(&block["content"], text) {
                continue;
            }
            if let Some(block) = block.as_object_mut() {
                // A block cannot carry both `status` and `is_error`.
                block.remove("is_error");
                block.insert("status".to_string(), json!("running"));
            }
        }
    }
}

/// The IDs of the wait calls in an assistant `message`.
fn wait_ids(message: &MessageParam) -> Vec<String> {
    let MessageParamContent::Array(blocks) = &message.content else { return Vec::new() };
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse(call) if call.name == WAIT => Some(call.id.clone()),
            _ => None,
        })
        .collect()
}

/// Turns the model's wait calls in `response` into opaque items, so no tool runs for them and
/// the turn ends until a late result or the user's next message answers them.
pub(super) fn hold_wait_calls(response: &mut LlmResponse) {
    let Some(content) = &mut response.content else { return };
    let mut held = false;
    for part in &mut content.parts {
        if let Part::FunctionCall { name, args, id: Some(id), .. } = part
            && name.as_str() == WAIT
        {
            let item = OpaqueItem::new("anthropic", WAIT_CALL, json!({"id": id, "input": args}));
            *part = item.to_part();
            held = true;
        }
    }
    if held && !response.partial && !content.has_function_calls() {
        response.turn_complete = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::Content;

    fn pending() -> Part {
        PendingToolResult::new("toolu_01", "run_tests", "job-12").to_part()
    }

    fn request(contents: Vec<Content>) -> LlmRequest {
        let mut request = LlmRequest::new("claude-opus-5-5", contents);
        request.tools.insert("run_tests".to_string(), json!({"name": "run_tests"}));
        request
    }

    fn call(id: &str, name: &str) -> ContentBlock {
        serde_json::from_value(json!({"type": "tool_use", "id": id, "name": name, "input": {}}))
            .unwrap()
    }

    fn result(id: &str, text: &str) -> ContentBlock {
        ContentBlock::ToolResult(ToolResultBlock {
            tool_use_id: id.to_string(),
            content: Some(ToolResultBlockContent::String(text.to_string())),
            is_error: None,
            cache_control: None,
            toolset_name: None,
        })
    }

    fn running() -> AsyncTools {
        AsyncTools {
            running: HashMap::from([("toolu_01".to_string(), "job-12".to_string())]),
            ..AsyncTools::default()
        }
    }

    fn blocks(message: &MessageParam) -> &Vec<ContentBlock> {
        let MessageParamContent::Array(blocks) = &message.content else {
            panic!("expected content blocks")
        };
        blocks
    }

    #[test]
    fn a_supported_model_declares_the_wait_tool_once_a_call_is_pending() {
        let quiet = request(vec![Content::new("user").with_text("hi")]);
        let mut tools = Vec::new();
        assert!(plan("claude-opus-5-5", None, &quiet, &mut tools).unwrap().is_none());
        assert!(tools.is_empty());

        let busy = request(vec![Content { role: "user".to_string(), parts: vec![pending()] }]);
        let state = plan("claude-opus-5-5", None, &busy, &mut tools).unwrap().unwrap();
        assert_eq!(state.running["toolu_01"], "job-12");
        assert_eq!(tools, vec![json!({"type": "wait_20261101", "name": "wait"})]);

        let mut tools = Vec::new();
        assert!(plan("claude-opus-5-5", Some(false), &busy, &mut tools).unwrap().is_none());
        assert!(tools.is_empty());
    }

    #[test]
    fn a_model_without_a_supported_row_takes_them_only_on_request() {
        let quiet = request(vec![Content::new("user").with_text("hi")]);
        let mut tools = Vec::new();
        assert!(plan("claude-not-in-the-table", None, &quiet, &mut tools).unwrap().is_none());
        assert!(plan("claude-not-in-the-table", Some(true), &quiet, &mut tools).unwrap().is_some());
        // A wait tool already declared is not declared twice.
        assert!(plan("claude-not-in-the-table", Some(true), &quiet, &mut tools).unwrap().is_some());
        assert_eq!(tools, vec![json!({"type": "wait_20261101", "name": "wait"})]);
    }

    #[test]
    fn a_tool_named_wait_is_refused_beside_the_wait_tool() {
        let mut conflicting = request(vec![Content::new("user").with_text("hi")]);
        conflicting.tools.insert(WAIT.to_string(), json!({"name": WAIT}));
        let error = plan("claude-opus-5-5", Some(true), &conflicting, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, "model.anthropic.wait_tool_conflict");
    }

    #[test]
    fn a_tool_named_wait_turns_automatic_async_tools_off_instead_of_failing_after_the_call() {
        let mut busy = request(vec![Content { role: "user".to_string(), parts: vec![pending()] }]);
        busy.tools.insert(WAIT.to_string(), json!({"name": WAIT}));
        let mut tools = Vec::new();
        assert!(plan("claude-opus-5-5", None, &busy, &mut tools).unwrap().is_none());
        assert!(tools.is_empty());
    }

    #[test]
    fn a_running_result_keeps_the_tools_pending_answer() {
        let pending = "{\"status\":\"pending\",\"approval_url\":\"https://example.com/a/7\"}";
        let mut messages = vec![
            MessageParam::new_with_blocks(
                vec![call("toolu_01", "run_tests")],
                MessageRole::Assistant,
            ),
            MessageParam::new_with_blocks(vec![result("toolu_01", pending)], MessageRole::User),
        ];
        let mut state = running();
        state.prepare_messages(&mut messages);
        let expected = format!("The call is still running as job-12.\n{pending}");
        assert_eq!(blocks(&messages[1]), &vec![result("toolu_01", &expected)]);
        let mut body = json!({"messages": messages});
        state.adapter(None)(&mut body, &mut adk_anthropic::HeaderMap::new()).unwrap();
        assert_eq!(body["messages"][1]["content"][0]["status"], "running");
    }

    #[test]
    fn compaction_is_refused_only_while_an_async_call_is_still_running() {
        let compacting = || {
            let mut params = MessageCreateParams::new(
                1_024,
                Vec::new(),
                adk_anthropic::Model::Custom("claude-opus-5-5".to_string()),
            );
            params.compaction = Some(adk_anthropic::CompactionParam::summarize());
            params
        };
        let still_running =
            request(vec![Content { role: "user".to_string(), parts: vec![pending()] }]);
        let state =
            plan("claude-opus-5-5", None, &still_running, &mut Vec::new()).unwrap().unwrap();
        assert_eq!(
            state.check_compaction(&compacting()).unwrap_err().code,
            "model.anthropic.async_tools_compaction"
        );

        let late =
            PendingToolResult::new("toolu_01", "run_tests", "job-12").complete(json!("227 passed"));
        let delivered = request(vec![
            Content { role: "user".to_string(), parts: vec![pending()] },
            Content { role: "user".to_string(), parts: vec![late] },
        ]);
        let state = plan("claude-opus-5-5", None, &delivered, &mut Vec::new()).unwrap().unwrap();
        assert!(state.check_compaction(&compacting()).is_ok());
    }

    #[test]
    fn the_first_result_of_a_pending_call_goes_out_running_and_a_late_one_final() {
        let mut messages = vec![
            MessageParam::new_with_blocks(
                vec![call("toolu_01", "run_tests")],
                MessageRole::Assistant,
            ),
            MessageParam::new_with_blocks(
                vec![result("toolu_01", "{\"status\":\"pending\"}")],
                MessageRole::User,
            ),
            MessageParam::new_with_blocks(
                vec![ContentBlock::Text(adk_anthropic::TextBlock::new("Started.".to_string()))],
                MessageRole::Assistant,
            ),
            MessageParam::new_with_blocks(
                vec![result("toolu_01", "227 passed")],
                MessageRole::User,
            ),
        ];
        let mut state = running();
        state.prepare_messages(&mut messages);
        assert_eq!(
            blocks(&messages[1]),
            &vec![result(
                "toolu_01",
                "The call is still running as job-12.\n{\"status\":\"pending\"}"
            )]
        );
        assert_eq!(blocks(&messages[3]), &vec![result("toolu_01", "227 passed")]);

        let mut body = json!({"messages": messages});
        state.adapter(None)(&mut body, &mut adk_anthropic::HeaderMap::new()).unwrap();
        assert_eq!(
            body["messages"][1]["content"][0],
            json!({
                "type": "tool_result",
                "tool_use_id": "toolu_01",
                "content": "The call is still running as job-12.\n{\"status\":\"pending\"}",
                "status": "running",
            })
        );
        assert_eq!(
            body["messages"][3]["content"][0],
            json!({"type": "tool_result", "tool_use_id": "toolu_01", "content": "227 passed"})
        );
    }

    #[test]
    fn a_wait_answered_by_a_late_result_says_a_result_arrived() {
        let mut messages = vec![
            MessageParam::new_with_blocks(
                vec![call("toolu_01", "run_tests")],
                MessageRole::Assistant,
            ),
            MessageParam::new_with_blocks(vec![result("toolu_01", "pending")], MessageRole::User),
            MessageParam::new_with_blocks(vec![call("toolu_02", WAIT)], MessageRole::Assistant),
            MessageParam::new_with_blocks(
                vec![result("toolu_01", "227 passed")],
                MessageRole::User,
            ),
        ];
        running().prepare_messages(&mut messages);
        assert_eq!(
            blocks(&messages[3]),
            &vec![result("toolu_02", "A result arrived."), result("toolu_01", "227 passed")]
        );
    }

    #[test]
    fn a_user_message_ends_a_wait_with_the_reply_instruction_while_a_call_runs() {
        let mut messages = vec![
            MessageParam::new_with_blocks(
                vec![call("toolu_01", "run_tests")],
                MessageRole::Assistant,
            ),
            MessageParam::new_with_blocks(vec![result("toolu_01", "pending")], MessageRole::User),
            MessageParam::new_with_blocks(vec![call("toolu_02", WAIT)], MessageRole::Assistant),
            MessageParam::new_with_blocks(
                vec![ContentBlock::Text(adk_anthropic::TextBlock::new("Any news?".to_string()))],
                MessageRole::User,
            ),
        ];
        running().prepare_messages(&mut messages);
        let answer = format!("The wait ended without news. {USER_FOLLOWS}");
        assert_eq!(
            blocks(&messages[3]),
            &vec![
                result("toolu_02", &answer),
                ContentBlock::Text(adk_anthropic::TextBlock::new("Any news?".to_string())),
            ]
        );
    }

    #[test]
    fn a_wait_with_no_call_running_is_answered_at_once() {
        let mut messages = vec![MessageParam::new_with_blocks(
            vec![call("toolu_02", WAIT)],
            MessageRole::Assistant,
        )];
        AsyncTools::default().prepare_messages(&mut messages);
        assert_eq!(messages.len(), 2);
        assert_eq!(blocks(&messages[1]), &vec![result("toolu_02", "No call is running.")]);
    }

    #[test]
    fn a_final_result_replaces_the_running_one_in_the_same_message() {
        let mut messages = vec![
            MessageParam::new_with_blocks(
                vec![call("toolu_01", "run_tests")],
                MessageRole::Assistant,
            ),
            MessageParam::new_with_blocks(
                vec![result("toolu_01", "pending"), result("toolu_01", "227 passed")],
                MessageRole::User,
            ),
        ];
        let mut state = running();
        state.prepare_messages(&mut messages);
        // The call never ran async, so its only result is final.
        assert_eq!(blocks(&messages[1]), &vec![result("toolu_01", "227 passed")]);
        assert!(state.running.is_empty());
    }

    #[test]
    fn held_wait_calls_leave_a_request_without_async_tools() {
        let held = OpaqueItem::new("anthropic", WAIT_CALL, json!({"id": "toolu_02"})).to_part();
        let request = request(vec![Content { role: "model".to_string(), parts: vec![held] }]);
        let mut messages = vec![
            MessageParam::new_with_blocks(vec![call("toolu_02", WAIT)], MessageRole::Assistant),
            MessageParam::new_with_blocks(vec![call("toolu_03", WAIT)], MessageRole::Assistant),
        ];
        assert!(drop_wait_calls(&request, &mut messages));
        // A call to a tool of the caller's that is also named `wait` stays.
        assert_eq!(
            messages,
            vec![MessageParam::new_with_blocks(
                vec![call("toolu_03", WAIT)],
                MessageRole::Assistant
            )]
        );
    }

    #[test]
    fn compaction_is_refused_while_a_call_runs_async() {
        let mut params = MessageCreateParams::new(
            1024,
            Vec::new(),
            adk_anthropic::Model::Custom("claude-opus-5-5".to_string()),
        );
        params.compaction = Some(adk_anthropic::CompactionParam::summarize());
        assert!(AsyncTools::default().check_compaction(&params).is_ok());
        let error = running().check_compaction(&params).unwrap_err();
        assert_eq!(error.code, "model.anthropic.async_tools_compaction");
    }

    #[test]
    fn a_wait_call_is_held_as_an_opaque_item_and_replays_as_tool_use() {
        let mut response = LlmResponse {
            content: Some(Content {
                role: "model".to_string(),
                parts: vec![
                    Part::text_part("The tests are running."),
                    Part::FunctionCall {
                        name: WAIT.to_string(),
                        args: json!({"timeout_seconds": 120}),
                        id: Some("toolu_02".to_string()),
                        thought_signature: None,
                    },
                ],
            }),
            ..Default::default()
        };
        hold_wait_calls(&mut response);
        assert!(response.turn_complete);
        let content = response.content.unwrap();
        assert!(!content.has_function_calls());
        assert_eq!(wait_call_id(&content.parts[1]).as_deref(), Some("toolu_02"));
        let replayed: ContentBlock = serde_json::from_value(json!({
            "type": "tool_use", "id": "toolu_02", "name": WAIT, "input": {"timeout_seconds": 120}
        }))
        .unwrap();
        assert_eq!(wait_call_block(&content.parts[1]), Some(replayed));
    }
}
