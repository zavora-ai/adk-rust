//! Opt-in recovery of long-lived realtime sessions (`recovery` feature, Experimental).
//!
//! A voice session lives for minutes to hours, and its transport drops: a load balancer
//! recycles a socket, a provider rotates a connection, a network blips. Without recovery the
//! session ends and [`RealtimeRunner`](crate::RealtimeRunner) reports the disconnect — the
//! runner does not reconnect on its own, and nothing here changes that unless asked.
//!
//! A [`RecoverySupervisor`] wraps one session and, where the provider can resume it, opens
//! the next *generation* through a [`RealtimeRecovery`] hook when the transport is lost or
//! the provider announces a rotation. Every wait, retry and queue is bounded by a
//! [`RecoveryPolicy`].
//!
//! | Part | Role |
//! |------|------|
//! | [`RealtimeRecovery`] | The provider hook: classifies an end, reads rotation requests, opens the replacement |
//! | [`RecoveryPolicy`] | Bounds: attempts, recoveries, backoff and its ceiling, timeouts, the write queue |
//! | [`RecoverySupervisor`] | The supervised session; implements [`RealtimeSession`](crate::RealtimeSession) |
//! | [`RecoveringModel`] | A model whose sessions are supervised, as the runner uses it |
//! | [`RecoveryHandle`], [`RecoveryStatus`] | Reads the supervisor's state and asks for a planned rotation |
//! | [`GenerationPhase`], [`RecoveryOutcome`] | The phase of the current generation, and why the supervisor stopped |
//!
//! | Provider | Hook | Recovers through |
//! |----------|------|------------------|
//! | Gemini Live, Vertex AI Live (`gemini`) | `GeminiLiveRecovery` | Session resumption handles; `goAway` starts a planned rotation |
//! | GPT-Live sideband (`openai-live`) | `LiveSidebandRecovery` | Reattaching the sideband; the meter and delivered events carry over |
//! | GPT-Live primary WebSocket, OpenAI Realtime, Muse Realtime Voice, LiveKit, WebRTC | none | No resumption handle: a reconnect would be a new conversation, so they stay manual |
//!
//! The supervisor is a pure core and a thin shell: every transition runs synchronously in a
//! state machine that returns the effects to carry out, and the shell carries them out —
//! reconnecting, retiring a replaced session, delivering held writes — outside its locks.
//!
//! # Example
//!
//! A runner whose Gemini Live session survives a dropped connection:
//!
//! ```rust,no_run
//! # #[cfg(feature = "gemini")]
//! # fn build(model: adk_realtime::gemini::GeminiRealtimeModel) -> adk_realtime::Result<()> {
//! use std::sync::Arc;
//!
//! use adk_realtime::RealtimeRunner;
//! use adk_realtime::recovery::{GeminiLiveRecovery, RecoveryPolicy};
//!
//! let runner = RealtimeRunner::builder()
//!     .model(Arc::new(model))
//!     .recovery(RecoveryPolicy::new().with_max_attempts(5), Arc::new(GeminiLiveRecovery::new()))
//!     .build()?;
//! let recovery = runner.recovery().expect("configured above");
//! # let _ = recovery;
//! # Ok(()) }
//! ```
//!
//! # A transport with stored state
//!
//! A transport that keeps the conversation on the provider's side and reattaches by its ID
//! — such as the Gemini Interactions API — plugs in with a hook of its own:
//!
//! | Method | Returns |
//! |--------|---------|
//! | `classify` | `Recover` for a dropped stream; `Terminal` for an expired or deleted interaction, which surfaces unchanged |
//! | `requires_detach_before_attach` | `true` when the provider allows one stream per interaction |
//! | `preserves_in_flight_calls` | `true` when the interaction holds a pending call (`requires_action`) until its output arrives |
//! | `recover` | A session attached to the same interaction ID, with a detach that disconnects the old stream without deleting the interaction |

mod hook;
mod machine;
mod policy;
mod supervisor;

#[cfg(feature = "gemini")]
mod gemini;
#[cfg(feature = "openai-live")]
mod openai_live;

pub use hook::{
    Attachment, RealtimeRecovery, RecoveryCause, RecoveryContext, RecoveryDecision, RecoverySignal,
    SessionEnd,
};
pub use machine::{GenerationPhase, RecoveryOutcome};
pub use policy::{
    DEFAULT_ATTEMPT_TIMEOUT, DEFAULT_CLOSE_TIMEOUT, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_ATTEMPTS,
    DEFAULT_MAX_BACKOFF, DEFAULT_MAX_QUEUED_WRITES, DEFAULT_MAX_RECOVERIES, DEFAULT_WRITE_TIMEOUT,
    RecoveryPolicy,
};
pub use supervisor::{RecoveringModel, RecoveryHandle, RecoveryStatus, RecoverySupervisor};

#[cfg(feature = "gemini")]
pub use gemini::GeminiLiveRecovery;
#[cfg(feature = "openai-live")]
pub use openai_live::LiveSidebandRecovery;
