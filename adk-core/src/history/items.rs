//! Items an append-only history carries that [`Part`] has no variant for (spec 3.8 §7.2):
//! configuration changes, provider items the framework does not model, and the immediate
//! answer of an async tool call.
//!
//! `Part` is exhaustive, so each item travels inside an existing variant:
//!
//! | Item | Carried as |
//! |------|------------|
//! | [`ConfigChange`] | `Part::ServerToolCall` whose payload is `{"x-adk-config-change": change}` and nothing else |
//! | [`OpaqueItem`] | `Part::ServerToolCall` whose payload is `{"x-adk-opaque": item}` and nothing else |
//! | [`PendingToolResult`] | `Part::FunctionResponse` with the call's ID, the response `{"status": "pending"}` and the annotations `{"adk": {"pending": true, "handle": handle}}` |
//!
//! | Rule | Behaviour |
//! |------|-----------|
//! | Native | Both envelopes are provider-native items ([`is_native`](super::is_native)): they reach a model only from the agent's own model turns ([`strip_native`](super::strip_native)), and never appear in another agent's context or a compaction summary |
//! | Owner only | An opaque item reaches only the provider that produced it: [`retain_replayable`](super::retain_replayable) leaves it out, with a debug log, for every other provider |
//! | Unchanged | No history function in this crate edits an envelope: a history cut keeps or drops a turn whole. A history processor or compactor keeps each envelope it keeps as it is |
//!
//! # Example
//!
//! ```rust
//! use adk_core::history::{ProviderOrigin, retain_replayable};
//! use adk_core::{Content, OpaqueItem};
//! use serde_json::json;
//!
//! let item =
//!     OpaqueItem::new("openai", "compaction", json!({ "type": "compaction", "id": "cmp_1" }));
//! let turn = Content { role: "model".into(), parts: vec![item.to_part()] };
//!
//! let mut for_openai = vec![turn.clone()];
//! retain_replayable(&mut for_openai, &ProviderOrigin::new("openai", "gpt-6.3-astra"));
//! assert_eq!(OpaqueItem::from_part(&for_openai[0].parts[0]), Some(item));
//!
//! let mut for_gemini = vec![turn];
//! retain_replayable(&mut for_gemini, &ProviderOrigin::new("gemini", "gemini-3.8-flash"));
//! assert!(for_gemini.is_empty());
//! ```

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{EffortLevel, FunctionResponseData, Part};

/// The namespace of the framework's own keys in a part's annotations.
const ANNOTATION_NAMESPACE: &str = "adk";

/// The item inside `part` when it is a `ServerToolCall` envelope under `marker`.
pub(super) fn envelope<'a>(part: &'a Part, marker: &str) -> Option<&'a Value> {
    let Part::ServerToolCall { server_tool_call } = part else { return None };
    let object = server_tool_call.as_object()?;
    // An envelope is the marker alone; a provider payload that merely holds the key is not one.
    if object.len() != 1 {
        return None;
    }
    object.get(marker)
}

fn wrap(marker: &str, item: Value) -> Part {
    let mut object = Map::new();
    object.insert(marker.to_string(), item);
    Part::ServerToolCall { server_tool_call: Value::Object(object) }
}

/// A provider item the framework does not model, kept in history and replayed unchanged.
///
/// A client that decodes a response item it has no mapping for — a new OpenAI Responses item
/// type, an Anthropic content block it does not know, a DeepSeek server tool call with its
/// signature — keeps it as an `OpaqueItem` instead of failing the turn or dropping it, and sends
/// it back as it was when the conversation returns to the same provider. No other provider
/// receives it ([`retain_replayable`](super::retain_replayable)).
///
/// [`to_part`](Self::to_part) builds the history part that carries it: a `Part::ServerToolCall`
/// whose payload is `{"x-adk-opaque": item}` and nothing else.
///
/// # Example
///
/// ```rust
/// use adk_core::OpaqueItem;
/// use serde_json::json;
///
/// let item = OpaqueItem::new(
///     "openai",
///     "compaction",
///     json!({ "type": "compaction", "id": "cmp_1", "encrypted_content": "gAAAAB" }),
/// );
/// let part = item.to_part();
/// assert_eq!(
///     serde_json::to_value(&part).unwrap()["server_tool_call"][OpaqueItem::MARKER]["item_type"],
///     "compaction"
/// );
/// assert_eq!(OpaqueItem::from_part(&part), Some(item));
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpaqueItem {
    /// The client family that decoded the item, as its
    /// [`ProviderOrigin`](super::ProviderOrigin) names it (`"openai"`, `"anthropic"`,
    /// `"deepseek"`, ...).
    pub provider: String,
    /// The item's type as the provider names it, such as `compaction` or `tool_search_call`.
    pub item_type: String,
    /// The item as the provider sent it.
    pub payload: Value,
}

impl OpaqueItem {
    /// The key of the envelope in a `Part::ServerToolCall` payload.
    pub const MARKER: &'static str = "x-adk-opaque";

    /// An item of type `item_type` that `provider` sent as `payload`.
    ///
    /// `provider` is the name the decoding client gives
    /// [`ProviderOrigin`](super::ProviderOrigin), so the item replays to that client.
    pub fn new(provider: impl Into<String>, item_type: impl Into<String>, payload: Value) -> Self {
        Self { provider: provider.into(), item_type: item_type.into(), payload }
    }

    /// The history part that carries this item.
    pub fn to_part(&self) -> Part {
        let item = serde_json::to_value(self)
            .expect("an opaque item serializes: its fields are strings and a JSON value");
        wrap(Self::MARKER, item)
    }

    /// The item `part` carries, or `None` when `part` is not an opaque item's envelope.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{OpaqueItem, Part};
    /// use serde_json::json;
    ///
    /// // A provider payload that merely holds the key is not an envelope.
    /// let payload = json!({ "x-adk-opaque": {}, "type": "web_search_call" });
    /// assert_eq!(OpaqueItem::from_part(&Part::ServerToolCall { server_tool_call: payload }), None);
    /// assert_eq!(OpaqueItem::from_part(&Part::text_part("hello")), None);
    /// ```
    pub fn from_part(part: &Part) -> Option<Self> {
        envelope(part, Self::MARKER).and_then(|item| Self::deserialize(item).ok())
    }
}

/// A change to the declared tools within a [`ConfigChange`].
///
/// Each declaration is a tool's JSON declaration, as [`Tool::declaration`](crate::Tool::declaration)
/// returns it.
///
/// # Example
///
/// ```rust
/// use adk_core::ToolSetChange;
/// use serde_json::json;
///
/// let change = ToolSetChange::Incremental {
///     add: vec![json!({ "name": "refund", "description": "Refund an order." })],
///     remove: vec!["lookup".to_string()],
/// };
/// assert_eq!(
///     serde_json::to_value(&change).unwrap(),
///     json!({ "incremental": {
///         "add": [{ "name": "refund", "description": "Refund an order." }],
///         "remove": ["lookup"],
///     } })
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolSetChange {
    /// The declared tools become exactly these declarations.
    Replace(Vec<Value>),
    /// The tools in `add` join the declared tools and the tools named in `remove` leave them.
    Incremental {
        /// Declarations of the tools added.
        #[serde(default)]
        add: Vec<Value>,
        /// Names of the tools removed.
        #[serde(default)]
        remove: Vec<String>,
    },
}

/// A change to the model's configuration in the middle of a conversation: its tools, its
/// reasoning effort, or its output format.
///
/// The change is recorded in history where it happens, so a conversation replayed without
/// provider-side storage sends the same sequence again. Providers take it as OpenAI's
/// `configuration_update` item, Anthropic's mid-conversation system message and tool changes,
/// or DeepSeek's `tool_addition`; each client maps it to its own wire form or leaves it out.
///
/// [`to_part`](Self::to_part) builds the history part that carries it: a `Part::ServerToolCall`
/// whose payload is `{"x-adk-config-change": change}` and nothing else. Like every
/// provider-native item, it reaches a model only from the agent's own model turns, so a user, a
/// peer or another agent cannot change an agent's tools by writing one.
///
/// # Example
///
/// ```rust
/// use adk_core::{ConfigChange, EffortLevel, ToolSetChange};
/// use serde_json::json;
///
/// let change = ConfigChange::new()
///     .with_tools(ToolSetChange::Incremental {
///         add: vec![json!({ "name": "refund", "description": "Refund an order." })],
///         remove: vec![],
///     })
///     .with_effort(EffortLevel::High);
/// assert_eq!(change.effort, Some(EffortLevel::High));
///
/// let part = change.to_part();
/// assert_eq!(ConfigChange::from_part(&part), Some(change));
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct ConfigChange {
    /// The change to the declared tools.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolSetChange>,
    /// The reasoning effort from here on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortLevel>,
    /// The output format from here on: a JSON Schema the response matches, in the form
    /// `GenerateContentConfig::response_schema` takes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_format: Option<Value>,
}

impl ConfigChange {
    /// The key of the envelope in a `Part::ServerToolCall` payload.
    pub const MARKER: &'static str = "x-adk-config-change";

    /// A change that changes nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Changes the declared tools.
    pub fn with_tools(mut self, tools: ToolSetChange) -> Self {
        self.tools = Some(tools);
        self
    }

    /// Changes the reasoning effort.
    pub fn with_effort(mut self, effort: impl Into<EffortLevel>) -> Self {
        self.effort = Some(effort.into());
        self
    }

    /// Changes the output format to the JSON Schema `schema`.
    pub fn with_output_format(mut self, schema: Value) -> Self {
        self.output_format = Some(schema);
        self
    }

    /// The history part that carries this change.
    pub fn to_part(&self) -> Part {
        let change = serde_json::to_value(self)
            .expect("a configuration change serializes: its fields are enums and JSON values");
        wrap(Self::MARKER, change)
    }

    /// The change `part` carries, or `None` when `part` is not a configuration change's
    /// envelope.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{ConfigChange, OpaqueItem};
    /// use serde_json::json;
    ///
    /// let opaque = OpaqueItem::new("openai", "compaction", json!({ "type": "compaction" }));
    /// assert_eq!(ConfigChange::from_part(&opaque.to_part()), None);
    /// assert_eq!(ConfigChange::from_part(&ConfigChange::new().to_part()), Some(ConfigChange::new()));
    /// ```
    pub fn from_part(part: &Part) -> Option<Self> {
        envelope(part, Self::MARKER).and_then(|change| Self::deserialize(change).ok())
    }
}

/// The immediate answer to an async tool call: the call is still running, and its result
/// arrives later under the same call ID.
///
/// A model whose provider runs tools asynchronously goes on with its turn while a long-running
/// tool works. An agent records this part as the call's response in the meantime, and delivers
/// the tool's result later as the function response [`complete`](Self::complete) builds, with
/// the same call ID and tool name.
///
/// [`to_part`](Self::to_part) builds a `Part::FunctionResponse` with the call's ID, the response
/// `{"status": "pending"}` and the annotations `{"adk": {"pending": true, "handle": handle}}`. A
/// provider without async tools reads it as a tool result saying the call is still running.
///
/// A long-running tool says its call is still running by answering
/// [`running_answer`](Self::running_answer): `{"status": "pending", "handle": handle}`. Any
/// other answer, of a long-running tool too, is the call's final result.
///
/// # Example
///
/// ```rust
/// use adk_core::{Part, PendingToolResult};
/// use serde_json::json;
///
/// let pending = PendingToolResult::new("call_7", "render_video", "task-42");
/// let part = pending.to_part();
/// assert_eq!(PendingToolResult::from_part(&part), Some(pending.clone()));
///
/// let done = pending.complete(json!({ "url": "https://example.com/video.mp4" }));
/// assert!(matches!(
///     &done,
///     Part::FunctionResponse { id: Some(id), annotations: None, .. } if id == "call_7"
/// ));
/// assert_eq!(PendingToolResult::from_part(&done), None);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PendingToolResult {
    /// The ID of the call this answers; the result arrives under the same ID.
    pub call_id: String,
    /// The name of the tool called.
    pub name: String,
    /// The identifier the runtime gives the running call, such as a task ID, to deliver its
    /// result by.
    pub handle: String,
}

impl PendingToolResult {
    /// The `status` of the response a pending part carries.
    pub const STATUS: &'static str = "pending";

    /// The pending answer to the call `call_id` of the tool `name`, running as `handle`.
    pub fn new(
        call_id: impl Into<String>,
        name: impl Into<String>,
        handle: impl Into<String>,
    ) -> Self {
        Self { call_id: call_id.into(), name: name.into(), handle: handle.into() }
    }

    /// The answer a long-running tool returns when its call is still running as `handle`, and
    /// its result is delivered later under the call's ID.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::PendingToolResult;
    /// use serde_json::json;
    ///
    /// let answer = PendingToolResult::running_answer("task-42");
    /// assert_eq!(answer, json!({ "status": "pending", "handle": "task-42" }));
    /// assert_eq!(PendingToolResult::handle_in(&answer), Some("task-42"));
    /// // An answer without both is final.
    /// assert_eq!(PendingToolResult::handle_in(&json!({ "status": "pending" })), None);
    /// assert_eq!(PendingToolResult::handle_in(&json!({ "task_id": "task-42" })), None);
    /// ```
    pub fn running_answer(handle: impl Into<String>) -> Value {
        serde_json::json!({ "status": Self::STATUS, "handle": handle.into() })
    }

    /// The handle a tool's `answer` says its call is still running as, or `None` when the
    /// answer is final: an answer is pending only when it carries both `"status": "pending"`
    /// and a string `handle`, as [`running_answer`](Self::running_answer) builds.
    pub fn handle_in(answer: &Value) -> Option<&str> {
        if answer.get("status").and_then(Value::as_str) != Some(Self::STATUS) {
            return None;
        }
        answer.get("handle")?.as_str()
    }

    /// The history part that records the call as pending.
    pub fn to_part(&self) -> Part {
        let response = serde_json::json!({ "status": Self::STATUS });
        let annotations = serde_json::json!({
            ANNOTATION_NAMESPACE: { "pending": true, "handle": self.handle },
        });
        Part::FunctionResponse {
            function_response: FunctionResponseData::new(self.name.clone(), response),
            id: Some(self.call_id.clone()),
            annotations: Some(annotations),
        }
    }

    /// The pending call `part` records, or `None` when `part` is not a pending answer.
    ///
    /// A function response is pending when it has a call ID and its annotations carry
    /// `{"adk": {"pending": true, "handle": handle}}`.
    pub fn from_part(part: &Part) -> Option<Self> {
        let Part::FunctionResponse {
            function_response,
            id: Some(call_id),
            annotations: Some(annotations),
        } = part
        else {
            return None;
        };
        let mark = annotations.get(ANNOTATION_NAMESPACE)?;
        if mark.get("pending").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let handle = mark.get("handle")?.as_str()?;
        Some(Self::new(call_id.clone(), function_response.name.clone(), handle))
    }

    /// The function response that delivers the call's `result`: the same call ID and tool
    /// name, and no pending mark.
    ///
    /// A result that carries `inline_data` or `file_data` keeps them, as
    /// [`FunctionResponseData::from_tool_result`] reads them.
    pub fn complete(&self, result: Value) -> Part {
        Part::FunctionResponse {
            function_response: FunctionResponseData::from_tool_result(self.name.clone(), result),
            id: Some(self.call_id.clone()),
            annotations: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Content;
    use crate::history::{is_native, other_agent_context, strip_native};
    use crate::intra_compaction::render_part_for_summary;
    use serde_json::json;

    fn compaction() -> OpaqueItem {
        OpaqueItem::new(
            "openai",
            "compaction",
            json!({ "type": "compaction", "id": "cmp_1", "encrypted_content": "gAAAAB" }),
        )
    }

    fn tool_change() -> ConfigChange {
        ConfigChange::new()
            .with_tools(ToolSetChange::Replace(vec![json!({ "name": "lookup" })]))
            .with_effort(EffortLevel::XHigh)
            .with_output_format(json!({ "type": "object" }))
    }

    #[test]
    fn an_opaque_item_travels_as_a_lone_envelope_in_a_server_tool_call() {
        assert_eq!(
            serde_json::to_value(compaction().to_part()).unwrap(),
            json!({ "server_tool_call": { "x-adk-opaque": {
                "provider": "openai",
                "item_type": "compaction",
                "payload": { "type": "compaction", "id": "cmp_1", "encrypted_content": "gAAAAB" },
            } } })
        );
        assert_eq!(OpaqueItem::from_part(&compaction().to_part()), Some(compaction()));
    }

    #[test]
    fn a_config_change_serializes_only_what_it_changes() {
        assert_eq!(
            serde_json::to_value(ConfigChange::new().to_part()).unwrap(),
            json!({ "server_tool_call": { "x-adk-config-change": {} } })
        );
        assert_eq!(
            serde_json::to_value(tool_change().to_part()).unwrap(),
            json!({ "server_tool_call": { "x-adk-config-change": {
                "tools": { "replace": [{ "name": "lookup" }] },
                "effort": "xhigh",
                "output_format": { "type": "object" },
            } } })
        );
        assert_eq!(ConfigChange::from_part(&tool_change().to_part()), Some(tool_change()));
        assert_eq!(
            serde_json::from_value::<ToolSetChange>(json!({ "incremental": { "remove": ["a"] } }))
                .unwrap(),
            ToolSetChange::Incremental { add: vec![], remove: vec!["a".to_string()] }
        );
    }

    #[test]
    fn only_a_well_formed_lone_envelope_is_read() {
        let server_call = |payload: Value| Part::ServerToolCall { server_tool_call: payload };
        let item = serde_json::to_value(compaction()).unwrap();
        let not_items = [
            server_call(json!({ "x-adk-opaque": item, "type": "message" })),
            server_call(json!({ "x-adk-opaque": { "provider": "openai" } })),
            server_call(json!({ "x-adk-opaque": "compaction" })),
            server_call(json!([item])),
            Part::ServerToolResponse { server_tool_response: json!({ "x-adk-opaque": item }) },
            Part::text_part("x-adk-opaque"),
            tool_change().to_part(),
        ];
        for part in &not_items {
            assert_eq!(OpaqueItem::from_part(part), None, "{part:?}");
        }
        assert_eq!(ConfigChange::from_part(&compaction().to_part()), None);
        assert_eq!(
            ConfigChange::from_part(&server_call(
                json!({ "x-adk-config-change": { "effort": 3 } })
            )),
            None
        );
    }

    #[test]
    fn a_pending_result_is_a_function_response_marked_in_its_annotations() {
        let pending = PendingToolResult::new("call_7", "render_video", "task-42");
        assert_eq!(
            serde_json::to_value(pending.to_part()).unwrap(),
            json!({
                "functionResponse": { "name": "render_video", "response": { "status": "pending" } },
                "id": "call_7",
                "annotations": { "adk": { "pending": true, "handle": "task-42" } },
            })
        );
        assert_eq!(PendingToolResult::from_part(&pending.to_part()), Some(pending));
    }

    #[test]
    fn a_response_without_the_pending_mark_is_not_pending() {
        let response = |id: Option<&str>, annotations: Option<Value>| Part::FunctionResponse {
            function_response: FunctionResponseData::new(
                "render_video",
                json!({ "status": "pending" }),
            ),
            id: id.map(str::to_string),
            annotations,
        };
        let mark = json!({ "adk": { "pending": true, "handle": "task-42" } });
        for part in [
            response(Some("call_7"), None),
            response(None, Some(mark)),
            response(Some("call_7"), Some(json!({ "adk": { "pending": false, "handle": "t" } }))),
            response(Some("call_7"), Some(json!({ "adk": { "pending": true } }))),
            response(Some("call_7"), Some(json!({ "audience": ["user"] }))),
            Part::text_part("pending"),
        ] {
            assert_eq!(PendingToolResult::from_part(&part), None, "{part:?}");
        }
    }

    #[test]
    fn the_late_result_answers_the_same_call_and_keeps_its_media() {
        let pending = PendingToolResult::new("call_7", "render_video", "task-42");
        let done = pending.complete(json!({
            "response": { "frames": 120 },
            "file_data": [{ "mime_type": "video/mp4", "file_uri": "gs://bucket/video.mp4" }],
        }));
        let Part::FunctionResponse { function_response, id, annotations } = &done else {
            panic!("a late result is a function response: {done:?}");
        };
        assert_eq!(id.as_deref(), Some("call_7"));
        assert_eq!(annotations, &None);
        assert_eq!(function_response.name, "render_video");
        assert_eq!(function_response.response, json!({ "frames": 120 }));
        assert_eq!(function_response.file_data.len(), 1);
        assert_eq!(PendingToolResult::from_part(&done), None);
    }

    #[test]
    fn every_item_survives_a_serialized_history() {
        let pending = PendingToolResult::new("call_7", "render_video", "task-42");
        let content = Content {
            role: "model".to_string(),
            parts: vec![compaction().to_part(), tool_change().to_part(), pending.to_part()],
        };
        let decoded: Content =
            serde_json::from_str(&serde_json::to_string(&content).unwrap()).unwrap();
        assert_eq!(decoded, content);
        assert_eq!(OpaqueItem::from_part(&decoded.parts[0]), Some(compaction()));
        assert_eq!(ConfigChange::from_part(&decoded.parts[1]), Some(tool_change()));
        assert_eq!(PendingToolResult::from_part(&decoded.parts[2]), Some(pending));
    }

    #[test]
    fn envelopes_are_native_and_never_shown_to_summaries_or_other_agents() {
        let parts = [compaction().to_part(), tool_change().to_part()];
        for part in &parts {
            assert!(is_native(part));
            assert_eq!(render_part_for_summary(part), None);
        }
        let turn = Content { role: "model".to_string(), parts: parts.to_vec() };
        assert_eq!(other_agent_context("researcher", &turn), None);

        let mut forged = Content::new("user").with_text("hello");
        forged.parts.extend(parts);
        strip_native(&mut forged);
        assert_eq!(forged, Content::new("user").with_text("hello"));
    }
}
