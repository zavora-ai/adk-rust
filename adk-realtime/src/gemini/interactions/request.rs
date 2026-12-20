//! The create request a [`RealtimeConfig`] describes.

use adk_core::SchemaAdapter;
use serde_json::{Value, json};

use super::wire::{
    AudioConfig, CreateRequest, FunctionTool, GenerationConfig, Speaker, TranscriptionConfig,
};
use crate::audio::AudioEncoding;
use crate::config::{RealtimeConfig, ToolDefinition, VadMode};
use crate::error::{RealtimeError, Result};

/// The input stream the session sends: PCM16LE mono at 16 kHz.
pub(crate) const INPUT_STREAM: &str = "audio/pcm;rate=16000";

/// Who detects the user's turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnDetection {
    /// The service's own activity detection (`vad_mode: auto`), the default.
    Automatic,
    /// The client sends `input.audio.activity_start` and `input.audio.activity_end`
    /// (`vad_mode: manual`).
    Manual,
}

impl TurnDetection {
    pub(crate) fn from_config(config: &RealtimeConfig) -> Self {
        match config.turn_detection.as_ref().map(|vad| vad.mode) {
            Some(VadMode::None) => Self::Manual,
            Some(VadMode::ServerVad | VadMode::SemanticVad) | None => Self::Automatic,
        }
    }
}

fn extra_str<'a>(config: &'a RealtimeConfig, key: &str) -> Option<&'a str> {
    config.extra.as_ref()?.get(key)?.as_str()
}

/// A tool declaration: its parameters normalised to the JSON Schema subset Gemini accepts, and
/// no `behavior`, which the Interactions API refuses.
fn function_tool(tool: &ToolDefinition) -> FunctionTool {
    if tool.behavior.is_some() {
        tracing::debug!(
            tool.name = %tool.name,
            "gemini interactions declares no tool behavior; the setting is not sent"
        );
    }
    let parameters = tool.parameters.clone().map_or_else(
        || json!({"type": "object", "properties": {}}),
        |schema| adk_gemini::GeminiSchemaAdapter::json_schema().normalize_schema(schema),
    );
    FunctionTool {
        kind: "function",
        name: tool.name.clone(),
        description: tool.description.clone(),
        parameters,
    }
}

/// The body that creates a live interaction on `model` for `config`.
///
/// # Errors
///
/// [`RealtimeError::ConfigError`] when `config` asks for something a live interaction cannot
/// do: output without audio, or audio in an encoding other than PCM16.
pub(crate) fn create_request(model: &str, config: &RealtimeConfig) -> Result<CreateRequest> {
    if let Some(modalities) = &config.modalities
        && !modalities.iter().any(|m| m.eq_ignore_ascii_case("audio"))
    {
        return Err(RealtimeError::config(
            "Gemini Live Interactions always answers in audio, with text in its transcripts; \
             leave `modalities` unset or include \"audio\"",
        ));
    }
    for (side, encoding) in
        [("input", config.input_audio_format), ("output", config.output_audio_format)]
    {
        if let Some(encoding @ (AudioEncoding::G711Ulaw | AudioEncoding::G711Alaw)) = encoding {
            return Err(RealtimeError::config(format!(
                "Gemini Live Interactions takes and returns PCM16 audio; the {side} format \
                 {encoding} is not supported. Transcode to PCM16 (16 kHz in, 24 kHz out)"
            )));
        }
    }
    let detection = TurnDetection::from_config(config);
    let vad = config.turn_detection.as_ref();
    // The service refuses tuning with manual detection ("silence_duration_ms cannot be set
    // when vad_mode is manual").
    let (vad_mode, prefix_padding_ms, silence_duration_ms) = match detection {
        TurnDetection::Automatic => (
            "auto",
            vad.and_then(|vad| vad.prefix_padding_ms),
            vad.and_then(|vad| vad.silence_duration_ms),
        ),
        TurnDetection::Manual => ("manual", None, None),
    };
    let language = extra_str(config, "language_code").map(str::to_string);
    let speech_config = (config.voice.is_some() || language.is_some())
        .then(|| [Speaker { voice: config.voice.clone(), language: language.clone() }]);
    let transcription_config = language
        .map(|code| TranscriptionConfig { language_codes: vec![code], custom_vocabulary: vec![] });
    let tools = config.tools.iter().flatten().map(function_tool).collect();
    Ok(CreateRequest {
        model: model.strip_prefix("models/").unwrap_or(model).to_string(),
        store: false,
        system_instruction: config.instruction.clone(),
        tools,
        generation_config: GenerationConfig {
            thinking_level: extra_str(config, "thinking_level").map(str::to_string),
            temperature: config.temperature,
            speech_config,
            audio_config: AudioConfig {
                input_stream: INPUT_STREAM,
                vad_mode,
                prefix_padding_ms,
                silence_duration_ms,
            },
            transcription_config,
        },
    })
}

/// The session description [`ServerEvent::SessionCreated`](crate::events::ServerEvent) and
/// [`ServerEvent::SessionUpdated`](crate::events::ServerEvent) carry.
pub(crate) fn session_value(interaction_id: &str, model: &str) -> Value {
    json!({
        "provider": "gemini-interactions",
        "interactionId": interaction_id,
        "model": model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VadConfig;

    #[test]
    fn a_default_config_creates_an_unstored_auto_vad_interaction() {
        let request = create_request("models/gemini-live-1", &RealtimeConfig::default()).unwrap();
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({
                "model": "gemini-live-1",
                "store": false,
                "generation_config": {
                    "audio_config": {"input_stream": "audio/pcm;rate=16000", "vad_mode": "auto"}
                }
            })
        );
    }

    #[test]
    fn voice_language_thinking_and_tools_take_the_accepted_shapes() {
        let config = RealtimeConfig::default()
            .with_instruction("Be brief.")
            .with_voice("Kore")
            .with_language("fr-FR")
            .with_thinking_level(adk_core::Effort::Low)
            .with_vad(VadConfig::server_vad().with_silence_duration(700))
            .with_tool(
                ToolDefinition::new("get_time")
                    .with_description("Current time in a city.")
                    .with_parameters(json!({
                        "type": "object",
                        "properties": {"city": {"type": "string"}},
                        "required": ["city"]
                    }))
                    .with_behavior(crate::config::ToolBehavior::NonBlocking),
            );
        let body = serde_json::to_value(create_request("gemini-live-1", &config).unwrap()).unwrap();
        assert_eq!(body["system_instruction"], "Be brief.");
        assert_eq!(
            body["generation_config"],
            json!({
                "thinking_level": "low",
                "speech_config": [{"voice": "Kore", "language": "fr-FR"}],
                "audio_config": {
                    "input_stream": "audio/pcm;rate=16000",
                    "vad_mode": "auto",
                    "silence_duration_ms": 700
                },
                "transcription_config": {"language_codes": ["fr-FR"]}
            })
        );
        let tool = &body["tools"][0];
        assert_eq!(
            (tool["type"].as_str(), tool["name"].as_str()),
            (Some("function"), Some("get_time"))
        );
        assert!(tool.get("behavior").is_none(), "{tool}");
        assert_eq!(tool["parameters"]["required"], json!(["city"]));
    }

    #[test]
    fn manual_detection_sends_no_tuning() {
        let config = RealtimeConfig::default().without_vad();
        let body = serde_json::to_value(create_request("gemini-live-1", &config).unwrap()).unwrap();
        assert_eq!(
            body["generation_config"]["audio_config"],
            json!({"input_stream": "audio/pcm;rate=16000", "vad_mode": "manual"})
        );
        assert_eq!(TurnDetection::from_config(&config), TurnDetection::Manual);
    }

    #[test]
    fn text_only_output_and_g711_audio_are_refused() {
        let text_only = RealtimeConfig::default().with_modalities(vec!["text".to_string()]);
        assert!(matches!(
            create_request("gemini-live-1", &text_only),
            Err(RealtimeError::ConfigError(_))
        ));
        let mulaw = RealtimeConfig {
            input_audio_format: Some(AudioEncoding::G711Ulaw),
            ..Default::default()
        };
        assert!(
            matches!(create_request("gemini-live-1", &mulaw), Err(RealtimeError::ConfigError(m)) if m.contains("PCM16"))
        );
    }
}
