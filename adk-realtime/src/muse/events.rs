//! Muse Realtime Voice server events.
//!
//! Every frame but the handshake is an envelope, `{"event_id", "type", "message"}`, whose
//! `message` repeats `type` and holds the event's fields; the server reads a client frame's
//! type from `message.type` too.

use adk_core::ModalityUsage;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use serde_json::{Value, json};

use crate::error::{RealtimeError, Result};

/// What `session.created` reported: the settings in effect.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct MuseSessionInfo {
    /// The session's ID.
    pub id: String,
    /// The voice model serving the session.
    pub model: Option<String>,
    /// The voice in use.
    pub voice: Option<String>,
    /// The delegation type in effect, `CLIENT` or `RESPONSES`; `None` without delegation.
    pub delegation_type: Option<String>,
    /// The Responses backend's model under Responses delegation.
    pub delegation_model: Option<String>,
}

impl MuseSessionInfo {
    fn read(session: &Value) -> Self {
        let text =
            |pointer: &str| session.pointer(pointer).and_then(Value::as_str).map(str::to_string);
        Self {
            id: text("/id").unwrap_or_default(),
            model: text("/model"),
            voice: text("/audio/output/voice"),
            delegation_type: text("/delegation/type"),
            delegation_model: text("/delegation/responses/model"),
        }
    }
}

/// A function call the Responses backend asks the application to run
/// (`delegation.tool_call`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MuseToolCall {
    /// The delegation the call belongs to.
    pub delegation_id: String,
    /// The ID its output answers.
    pub call_id: String,
    /// The function's name.
    pub name: String,
    /// The arguments, a JSON object as a string.
    pub arguments: String,
}

/// The Responses backend's token usage for one delegation step, from
/// `delegation.response.done`. Muse bills it at the backend model's token rates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DelegationUsage {
    /// Input tokens, cached tokens included.
    pub input_tokens: u64,
    /// Input tokens read from the cache.
    pub cached_tokens: u64,
    /// Input tokens written to the cache.
    pub cache_write_tokens: u64,
    /// Output tokens, reasoning included.
    pub output_tokens: u64,
    /// Reasoning tokens.
    pub reasoning_tokens: u64,
}

impl DelegationUsage {
    fn read(usage: &Value) -> Option<Self> {
        if !usage.is_object() {
            return None;
        }
        let count = |pointer: &str| usage.pointer(pointer).and_then(Value::as_u64).unwrap_or(0);
        let input_tokens = count("/input_tokens");
        let output_tokens = count("/output_tokens");
        Some(Self {
            input_tokens,
            cached_tokens: count("/input_tokens_details/cached_tokens").min(input_tokens),
            cache_write_tokens: count("/input_tokens_details/cache_write_tokens").min(input_tokens),
            output_tokens,
            reasoning_tokens: count("/output_tokens_details/reasoning_tokens").min(output_tokens),
        })
    }

    /// The usage split by modality, as a [`Receipt`](adk_core::Receipt) carries it.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_realtime::muse::DelegationUsage;
    ///
    /// let usage = DelegationUsage::default();
    /// assert_eq!(usage.modality().input_text, 0);
    /// ```
    pub fn modality(&self) -> ModalityUsage {
        let mut split = ModalityUsage::default();
        split.input_text = self.input_tokens;
        split.cache_read = self.cached_tokens;
        split.cache_write_short = self.cache_write_tokens;
        split.output_text = self.output_tokens - self.reasoning_tokens;
        split.reasoning = self.reasoning_tokens;
        split
    }
}

/// One Muse Realtime Voice server event.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum MuseVoiceEvent {
    /// `session.created`: the session is open with these settings.
    SessionCreated {
        /// The settings in effect.
        session: MuseSessionInfo,
    },
    /// `input_audio_buffer.speech_started`.
    SpeechStarted {
        /// The user item the speech goes into.
        item_id: Option<String>,
        /// Where the speech starts in the session's input audio.
        audio_start_ms: Option<u64>,
    },
    /// `input_audio_buffer.speech_stopped`.
    SpeechStopped {
        /// The user item.
        item_id: Option<String>,
        /// Where the speech ends in the session's input audio.
        audio_end_ms: Option<u64>,
    },
    /// `input_audio_buffer.committed`: the caller's turn ended.
    InputCommitted {
        /// The user item.
        item_id: Option<String>,
    },
    /// `conversation.item.input_audio_transcription.delta`.
    InputTranscriptDelta {
        /// The user item.
        item_id: Option<String>,
        /// More of the caller's words.
        delta: String,
    },
    /// `conversation.item.input_audio_transcription.completed`.
    InputTranscriptCompleted {
        /// The user item.
        item_id: Option<String>,
        /// The caller's words.
        transcript: String,
    },
    /// `response.created`: a reply started.
    ResponseCreated {
        /// The reply.
        response_id: Option<String>,
    },
    /// `response.output_audio.delta`: PCM16 at 24 kHz to play in order.
    OutputAudio {
        /// The reply.
        response_id: Option<String>,
        /// The audio.
        delta: Bytes,
    },
    /// `response.output_audio_transcript.delta`.
    OutputTranscriptDelta {
        /// The reply.
        response_id: Option<String>,
        /// More of the reply's words.
        delta: String,
    },
    /// `response.output_audio_transcript.done`.
    OutputTranscriptDone {
        /// The reply.
        response_id: Option<String>,
        /// The reply's words.
        transcript: String,
    },
    /// `response.done`: a reply ended.
    ResponseDone {
        /// The reply.
        response_id: Option<String>,
        /// `completed`, `cancelled`, `incomplete` or `failed`.
        status: Option<String>,
        /// The only usage Muse reports for a reply; session time is what it bills.
        total_tokens: Option<u64>,
    },
    /// `conversation.item.added`, such as the echo of a commentary item.
    ItemAdded {
        /// The item's ID.
        item_id: Option<String>,
        /// `message` or `commentary`.
        item_type: Option<String>,
        /// `user`, `assistant` or `delegation_output`.
        role: Option<String>,
    },
    /// `conversation.delegation.created`: the voice model delegated a task. It carries no
    /// task text; under client delegation the task is the conversation.
    DelegationCreated {
        /// The delegation.
        delegation_id: String,
    },
    /// `delegation.tool_call`: the Responses backend asks the application to run a function.
    ToolCall(MuseToolCall),
    /// `delegation.item.created`: Muse accepted a tool output.
    ToolOutputAccepted {
        /// The call the output answers.
        call_id: Option<String>,
    },
    /// `delegation.response.done`: a step of the Responses backend ended.
    DelegationDone {
        /// The delegation.
        delegation_id: Option<String>,
        /// `completed`, `superseded`, `cancelled` or `failed`.
        status: Option<String>,
        /// The backend's answer, on a step that made no tool call.
        output_text: Option<String>,
        /// The backend's tokens for the step.
        usage: Option<DelegationUsage>,
    },
    /// `safety_violation`: Muse stopped a prompt or a reply under its safety policy. A
    /// policy stop is final; nothing sends the same request again.
    SafetyViolation {
        /// `PROMPT` or `RESPONSE`.
        violation_type: String,
    },
    /// `error`: a client event was refused. The session stays open.
    Error {
        /// The error type, such as `invalid_request_error` or `rate_limit_error`.
        kind: String,
        /// Muse's message.
        message: String,
        /// The field at fault, on a handshake error.
        param: Option<String>,
    },
    /// The socket closed; nothing follows.
    Closed {
        /// The close code: 1000 normal, 1008 refused (handshake, limits, 60-minute end),
        /// 1011 server error, 1013 rate limited. `None` when the socket dropped.
        code: Option<u16>,
        /// The close reason.
        reason: String,
    },
    /// An event this version does not read.
    Other {
        /// The event type.
        event_type: String,
    },
}

impl MuseVoiceEvent {
    /// Whether a subscriber can miss the event without losing state: audio and deltas.
    pub(crate) fn is_data(&self) -> bool {
        matches!(
            self,
            Self::OutputAudio { .. }
                | Self::OutputTranscriptDelta { .. }
                | Self::InputTranscriptDelta { .. }
        )
    }
}

/// Reads one text frame.
///
/// # Errors
///
/// [`RealtimeError::MessageError`] for a frame that is not a JSON object with a type, or
/// output audio that is not base64.
pub(crate) fn parse(text: &str) -> Result<MuseVoiceEvent> {
    let frame: Value = serde_json::from_str(text)
        .map_err(|_| RealtimeError::protocol("Muse sent a frame that is not JSON"))?;
    let message = frame.get("message").filter(|message| message.is_object()).unwrap_or(&frame);
    let Some(kind) = message
        .get("type")
        .or_else(|| frame.get("type"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Err(RealtimeError::protocol("Muse sent a frame without a type"));
    };
    let text = |key: &str| message.get(key).and_then(Value::as_str).map(str::to_string);
    let number = |key: &str| message.get(key).and_then(Value::as_u64);
    let response_id = || {
        text("response_id")
            .or_else(|| message.pointer("/response/id").and_then(Value::as_str).map(str::to_string))
    };
    Ok(match kind.as_str() {
        "session.created" => MuseVoiceEvent::SessionCreated {
            session: MuseSessionInfo::read(message.get("session").unwrap_or(&json!({}))),
        },
        "input_audio_buffer.speech_started" => MuseVoiceEvent::SpeechStarted {
            item_id: text("item_id"),
            audio_start_ms: number("audio_start_ms"),
        },
        "input_audio_buffer.speech_stopped" => MuseVoiceEvent::SpeechStopped {
            item_id: text("item_id"),
            audio_end_ms: number("audio_end_ms"),
        },
        "input_audio_buffer.committed" => {
            MuseVoiceEvent::InputCommitted { item_id: text("item_id") }
        }
        "conversation.item.input_audio_transcription.delta" => {
            MuseVoiceEvent::InputTranscriptDelta {
                item_id: text("item_id"),
                delta: text("delta").unwrap_or_default(),
            }
        }
        "conversation.item.input_audio_transcription.completed" => {
            MuseVoiceEvent::InputTranscriptCompleted {
                item_id: text("item_id"),
                transcript: text("transcript").unwrap_or_default(),
            }
        }
        "response.created" => MuseVoiceEvent::ResponseCreated { response_id: response_id() },
        "response.output_audio.delta" => {
            let delta = STANDARD.decode(text("delta").unwrap_or_default()).map_err(|_| {
                RealtimeError::protocol("Muse sent output audio that is not base64")
            })?;
            MuseVoiceEvent::OutputAudio { response_id: response_id(), delta: Bytes::from(delta) }
        }
        "response.output_audio_transcript.delta" => MuseVoiceEvent::OutputTranscriptDelta {
            response_id: response_id(),
            delta: text("delta").unwrap_or_default(),
        },
        "response.output_audio_transcript.done" => MuseVoiceEvent::OutputTranscriptDone {
            response_id: response_id(),
            transcript: text("transcript").unwrap_or_default(),
        },
        "response.done" => MuseVoiceEvent::ResponseDone {
            response_id: response_id(),
            status: message.pointer("/response/status").and_then(Value::as_str).map(str::to_string),
            total_tokens: message.pointer("/response/usage/total_tokens").and_then(Value::as_u64),
        },
        "conversation.item.added" => {
            let item = message.get("item");
            let field = |key: &str| {
                item.and_then(|item| item.get(key)).and_then(Value::as_str).map(str::to_string)
            };
            MuseVoiceEvent::ItemAdded {
                item_id: field("id"),
                item_type: field("type"),
                role: field("role"),
            }
        }
        "conversation.delegation.created" => match text("delegation_id") {
            Some(delegation_id) if !delegation_id.is_empty() => {
                MuseVoiceEvent::DelegationCreated { delegation_id }
            }
            _ => MuseVoiceEvent::Other { event_type: kind },
        },
        "delegation.tool_call" => match (text("call_id"), text("name")) {
            (Some(call_id), Some(name)) if !call_id.is_empty() && !name.is_empty() => {
                let arguments = match message.get("arguments") {
                    Some(Value::String(arguments)) => arguments.clone(),
                    Some(value @ Value::Object(_)) => value.to_string(),
                    _ => "{}".to_string(),
                };
                MuseVoiceEvent::ToolCall(MuseToolCall {
                    delegation_id: text("delegation_id").unwrap_or_default(),
                    call_id,
                    name,
                    arguments,
                })
            }
            _ => MuseVoiceEvent::Other { event_type: kind },
        },
        "delegation.item.created" => MuseVoiceEvent::ToolOutputAccepted {
            call_id: message.pointer("/item/call_id").and_then(Value::as_str).map(str::to_string),
        },
        "delegation.response.done" => MuseVoiceEvent::DelegationDone {
            delegation_id: text("delegation_id"),
            status: text("status"),
            output_text: text("output_text"),
            usage: message.get("usage").and_then(DelegationUsage::read),
        },
        "safety_violation" => MuseVoiceEvent::SafetyViolation {
            violation_type: text("violation_type").unwrap_or_else(|| "unknown".to_string()),
        },
        "error" => {
            let error = message.get("error").unwrap_or(message);
            let field = |key: &str| error.get(key).and_then(Value::as_str).map(str::to_string);
            MuseVoiceEvent::Error {
                kind: field("type").unwrap_or_else(|| "error".to_string()),
                message: field("message").unwrap_or_default(),
                param: field("param"),
            }
        }
        _ => MuseVoiceEvent::Other { event_type: kind },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegation_events_read_their_recorded_fields() {
        let call = parse(r#"{"message":{"arguments":"{\"order_id\":\"1042\"}","name":"get_order_status","call_id":"call_f2","delegation_id":"fallback_resp-b4__0","type":"delegation.tool_call"},"type":"delegation.tool_call","event_id":"cosmos_frontend_26"}"#).unwrap();
        assert_eq!(
            call,
            MuseVoiceEvent::ToolCall(MuseToolCall {
                delegation_id: "fallback_resp-b4__0".into(),
                call_id: "call_f2".into(),
                name: "get_order_status".into(),
                arguments: "{\"order_id\":\"1042\"}".into(),
            })
        );
        let done = parse(r#"{"message":{"usage":{"total_tokens":1735,"output_tokens_details":{"reasoning_tokens":77},"output_tokens":101,"input_tokens_details":{"cache_write_tokens":0,"cached_tokens":1265},"input_tokens":1634},"output_text":"Out for delivery.","status":"completed","delegation_id":"d","type":"delegation.response.done"},"type":"delegation.response.done","event_id":"e"}"#).unwrap();
        let usage = DelegationUsage {
            input_tokens: 1634,
            cached_tokens: 1265,
            cache_write_tokens: 0,
            output_tokens: 101,
            reasoning_tokens: 77,
        };
        assert_eq!(
            done,
            MuseVoiceEvent::DelegationDone {
                delegation_id: Some("d".into()),
                status: Some("completed".into()),
                output_text: Some("Out for delivery.".into()),
                usage: Some(usage),
            }
        );
        assert_eq!((usage.modality().output_text, usage.modality().reasoning), (24, 77));
    }

    #[test]
    fn an_error_reads_its_type_message_and_field() {
        let error = parse(r#"{"message":{"error":{"param":"session.delegation.responses.tools[0].type","message":"not a supported tool type","type":"invalid_request_error"},"type":"error"},"type":"error","event_id":""}"#).unwrap();
        assert_eq!(
            error,
            MuseVoiceEvent::Error {
                kind: "invalid_request_error".into(),
                message: "not a supported tool type".into(),
                param: Some("session.delegation.responses.tools[0].type".into()),
            }
        );
    }

    #[test]
    fn frames_without_a_type_are_refused_and_unknown_types_kept() {
        assert!(parse("[]").is_err());
        assert!(parse("not json").is_err());
        assert_eq!(
            parse(r#"{"type":"x.y","message":{"type":"x.y"}}"#).unwrap(),
            MuseVoiceEvent::Other { event_type: "x.y".into() }
        );
        assert!(parse(r#"{"type":"response.output_audio.delta","message":{"type":"response.output_audio.delta","delta":"%%"}}"#).is_err());
    }
}
