//! GPT-Live behind the provider-neutral [`RealtimeModel`] and [`RealtimeSession`] traits.

use std::pin::Pin;

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::Stream;
use serde_json::json;

use super::config::{LiveAudioFormat, LiveConfig, Voice};
use super::events::{LiveContext, LiveEvent, LiveSessionInfo};
use super::meter::LiveMeter;
use super::session::{LiveSession, LiveSessions};
use crate::audio::{AudioChunk, AudioEncoding, AudioFormat};
use crate::config::RealtimeConfig;
use crate::error::{RealtimeError, Result};
use crate::events::{ClientEvent, ErrorInfo, ServerEvent, ToolResponse};
use crate::metering::DurationPricing;
use crate::model::RealtimeModel;
use crate::session::{BoxedSession, ContextMutationOutcome, DisconnectReason, RealtimeSession};
use adk_core::ModelCallScope;

/// GPT-Live's built-in voices: the 48 names of the API reference on 2026-12-19. The API also
/// takes names outside this list, so [`Voice::Named`] stays an open string.
pub const OPENAI_LIVE_VOICES: &[&str] = &[
    "aabha",
    "alloy",
    "ash",
    "bailin",
    "ballad",
    "beacon",
    "bossa",
    "brise",
    "calandria",
    "cedar",
    "cinder",
    "compas",
    "coral",
    "delta",
    "destello",
    "echo",
    "flitz",
    "gleam",
    "halo",
    "harema",
    "hornero",
    "juni",
    "lino",
    "luciernaga",
    "marin",
    "meridian",
    "nader",
    "nira",
    "noeul",
    "nuri",
    "orkun",
    "pearl",
    "quartz",
    "ripple",
    "sage",
    "sandeul",
    "senda",
    "shida",
    "shimmer",
    "sillage",
    "stone",
    "tanyang",
    "tempo",
    "verse",
    "vesper",
    "willow",
    "yaz",
    "yomna",
];

/// How long [`RealtimeSession::close`] reads events for `session.closed` before stopping the
/// transport.
const CLOSE_DRAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// GPT-Live as a [`RealtimeModel`], so `RealtimeAgent` and `RealtimeRunner` can host it.
///
/// Each [`connect`](RealtimeModel::connect) starts from the base [`LiveConfig`] and applies
/// the [`RealtimeConfig`]'s model, instruction, voice and audio format. Live runs no tools in
/// the session, so a configuration that declares tools is refused: delegated work reaches the
/// application through [`LiveSession::subscribe`] instead. VAD, temperature, modalities and
/// transcription settings have no Live equivalent and are ignored.
///
/// A session connected inside a metered [`ModelCallScope`] (`ModelCallScope::within`) gets a
/// [`LiveMeter`] at the model's prices ([`with_pricing`](Self::with_pricing)), so a cap in
/// the scope's spend ledger or budget stops it. `RealtimeAgent` and `RealtimeRunner` connect
/// inside their run's scope. A session connected outside any scope is not metered, which is
/// logged as a warning.
///
/// # Example
///
/// ```no_run
/// use adk_realtime::openai::live::{LiveConfig, LiveSessions, OpenAILiveModel};
/// use adk_realtime::{RealtimeConfig, RealtimeModel};
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let model = OpenAILiveModel::new(
///     LiveSessions::new(std::env::var("OPENAI_API_KEY")?),
///     LiveConfig::new("You answer questions about opening hours."),
/// );
/// let session = model.connect(RealtimeConfig::default().with_voice("cedar")).await?;
/// session.send_text("The caller typed: are you open on Sunday? Reply aloud now.").await?;
/// # Ok(()) }
/// ```
#[derive(Debug, Clone)]
pub struct OpenAILiveModel {
    sessions: LiveSessions,
    config: LiveConfig,
    /// The prices sessions are metered at; the model's published prices when unset.
    pricing: Option<DurationPricing>,
}

impl OpenAILiveModel {
    /// A model that opens sessions with `sessions`, starting from `config`.
    pub fn new(sessions: LiveSessions, config: LiveConfig) -> Self {
        Self { sessions, config, pricing: None }
    }

    /// Replaces the prices sessions are metered at, such as a negotiated rate. Without it
    /// each session is metered at its model's published prices
    /// ([`DurationPricing::gpt_live_for`]).
    #[must_use]
    pub fn with_pricing(mut self, pricing: DurationPricing) -> Self {
        self.pricing = Some(pricing);
        self
    }

    /// The client sessions open through.
    pub(crate) fn sessions(&self) -> &LiveSessions {
        &self.sessions
    }

    /// The Live configuration a [`RealtimeConfig`] produces.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] when it declares tools, or input and output formats
    /// Live cannot serve.
    pub fn live_config(&self, config: &RealtimeConfig) -> Result<LiveConfig> {
        if config.tools.as_ref().is_some_and(|tools| !tools.is_empty()) {
            return Err(RealtimeError::config(
                "GPT-Live runs no tools in the session; serve them through delegation instead",
            ));
        }
        let mut live = self.config.clone();
        if let Some(model) = &config.model {
            live = live.with_model(model.clone());
        }
        if let Some(instruction) = &config.instruction {
            live = live.with_instructions(instruction.clone());
        }
        if let Some(voice) = &config.voice {
            live = live.with_voice(Voice::from(voice.as_str()));
        }
        let format = |encoding: AudioEncoding| match encoding {
            // PCM16 keeps the base configuration's rate.
            AudioEncoding::Pcm16 => match live.audio_format() {
                LiveAudioFormat::Pcmu | LiveAudioFormat::Pcma => LiveAudioFormat::Pcm24k,
                pcm => pcm,
            },
            AudioEncoding::G711Ulaw => LiveAudioFormat::Pcmu,
            AudioEncoding::G711Alaw => LiveAudioFormat::Pcma,
        };
        let input = config.input_audio_format.map(format);
        let output = config.output_audio_format.map(format);
        match (input, output) {
            (Some(input), Some(output)) if input != output => {
                return Err(RealtimeError::config(
                    "GPT-Live uses one audio format for input and output; set the same for both",
                ));
            }
            (Some(format), _) | (None, Some(format)) => live = live.with_audio_format(format),
            (None, None) => {}
        }
        Ok(live)
    }
}

#[async_trait]
impl RealtimeModel for OpenAILiveModel {
    fn provider(&self) -> &str {
        "openai-live"
    }

    fn model_id(&self) -> &str {
        self.config.model()
    }

    /// Live decides when to speak, several times a second, and refuses `response.create`
    /// through the session trait.
    fn answers_on_its_own(&self) -> bool {
        true
    }

    fn supported_input_formats(&self) -> Vec<AudioFormat> {
        [
            LiveAudioFormat::Pcm24k,
            LiveAudioFormat::Pcm16k,
            LiveAudioFormat::Pcmu,
            LiveAudioFormat::Pcma,
        ]
        .into_iter()
        .map(LiveAudioFormat::audio_format)
        .collect()
    }

    fn supported_output_formats(&self) -> Vec<AudioFormat> {
        self.supported_input_formats()
    }

    fn available_voices(&self) -> Vec<&str> {
        OPENAI_LIVE_VOICES.to_vec()
    }

    async fn connect(&self, config: RealtimeConfig) -> Result<BoxedSession> {
        let live = self.live_config(&config)?;
        let model = live.model().to_string();
        let session = self.sessions.connect(live).await?;
        match ModelCallScope::current() {
            Some(scope) if !scope.is_unmetered() => {
                let pricing = self.pricing.unwrap_or_else(|| DurationPricing::gpt_live_for(&model));
                let meter = LiveMeter::new(scope, model).with_pricing(pricing);
                if let Err(refused) = session.attach_meter(meter).await {
                    // Closed through Live before the session is dropped, which would cut the
                    // socket before `session.close` is sent.
                    let _ = RealtimeSession::close(&session).await;
                    return Err(refused);
                }
            }
            Some(_) => {
                tracing::debug!(session.id = %session.id(), "gpt-live session's run has no budget, ledger or receipt sink; not metered");
            }
            None => {
                tracing::warn!(
                    session.id = %session.id(),
                    model = %model,
                    "gpt-live session connected outside a ModelCallScope; its time is not metered or capped. Connect inside ModelCallScope::within, or attach a LiveMeter"
                );
            }
        }
        Ok(Box::new(session))
    }
}

fn unsupported(operation: &str, instead: &str) -> RealtimeError {
    RealtimeError::ProviderError(format!("GPT-Live does not support {operation}: {instead}"))
}

fn session_value(session: &LiveSessionInfo) -> serde_json::Value {
    json!({ "id": session.id, "model": session.model, "expires_at": session.expires_at })
}

/// The provider-neutral event for a Live event; `None` once the session closed.
fn server_event(event: LiveEvent) -> Option<ServerEvent> {
    Some(match event {
        LiveEvent::Started { session } => ServerEvent::SessionCreated {
            event_id: String::new(),
            session: session_value(&session),
        },
        LiveEvent::Updated { session, client_event_id } => ServerEvent::SessionUpdated {
            event_id: client_event_id.unwrap_or_default(),
            session: session_value(&session),
        },
        LiveEvent::OutputAudio { delta } => ServerEvent::AudioDelta {
            event_id: String::new(),
            response_id: String::new(),
            item_id: String::new(),
            output_index: 0,
            content_index: 0,
            delta: delta.to_vec(),
        },
        LiveEvent::OutputTranscript { event_id, delta, .. } => ServerEvent::TranscriptDelta {
            event_id: event_id.unwrap_or_default(),
            response_id: String::new(),
            item_id: String::new(),
            output_index: 0,
            content_index: 0,
            delta,
        },
        LiveEvent::InputTranscript { event_id, delta, .. } => ServerEvent::InputTranscriptDelta {
            item_id: event_id.unwrap_or_default(),
            content_index: 0,
            delta,
        },
        LiveEvent::Error { code, kind, param, client_event_id, .. } => ServerEvent::Error {
            event_id: client_event_id.unwrap_or_default(),
            error: ErrorInfo {
                error_type: kind,
                message: format!("GPT-Live reported {code}"),
                code: Some(code),
                param,
            },
        },
        LiveEvent::Closed { .. } => return None,
        LiveEvent::Appended { .. }
        | LiveEvent::DelegationCreated { .. }
        | LiveEvent::UsageUpdated { .. }
        | LiveEvent::InputMuted { .. }
        | LiveEvent::InputUnmuted { .. }
        | LiveEvent::FixturePlaying { .. }
        | LiveEvent::FixturePlayed { .. }
        | LiveEvent::Info { .. }
        | LiveEvent::Other { .. }
        | LiveEvent::Paused
        | LiveEvent::Resumed
        | LiveEvent::ReflectedAudio { .. }
        | LiveEvent::VideoChunk { .. }
        | LiveEvent::Decision(_)
        | LiveEvent::CallProgress(_)
        | LiveEvent::ResponseEvent { .. }
        | LiveEvent::Unread { .. } => ServerEvent::Unknown,
    })
}

/// GPT-Live as a [`RealtimeSession`].
///
/// | Operation | On GPT-Live |
/// |-----------|-------------|
/// | `send_audio`, `send_audio_base64` | `session.input_audio.append`, in the session's format |
/// | `send_text` | a session-wide `session.thinking.append`: the way Live takes typed input |
/// | `next_event` | output audio, transcripts, errors and session updates; Live-only events arrive as `ServerEvent::Unknown` and on [`LiveSession::subscribe`]; `None` after `session.closed` |
/// | `close` | `session.close`, then events read for up to five seconds so the final usage is confirmed |
/// | `mutate_context` | new instructions alone become a `session.instructions.append`; anything else needs a new session |
/// | `commit_audio`, `clear_audio`, `create_response`, `interrupt`, `send_tool_response`, `send_video_frame` | refused with [`RealtimeError::ProviderError`]: Live takes turns on its own, runs no tools in the session, and takes video only as a WebRTC track |
#[async_trait]
impl RealtimeSession for LiveSession {
    fn session_id(&self) -> &str {
        self.id()
    }

    fn is_connected(&self) -> bool {
        self.is_open()
    }

    fn disconnect_reason(&self) -> Option<DisconnectReason> {
        self.close_reason()
            .map(|reason| DisconnectReason { code: None, reason: reason.as_str().to_string() })
    }

    async fn send_audio(&self, audio: &AudioChunk) -> Result<()> {
        if LiveAudioFormat::from_audio_format(&audio.format) != Some(self.audio_format()) {
            return Err(RealtimeError::audio(format!(
                "the session takes {:?} audio; resample the chunk first",
                self.audio_format()
            )));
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
        self.append_context(LiveContext::Thinking, text, None).await.map(drop)
    }

    async fn send_video_frame(&self, _mime_type: &str, _data_base64: &str) -> Result<()> {
        Err(unsupported(
            "video frames",
            "video reaches gpt-live-1.2 only as an H.264 WebRTC track negotiated when the session is created",
        ))
    }

    async fn send_tool_response(&self, _response: ToolResponse) -> Result<()> {
        Err(unsupported(
            "tool responses",
            "Live runs no tools in the session; answer a delegation with append_context",
        ))
    }

    async fn commit_audio(&self) -> Result<()> {
        Err(unsupported("commit_audio", "Live takes turns on its own; stream audio continuously"))
    }

    async fn clear_audio(&self) -> Result<()> {
        Err(unsupported("clear_audio", "Live keeps no input buffer; mute_input silences input"))
    }

    async fn create_response(&self) -> Result<()> {
        Err(unsupported(
            "create_response",
            "Live decides when to speak; steer it with context appends",
        ))
    }

    async fn interrupt(&self) -> Result<()> {
        Err(unsupported(
            "interrupt",
            "no API stops Live's speech or a delegation; append instructions to steer it",
        ))
    }

    async fn send_event(&self, event: ClientEvent) -> Result<()> {
        match event {
            ClientEvent::AudioDelta { audio, .. } => self.append_audio(&audio).await,
            ClientEvent::Message { parts, .. } => {
                let text: Vec<&str> = parts.iter().filter_map(adk_core::Part::text).collect();
                RealtimeSession::send_text(self, &text.join("")).await
            }
            ClientEvent::SessionUpdate { .. }
            | ClientEvent::UpdateSession { .. }
            | ClientEvent::InputAudioBufferCommit
            | ClientEvent::InputAudioBufferClear
            | ClientEvent::ConversationItemTruncate { .. }
            | ClientEvent::OutputAudioBufferClear
            | ClientEvent::ConversationItemCreate { .. }
            | ClientEvent::ResponseCreate { .. }
            | ClientEvent::ResponseCancel => Err(unsupported(
                "this client event",
                "use LiveSession's own methods for Live commands",
            )),
        }
    }

    async fn next_event(&self) -> Option<Result<ServerEvent>> {
        match LiveSession::next_event(self).await {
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
        if !self.has_ended() {
            let _ = self.request_close().await;
            // Read until the final usage, past the refusals a refused meter returns.
            let _ = tokio::time::timeout(CLOSE_DRAIN, async {
                loop {
                    match LiveSession::next_event(self).await {
                        Ok(LiveEvent::Closed { .. }) => break,
                        Err(RealtimeError::SpendRefused(_)) | Ok(_) => {}
                        Err(_) => break,
                    }
                }
            })
            .await;
        }
        LiveSession::close(self).await
    }

    async fn mutate_context(&self, config: RealtimeConfig) -> Result<ContextMutationOutcome> {
        let instruction_only =
            RealtimeConfig { instruction: None, ..config.clone() } == RealtimeConfig::default();
        if let Some(instruction) = config.instruction.as_deref().filter(|_| instruction_only)
            && self.append_context(LiveContext::Instructions, instruction, None).await.is_ok()
        {
            return Ok(ContextMutationOutcome::Applied);
        }
        Ok(ContextMutationOutcome::RequiresResumption(Box::new(config)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openai::live::session::tests::{client, mock, receive, reply, started};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn the_voice_list_has_the_48_documented_names() {
        assert_eq!(OPENAI_LIVE_VOICES.len(), 48);
        assert!(OPENAI_LIVE_VOICES.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(OPENAI_LIVE_VOICES.contains(&"yomna") && OPENAI_LIVE_VOICES.contains(&"nader"));
    }

    #[test]
    fn a_realtime_config_maps_onto_the_live_config() {
        let model = OpenAILiveModel::new(LiveSessions::new("k"), LiveConfig::new("base"));
        let config = RealtimeConfig::default()
            .with_model("gpt-live-1.1")
            .with_instruction("Be brief.")
            .with_voice("cedar")
            .with_server_vad();
        let live = model.live_config(&config).unwrap();
        assert_eq!(
            live,
            LiveConfig::new("Be brief.").with_model("gpt-live-1.1").with_voice("cedar")
        );
        let g711 = RealtimeConfig {
            input_audio_format: Some(AudioEncoding::G711Ulaw),
            ..Default::default()
        };
        assert_eq!(model.live_config(&g711).unwrap().audio_format(), LiveAudioFormat::Pcmu);
        let mixed = RealtimeConfig {
            input_audio_format: Some(AudioEncoding::G711Ulaw),
            output_audio_format: Some(AudioEncoding::Pcm16),
            ..Default::default()
        };
        assert!(model.live_config(&mixed).is_err());
        let tools =
            RealtimeConfig::default().with_tool(crate::config::ToolDefinition::new("lookup"));
        assert!(model.live_config(&tools).is_err());
        assert_eq!((model.provider(), model.model_id()), ("openai-live", "gpt-live-1.2"));
        assert_eq!(model.available_voices().len(), 48);
        assert_eq!(model.supported_input_formats().len(), 4);
    }

    #[tokio::test]
    async fn the_session_conforms_to_the_realtime_session_trait() {
        let (url, server) = mock(|mut peer, start| async move {
            assert_eq!(start["session"]["instructions"], "Be brief.");
            started(&mut peer).await;
            assert_eq!(receive(&mut peer).await["audio"], "AAE=");
            assert_eq!(receive(&mut peer).await["audio"], "AgM=");
            let typed = receive(&mut peer).await;
            assert_eq!((typed["type"].as_str(), typed["content"].as_str()), (Some("session.thinking.append"), Some("The caller typed: hi")));
            let steer = receive(&mut peer).await;
            assert_eq!((steer["type"].as_str(), steer["content"].as_str()), (Some("session.instructions.append"), Some("Speak slowly.")));
            for event in [
                json!({"type": "session.output_audio.delta", "delta": "AAE="}),
                json!({"type": "session.output_transcript.delta", "event_id": "t1", "delta": "Hi", "start_ms": 0, "end_ms": 90}),
                json!({"type": "session.input_transcript.delta", "event_id": "t2", "delta": "Hello", "start_ms": 0, "end_ms": 90}),
                json!({"type": "session.delegation.created", "delegation": {"id": "del_1", "type": "delegation", "target": "client"}}),
                json!({"type": "error", "error": {"code": "moderation_cut", "type": "invalid_request_error", "message": "x"}}),
            ] {
                reply(&mut peer, event).await;
            }
            assert_eq!(receive(&mut peer).await["type"], "session.close");
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested", "usage": {"seconds": 2}})).await;
            assert_eq!(receive(&mut peer).await["type"], "<close>");
        })
        .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            let live = client(&url).connect(LiveConfig::new("Be brief.")).await.unwrap();
            let mut tap = live.subscribe();
            let session: &dyn RealtimeSession = &live;
            assert_eq!(session.session_id(), "live_test1");
            assert!(session.is_connected());
            session.send_audio(&AudioChunk::pcm16_24khz(vec![0, 1])).await.unwrap();
            assert!(session.send_audio(&AudioChunk::pcm16_16khz(vec![0, 1])).await.is_err());
            session.send_audio_base64("AgM=").await.unwrap();
            session.send_text("The caller typed: hi").await.unwrap();
            let steer = RealtimeConfig::default().with_instruction("Speak slowly.");
            assert!(matches!(session.mutate_context(steer).await.unwrap(), ContextMutationOutcome::Applied));
            let voice = RealtimeConfig::default().with_voice("cedar");
            assert!(matches!(session.mutate_context(voice).await.unwrap(), ContextMutationOutcome::RequiresResumption(_)));
            for refused in [
                session.commit_audio().await,
                session.clear_audio().await,
                session.create_response().await,
                session.interrupt().await,
                session.send_tool_response(ToolResponse::from_string("c1", "x")).await,
                session.send_video_frame("image/jpeg", "AA==").await,
                session.send_event(ClientEvent::ResponseCancel).await,
            ] {
                assert!(matches!(refused, Err(RealtimeError::ProviderError(message)) if message.starts_with("GPT-Live does not support")));
            }
            assert!(matches!(session.next_event().await, Some(Ok(ServerEvent::AudioDelta { delta, .. })) if delta == [0, 1]));
            assert!(matches!(session.next_event().await, Some(Ok(ServerEvent::TranscriptDelta { delta, .. })) if delta == "Hi"));
            assert!(matches!(session.next_event().await, Some(Ok(ServerEvent::InputTranscriptDelta { delta, .. })) if delta == "Hello"));
            assert!(matches!(session.next_event().await, Some(Ok(ServerEvent::Unknown))));
            assert!(matches!(session.next_event().await,
                Some(Ok(ServerEvent::Error { error, .. })) if error.code.as_deref() == Some("moderation_cut")));
            // The tap saw the delegation the trait could not carry, and no audio.
            assert!(matches!(tap.recv().await.unwrap(), LiveEvent::OutputTranscript { .. }));
            assert!(matches!(tap.recv().await.unwrap(), LiveEvent::InputTranscript { .. }));
            assert!(matches!(tap.recv().await.unwrap(), LiveEvent::DelegationCreated { delegation, .. } if delegation.id == "del_1"));
            session.close().await.unwrap();
            assert_eq!(live.final_usage(), Some(crate::openai::live::LiveUsage::new(2)));
            assert_eq!(
                session.disconnect_reason(),
                Some(DisconnectReason { code: None, reason: "close_requested".to_string() })
            );
            assert!(session.next_event().await.is_none());
            assert!(!session.is_connected());
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_model_connects_a_boxed_session() {
        let (url, server) = mock(|mut peer, start| async move {
            assert_eq!(start["session"]["audio"]["output"]["voice"], "cedar");
            started(&mut peer).await;
        })
        .await;
        let model = OpenAILiveModel::new(client(&url), LiveConfig::new("base"));
        let session = model.connect(RealtimeConfig::default().with_voice("cedar")).await.unwrap();
        assert_eq!(session.session_id(), "live_test1");
        server.await.unwrap();
    }

    fn capped(
        limit: u64,
    ) -> (Arc<adk_core::InMemorySpendLedger>, Arc<adk_core::InMemoryReceiptSink>) {
        use adk_core::{InMemorySpendLedger, SpendKey, SpendLimits, SpendPeriod};
        let limits =
            SpendLimits::new().limit(SpendKey::org("voice-app").per(SpendPeriod::Day), limit);
        (Arc::new(InMemorySpendLedger::new(limits)), Arc::new(adk_core::InMemoryReceiptSink::new()))
    }

    async fn spent(ledger: &adk_core::InMemorySpendLedger) -> u64 {
        use adk_core::{SpendKey, SpendLedger, SpendPeriod};
        ledger.spent(&SpendKey::org("voice-app"), SpendPeriod::Day).await.unwrap()
    }

    /// A `RealtimeAgent` hosting GPT-Live under a capped runner meters the session in the
    /// run's ledger: the minute past the cap is refused, the run ends with the refusal, and the
    /// time used is committed with its receipt.
    #[tokio::test]
    async fn a_capped_realtime_agent_stops_its_live_session_at_the_cap() {
        use adk_session::{CreateRequest, InMemorySessionService, SessionService};
        use futures::StreamExt;

        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            let usage = json!({"seconds": 61, "active_seconds": 61, "paused_seconds": 0});
            reply(&mut peer, json!({"type": "session.usage.updated", "usage": usage.clone()})).await;
            // The run ends on the refusal and closes the session.
            while let Some(Ok(message)) = peer.next().await {
                if message.to_text().is_ok_and(|text| text.contains("\"session.close\"")) {
                    let closed = json!({"type": "session.closed", "reason": "close_requested", "usage": usage.clone()});
                    reply(&mut peer, closed).await;
                }
            }
        })
        .await;
        // The first minute holds 50,000 of 90,000; the second does not fit.
        let (ledger, sink) = capped(90_000);
        let sessions = Arc::new(InMemorySessionService::new());
        sessions
            .create(CreateRequest {
                app_name: "voice-app".to_string(),
                user_id: "ana".to_string(),
                session_id: Some("s1".to_string()),
                state: Default::default(),
            })
            .await
            .unwrap();
        let model = OpenAILiveModel::new(client(&url), LiveConfig::new("Be brief."));
        let agent = crate::RealtimeAgent::builder("voice").model(Arc::new(model)).build().unwrap();
        let runner = adk_runner::Runner::builder()
            .app_name("voice-app")
            .agent(Arc::new(agent))
            .session_service(sessions as Arc<dyn SessionService>)
            .spend_ledger(ledger.clone())
            .receipt_sink(sink.clone())
            .build()
            .unwrap();
        let results: Vec<_> = tokio::time::timeout(Duration::from_secs(10), async {
            runner
                .run_str("ana", "s1", adk_core::Content::new("user"))
                .await
                .unwrap()
                .collect()
                .await
        })
        .await
        .expect("the capped session ends");
        assert!(
            results.iter().any(|result| result
                .as_ref()
                .is_err_and(|error| error.message.contains("GPT-Live spend was refused"))),
            "{results:?}"
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while spent(&ledger).await != 50_834 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the 61 seconds used are committed");
        let receipts = sink.receipts().await;
        assert_eq!(receipts.len(), 1);
        assert_eq!(
            (
                receipts[0].provider.as_deref(),
                receipts[0].request_id.as_deref(),
                receipts[0].usage.duration_active_ms
            ),
            (Some("openai-live"), Some("live_test1"), 61_000)
        );
        tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
    }

    /// A `RealtimeAgent` sends typed text to GPT-Live without asking for a response, which
    /// Live refuses, and closes the session when the run ends on an error.
    #[tokio::test]
    async fn a_realtime_agent_types_to_live_without_a_response_request_and_closes_on_error() {
        use adk_session::{CreateRequest, InMemorySessionService, SessionService};
        use futures::StreamExt;

        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            let typed = receive(&mut peer).await;
            assert_eq!(
                (typed["type"].as_str(), typed["content"].as_str()),
                (Some("session.thinking.append"), Some("hi"))
            );
            let cut = json!({"type": "error", "error": {"code": "moderation_cut", "type": "invalid_request_error", "message": "cut"}});
            reply(&mut peer, cut).await;
            assert_eq!(receive(&mut peer).await["type"], "session.close", "the session is closed");
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
            assert_eq!(receive(&mut peer).await["type"], "<close>");
        })
        .await;
        let sessions = Arc::new(InMemorySessionService::new());
        sessions
            .create(CreateRequest {
                app_name: "voice-app".to_string(),
                user_id: "ana".to_string(),
                session_id: Some("s1".to_string()),
                state: Default::default(),
            })
            .await
            .unwrap();
        let model = OpenAILiveModel::new(client(&url), LiveConfig::new("Be brief."));
        let agent = crate::RealtimeAgent::builder("voice").model(Arc::new(model)).build().unwrap();
        let runner = adk_runner::Runner::builder()
            .app_name("voice-app")
            .agent(Arc::new(agent))
            .session_service(sessions as Arc<dyn SessionService>)
            .build()
            .unwrap();
        let results: Vec<_> = tokio::time::timeout(Duration::from_secs(10), async {
            runner
                .run_str("ana", "s1", adk_core::Content::new("user").with_text("hi"))
                .await
                .unwrap()
                .collect()
                .await
        })
        .await
        .expect("the run ends on the error");
        let errors: Vec<&str> = results
            .iter()
            .filter_map(|result| result.as_ref().err().map(|error| error.message.as_str()))
            .collect();
        assert!(errors.iter().any(|error| error.contains("moderation_cut")), "{errors:?}");
        assert!(
            !errors.iter().any(|error| error.contains("Failed to create response")),
            "{errors:?}"
        );
        tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
    }

    /// A `RealtimeRunner` connects GPT-Live inside its governance's scope, so a cap below one
    /// minute refuses the session before any time is used.
    #[tokio::test]
    async fn a_capped_realtime_runner_meters_its_live_session() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            assert_eq!(receive(&mut peer).await["type"], "session.close");
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
            assert_eq!(receive(&mut peer).await["type"], "<close>");
        })
        .await;
        let (ledger, _) = capped(10_000);
        let model = OpenAILiveModel::new(client(&url), LiveConfig::new("Be brief."));
        let runner = crate::RealtimeRunner::builder()
            .model(Arc::new(model))
            .tool_governance(
                adk_core::RunConfig::builder().spend_ledger(ledger.clone()).build(),
                adk_core::ApprovalScope::new("voice-app", "ana", "s1"),
            )
            .build()
            .unwrap();
        let refused = runner.connect().await;
        assert!(matches!(refused, Err(RealtimeError::SpendRefused(_))), "{refused:?}");
        assert_eq!(spent(&ledger).await, 0);
        tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
    }
}
