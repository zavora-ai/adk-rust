//! Meta Muse Realtime Voice (`muse-realtime-voice-1.0`) over its WebSocket.
//!
//! One socket carries a whole voice conversation: the application streams the caller's
//! audio, Muse speaks back, and work the voice model cannot do in conversation is delegated
//! to the application.
//!
//! | Piece | Role |
//! |-------|------|
//! | [`MuseVoiceSessions`] | Opens sessions for an API key; the key goes only in the handshake frame |
//! | [`MuseVoiceSession`] | Audio, instructions, replies, delegation results and tool outputs; events through [`next_event`](MuseVoiceSession::next_event) and [`subscribe`](MuseVoiceSession::subscribe) |
//! | [`MuseVoiceConfig`] | The handshake: instructions, voice, turn detection, delegation, preseeded history |
//! | [`MuseDelegationBridge`] | Client delegation: each delegated task as a governed `Runner` run, its answer spoken |
//! | [`MuseToolDriver`], [`MuseToolModel`] | Responses delegation: each backend function call as a governed tool call |
//! | [`MuseVoiceMeter`] | Session time at $0.02 a minute and the backend's tokens, in the run's spend ledger and budget |
//! | [`MuseVoiceModel`] | The provider-neutral [`RealtimeModel`](crate::RealtimeModel) for `RealtimeAgent` and `RealtimeRunner` |
//!
//! Both delegation adapters run tools through `adk_core::authorize_tool_call` by running an
//! `LlmAgent` under a [`Runner`](adk_runner::Runner): tool policies, confirmation, the action
//! ledger and the kill switch apply as in any run, and a call held for approval resumes
//! through the runner's held-call path.
//!
//! Muse offers no WebRTC, SIP or ephemeral tokens: a browser or phone reaches a session
//! through a server that holds the key. A session lasts at most 60 minutes, then Muse closes
//! it with 1008; [`MuseVoiceSession::continuation`] seeds a new session with the
//! conversation, at most 8,192 tokens of it.
//!
//! # Example
//!
//! ```no_run
//! use adk_realtime::muse::{MuseVoiceConfig, MuseVoiceEvent, MuseVoiceSessions, TurnDetection};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let config = MuseVoiceConfig::new("You answer questions about opening hours. Be brief.")
//!     .with_voice("jade")
//!     .with_turn_detection(TurnDetection::NativeVad { endpointing_delay_ms: Some(600) });
//! let session = MuseVoiceSessions::new(std::env::var("META_API_KEY")?).connect(config).await?;
//! session.append_audio(&[0; 4_800]).await?;
//! while let Ok(event) = session.next_event().await {
//!     match event {
//!         MuseVoiceEvent::OutputAudio { delta, .. } => { let _ = delta; } // play in order
//!         MuseVoiceEvent::OutputTranscriptDone { transcript, .. } => tracing::info!(%transcript, "said"),
//!         MuseVoiceEvent::Closed { .. } => break,
//!         _ => {}
//!     }
//! }
//! # Ok(()) }
//! ```

mod bridge;
mod config;
mod events;
mod meter;
mod realtime;
mod session;
mod tap;
mod tools;
mod transcript;

pub use bridge::{MuseDelegationBridge, MuseHeldDelegation};
pub use config::{
    DELEGATION_INSTRUCTIONS_TOKEN_LIMIT, HISTORY_TOKEN_LIMIT, HistoryItem, HistoryRole,
    INSTRUCTIONS_TOKEN_LIMIT, ITEM_TOKEN_LIMIT, MuseDelegation, MuseResponsesBackend,
    MuseVoiceConfig, TurnDetection, estimate_tokens,
};
pub use events::{DelegationUsage, MuseSessionInfo, MuseToolCall, MuseVoiceEvent};
pub use meter::MuseVoiceMeter;
pub use realtime::MuseVoiceModel;
pub use session::{MuseVoiceSession, MuseVoiceSessions};
pub use tap::MuseVoiceSubscription;
pub use tools::{MuseToolDriver, MuseToolModel};
pub use transcript::MuseTranscript;

/// The Muse Realtime Voice endpoint.
pub const MUSE_VOICE_URL: &str = "wss://api.meta.ai/v1/voice/realtime";

/// The Muse Realtime Voice model.
pub const DEFAULT_MODEL: &str = "muse-realtime-voice-1.0";

/// The voice Muse uses by default, and for a voice ID it does not know.
pub const DEFAULT_VOICE: &str = "jade";

/// The sample rate of the session's PCM16 audio, both directions.
pub const SAMPLE_RATE: u32 = 24_000;
