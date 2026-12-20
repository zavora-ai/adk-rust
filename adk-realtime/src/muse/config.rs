//! The startup configuration of a Muse Realtime Voice session.

use adk_core::EffortLevel;
use serde_json::{Value, json};

use super::{DEFAULT_MODEL, SAMPLE_RATE};
use crate::error::{RealtimeError, Result};

/// Most tokens the session instructions may carry.
pub const INSTRUCTIONS_TOKEN_LIMIT: usize = 16_384;

/// Most tokens the delegation instructions may carry.
pub const DELEGATION_INSTRUCTIONS_TOKEN_LIMIT: usize = 4_096;

/// Most tokens the preseeded history may carry, all items together.
pub const HISTORY_TOKEN_LIMIT: usize = 8_192;

/// Most tokens the text of one conversation item may carry.
pub const ITEM_TOKEN_LIMIT: usize = 1_024;

/// The endpointing delays native VAD takes, in milliseconds.
const ENDPOINTING_DELAYS: [u16; 5] = [200, 400, 600, 800, 1000];

/// Estimates how many tokens `text` takes, erring high: a token per three bytes.
///
/// The crate ships no tokenizer, so Muse's token limits are checked against this estimate,
/// which overcounts English prose by about a third.
///
/// # Example
///
/// ```
/// use adk_realtime::muse::estimate_tokens;
///
/// assert_eq!(estimate_tokens("Order 1042"), 4);
/// ```
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(3)
}

/// How a session finds the end of the caller's turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TurnDetection {
    /// The server's voice activity detection ends a turn after the caller's silence, the
    /// server's default delay when `endpointing_delay_ms` is `None`.
    NativeVad {
        /// Silence that ends a turn: 200, 400, 600, 800 or 1000 ms.
        endpointing_delay_ms: Option<u16>,
    },
    /// Push to talk: the application ends each turn with
    /// [`MuseVoiceSession::commit_audio`](super::MuseVoiceSession::commit_audio).
    Manual,
}

impl Default for TurnDetection {
    fn default() -> Self {
        Self::NativeVad { endpointing_delay_ms: None }
    }
}

impl TurnDetection {
    fn to_wire(self) -> Result<Value> {
        match self {
            Self::NativeVad { endpointing_delay_ms: None } => Ok(json!({ "type": "native_vad" })),
            Self::NativeVad { endpointing_delay_ms: Some(delay) } => {
                if !ENDPOINTING_DELAYS.contains(&delay) {
                    return Err(RealtimeError::config(format!(
                        "Muse takes an endpointing delay of 200, 400, 600, 800 or 1000 ms, not {delay}"
                    )));
                }
                Ok(json!({ "type": "native_vad", "endpointing_delay_ms": delay }))
            }
            Self::Manual => Ok(json!({ "type": "manual_endpointing" })),
        }
    }
}

/// The speaker of a preseeded history item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HistoryRole {
    /// The caller.
    User,
    /// The voice assistant.
    Assistant,
    /// The application, such as a note about a delegated result.
    Developer,
}

impl HistoryRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Developer => "developer",
        }
    }
}

/// One item of the history a session starts from (`session.preseeded_history`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HistoryItem {
    /// Who said it.
    pub role: HistoryRole,
    /// What was said.
    pub text: String,
}

impl HistoryItem {
    /// An item of `text` said by `role`.
    pub fn new(role: HistoryRole, text: impl Into<String>) -> Self {
        Self { role, text: text.into() }
    }
}

/// The Responses backend of a session under Responses delegation: a Muse model that plans
/// the delegated task and calls the application's function tools, whose calls reach the
/// application as [`MuseVoiceEvent::ToolCall`](super::MuseVoiceEvent::ToolCall).
///
/// Muse takes `function` tools and `{"type": "web_search"}` only; any other tool fails the
/// handshake, so it is refused before connecting.
///
/// # Example
///
/// ```
/// use adk_core::EffortLevel;
/// use adk_realtime::muse::MuseResponsesBackend;
/// use serde_json::json;
///
/// let backend = MuseResponsesBackend::new("muse-spark-1.3")
///     .with_instructions("Use find_order for order questions.")
///     .with_effort(EffortLevel::Low)
///     .with_tools(vec![json!({
///         "type": "function", "name": "find_order", "description": "Looks up an order.",
///         "parameters": {"type": "object", "properties": {"id": {"type": "string"}}},
///     })]);
/// assert_eq!(backend.model(), "muse-spark-1.3");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct MuseResponsesBackend {
    model: String,
    instructions: Option<String>,
    effort: Option<EffortLevel>,
    tools: Vec<Value>,
}

impl MuseResponsesBackend {
    /// A backend on `model`, such as `muse-spark-1.3`.
    pub fn new(model: impl Into<String>) -> Self {
        Self { model: model.into(), instructions: None, effort: None, tools: Vec::new() }
    }

    /// Sets the backend's instructions.
    #[must_use]
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Sets the backend's reasoning effort, `Low` to `Max`.
    #[must_use]
    pub fn with_effort(mut self, effort: EffortLevel) -> Self {
        self.effort = Some(effort);
        self
    }

    /// Sets the backend's tools: Responses `function` declarations and `web_search`.
    #[must_use]
    pub fn with_tools(mut self, tools: Vec<Value>) -> Self {
        self.tools = tools;
        self
    }

    /// The backend model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The backend's tools.
    pub fn tools(&self) -> &[Value] {
        &self.tools
    }

    fn to_wire(&self) -> Result<Value> {
        if self.model.trim().is_empty() {
            return Err(RealtimeError::config("a Muse Responses backend needs a model"));
        }
        for (index, tool) in self.tools.iter().enumerate() {
            match tool.get("type").and_then(Value::as_str) {
                Some("function") => {
                    if tool.get("name").and_then(Value::as_str).is_none_or(str::is_empty) {
                        return Err(RealtimeError::config(format!(
                            "Muse Responses tool {index} is a function without a name"
                        )));
                    }
                }
                Some("web_search") => {}
                other => {
                    return Err(RealtimeError::config(format!(
                        "Muse Responses delegation takes function and web_search tools only; tool {index} is {}",
                        other.unwrap_or("untyped")
                    )));
                }
            }
        }
        let mut responses = json!({ "model": self.model, "tools": self.tools });
        if let Some(instructions) = &self.instructions {
            responses["instructions"] = json!(instructions);
        }
        if let Some(effort) = self.effort {
            if effort < EffortLevel::Low {
                return Err(RealtimeError::config(format!(
                    "Muse Realtime Voice takes a delegation effort of low to max, not {}",
                    effort.as_str()
                )));
            }
            responses["reasoning"] = json!({ "effort": effort.as_str() });
        }
        Ok(responses)
    }
}

/// How a session delegates work it cannot do in conversation.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum MuseDelegation {
    /// The application receives each task as
    /// [`MuseVoiceEvent::DelegationCreated`](super::MuseVoiceEvent::DelegationCreated) and
    /// answers it with a commentary item ([`MuseDelegationBridge`](super::MuseDelegationBridge)).
    Client,
    /// A Muse model plans each task and calls the application's function tools
    /// ([`MuseToolDriver`](super::MuseToolDriver)).
    Responses(MuseResponsesBackend),
}

impl MuseDelegation {
    /// The delegation's wire name: `client` or `responses`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Responses(_) => "responses",
        }
    }

    fn to_wire(&self) -> Result<Value> {
        Ok(match self {
            Self::Client => json!({ "type": "CLIENT" }),
            Self::Responses(backend) => {
                json!({ "type": "RESPONSES", "responses": backend.to_wire()? })
            }
        })
    }
}

/// The startup configuration of a Muse Realtime Voice session, sent once in the handshake
/// frame; Muse takes no session update.
///
/// Audio is PCM16 at 24 kHz in both directions.
///
/// # Example
///
/// ```
/// use adk_realtime::muse::{MuseDelegation, MuseVoiceConfig, TurnDetection};
///
/// let config = MuseVoiceConfig::new("You track orders. Keep replies short.")
///     .with_voice("jade")
///     .with_turn_detection(TurnDetection::NativeVad { endpointing_delay_ms: Some(600) })
///     .with_delegation(MuseDelegation::Client)
///     .with_delegation_instructions("The backend looks up orders and delivery windows.");
/// assert_eq!(config.model(), "muse-realtime-voice-1.0");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct MuseVoiceConfig {
    model: String,
    instructions: String,
    voice: Option<String>,
    turn_detection: TurnDetection,
    create_response: bool,
    max_output_tokens: Option<u32>,
    delegation: Option<MuseDelegation>,
    delegation_instructions: Option<String>,
    preseeded_history: Vec<HistoryItem>,
}

impl MuseVoiceConfig {
    /// A configuration on [`DEFAULT_MODEL`] with `instructions`, native VAD, and replies
    /// started on each finished turn.
    pub fn new(instructions: impl Into<String>) -> Self {
        Self {
            model: DEFAULT_MODEL.to_string(),
            instructions: instructions.into(),
            voice: None,
            turn_detection: TurnDetection::default(),
            create_response: true,
            max_output_tokens: None,
            delegation: None,
            delegation_instructions: None,
            preseeded_history: Vec::new(),
        }
    }

    /// Sets the model.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Replaces the instructions.
    #[must_use]
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = instructions.into();
        self
    }

    /// Sets the voice; Muse falls back to `jade` for an ID it does not know.
    #[must_use]
    pub fn with_voice(mut self, voice: impl Into<String>) -> Self {
        self.voice = Some(voice.into());
        self
    }

    /// Sets how the caller's turns end.
    #[must_use]
    pub fn with_turn_detection(mut self, turn_detection: TurnDetection) -> Self {
        self.turn_detection = turn_detection;
        self
    }

    /// Sets whether a finished turn starts a reply on its own; with `false` the application
    /// starts each with [`MuseVoiceSession::create_response`](super::MuseVoiceSession::create_response).
    #[must_use]
    pub fn with_create_response(mut self, create_response: bool) -> Self {
        self.create_response = create_response;
        self
    }

    /// Caps the length of each reply.
    #[must_use]
    pub fn with_max_output_tokens(mut self, max_output_tokens: u32) -> Self {
        self.max_output_tokens = Some(max_output_tokens);
        self
    }

    /// Sets the delegation mode; without one the session delegates nothing.
    #[must_use]
    pub fn with_delegation(mut self, delegation: MuseDelegation) -> Self {
        self.delegation = Some(delegation);
        self
    }

    /// Tells the voice model what the application's backend can do, at most 4,096 tokens.
    #[must_use]
    pub fn with_delegation_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.delegation_instructions = Some(instructions.into());
        self
    }

    /// Sets the history the session starts from, at most 8,192 tokens in all, as when it
    /// continues an earlier session.
    #[must_use]
    pub fn with_preseeded_history(mut self, history: Vec<HistoryItem>) -> Self {
        self.preseeded_history = history;
        self
    }

    /// The model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The instructions.
    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    /// The delegation mode.
    pub fn delegation(&self) -> Option<&MuseDelegation> {
        self.delegation.as_ref()
    }

    /// The turn detection.
    pub fn turn_detection(&self) -> TurnDetection {
        self.turn_detection
    }

    /// The handshake frame for `api_key`, checked against Muse's limits.
    pub(crate) fn handshake(&self, api_key: &str) -> Result<Value> {
        if self.model.trim().is_empty() {
            return Err(RealtimeError::config("a Muse Realtime Voice session needs a model"));
        }
        check_tokens("instructions", &self.instructions, INSTRUCTIONS_TOKEN_LIMIT)?;
        let format = json!({ "type": "audio/pcm", "rate": SAMPLE_RATE });
        let mut output = json!({ "format": format });
        if let Some(voice) = &self.voice {
            output["voice"] = json!(voice);
        }
        let mut session = json!({
            "instructions": self.instructions,
            "audio": {
                "input": {
                    "format": format,
                    "turn_detection": {
                        "create_response": self.create_response,
                        "vad_settings": self.turn_detection.to_wire()?,
                    },
                },
                "output": output,
            },
        });
        if let Some(max) = self.max_output_tokens {
            session["max_output_tokens"] = json!(max);
        }
        if let Some(delegation) = &self.delegation {
            session["delegation"] = delegation.to_wire()?;
        }
        if let Some(instructions) = &self.delegation_instructions {
            check_tokens(
                "delegation instructions",
                instructions,
                DELEGATION_INSTRUCTIONS_TOKEN_LIMIT,
            )?;
            session["delegation_instructions"] = json!(instructions);
        }
        if !self.preseeded_history.is_empty() {
            let total: usize =
                self.preseeded_history.iter().map(|item| estimate_tokens(&item.text)).sum();
            if total > HISTORY_TOKEN_LIMIT {
                return Err(RealtimeError::config(format!(
                    "the preseeded history is an estimated {total} tokens; Muse takes at most {HISTORY_TOKEN_LIMIT}, so drop the oldest items"
                )));
            }
            for item in &self.preseeded_history {
                check_tokens("history item", &item.text, ITEM_TOKEN_LIMIT)?;
            }
            session["preseeded_history"] = self
                .preseeded_history
                .iter()
                .map(|item| json!({ "role": item.role.as_str(), "text": item.text }))
                .collect();
        }
        Ok(json!({
            "model": self.model,
            "authorization": { "access_token": api_key },
            "session": session,
        }))
    }
}

/// Refuses `text` over `limit` estimated tokens.
pub(crate) fn check_tokens(what: &str, text: &str, limit: usize) -> Result<()> {
    let tokens = estimate_tokens(text);
    if tokens > limit {
        return Err(RealtimeError::config(format!(
            "the {what} are an estimated {tokens} tokens; Muse takes at most {limit}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handshake_carries_the_documented_fields() {
        let backend = MuseResponsesBackend::new("muse-spark-1.3")
            .with_instructions("Use the tools.")
            .with_effort(EffortLevel::Low)
            .with_tools(vec![
                json!({"type": "function", "name": "find_order", "parameters": {"type": "object"}}),
                json!({"type": "web_search"}),
            ]);
        let config = MuseVoiceConfig::new("Be brief.")
            .with_voice("jade")
            .with_turn_detection(TurnDetection::NativeVad { endpointing_delay_ms: Some(600) })
            .with_max_output_tokens(200)
            .with_delegation(MuseDelegation::Responses(backend))
            .with_delegation_instructions("The backend finds orders.")
            .with_preseeded_history(vec![HistoryItem::new(HistoryRole::User, "Hi.")]);
        let frame = config.handshake("key-1").unwrap();
        assert_eq!(
            frame,
            json!({
                "model": "muse-realtime-voice-1.0",
                "authorization": {"access_token": "key-1"},
                "session": {
                    "instructions": "Be brief.",
                    "audio": {
                        "input": {
                            "format": {"type": "audio/pcm", "rate": 24000},
                            "turn_detection": {
                                "create_response": true,
                                "vad_settings": {"type": "native_vad", "endpointing_delay_ms": 600},
                            },
                        },
                        "output": {"format": {"type": "audio/pcm", "rate": 24000}, "voice": "jade"},
                    },
                    "max_output_tokens": 200,
                    "delegation": {"type": "RESPONSES", "responses": {
                        "model": "muse-spark-1.3",
                        "instructions": "Use the tools.",
                        "reasoning": {"effort": "low"},
                        "tools": [
                            {"type": "function", "name": "find_order", "parameters": {"type": "object"}},
                            {"type": "web_search"},
                        ],
                    }},
                    "delegation_instructions": "The backend finds orders.",
                    "preseeded_history": [{"role": "user", "text": "Hi."}],
                },
            })
        );
    }

    #[test]
    fn values_muse_refuses_are_refused_before_connecting() {
        let refused = |config: MuseVoiceConfig| config.handshake("k").unwrap_err().to_string();
        let backend = |tools: Vec<Value>| {
            MuseVoiceConfig::new("x").with_delegation(MuseDelegation::Responses(
                MuseResponsesBackend::new("muse-spark-1.3").with_tools(tools),
            ))
        };
        assert!(
            refused(backend(vec![json!({"type": "code_interpreter"})]))
                .contains("function and web_search")
        );
        assert!(refused(backend(vec![json!({"type": "function"})])).contains("without a name"));
        let minimal = MuseVoiceConfig::new("x").with_delegation(MuseDelegation::Responses(
            MuseResponsesBackend::new("muse-spark-1.3").with_effort(EffortLevel::Minimal),
        ));
        assert!(refused(minimal).contains("low to max"));
        let delay = MuseVoiceConfig::new("x")
            .with_turn_detection(TurnDetection::NativeVad { endpointing_delay_ms: Some(500) });
        assert!(refused(delay).contains("endpointing delay"));
        assert!(refused(MuseVoiceConfig::new("word ".repeat(20_000))).contains("instructions"));
        let history = vec![HistoryItem::new(HistoryRole::User, "a".repeat(3_000)); 10];
        assert!(
            refused(MuseVoiceConfig::new("x").with_preseeded_history(history)).contains("8192")
        );
    }

    #[test]
    fn manual_endpointing_and_client_delegation_have_their_wire_names() {
        let frame = MuseVoiceConfig::new("x")
            .with_turn_detection(TurnDetection::Manual)
            .with_create_response(false)
            .with_delegation(MuseDelegation::Client)
            .handshake("k")
            .unwrap();
        assert_eq!(
            frame["session"]["audio"]["input"]["turn_detection"],
            json!({"create_response": false, "vad_settings": {"type": "manual_endpointing"}})
        );
        assert_eq!(frame["session"]["delegation"], json!({"type": "CLIENT"}));
    }
}
