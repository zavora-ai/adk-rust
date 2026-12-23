use crate::RealtimeSession;
use crate::audio::{AudioChunk, AudioEncoding};
use crate::error::{RealtimeError, Result};
use crate::events::{ClientEvent, ServerEvent, ToolResponse};
use crate::session::ContextMutationOutcome;
use async_trait::async_trait;
use futures::Stream;
use serde_json::{Value, json};
use std::pin::Pin;

/// A minimal transport trait abstracting WebSocket, WebRTC, etc.
#[async_trait]
pub trait OpenAITransportLink: Send + Sync {
    /// Provide the unique session id.
    fn session_id(&self) -> &str;

    /// Is the transport currently connected and healthy?
    fn is_connected(&self) -> bool;

    /// Send a raw JSON payload to the provider.
    async fn send_raw(&self, payload: &Value) -> Result<()>;

    /// Read the next parsed ServerEvent from the provider.
    async fn receive_raw(&self) -> Option<Result<ServerEvent>>;

    /// Gracefully terminate the connection.
    async fn close(&self) -> Result<()>;

    /// Send PCM16 audio. For WebSocket, defaults to base64 encoding over `send_raw`.
    /// For WebRTC, this is MUST be overridden to directly write to the media track.
    async fn send_audio(&self, audio: &crate::audio::AudioChunk) -> Result<()> {
        self.send_audio_base64(&audio.to_base64()).await
    }

    /// Send base64-encoded PCM16 audio. Defaults to `input_audio_buffer.append` via `send_raw`.
    /// For WebRTC, this MUST be overridden to directly decode and write to the media track.
    async fn send_audio_base64(&self, audio_base64: &str) -> Result<()> {
        let event = json!({
            "type": "input_audio_buffer.append",
            "audio": audio_base64
        });
        self.send_raw(&event).await
    }

    /// Whether OpenAI plays the model's audio out itself, over WebRTC or a SIP call. It then
    /// knows what the user heard and truncates an interrupted reply on its own, and an
    /// interruption by the client also clears its output buffer.
    fn provider_plays_audio(&self) -> bool {
        false
    }

    /// Trigger a specific native configuration logic payload if needed by the transport
    /// Note: mostly WebRTC uses configure_session dynamically over the data channel
    async fn configure_session(&self, config: crate::config::RealtimeConfig) -> Result<()> {
        let update_json = convert_config_to_openai(&config);
        let event = json!({
            "type": "session.update",
            "session": update_json
        });
        // Without the payload: it holds the instructions, which can be private.
        tracing::debug!("sending session.update to OpenAI");
        self.send_raw(&event).await
    }
}

/// Convert this configuration to an OpenAI specific session configuration.
///
/// This follows the schema expected by the `session.update` client event for
/// the GA Realtime API (the nested `audio.input`/`audio.output` structure).
///
/// Reference: <https://developers.openai.com/api/docs/guides/realtime>
///
/// # Provider-specific overrides via `extra`
///
/// Any GA session field not modelled by [`RealtimeConfig`] can be supplied
/// through [`config.extra`](crate::config::RealtimeConfig::extra), which is
/// merged into the generated session object (caller values win). This is the
/// idiomatic way to set, e.g., `reasoning` (recommended for `gpt-realtime-2`:
/// `{"reasoning": {"effort": "low"}}`) or `speed` without a crate change.
/// `reasoning.effort` is intentionally **not** sent by default, because the
/// non-reasoning GA `gpt-realtime` model rejects it.
pub(crate) fn convert_config_to_openai(config: &crate::config::RealtimeConfig) -> Value {
    use crate::config::VadMode;

    let mut session_config = json!({
        "type": "realtime"
    });

    // Instructions (system prompt)
    if let Some(instruction) = &config.instruction {
        session_config["instructions"] = json!(instruction);
    }

    // Output modalities — GA API uses "output_modalities"
    // Default to ["audio"] for voice agents
    if let Some(modalities) = &config.modalities {
        session_config["output_modalities"] = json!(modalities);
    } else {
        session_config["output_modalities"] = json!(["audio"]);
    }

    // Max output tokens — GA renamed `max_response_output_tokens` → `max_output_tokens`.
    if let Some(max_tokens) = config.max_response_output_tokens {
        session_config["max_output_tokens"] = json!(max_tokens);
    }

    // ─── Audio configuration (nested GA format) ─────────────────────────────
    let mut audio_input = json!({ "format": audio_format(config.input_audio_format) });

    // Transcription model is config-driven (e.g. "whisper-1", "gpt-4o-transcribe",
    // "gpt-realtime-whisper"). Language is left unset so the API auto-detects;
    // set it via `extra` if you need to pin it.
    if let Some(transcription) = &config.input_audio_transcription {
        audio_input["transcription"] = json!({ "model": transcription.model });
    }

    // Turn detection / VAD — nested under audio.input in GA
    if let Some(vad) = &config.turn_detection {
        let interrupt_response = vad.interrupt_response.unwrap_or(true);
        audio_input["turn_detection"] = match vad.mode {
            VadMode::ServerVad => {
                let mut cfg = json!({
                    "type": "server_vad",
                    "interrupt_response": interrupt_response
                });
                if let Some(ms) = vad.silence_duration_ms {
                    cfg["silence_duration_ms"] = json!(ms);
                }
                if let Some(thresh) = vad.threshold {
                    cfg["threshold"] = json!(thresh);
                }
                if let Some(prefix) = vad.prefix_padding_ms {
                    cfg["prefix_padding_ms"] = json!(prefix);
                }
                cfg
            }
            VadMode::SemanticVad => {
                let mut cfg = json!({
                    "type": "semantic_vad",
                    "interrupt_response": interrupt_response
                });
                if let Some(eagerness) = &vad.eagerness {
                    cfg["eagerness"] = json!(eagerness);
                }
                cfg
            }
            // An absent key keeps the server's VAD on; `null` turns it off.
            VadMode::None => Value::Null,
        };
    }

    // Audio output
    let mut audio_output = json!({ "format": audio_format(config.output_audio_format) });

    if let Some(voice) = &config.voice {
        audio_output["voice"] = json!(voice);
    }

    session_config["audio"] = json!({
        "input": audio_input,
        "output": audio_output
    });

    // ─── Tools ──────────────────────────────────────────────────────────────
    if let Some(tools) = &config.tools {
        let tool_defs: Vec<Value> = tools
            .iter()
            .map(|t| {
                let mut def = json!({
                    "type": "function",
                    "name": t.name,
                });
                if let Some(desc) = &t.description {
                    def["description"] = json!(desc);
                }
                if let Some(params) = &t.parameters {
                    def["parameters"] = params.clone();
                }
                def
            })
            .collect();
        session_config["tools"] = json!(tool_defs);
    }

    if let Some(tool_choice) = &config.tool_choice {
        session_config["tool_choice"] = json!(tool_choice);
    }

    // Provider-specific overrides: merge `extra` object keys into the session
    // (caller values win). This is the supported escape hatch for GA fields the
    // typed config doesn't model — e.g. `reasoning`, `speed`, `prompt`.
    if let Some(Value::Object(extra)) = &config.extra
        && let Value::Object(session) = &mut session_config
    {
        for (key, value) in extra {
            session.insert(key.clone(), value.clone());
        }
    }

    session_config
}

/// The `audio.*.format` object of `encoding`. PCM runs at 24 kHz, the only rate the API takes,
/// and G.711 at 8 kHz.
fn audio_format(encoding: Option<AudioEncoding>) -> Value {
    match encoding.unwrap_or_default() {
        AudioEncoding::Pcm16 => json!({ "type": "audio/pcm", "rate": 24000 }),
        AudioEncoding::G711Ulaw => json!({ "type": "audio/pcmu" }),
        AudioEncoding::G711Alaw => json!({ "type": "audio/pcma" }),
    }
}

/// The session object for a session attached to a SIP call: [`convert_config_to_openai`]
/// without `audio.input.format` and `audio.output.format`, since the call fixes the media
/// format. An `audio` object set explicitly through `RealtimeConfig::extra` is kept as is.
pub(crate) fn call_session_config(config: &crate::config::RealtimeConfig) -> Value {
    let mut session = convert_config_to_openai(config);
    let explicit_audio = config.extra.as_ref().and_then(|extra| extra.get("audio")).is_some();
    if !explicit_audio {
        for direction in ["input", "output"] {
            if let Some(Value::Object(audio)) = session.pointer_mut(&format!("/audio/{direction}"))
            {
                audio.remove("format");
            }
        }
    }
    session
}

/// The universal Protocol Handler wrapping any transport layer.
pub struct OpenAIProtocolHandler<T: OpenAITransportLink> {
    pub transport: T,
}

impl<T: OpenAITransportLink> OpenAIProtocolHandler<T> {
    pub fn new(transport: T) -> Self {
        Self { transport }
    }
}

#[async_trait]
impl<T: OpenAITransportLink> RealtimeSession for OpenAIProtocolHandler<T> {
    fn session_id(&self) -> &str {
        self.transport.session_id()
    }

    fn is_connected(&self) -> bool {
        self.transport.is_connected()
    }

    async fn send_audio(&self, audio: &AudioChunk) -> Result<()> {
        self.transport.send_audio(audio).await
    }

    async fn send_audio_base64(&self, audio_base64: &str) -> Result<()> {
        self.transport.send_audio_base64(audio_base64).await
    }

    async fn send_text(&self, text: &str) -> Result<()> {
        let event = json!({
            "type": "conversation.item.create",
            "item": {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": text
                }]
            }
        });
        self.transport.send_raw(&event).await
    }

    async fn send_video_frame(&self, mime_type: &str, data_base64: &str) -> Result<()> {
        // OpenAI Realtime accepts images as an input_image content part on a
        // conversation item (data URL). Callers should throttle frames — this is
        // image-in-context, not a continuous video stream like Gemini.
        let event = json!({
            "type": "conversation.item.create",
            "item": {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_image",
                    "image_url": format!("data:{mime_type};base64,{data_base64}")
                }]
            }
        });
        self.transport.send_raw(&event).await
    }

    async fn send_tool_output(&self, response: ToolResponse) -> Result<()> {
        let output = match &response.output {
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).unwrap_or_default(),
        };

        let event = json!({
            "type": "conversation.item.create",
            "item": {
                "type": "function_call_output",
                "call_id": response.call_id,
                "output": output
            }
        });
        self.transport.send_raw(&event).await
    }

    async fn send_tool_response(&self, response: ToolResponse) -> Result<()> {
        // Output, then one response trigger. For *parallel* tool calls the runner
        // uses `send_tool_output` per call + a single `create_response` once the
        // dispatch response is done, so it must not fire one create per output.
        self.send_tool_output(response).await?;
        self.create_response().await
    }

    async fn commit_audio(&self) -> Result<()> {
        let event = json!({ "type": "input_audio_buffer.commit" });
        self.transport.send_raw(&event).await
    }

    async fn clear_audio(&self) -> Result<()> {
        let event = json!({ "type": "input_audio_buffer.clear" });
        self.transport.send_raw(&event).await
    }

    async fn create_response(&self) -> Result<()> {
        let event = json!({ "type": "response.create" });
        self.transport.send_raw(&event).await
    }

    async fn interrupt(&self) -> Result<()> {
        self.transport.send_raw(&json!({ "type": "response.cancel" })).await?;
        if self.transport.provider_plays_audio() {
            self.transport.send_raw(&json!({ "type": "output_audio_buffer.clear" })).await?;
        }
        Ok(())
    }

    async fn truncate_audio(
        &self,
        item_id: &str,
        content_index: u32,
        heard: std::time::Duration,
    ) -> Result<()> {
        if self.transport.provider_plays_audio() {
            return Ok(());
        }
        let event = json!({
            "type": "conversation.item.truncate",
            "item_id": item_id,
            "content_index": content_index,
            // Rounded down: more than the item holds is refused.
            "audio_end_ms": heard.as_millis() as u64
        });
        self.transport.send_raw(&event).await
    }

    async fn send_event(&self, event: ClientEvent) -> Result<()> {
        match event {
            ClientEvent::Message { role, parts } => {
                let payload = translate_client_message(&role, parts);
                tracing::info!(role = ?role, "injecting mid-flight context via native adk-rust types");
                self.transport.send_raw(&payload).await
            }
            ClientEvent::UpdateSession { .. } => {
                tracing::error!(
                    "internal UpdateSession intent leaked to the OpenAI transport socket"
                );
                Err(RealtimeError::ProviderError("Internal intent leaked to transport".to_string()))
            }
            other => {
                let value = serde_json::to_value(&other)
                    .map_err(|e| RealtimeError::protocol(format!("serialize error: {e}")))?;
                self.transport.send_raw(&value).await
            }
        }
    }

    async fn next_event(&self) -> Option<Result<ServerEvent>> {
        self.transport.receive_raw().await
    }

    fn events(&self) -> Pin<Box<dyn Stream<Item = Result<ServerEvent>> + Send + '_>> {
        Box::pin(futures::stream::unfold(self, |session| async move {
            let event = session.transport.receive_raw().await?;
            Some((event, session))
        }))
    }

    async fn close(&self) -> Result<()> {
        self.transport.close().await
    }

    async fn mutate_context(
        &self,
        config: crate::config::RealtimeConfig,
    ) -> Result<ContextMutationOutcome> {
        tracing::info!("updating OpenAI realtime session context via unified transport handler");
        self.transport.configure_session(config).await?;
        Ok(ContextMutationOutcome::Applied)
    }
}

/// Pure translation function for converting a standard `adk_core` message into
/// OpenAI Realtime API's native `conversation.item.create` payload.
pub(crate) fn translate_client_message(role: &str, parts: Vec<adk_core::types::Part>) -> Value {
    let openai_role = match role {
        "system" | "developer" => "system",
        "user" => "user",
        "model" | "assistant" => "assistant",
        _ => "user",
    };

    let mut content: Vec<Value> = Vec::new();
    for p in parts {
        match p {
            adk_core::types::Part::Text { text } => {
                content.push(json!({ "type": "input_text", "text": text }));
            }
            adk_core::types::Part::InlineData { mime_type, data, .. } => {
                if mime_type.starts_with("audio/") {
                    use base64::Engine;
                    let encoded = base64::engine::general_purpose::STANDARD.encode(&data);
                    content.push(json!({ "type": "input_audio", "audio": encoded }));
                } else {
                    tracing::warn!(
                        "dropping unsupported InlineData (non-audio) part in OpenAI session: {mime_type}"
                    );
                }
            }
            adk_core::types::Part::FileData { file_uri, .. } => {
                tracing::warn!("dropping unsupported FileData part in OpenAI session: {file_uri}");
            }
            adk_core::types::Part::Thinking { .. } => {
                tracing::warn!("dropping unsupported Thinking part in OpenAI session");
            }
            adk_core::types::Part::FunctionCall { name, .. } => {
                tracing::warn!("dropping unsupported FunctionCall part in OpenAI session: {name}");
            }
            adk_core::types::Part::FunctionResponse { .. } => {
                tracing::warn!("dropping unsupported FunctionResponse part in OpenAI session");
            }
            adk_core::types::Part::ServerToolCall { .. } => {
                tracing::warn!("dropping unsupported ServerToolCall part in OpenAI session");
            }
            adk_core::types::Part::ServerToolResponse { .. } => {
                tracing::warn!("dropping unsupported ServerToolResponse part in OpenAI session");
            }
            adk_core::types::Part::EmbeddedResource { resource } => {
                tracing::warn!(
                    "dropping unsupported EmbeddedResource part in OpenAI session: {}",
                    resource.uri()
                );
            }
        }
    }

    json!({
        "type": "conversation.item.create",
        "item": {
            "type": "message",
            "role": openai_role,
            "content": content
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::types::Part;

    #[test]
    fn test_openai_translate_text_only() {
        let parts = vec![Part::Text { text: "Hello".to_string() }];
        let value = translate_client_message("user", parts);
        let item = &value["item"];
        assert_eq!(item["role"], "user");
        let content = item["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "input_text");
        assert_eq!(content[0]["text"], "Hello");
    }

    #[test]
    fn test_openai_translate_text_and_audio() {
        let parts = vec![
            Part::Text { text: "Listen:".to_string() },
            Part::inline_data("audio/wav", vec![0x1, 0x2, 0x3]),
        ];
        let value = translate_client_message("user", parts);
        let content = value["item"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "input_text");
        assert_eq!(content[0]["text"], "Listen:");
        assert_eq!(content[1]["type"], "input_audio");
        assert_eq!(content[1]["audio"], "AQID");
    }

    #[test]
    fn test_openai_skips_unsupported_parts() {
        let parts = vec![
            Part::Text { text: "First".to_string() },
            Part::inline_data("image/png", vec![0x1]),
            Part::Thinking { thinking: "Hmm".to_string(), signature: None },
            Part::Text { text: "Last".to_string() },
        ];
        let value = translate_client_message("user", parts);
        let content = value["item"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["text"], "First");
        assert_eq!(content[1]["text"], "Last");
    }

    /// The instructions of a session can be private, so configuring one never logs them.
    #[tokio::test]
    async fn configuring_a_session_does_not_log_its_instructions() {
        #[derive(Clone, Default)]
        struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Captured {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        struct Link;
        #[async_trait]
        impl OpenAITransportLink for Link {
            fn session_id(&self) -> &str {
                "link"
            }
            fn is_connected(&self) -> bool {
                true
            }
            async fn receive_raw(&self) -> Option<Result<ServerEvent>> {
                None
            }
            async fn close(&self) -> Result<()> {
                Ok(())
            }
            async fn send_raw(&self, payload: &Value) -> Result<()> {
                assert_eq!(payload["session"]["instructions"], "The vault code is 4711.");
                Ok(())
            }
        }

        let logs = Captured::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        {
            let _capturing = tracing::subscriber::set_default(subscriber);
            let config = crate::config::RealtimeConfig::default()
                .with_instruction("The vault code is 4711.");
            Link.configure_session(config).await.unwrap();
        }
        let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("session.update"), "{logged}");
        assert!(!logged.contains("4711"), "{logged}");
    }
}
