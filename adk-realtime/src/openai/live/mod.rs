//! OpenAI GPT-Live (`/v1/live/sessions`), behind the Experimental `openai-live` feature.
//!
//! GPT-Live is a full-duplex voice model: it decides when to speak several times a second,
//! has no turn or commit API, and runs no tools itself. Work it cannot do in conversation it
//! *delegates*: under client delegation the application receives
//! [`LiveEvent::DelegationCreated`], does the work, and answers with context appends.
//!
//! | Piece | What it does |
//! |-------|--------------|
//! | [`LiveSessions`] | Opens sessions for one API key, on the default or a residency endpoint |
//! | [`LiveConfig`] | The startup configuration, sent once as `session.start`: model, voice ([`Voice`]), audio format ([`LiveAudioFormat`]), startup history ([`LiveMessage`]), safety identifier, storage and delegation mode ([`LiveDelegationMode`], [`ResponsesBackend`]) |
//! | [`LiveSession`] | Streams input audio, sends context appends, mutes input, plays fixture clips, updates delegation settings and reads [`LiveEvent`]s |
//! | [`OpenAILiveModel`] | GPT-Live as a [`RealtimeModel`](crate::RealtimeModel); [`LiveSession`] implements [`RealtimeSession`](crate::RealtimeSession) |
//! | [`LiveSessions::fork`], [`LiveSessions::reconnect`] | Continue a conversation: fork a stored session ([`ForkOptions`]), or seed a new one from a [`TranscriptBuffer`] ([`SessionContinuation`]); late delegation results go out with [`LiveSession::append_result`] |
//! | [`LiveSessions::download_recording`] | A stored session's stereo WAV recording |
//! | [`LiveSessions::create_webrtc`] | Creates a WebRTC session for a browser from its SDP offer ([`WebRtcOffer`]), with what the browser may send limited by a [`DataChannelPolicy`], and standby after an idle timeout |
//! | [`DecisionsBackend`], [`TranscriptTrigger`] | Decisions delegation and Decisions triggers on either transcript; each `decision.event` reads as a [`LiveDecision`] carrying an `adk_core::DecisionResponse`, and [`ForceDelegation`] forces a delegation once per utterance when a predicate passes a threshold |
//! | [`incoming_live_call`], [`LiveSessions::accept_call`], [`LiveSessions::create_sip`] | SIP calls: inbound from the `live.transport.incoming` webhook, accept, decline, transfer and hang up; outbound through a [`SipTrunk`]; [`LiveSipCall`], [`LiveSipDialer`] and [`OpenAILiveModel`] implement the `telephony` traits, with DTMF and call progress on the sideband |
//! | [`LiveSideband`] | The server's connection to a session a browser or a call carries: the same events and controls, the attach replay deduplicated, and [`LiveEvent::ReflectedAudio`] |
//! | [`DelegationBridge`] | Runs each client delegation as a governed [`Runner`](adk_runner::Runner) run, with the camera frames Live sent ([`FrameAssembler`]) as image parts, and speaks its verified result; [`DelegationHandler`] for a handler of your own |
//! | [`LiveResponsesDriver`], [`LiveResponsesModel`] | Under Responses delegation, runs the calls the backend leaves to the client (functions, custom tools, MCP approvals, computer, shell, apply-patch, client tool search) as governed [`Runner`](adk_runner::Runner) runs, and sends each result back as its output item |
//! | [`LiveMeter`] | Meters a session's active and standby time in the run's spend ledger and budget, with a receipt per commit |
//! | [`estimate_tokens`] | The conservative estimate the 500-token append limit is checked against |
//!
//! No tool runs inside this transport. A delegated task needs an application decision and the
//! same authorization as any other tool call.
//!
//! # Example
//!
//! ```no_run
//! use adk_realtime::openai::live::{LiveConfig, LiveContext, LiveEvent, LiveSessions};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let sessions = LiveSessions::new(std::env::var("OPENAI_API_KEY")?);
//! let live = sessions.connect(LiveConfig::new("You help callers track orders.")).await?;
//! loop {
//!     match live.next_event().await? {
//!         LiveEvent::OutputAudio { delta } => { /* play in order */ let _ = delta; }
//!         LiveEvent::DelegationCreated { delegation, .. } => {
//!             let status = "Order 1042 left the depot at 9:10.";
//!             live.append_context(LiveContext::Commentary, status, Some(&delegation.id)).await?;
//!         }
//!         LiveEvent::Closed { usage, .. } => {
//!             println!("billed seconds: {:?}", usage.map(|u| u.seconds));
//!             break;
//!         }
//!         _ => {}
//!     }
//! }
//! live.close().await?;
//! # Ok(()) }
//! ```

mod config;
mod continuation;
mod decisions;
mod delegation;
mod events;
mod frames;
mod meter;
mod realtime;
mod responses;
mod rest;
mod session;
mod sideband;
mod sip;
mod tap;
mod tokens;
mod webrtc;

pub use config::{
    DEFAULT_MODEL, DEFAULT_VOICE, INPUT_MESSAGE_LIMIT, LiveAudioFormat, LiveConfig,
    LiveDelegationMode, LiveMessage, LiveRole, ResponsesBackend, SpeechEagerness, Voice,
};
pub use continuation::{ForkOptions, SessionContinuation, TranscriptBuffer};
pub use decisions::{
    DEFAULT_DECISIONS_MODEL, DecisionsBackend, ForceDelegation, LiveDecision, TranscriptSource,
    TranscriptTrigger,
};
pub use delegation::{DelegationBridge, DelegationContext, DelegationHandler, HeldDelegation};
pub use events::{
    AudioDirection, CloseReason, LiveContext, LiveDelegation, LiveEvent, LiveSessionInfo, LiveUsage,
};
pub use frames::{DelegationFrame, FrameAssembler};
pub use meter::LiveMeter;
pub use realtime::{OPENAI_LIVE_VOICES, OpenAILiveModel};
pub use responses::{LiveResponsesDriver, LiveResponsesModel};
pub use session::{LiveSession, LiveSessions};
pub use sideband::LiveSideband;
pub use sip::{
    LIVE_SIP_PROVIDER, LiveSipCall, LiveSipDialer, SipCodec, SipTrunk, incoming_live_call,
};
pub use tap::LiveSubscription;
pub use tokens::{
    APPEND_TOKEN_LIMIT, INPUT_TOKEN_LIMIT, INSTRUCTIONS_TOKEN_LIMIT, estimate_tokens,
};
pub use webrtc::{DATA_CHANNEL_LABEL, DataChannelPolicy, WebRtcAnswer, WebRtcOffer};

/// The GPT-Live sessions endpoint.
pub const OPENAI_LIVE_URL: &str = "wss://api.openai.com/v1/live/sessions";

/// The sessions endpoint for US data residency.
pub const OPENAI_LIVE_US_URL: &str = "wss://us.api.openai.com/v1/live/sessions";

/// The sessions endpoint for EU data residency.
pub const OPENAI_LIVE_EU_URL: &str = "wss://eu.api.openai.com/v1/live/sessions";

/// Samples per second of the default PCM16 format, in and out.
pub const SAMPLE_RATE: usize = 24_000;
