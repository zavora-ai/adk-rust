//! Muse Realtime Voice behind the provider-neutral [`RealtimeModel`] and [`RealtimeSession`]
//! traits.

use std::pin::Pin;

use adk_core::ModelCallScope;
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::Stream;
use serde_json::json;

use super::SAMPLE_RATE;
use super::config::MuseVoiceConfig;
use super::events::MuseVoiceEvent;
use super::meter::MuseVoiceMeter;
use super::session::{MuseVoiceSession, MuseVoiceSessions};
use crate::audio::{AudioChunk, AudioEncoding, AudioFormat};
use crate::config::RealtimeConfig;
use crate::error::{RealtimeError, Result};
use crate::events::{ClientEvent, ErrorInfo, ServerEvent, ToolResponse};
use crate::metering::DurationPricing;
use crate::model::RealtimeModel;
use crate::session::{BoxedSession, ContextMutationOutcome, DisconnectReason, RealtimeSession};

/// Muse Realtime Voice as a [`RealtimeModel`], so `RealtimeAgent` and `RealtimeRunner` can
/// host it.
///
/// Each [`connect`](RealtimeModel::connect) starts from the base [`MuseVoiceConfig`] and
/// applies the [`RealtimeConfig`]'s model, instruction and voice. Muse runs no tools in the
/// session, so a configuration that declares tools is refused: delegated work reaches the
/// application through [`MuseVoiceSession::subscribe`] ([`MuseDelegationBridge`](super::MuseDelegationBridge),
/// [`MuseToolDriver`](super::MuseToolDriver)). Audio is PCM16 at 24 kHz in both directions;
/// VAD, temperature, modalities and transcription settings have no Muse equivalent and are
/// ignored.
///
/// A session connected inside a metered [`ModelCallScope`] (`ModelCallScope::within`) gets a
/// [`MuseVoiceMeter`], so a cap in the scope's spend ledger or budget stops it, and a cap that
/// refuses the first minute refuses the session before it connects. `RealtimeAgent` and
/// `RealtimeRunner` connect inside their run's scope. A session connected outside any scope is
/// not metered, which is logged as a warning.
///
/// # Example
///
/// ```no_run
/// use adk_realtime::muse::{MuseVoiceConfig, MuseVoiceModel, MuseVoiceSessions};
/// use adk_realtime::{RealtimeConfig, RealtimeModel};
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let model = MuseVoiceModel::new(
///     MuseVoiceSessions::new(std::env::var("META_API_KEY")?),
///     MuseVoiceConfig::new("You answer questions about opening hours."),
/// );
/// let session = model.connect(RealtimeConfig::default().with_voice("jade")).await?;
/// session.send_text("The caller typed: are you open on Sunday?").await?;
/// session.create_response().await?;
/// # Ok(()) }
/// ```
pub struct MuseVoiceModel {
    sessions: MuseVoiceSessions,
    config: MuseVoiceConfig,
    pricing: Option<DurationPricing>,
    delegation_pricing: Option<std::sync::Arc<DelegationPricer>>,
}

type DelegationPricer = dyn Fn(&adk_core::Receipt) -> Option<u64> + Send + Sync;

impl std::fmt::Debug for MuseVoiceModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuseVoiceModel")
            .field("sessions", &self.sessions)
            .field("config", &self.config)
            .field("pricing", &self.pricing)
            .field("delegation_pricing", &self.delegation_pricing.is_some())
            .finish()
    }
}

impl MuseVoiceModel {
    /// A model that opens sessions with `sessions`, starting from `config`.
    pub fn new(sessions: MuseVoiceSessions, config: MuseVoiceConfig) -> Self {
        Self { sessions, config, pricing: None, delegation_pricing: None }
    }

    /// Replaces the session-time prices, such as a negotiated rate; Muse's published price
    /// ([`DurationPricing::muse_realtime_voice`]) otherwise.
    #[must_use]
    pub fn with_pricing(mut self, pricing: DurationPricing) -> Self {
        self.pricing = Some(pricing);
        self
    }

    /// Prices the Responses backend's tokens for each session's meter
    /// ([`MuseVoiceMeter::with_delegation_pricing`]). A metered scope that caps spend refuses
    /// a session with Responses delegation without it.
    #[must_use]
    pub fn with_delegation_pricing(
        mut self,
        price: impl Fn(&adk_core::Receipt) -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        self.delegation_pricing = Some(std::sync::Arc::new(price));
        self
    }

    /// The Muse configuration a [`RealtimeConfig`] produces.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] when it declares tools, or audio other than PCM16.
    pub fn voice_config(&self, config: &RealtimeConfig) -> Result<MuseVoiceConfig> {
        if config.tools.as_ref().is_some_and(|tools| !tools.is_empty()) {
            return Err(RealtimeError::config(
                "Muse Realtime Voice runs no tools in the session; serve them through delegation instead",
            ));
        }
        let pcm =
            |format: Option<AudioEncoding>| matches!(format, None | Some(AudioEncoding::Pcm16));
        if !pcm(config.input_audio_format) || !pcm(config.output_audio_format) {
            return Err(RealtimeError::config(
                "Muse Realtime Voice takes PCM16 audio at 24 kHz only",
            ));
        }
        let mut muse = self.config.clone();
        if let Some(model) = &config.model {
            muse = muse.with_model(model.clone());
        }
        if let Some(instruction) = &config.instruction {
            muse = muse.with_instructions(instruction.clone());
        }
        if let Some(voice) = &config.voice {
            muse = muse.with_voice(voice.clone());
        }
        Ok(muse)
    }
}

#[async_trait]
impl RealtimeModel for MuseVoiceModel {
    fn provider(&self) -> &str {
        "muse"
    }

    fn model_id(&self) -> &str {
        self.config.model()
    }

    fn supported_input_formats(&self) -> Vec<AudioFormat> {
        vec![AudioFormat::pcm16_24khz()]
    }

    fn supported_output_formats(&self) -> Vec<AudioFormat> {
        vec![AudioFormat::pcm16_24khz()]
    }

    fn available_voices(&self) -> Vec<&str> {
        // Muse lists 200+ voices without publishing the IDs; an unknown one falls back.
        vec![super::DEFAULT_VOICE]
    }

    async fn connect(&self, config: RealtimeConfig) -> Result<BoxedSession> {
        let muse = self.voice_config(&config)?;
        let model = muse.model().to_string();
        let session = match ModelCallScope::current() {
            Some(scope) if !scope.is_unmetered() => {
                let mut meter = MuseVoiceMeter::new(scope, model).with_pricing(
                    self.pricing.unwrap_or_else(DurationPricing::muse_realtime_voice),
                );
                if let Some(price) = self.delegation_pricing.clone() {
                    meter = meter.with_delegation_pricing(move |receipt| price(receipt));
                }
                self.sessions.connect_with_meter(muse, meter).await?
            }
            Some(_) => {
                let session = self.sessions.connect(muse).await?;
                tracing::debug!(session.id = %session.id(), "muse voice session's run has no budget, ledger or receipt sink; not metered");
                session
            }
            None => {
                let session = self.sessions.connect(muse).await?;
                tracing::warn!(
                    session.id = %session.id(),
                    model = %model,
                    "muse voice session connected outside a ModelCallScope; its time is not metered or capped. Connect inside ModelCallScope::within, or use connect_with_meter"
                );
                session
            }
        };
        Ok(Box::new(session))
    }
}

fn unsupported(operation: &str, instead: &str) -> RealtimeError {
    RealtimeError::ProviderError(format!(
        "Muse Realtime Voice does not support {operation}: {instead}"
    ))
}

/// The provider-neutral event for a Muse event; `None` once the session closed.
fn server_event(event: MuseVoiceEvent) -> Option<ServerEvent> {
    Some(match event {
        MuseVoiceEvent::SessionCreated { session } => ServerEvent::SessionCreated {
            event_id: String::new(),
            session: json!({ "id": session.id, "model": session.model, "voice": session.voice }),
        },
        MuseVoiceEvent::SpeechStarted { audio_start_ms, .. } => ServerEvent::SpeechStarted {
            event_id: String::new(),
            audio_start_ms: audio_start_ms.unwrap_or_default(),
        },
        MuseVoiceEvent::SpeechStopped { audio_end_ms, .. } => ServerEvent::SpeechStopped {
            event_id: String::new(),
            audio_end_ms: audio_end_ms.unwrap_or_default(),
        },
        MuseVoiceEvent::InputCommitted { item_id } => ServerEvent::AudioCommitted {
            event_id: String::new(),
            item_id: item_id.unwrap_or_default(),
        },
        MuseVoiceEvent::ResponseCreated { response_id } => ServerEvent::ResponseCreated {
            event_id: String::new(),
            response: json!({ "id": response_id }),
        },
        MuseVoiceEvent::ResponseDone { response_id, status, total_tokens } => {
            ServerEvent::ResponseDone {
                event_id: String::new(),
                response: json!({
                    "id": response_id,
                    "status": status,
                    "usage": { "total_tokens": total_tokens },
                }),
            }
        }
        MuseVoiceEvent::OutputAudio { response_id, delta } => ServerEvent::AudioDelta {
            event_id: String::new(),
            response_id: response_id.unwrap_or_default(),
            item_id: String::new(),
            output_index: 0,
            content_index: 0,
            delta: delta.to_vec(),
        },
        MuseVoiceEvent::OutputTranscriptDelta { response_id, delta } => {
            ServerEvent::TranscriptDelta {
                event_id: String::new(),
                response_id: response_id.unwrap_or_default(),
                item_id: String::new(),
                output_index: 0,
                content_index: 0,
                delta,
            }
        }
        MuseVoiceEvent::OutputTranscriptDone { response_id, transcript } => {
            ServerEvent::TranscriptDone {
                event_id: String::new(),
                response_id: response_id.unwrap_or_default(),
                item_id: String::new(),
                output_index: 0,
                content_index: 0,
                transcript,
            }
        }
        MuseVoiceEvent::InputTranscriptDelta { item_id, delta } => {
            ServerEvent::InputTranscriptDelta {
                item_id: item_id.unwrap_or_default(),
                content_index: 0,
                delta,
            }
        }
        MuseVoiceEvent::InputTranscriptCompleted { item_id, transcript } => {
            ServerEvent::InputTranscriptCompleted {
                item_id: item_id.unwrap_or_default(),
                content_index: 0,
                transcript,
            }
        }
        MuseVoiceEvent::Error { kind, message, param } => ServerEvent::Error {
            event_id: String::new(),
            error: ErrorInfo { error_type: kind, code: None, message, param },
        },
        MuseVoiceEvent::SafetyViolation { violation_type } => ServerEvent::Error {
            event_id: String::new(),
            error: ErrorInfo {
                error_type: "safety_violation".to_string(),
                code: Some("model.policy_stop".to_string()),
                message: format!(
                    "Muse stopped the {} under its safety policy; it is not sent again",
                    violation_type.to_lowercase()
                ),
                param: None,
            },
        },
        MuseVoiceEvent::Closed { .. } => return None,
        MuseVoiceEvent::ItemAdded { .. }
        | MuseVoiceEvent::DelegationCreated { .. }
        | MuseVoiceEvent::ToolCall(_)
        | MuseVoiceEvent::ToolOutputAccepted { .. }
        | MuseVoiceEvent::DelegationDone { .. }
        | MuseVoiceEvent::Other { .. } => ServerEvent::Unknown,
    })
}

/// Muse Realtime Voice as a [`RealtimeSession`].
///
/// | Operation | On Muse |
/// |-----------|---------|
/// | `send_audio`, `send_audio_base64` | `input_audio_buffer.append`, PCM16 at 24 kHz |
/// | `send_text` | a developer instruction, spoken at the next reply: Muse takes no typed user turn |
/// | `commit_audio` | `input_audio_buffer.commit`, under [`TurnDetection::Manual`](super::TurnDetection::Manual) only |
/// | `create_response` | `response.create`, sent once no reply is playing ([`MuseVoiceSession::reply_when_idle`]) |
/// | `interrupt` | `response.cancel` |
/// | `next_event` | audio, transcripts, speech, replies, errors; a safety stop arrives as `ServerEvent::Error` with code `model.policy_stop`; delegation events arrive as `ServerEvent::Unknown` and on [`MuseVoiceSession::subscribe`]; `None` after the close |
/// | `mutate_context` | needs a new session: Muse takes its configuration once, in the handshake |
/// | `clear_audio`, `send_tool_response`, `send_video_frame` | refused with [`RealtimeError::ProviderError`]: Muse has no buffer clear, runs no tools in the session and takes no video |
#[async_trait]
impl RealtimeSession for MuseVoiceSession {
    fn session_id(&self) -> &str {
        self.id()
    }

    fn is_connected(&self) -> bool {
        self.is_open()
    }

    fn disconnect_reason(&self) -> Option<DisconnectReason> {
        self.close_reason().map(|(code, reason)| DisconnectReason { code, reason })
    }

    async fn send_audio(&self, audio: &AudioChunk) -> Result<()> {
        if audio.format.encoding != AudioEncoding::Pcm16
            || audio.format.sample_rate != SAMPLE_RATE
            || audio.format.channels != 1
        {
            return Err(RealtimeError::audio(
                "Muse Realtime Voice takes PCM16 at 24 kHz; resample the chunk first",
            ));
        }
        self.append_audio(&audio.data).await
    }

    async fn send_audio_base64(&self, audio_base64: &str) -> Result<()> {
        let audio = STANDARD
            .decode(audio_base64)
            .map_err(|_| RealtimeError::audio("the audio is not valid base64"))?;
        self.append_audio(&audio).await
    }

    async fn send_text(&self, text: &str) -> Result<()> {
        self.instruct(text).await
    }

    async fn send_video_frame(&self, _mime_type: &str, _data_base64: &str) -> Result<()> {
        Err(unsupported("video frames", "the session takes audio only"))
    }

    async fn send_tool_response(&self, _response: ToolResponse) -> Result<()> {
        Err(unsupported(
            "tool responses",
            "Muse runs no tools in the session; answer delegations with MuseDelegationBridge or MuseToolDriver",
        ))
    }

    async fn commit_audio(&self) -> Result<()> {
        MuseVoiceSession::commit_audio(self).await
    }

    async fn clear_audio(&self) -> Result<()> {
        Err(unsupported(
            "clear_audio",
            "Muse keeps no clearable input buffer; barge-in trims replies itself",
        ))
    }

    async fn create_response(&self) -> Result<()> {
        self.reply_when_idle().await
    }

    async fn interrupt(&self) -> Result<()> {
        self.cancel_response().await
    }

    async fn send_event(&self, event: ClientEvent) -> Result<()> {
        match event {
            ClientEvent::AudioDelta { audio, .. } => self.append_audio(&audio).await,
            ClientEvent::Message { parts, .. } => {
                let text: Vec<&str> = parts.iter().filter_map(adk_core::Part::text).collect();
                RealtimeSession::send_text(self, &text.join("")).await
            }
            ClientEvent::InputAudioBufferCommit => MuseVoiceSession::commit_audio(self).await,
            ClientEvent::ResponseCreate { .. } => self.reply_when_idle().await,
            ClientEvent::ResponseCancel => self.cancel_response().await,
            ClientEvent::SessionUpdate { .. }
            | ClientEvent::UpdateSession { .. }
            | ClientEvent::InputAudioBufferClear
            | ClientEvent::ConversationItemTruncate { .. }
            | ClientEvent::OutputAudioBufferClear
            | ClientEvent::ConversationItemCreate { .. } => Err(unsupported(
                "this client event",
                "use MuseVoiceSession's own methods for Muse commands",
            )),
        }
    }

    async fn next_event(&self) -> Option<Result<ServerEvent>> {
        match MuseVoiceSession::next_event(self).await {
            Ok(event) => server_event(event).map(Ok),
            Err(RealtimeError::SessionClosed) => None,
            Err(error) => Some(Err(error)),
        }
    }

    fn events(&self) -> Pin<Box<dyn Stream<Item = Result<ServerEvent>> + Send + '_>> {
        Box::pin(futures::stream::unfold(self, |session| async move {
            let event = RealtimeSession::next_event(session).await?;
            Some((event, session))
        }))
    }

    async fn close(&self) -> Result<()> {
        MuseVoiceSession::close(self).await
    }

    async fn mutate_context(&self, config: RealtimeConfig) -> Result<ContextMutationOutcome> {
        Ok(ContextMutationOutcome::RequiresResumption(Box::new(config)))
    }
}
