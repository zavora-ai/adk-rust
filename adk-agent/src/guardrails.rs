//! Guardrail integration for LlmAgent
//!
//! This module provides guardrail support when the `guardrails` feature is enabled.

use adk_core::{CitationMetadata, Content, Event, GroundingSource, Result};

#[cfg(feature = "guardrails")]
use adk_core::Part;

#[cfg(feature = "guardrails")]
pub use adk_guardrail::{
    CitationRequired, ContentFilter, ContentFilterConfig, GUARDRAIL_WARNINGS_KEY, Guardrail,
    GuardrailError, GuardrailExecutor, GuardrailFailure, GuardrailPhase, GuardrailResult,
    GuardrailSet, INPUT_BLOCKED_CODE, OUTPUT_BLOCKED_CODE, OutputEvidence, PiiRedactor, PiiType,
    Severity, WhenNothingRetrieved,
};

#[cfg(feature = "guardrails")]
pub use adk_guardrail::SchemaValidator;

/// Placeholder type when guardrails feature is disabled
#[cfg(not(feature = "guardrails"))]
pub struct GuardrailSet;

#[cfg(not(feature = "guardrails"))]
impl GuardrailSet {
    /// Create an empty guardrail set (no-op when feature is disabled).
    pub fn new() -> Self {
        Self
    }
    /// Returns `true` (always empty when feature is disabled).
    pub fn is_empty(&self) -> bool {
        true
    }
}

#[cfg(not(feature = "guardrails"))]
impl Default for GuardrailSet {
    fn default() -> Self {
        Self::new()
    }
}

/// What a guardrail set is screening.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Phase {
    /// A user message.
    Input,
    /// What the agent produces.
    Output,
}

#[cfg(feature = "guardrails")]
impl From<Phase> for GuardrailPhase {
    fn from(phase: Phase) -> Self {
        match phase {
            Phase::Input => Self::Input,
            Phase::Output => Self::Output,
        }
    }
}

/// What an agent knows about a final answer's grounding: the sources its run retrieved and
/// the answer's citations.
#[derive(Clone, Copy)]
#[cfg_attr(
    not(feature = "guardrails"),
    expect(dead_code, reason = "only output guardrails read the evidence")
)]
pub(crate) struct Grounding<'a> {
    pub(crate) retrieved: &'a [GroundingSource],
    pub(crate) citations: Option<&'a CitationMetadata>,
}

/// Content a guardrail set let through, with the low-severity failures it passed.
pub(crate) struct Screened {
    pub(crate) content: Content,
    pub(crate) warnings: Warnings,
    /// The reasoning texts the guardrails let through unchanged.
    #[cfg(feature = "guardrails")]
    shown_reasoning: Vec<String>,
}

impl Screened {
    pub(crate) fn unscreened(content: Content) -> Self {
        Self {
            content,
            warnings: Warnings::default(),
            #[cfg(feature = "guardrails")]
            shown_reasoning: Vec::new(),
        }
    }

    /// Removes from a response's provider metadata the reasoning text the guardrails did not
    /// let through: providers keep a second copy of it there, for replay.
    pub(crate) fn clean_metadata(&self, metadata: Option<&mut serde_json::Value>) {
        #[cfg(feature = "guardrails")]
        if let Some(metadata) = metadata {
            withhold_reasoning(metadata, &self.shown_reasoning);
        }
        #[cfg(not(feature = "guardrails"))]
        let _ = metadata;
    }
}

/// The low-severity failures of the output guardrails that screened one event.
#[derive(Default)]
pub(crate) struct Warnings {
    #[cfg(feature = "guardrails")]
    failures: Vec<GuardrailFailure>,
}

impl Warnings {
    /// Adds the warnings of another screening of the same event.
    pub(crate) fn extend(&mut self, other: Warnings) {
        #[cfg(feature = "guardrails")]
        self.failures.extend(other.failures);
        #[cfg(not(feature = "guardrails"))]
        let _ = other;
    }

    /// Records the failures on `event`, under `GUARDRAIL_WARNINGS_KEY`, so the client and the
    /// session see what the guardrails flagged but passed.
    pub(crate) fn record_on(&self, event: &mut Event) {
        #[cfg(feature = "guardrails")]
        if !self.failures.is_empty() {
            event.provider_metadata.insert(
                GUARDRAIL_WARNINGS_KEY.to_string(),
                serde_json::to_string(&self.failures).unwrap_or_default(),
            );
        }
        #[cfg(not(feature = "guardrails"))]
        let _ = event;
    }
}

/// Runs `guardrails` over `content`, failing with a structured block (category
/// `InvalidInput`, code `guardrail.input_blocked` or `guardrail.output_blocked`, and the
/// blocking guardrail's name and severity in the error details).
#[cfg(feature = "guardrails")]
pub(crate) async fn enforce_guardrails(
    guardrails: &GuardrailSet,
    content: &Content,
    phase: Phase,
) -> Result<Screened> {
    if guardrails.is_empty() {
        return Ok(Screened::unscreened(content.clone()));
    }
    let screening = GuardrailExecutor::enforce(guardrails, content, phase.into(), false).await?;
    Ok(Screened {
        content: screening.content,
        warnings: Warnings { failures: screening.warnings },
        shown_reasoning: Vec::new(),
    })
}

/// Runs output `guardrails` over an agent's final answer with `grounding` as the evidence,
/// failing with a structured block as [`enforce_guardrails`] does.
#[cfg(all(feature = "guardrails", feature = "codeact"))]
pub(crate) async fn enforce_final_output(
    guardrails: &GuardrailSet,
    content: &Content,
    grounding: Grounding<'_>,
) -> Result<Screened> {
    if guardrails.is_empty() {
        return Ok(Screened::unscreened(content.clone()));
    }
    let evidence = OutputEvidence::new(grounding.retrieved, grounding.citations);
    let screening = GuardrailExecutor::enforce_output(guardrails, content, &evidence).await?;
    Ok(Screened {
        content: screening.content,
        warnings: Warnings { failures: screening.warnings },
        shown_reasoning: Vec::new(),
    })
}

#[cfg(all(not(feature = "guardrails"), feature = "codeact"))]
pub(crate) async fn enforce_final_output(
    _guardrails: &GuardrailSet,
    content: &Content,
    _grounding: Grounding<'_>,
) -> Result<Screened> {
    Ok(Screened::unscreened(content.clone()))
}

#[cfg(not(feature = "guardrails"))]
pub(crate) async fn enforce_guardrails(
    _guardrails: &GuardrailSet,
    content: &Content,
    _phase: Phase,
) -> Result<Screened> {
    Ok(Screened::unscreened(content.clone()))
}

/// Where a text shown to output guardrails sits in the model turn.
#[cfg(feature = "guardrails")]
enum Slot {
    /// A text part.
    Text(usize),
    /// A text item of a provider-native assistant message kept for replay.
    Native { part: usize, item: usize },
    /// Any other part of a final turn, shown to the guardrails unchanged.
    Other(usize),
}

/// The text items of a provider-native assistant message that a turn carries for replay, such
/// as an OpenAI Responses `commentary` message written beside a tool call.
#[cfg(feature = "guardrails")]
fn native_message_texts(payload: &serde_json::Value) -> Vec<(usize, String)> {
    if payload.get("type").and_then(serde_json::Value::as_str) != Some("message")
        || payload.get("role").and_then(serde_json::Value::as_str) != Some("assistant")
    {
        return Vec::new();
    }
    payload
        .get("content")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .enumerate()
                .filter_map(|(item, entry)| {
                    entry.get("text").and_then(serde_json::Value::as_str).map(|t| (item, t.into()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A provider-native reasoning item `part` carries for replay, such as an OpenAI Responses
/// `reasoning` item.
#[cfg(feature = "guardrails")]
fn native_reasoning(part: &mut Part) -> Option<&mut serde_json::Value> {
    let Part::ServerToolCall { server_tool_call: payload } = part else { return None };
    let marker = adk_core::OpaqueItem::MARKER;
    let item = if payload.get(marker).is_some() {
        payload.get_mut(marker)?.get_mut("payload")?
    } else {
        payload
    };
    (item.get("type").and_then(serde_json::Value::as_str) == Some("reasoning")).then_some(item)
}

/// The texts a native reasoning item shows: its summary and its raw reasoning.
#[cfg(feature = "guardrails")]
fn reasoning_texts(item: &serde_json::Value) -> impl Iterator<Item = &str> {
    ["summary", "content"]
        .into_iter()
        .filter_map(|field| item.get(field)?.as_array())
        .flatten()
        .filter_map(|entry| entry.get("text")?.as_str())
}

/// Leaves a native reasoning item only its encrypted reasoning, which the provider reads back
/// and nobody else can. An item without a summary is what a provider returns when none is
/// asked for.
#[cfg(feature = "guardrails")]
fn clear_reasoning_text(item: &mut serde_json::Value) {
    if let Some(item) = item.as_object_mut() {
        item.insert("summary".to_string(), serde_json::json!([]));
        item.remove("content");
    }
}

/// Removes from provider metadata the reasoning text that is not in `shown`, wherever the
/// provider keeps it.
#[cfg(feature = "guardrails")]
fn withhold_reasoning(metadata: &mut serde_json::Value, shown: &[String]) {
    use serde_json::Value;
    let withheld =
        |text: &str| !text.trim().is_empty() && !shown.iter().any(|shown| shown.contains(text));
    match metadata {
        Value::Array(items) => items.iter_mut().for_each(|item| withhold_reasoning(item, shown)),
        Value::Object(fields) => {
            // OpenRouter takes these back only as the unmodified sequence it sent.
            let details = fields.get("reasoning_details").and_then(Value::as_array);
            if details.into_iter().flatten().any(|detail| {
                ["text", "summary"]
                    .into_iter()
                    .filter_map(|field| detail.get(field)?.as_str())
                    .any(withheld)
            }) {
                fields.remove("reasoning_details");
            }
            if fields.get("type").and_then(Value::as_str) == Some("reasoning") {
                if reasoning_texts(metadata).any(withheld) {
                    clear_reasoning_text(metadata);
                }
                return;
            }
            fields.values_mut().for_each(|value| withhold_reasoning(value, shown));
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// Screens the thinking of a model turn, in place, and returns the reasoning texts that went
/// through unchanged: all of them, or none.
///
/// A failure withholds the turn's thinking and is recorded as a warning: the answer is screened
/// on its own, and thinking often restates what the user asked. A provider refuses a signed
/// block that was edited, or left out of the blocks beside it, so a change removes the
/// signature of every thought of the turn: the thoughts stay readable, and none is sent back
/// as the block the provider signed.
#[cfg(feature = "guardrails")]
async fn screen_thinking(
    guardrails: &GuardrailSet,
    content: &mut Content,
    warnings: &mut Warnings,
) -> Result<Vec<String>> {
    let mut texts: Vec<String> = Vec::new();
    let mut thoughts: Vec<usize> = Vec::new();
    for (index, part) in content.parts.iter().enumerate() {
        if let Part::Thinking { thinking, .. } = part
            && !thinking.trim().is_empty()
        {
            thoughts.push(index);
            texts.push(thinking.clone());
        }
    }
    // Reasoning a native item holds and no thought shows.
    for item in content.parts.iter_mut().filter_map(native_reasoning) {
        for text in reasoning_texts(item) {
            if !text.trim().is_empty() && !texts.iter().any(|shown| shown.contains(text)) {
                texts.push(text.to_string());
            }
        }
    }
    if texts.is_empty() {
        return Ok(texts);
    }

    let shown = Content {
        role: content.role.clone(),
        parts: texts.iter().map(|text| Part::Text { text: text.clone() }).collect(),
    };
    let screened: Vec<String> = match GuardrailExecutor::enforce_thinking(guardrails, &shown).await
    {
        Ok(screening) => {
            warnings.failures.extend(screening.warnings);
            screening
                .content
                .parts
                .iter()
                .map(|part| part.text().unwrap_or_default().to_string())
                .collect()
        }
        Err(GuardrailError::Blocked { failures, .. }) => {
            for mut failure in failures {
                tracing::warn!(
                    guardrail.name = %failure.guardrail,
                    guardrail.severity = ?failure.severity,
                    "guardrail withheld the model's thinking"
                );
                failure.reason = format!("thinking withheld: {}", failure.reason);
                warnings.failures.push(failure);
            }
            Vec::new()
        }
        Err(error) => return Err(error.into()),
    };
    if screened == texts {
        return Ok(texts);
    }

    // A guardrail that returned another number of parts merged them: its text takes the first
    // thought and the others are emptied, so no unscreened text survives.
    let mut screened = if screened.len() == texts.len() {
        screened.into_iter()
    } else {
        vec![screened.concat()].into_iter()
    };
    for index in thoughts {
        if let Part::Thinking { thinking, .. } = &mut content.parts[index] {
            *thinking = screened.next().unwrap_or_default();
        }
    }
    unsign_thinking(content);
    content.parts.iter_mut().filter_map(native_reasoning).for_each(clear_reasoning_text);
    Ok(Vec::new())
}

/// Removes the signature of every thought, and the thoughts with nothing else to show.
#[cfg(feature = "guardrails")]
fn unsign_thinking(content: &mut Content) {
    content.parts.retain_mut(|part| {
        let Part::Thinking { thinking, signature } = part else { return true };
        *signature = None;
        !thinking.trim().is_empty()
    });
}

/// Screens a model turn with output guardrails before it reaches the client or the session.
///
/// Its thinking is screened first, whatever the turn is; see [`screen_thinking`].
///
/// A final turn is shown to the guardrails whole and `validate_output` decides, with
/// `grounding` as the evidence. A `preamble` turn —
/// one that also calls tools, or that the provider paused — is screened with
/// `validate_preamble`, and only its text is shown, so its function calls pass untouched. In
/// both, the text of a provider-native assistant message carried for replay is shown as a text
/// part and written back into the message. A block fails the turn; a transform rewrites the
/// text in place.
#[cfg(feature = "guardrails")]
pub(crate) async fn screen_model_output(
    guardrails: &GuardrailSet,
    mut content: Content,
    preamble: bool,
    grounding: Grounding<'_>,
) -> Result<Screened> {
    if guardrails.is_empty() {
        return Ok(Screened::unscreened(content));
    }
    // The provider's own copy of the turn holds what a guardrail may rewrite below, so a
    // rewritten turn is replayed from its parts instead.
    let native_copy = content.parts.iter().any(adk_core::history::is_replay_only);
    let original = native_copy.then(|| content.clone());
    let mut warnings = Warnings::default();
    let shown_reasoning = screen_thinking(guardrails, &mut content, &mut warnings).await?;
    let without_copy = |mut content: Content| {
        if original.as_ref().is_some_and(|original| *original != content) {
            content.parts.retain(|part| !adk_core::history::is_replay_only(part));
            // The copy may hold thoughts no part shows, without which the signed ones beside
            // them are refused.
            unsign_thinking(&mut content);
        }
        content
    };

    let mut slots = Vec::new();
    let mut view = Vec::new();
    for (index, part) in content.parts.iter().enumerate() {
        let native = match part {
            Part::ServerToolCall { server_tool_call } => native_message_texts(server_tool_call),
            _ => Vec::new(),
        };
        if !native.is_empty() {
            for (item, text) in native {
                slots.push(Slot::Native { part: index, item });
                view.push(Part::Text { text });
            }
        } else if let Part::Text { text } = part {
            slots.push(Slot::Text(index));
            view.push(Part::Text { text: text.clone() });
        } else if !preamble {
            slots.push(Slot::Other(index));
            view.push(part.clone());
        }
    }
    if preamble && view.is_empty() {
        return Ok(Screened { content: without_copy(content), warnings, shown_reasoning });
    }

    let shown = Content { role: content.role.clone(), parts: view };
    let screening = if preamble {
        GuardrailExecutor::enforce(guardrails, &shown, GuardrailPhase::Output, true).await?
    } else {
        let evidence = OutputEvidence::new(grounding.retrieved, grounding.citations);
        GuardrailExecutor::enforce_output(guardrails, &shown, &evidence).await?
    };
    let mut screened = screening.content.parts;

    if screened.len() == slots.len() {
        for (slot, part) in slots.iter().zip(screened) {
            match *slot {
                Slot::Text(index) | Slot::Other(index) => content.parts[index] = part,
                Slot::Native { part: index, item } => {
                    let text = part.text().unwrap_or_default().to_string();
                    if let Part::ServerToolCall { server_tool_call } = &mut content.parts[index]
                        && let Some(entry) = server_tool_call
                            .get_mut("content")
                            .and_then(|items| items.get_mut(item))
                    {
                        entry["text"] = serde_json::Value::String(text);
                    }
                }
            }
        }
    } else if !preamble {
        // A guardrail that restructured the turn replaces it, as it always has.
        content.parts = screened;
    } else {
        // The guardrail returned a different number of parts: its text takes the first text
        // slot and the other slots are emptied, so no unscreened text survives and the calls
        // are kept.
        let joined: String =
            screened.drain(..).filter_map(|part| part.text().map(str::to_string)).collect();
        let mut first = Some(joined);
        let mut emptied = Vec::new();
        for slot in &slots {
            let text = first.take().unwrap_or_default();
            match *slot {
                Slot::Text(index) => {
                    if text.is_empty() {
                        emptied.push(index);
                    }
                    content.parts[index] = Part::Text { text };
                }
                Slot::Native { part: index, item } => {
                    if let Part::ServerToolCall { server_tool_call } = &mut content.parts[index]
                        && let Some(entry) = server_tool_call
                            .get_mut("content")
                            .and_then(|items| items.get_mut(item))
                    {
                        entry["text"] = serde_json::Value::String(text);
                    }
                }
                Slot::Other(_) => {}
            }
        }
        let mut index = 0;
        content.parts.retain(|_| {
            let keep = !emptied.contains(&index);
            index += 1;
            keep
        });
    }
    warnings.failures.extend(screening.warnings);
    Ok(Screened { content: without_copy(content), warnings, shown_reasoning })
}

#[cfg(not(feature = "guardrails"))]
pub(crate) async fn screen_model_output(
    _guardrails: &GuardrailSet,
    content: Content,
    _preamble: bool,
    _grounding: Grounding<'_>,
) -> Result<Screened> {
    Ok(Screened::unscreened(content))
}

#[cfg(feature = "guardrails")]
pub use adk_guardrail::{
    DeniedArgumentPattern, PathAllowList, ResultTextGuardrail, ToolCallDecision, ToolGuardrail,
    ToolGuardrailResult, ToolGuardrailSet, ToolResultDecision, ToolResultGuardrailResult,
};

/// Placeholder type when the guardrails feature is disabled.
#[cfg(not(feature = "guardrails"))]
pub struct ToolGuardrailSet;

#[cfg(not(feature = "guardrails"))]
impl ToolGuardrailSet {
    /// Create an empty tool guardrail set (no-op when the feature is disabled).
    pub fn new() -> Self {
        Self
    }
    /// Returns `true` (always empty when the feature is disabled).
    pub fn is_empty(&self) -> bool {
        true
    }
}

#[cfg(not(feature = "guardrails"))]
impl Default for ToolGuardrailSet {
    fn default() -> Self {
        Self::new()
    }
}

/// Outcome of screening a tool call, independent of whether guardrails are compiled in.
pub(crate) enum ToolScreening {
    /// The call may proceed with these arguments.
    Allow(serde_json::Value),
    /// The call is refused, with a reason to report back to the model.
    ///
    /// Never constructed without the `guardrails` feature, where screening is a no-op that always
    /// allows. The variant still exists so the call site is identical in both builds.
    #[cfg_attr(not(feature = "guardrails"), allow(dead_code))]
    Deny(String),
}

/// Screens a tool call against `guardrails` before it executes.
#[cfg(feature = "guardrails")]
pub(crate) async fn screen_tool_call(
    guardrails: &ToolGuardrailSet,
    tool_name: &str,
    args: &serde_json::Value,
) -> ToolScreening {
    if guardrails.is_empty() {
        return ToolScreening::Allow(args.clone());
    }

    match guardrails.evaluate(tool_name, args).await {
        ToolCallDecision::Allow { args } => ToolScreening::Allow(args),
        ToolCallDecision::Deny { guardrail, reason, severity } => ToolScreening::Deny(format!(
            "Tool '{tool_name}' blocked by guardrail '{guardrail}' ({severity:?}): {reason}"
        )),
    }
}

#[cfg(not(feature = "guardrails"))]
pub(crate) async fn screen_tool_call(
    _guardrails: &ToolGuardrailSet,
    _tool_name: &str,
    args: &serde_json::Value,
) -> ToolScreening {
    ToolScreening::Allow(args.clone())
}

/// Presents a tool guardrail set to the governed execution path as its screen.
pub(crate) struct GuardrailScreen<'a>(pub(crate) &'a ToolGuardrailSet);

#[async_trait::async_trait]
impl adk_core::ToolCallScreen for GuardrailScreen<'_> {
    async fn screen(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> std::result::Result<serde_json::Value, String> {
        match screen_tool_call(self.0, tool_name, args).await {
            ToolScreening::Allow(args) => Ok(args),
            ToolScreening::Deny(reason) => Err(reason),
        }
    }
}

/// Screens the function responses of one call's result with the agent's tool guardrails
/// (`ToolGuardrail::validate_result`) before the model and the session see them.
///
/// A withheld result is replaced by `adk_core::result_blocked_response`, and its inline and
/// file data are dropped with it; its status follows `ToolResultStatus::when_withheld`, given
/// whether the tool `executed`. Returns the screened content and the reason for each withheld
/// response, which the caller logs under the payload rule.
#[cfg(feature = "guardrails")]
pub(crate) async fn screen_tool_result(
    guardrails: &ToolGuardrailSet,
    tool_name: &str,
    args: &serde_json::Value,
    executed: bool,
    mut content: Content,
) -> (Content, Vec<String>) {
    use adk_core::ToolResultScreen as _;

    let mut withheld = Vec::new();
    if guardrails.is_empty() {
        return (content, withheld);
    }
    for part in &mut content.parts {
        let previous = part.tool_result_status();
        let Part::FunctionResponse { function_response, .. } = part else { continue };
        match guardrails.screen_result(tool_name, args, &function_response.response).await {
            Ok(result) => function_response.response = result,
            Err(reason) => {
                function_response.response = adk_core::result_blocked_response(tool_name, &reason);
                function_response.inline_data.clear();
                function_response.file_data.clear();
                withheld.push(reason);
                let status = adk_core::ToolResultStatus::when_withheld(previous, executed);
                // A status that stands keeps the cause behind it.
                if previous != Some(status) {
                    part.set_tool_result_status(status, None);
                }
            }
        }
    }
    (content, withheld)
}

#[cfg(not(feature = "guardrails"))]
pub(crate) async fn screen_tool_result(
    _guardrails: &ToolGuardrailSet,
    _tool_name: &str,
    _args: &serde_json::Value,
    _executed: bool,
    content: Content,
) -> (Content, Vec<String>) {
    (content, Vec::new())
}
