//! What a configured session sends to OpenAI, read at the transport.
//!
//! The shapes follow the Realtime client events reference
//! (<https://developers.openai.com/api/reference/resources/realtime/client-events>).

#![cfg(feature = "openai")]

use std::sync::Arc;

use adk_realtime::audio::AudioEncoding;
use adk_realtime::config::{RealtimeConfig, VadConfig};
use adk_realtime::error::Result;
use adk_realtime::events::ServerEvent;
use adk_realtime::openai::{OpenAIProtocolHandler, OpenAITransportLink};
use adk_realtime::session::RealtimeSession;
use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};

/// A transport that keeps what it is asked to send.
#[derive(Clone, Default)]
struct Wire {
    sent: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl OpenAITransportLink for Wire {
    fn session_id(&self) -> &str {
        "wire"
    }
    fn is_connected(&self) -> bool {
        true
    }
    async fn send_raw(&self, payload: &Value) -> Result<()> {
        self.sent.lock().push(payload.clone());
        Ok(())
    }
    async fn receive_raw(&self) -> Option<Result<ServerEvent>> {
        None
    }
    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

/// The `session.audio` object of the `session.update` for `config`.
async fn audio(config: RealtimeConfig) -> Value {
    let wire = Wire::default();
    OpenAIProtocolHandler::new(wire.clone()).mutate_context(config).await.unwrap();
    let sent = wire.sent.lock().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["type"], "session.update");
    sent[0]["session"]["audio"].clone()
}

#[tokio::test]
async fn disabled_vad_is_sent_as_null() {
    let audio = audio(RealtimeConfig::default().without_vad()).await;
    assert_eq!(audio["input"].get("turn_detection"), Some(&Value::Null));
}

#[tokio::test]
async fn unset_vad_keeps_the_servers_setting() {
    let audio = audio(RealtimeConfig::default()).await;
    assert_eq!(audio["input"].get("turn_detection"), None);
}

#[tokio::test]
async fn the_configured_interruption_is_sent() {
    let server =
        audio(RealtimeConfig::default().with_vad(VadConfig::server_vad().with_interrupt(false)))
            .await;
    assert_eq!(
        server["input"]["turn_detection"],
        json!({ "type": "server_vad", "silence_duration_ms": 500, "interrupt_response": false })
    );

    let semantic =
        audio(RealtimeConfig::default().with_vad(VadConfig::semantic_vad().with_interrupt(false)))
            .await;
    assert_eq!(
        semantic["input"]["turn_detection"],
        json!({ "type": "semantic_vad", "interrupt_response": false })
    );

    let default = audio(RealtimeConfig::default().with_server_vad()).await;
    assert_eq!(default["input"]["turn_detection"]["interrupt_response"], json!(true));
}

#[tokio::test]
async fn the_configured_audio_formats_are_sent() {
    let pcm = json!({ "type": "audio/pcm", "rate": 24000 });
    let default = audio(RealtimeConfig::default()).await;
    assert_eq!(default["input"]["format"], pcm);
    assert_eq!(default["output"]["format"], pcm);

    let telephone = audio(RealtimeConfig {
        input_audio_format: Some(AudioEncoding::G711Ulaw),
        output_audio_format: Some(AudioEncoding::G711Alaw),
        ..Default::default()
    })
    .await;
    assert_eq!(telephone["input"]["format"], json!({ "type": "audio/pcmu" }));
    assert_eq!(telephone["output"]["format"], json!({ "type": "audio/pcma" }));
}
