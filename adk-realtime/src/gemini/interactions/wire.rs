//! Wire frames of the Gemini Live Interactions API (`v1beta`).
//!
//! Every shape here is one the service sent or accepted on 2026-12-20 (the recorded frames are
//! in `tests/fixtures/gemini_interactions/`), except where a comment says otherwise.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The body of `POST /v1beta/interactions` that creates a live interaction.
///
/// `store` is always sent: the service refuses a live interaction stored or with `store`
/// omitted ("store=true is not supported for this model; set store=false.").
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct CreateRequest {
    pub model: String,
    pub store: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_instruction: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<FunctionTool>,
    pub generation_config: GenerationConfig,
}

/// A custom function declaration. It has no `behavior`: the service answers one with
/// "Unknown parameter 'behavior' at 'tools[0]'".
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct FunctionTool {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema (draft 2020-12).
    pub parameters: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct GenerationConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// One speaker. A flat object is refused ("Unknown parameter 'voice' at
    /// 'generation_config.speech_config'").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speech_config: Option<[Speaker; 1]>,
    pub audio_config: AudioConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcription_config: Option<TranscriptionConfig>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Speaker {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// Input stream and turn detection. It has no `activity_handling`: the service refuses one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct AudioConfig {
    pub input_stream: &'static str,
    pub vad_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_padding_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silence_duration_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct TranscriptionConfig {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub language_codes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom_vocabulary: Vec<String>,
}

/// The reply to a create: the interaction's ID, which the socket's `interaction.connect` names.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CreateResponse {
    pub id: Option<String>,
}

/// An error body, on a REST reply or an `error` frame: `{"error": {"code", "message"}}`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub(crate) struct ErrorBody {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct ErrorEnvelope {
    #[serde(default)]
    pub error: Option<ErrorBody>,
}

/// A frame the client sends on the live socket.
#[derive(Debug, Serialize)]
#[serde(tag = "event_type")]
pub(crate) enum ClientFrame<'a> {
    /// The first frame. The field is `id`: `interaction_id` is refused with
    /// `parameter_unknown`.
    #[serde(rename = "interaction.connect")]
    Connect { id: &'a str },
    /// Base64 PCM16LE at 16 kHz.
    #[serde(rename = "input.audio.append")]
    AudioAppend { data: String },
    #[serde(rename = "input.audio.activity_start")]
    ActivityStart {},
    #[serde(rename = "input.audio.activity_end")]
    ActivityEnd {},
    #[serde(rename = "input.video.append")]
    VideoAppend { mime_type: &'a str, data: &'a str },
    #[serde(rename = "input")]
    Input { content: Vec<InputContent<'a>> },
    /// A tool's result. It has no `scheduling`: the service answers one with
    /// `parameter_unknown`.
    #[serde(rename = "function_result")]
    FunctionResult { call_id: &'a str, name: &'a str, is_error: bool, result: &'a Value },
    /// Applied while idle and while awaiting a tool result.
    #[serde(rename = "interaction.update")]
    Update { system_instruction: &'a str },
    #[serde(rename = "interaction.complete")]
    Complete {},
    #[serde(rename = "interaction.cancel")]
    Cancel {},
}

/// One item of an `input` frame.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum InputContent<'a> {
    Text { text: &'a str },
}

/// A frame the service sends on the live socket.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "event_type")]
pub(crate) enum ServerFrame {
    #[serde(rename = "interaction.connected")]
    Connected {},
    #[serde(rename = "interaction.created")]
    Created {
        #[serde(default)]
        interaction_id: Option<String>,
    },
    /// `status` is `in_progress`, `requires_action`, `idle`, `completed`, `failed` or
    /// `cancelled`. An `in_progress` update at the end of each stretch of output carries the
    /// interaction's cumulative usage.
    #[serde(rename = "interaction.status_update")]
    StatusUpdate {
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        usage: Option<WireUsage>,
    },
    /// The service will end the socket soon; reconnect with the same ID. Documented, not
    /// observed (it comes about an hour into a socket). `time_left` is not documented.
    #[serde(rename = "interaction.requires_reconnection")]
    RequiresReconnection {
        #[serde(default)]
        time_left: Option<String>,
    },
    #[serde(rename = "interaction.completed")]
    Completed {
        #[serde(default)]
        usage: Option<WireUsage>,
    },
    /// The spelling the service sends.
    #[serde(rename = "interaction.cancelled")]
    Cancelled {
        #[serde(default)]
        usage: Option<WireUsage>,
    },
    /// The American spelling, accepted as the same event.
    #[serde(rename = "interaction.canceled")]
    Canceled {
        #[serde(default)]
        usage: Option<WireUsage>,
    },
    #[serde(rename = "output.audio.start")]
    AudioStart {
        #[serde(default)]
        stream_id: Option<String>,
    },
    /// Base64 PCM16LE at 24 kHz.
    #[serde(rename = "output.audio.append")]
    AudioAppend {
        #[serde(default)]
        stream_id: Option<String>,
        #[serde(default)]
        data: String,
    },
    #[serde(rename = "output.audio.stop")]
    AudioStop {
        #[serde(default)]
        stream_id: Option<String>,
    },
    /// `source` is `model` or `user`; only the start frame names it.
    #[serde(rename = "output.transcript.start")]
    TranscriptStart {
        #[serde(default)]
        transcript_id: Option<String>,
        #[serde(default)]
        source: Option<String>,
    },
    /// `transcription_type` is `final` or `interim`.
    #[serde(rename = "output.transcript.delta")]
    TranscriptDelta {
        #[serde(default)]
        transcript_id: Option<String>,
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        transcription_type: Option<String>,
    },
    #[serde(rename = "output.transcript.stop")]
    TranscriptStop {
        #[serde(default)]
        transcript_id: Option<String>,
    },
    /// The user's speech cut the model's output off.
    #[serde(rename = "output.interrupted")]
    Interrupted {},
    #[serde(rename = "function_call")]
    FunctionCall {
        call_id: String,
        name: String,
        #[serde(default)]
        arguments: Option<Value>,
    },
    /// Documented as per-turn token deltas on `gemini-live-1`; not observed.
    #[serde(rename = "usage_update")]
    UsageUpdate {
        #[serde(default)]
        usage: Option<WireUsage>,
    },
    #[serde(rename = "error")]
    Error {
        #[serde(default)]
        error: Option<ErrorBody>,
    },
    /// `step.*` and any event this version does not know.
    #[serde(other)]
    Unknown,
}

/// What [`parse_frame`] made of a text frame.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Parsed {
    Frame(ServerFrame),
    /// A frame of a known type whose fields did not match, named by type only: its contents
    /// may hold transcripts or tool arguments.
    Malformed {
        event_type: String,
    },
    /// Not JSON, or JSON without an `event_type`.
    Ignored,
}

/// Parses one text frame from the live socket.
pub(crate) fn parse_frame(text: &str) -> Parsed {
    match serde_json::from_str::<ServerFrame>(text) {
        Ok(frame) => Parsed::Frame(frame),
        Err(_) => match serde_json::from_str::<Value>(text) {
            Ok(value) => match value.get("event_type").and_then(Value::as_str) {
                Some(event_type) => Parsed::Malformed { event_type: event_type.to_string() },
                None => Parsed::Ignored,
            },
            Err(_) => Parsed::Ignored,
        },
    }
}

/// A usage object: the interaction's running totals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(crate) struct WireUsage {
    #[serde(default)]
    pub total_tokens: Option<u64>,
    #[serde(default)]
    pub total_input_tokens: Option<u64>,
    #[serde(default)]
    pub total_output_tokens: Option<u64>,
    #[serde(default)]
    pub total_thought_tokens: Option<u64>,
    #[serde(default)]
    pub total_cached_tokens: Option<u64>,
    #[serde(default)]
    pub total_tool_use_tokens: Option<u64>,
    #[serde(default)]
    pub input_tokens_by_modality: Vec<ModalityTokens>,
    #[serde(default)]
    pub output_tokens_by_modality: Vec<ModalityTokens>,
    #[serde(default)]
    pub cached_tokens_by_modality: Vec<ModalityTokens>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(crate) struct ModalityTokens {
    #[serde(default)]
    pub modality: String,
    #[serde(default)]
    pub tokens: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_create_body_has_the_shape_the_service_accepted() {
        let body = CreateRequest {
            model: "gemini-live-1".into(),
            store: false,
            system_instruction: Some("Be brief.".into()),
            tools: vec![FunctionTool {
                kind: "function",
                name: "get_time".into(),
                description: None,
                parameters: json!({"type": "object"}),
            }],
            generation_config: GenerationConfig {
                thinking_level: None,
                temperature: None,
                speech_config: Some([Speaker { voice: Some("Puck".into()), language: None }]),
                audio_config: AudioConfig {
                    input_stream: "audio/pcm;rate=16000",
                    vad_mode: "auto",
                    prefix_padding_ms: None,
                    silence_duration_ms: None,
                },
                transcription_config: None,
            },
        };
        assert_eq!(
            serde_json::to_value(&body).unwrap(),
            json!({
                "model": "gemini-live-1",
                "store": false,
                "system_instruction": "Be brief.",
                "tools": [{"type": "function", "name": "get_time", "parameters": {"type": "object"}}],
                "generation_config": {
                    "speech_config": [{"voice": "Puck"}],
                    "audio_config": {"input_stream": "audio/pcm;rate=16000", "vad_mode": "auto"}
                }
            })
        );
    }

    #[test]
    fn client_frames_carry_the_event_type_and_no_refused_field() {
        let result = json!({"time": "14:05"});
        let frames = [
            (
                ClientFrame::Connect { id: "v1_x" },
                json!({"event_type": "interaction.connect", "id": "v1_x"}),
            ),
            (
                ClientFrame::FunctionResult {
                    call_id: "c1",
                    name: "get_time",
                    is_error: false,
                    result: &result,
                },
                json!({"event_type": "function_result", "call_id": "c1", "name": "get_time", "is_error": false, "result": {"time": "14:05"}}),
            ),
            (ClientFrame::Complete {}, json!({"event_type": "interaction.complete"})),
            (
                ClientFrame::Input { content: vec![InputContent::Text { text: "hi" }] },
                json!({"event_type": "input", "content": [{"type": "text", "text": "hi"}]}),
            ),
            (
                ClientFrame::Update { system_instruction: "Answer in French." },
                json!({"event_type": "interaction.update", "system_instruction": "Answer in French."}),
            ),
        ];
        for (frame, expected) in frames {
            assert_eq!(serde_json::to_value(&frame).unwrap(), expected);
        }
    }

    #[test]
    fn both_cancel_spellings_parse_and_unknown_frames_are_kept_apart() {
        assert_eq!(
            parse_frame(r#"{"event_type":"interaction.cancelled"}"#),
            Parsed::Frame(ServerFrame::Cancelled { usage: None })
        );
        assert_eq!(
            parse_frame(r#"{"event_type":"interaction.canceled"}"#),
            Parsed::Frame(ServerFrame::Canceled { usage: None })
        );
        assert_eq!(
            parse_frame(r#"{"event_type":"step.delta","x":1}"#),
            Parsed::Frame(ServerFrame::Unknown)
        );
        assert_eq!(parse_frame(r#"{"no_type":true}"#), Parsed::Ignored);
        assert_eq!(parse_frame("not json"), Parsed::Ignored);
        assert_eq!(
            parse_frame(r#"{"event_type":"function_call","name":"get_time"}"#),
            Parsed::Malformed { event_type: "function_call".into() }
        );
    }

    #[test]
    fn a_status_update_carries_cumulative_usage() {
        let frame = parse_frame(
            r#"{"interaction_id":"v1_x","status":"in_progress","usage":{"total_tokens":632,
            "total_input_tokens":288,"input_tokens_by_modality":[{"modality":"text","tokens":288}],
            "total_output_tokens":83,"output_tokens_by_modality":[{"modality":"text","tokens":12},
            {"modality":"audio","tokens":71}],"total_thought_tokens":261},
            "event_type":"interaction.status_update"}"#,
        );
        let Parsed::Frame(ServerFrame::StatusUpdate { status, usage: Some(usage) }) = frame else {
            panic!("{frame:?}");
        };
        assert_eq!(status.as_deref(), Some("in_progress"));
        assert_eq!(usage.total_tokens, Some(632));
        assert_eq!(
            usage.output_tokens_by_modality[1],
            ModalityTokens { modality: "audio".into(), tokens: 71 }
        );
    }
}
