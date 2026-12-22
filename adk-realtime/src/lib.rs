//! # adk-realtime
//!
//! Real-time bidirectional audio streaming for ADK agents.
//!
//! The crate offers a low-level session API ([`RealtimeModel`], [`RealtimeSession`]), an event
//! loop with tool dispatch ([`RealtimeRunner`]), and [`RealtimeAgent`], which implements
//! `adk_core::Agent` so a voice agent runs under the standard ADK runner.
//!
//! ```text
//!                     ┌─────────────────────────────────────────┐
//!                     │              Agent trait                │
//!                     │  (name, description, run, sub_agents)   │
//!                     └────────────────┬────────────────────────┘
//!                                      │
//!              ┌───────────────────────┼───────────────────────┐
//!              │                       │                       │
//!     ┌────────▼────────┐    ┌─────────▼─────────┐   ┌─────────▼─────────┐
//!     │    LlmAgent     │    │  RealtimeAgent    │   │  SequentialAgent  │
//!     │  (text-based)   │    │  (voice-based)    │   │   (workflow)      │
//!     └─────────────────┘    └───────────────────┘   └───────────────────┘
//! ```
//!
//! ## Providers
//!
//! | Feature | Provider |
//! |---------|----------|
//! | `openai` | OpenAI Realtime API over WebSocket |
//! | `openai-live` | OpenAI GPT-Live over WebSocket (the `openai::live` module); Experimental |
//! | `openai-webrtc` | OpenAI Realtime API over WebRTC with Opus |
//! | `telephony` | Provider-neutral phone-call control and governed call tools (the `telephony` module) |
//! | `openai-sip` | OpenAI Realtime SIP: incoming-call webhooks, accept, reject, transfer, hang up |
//! | `gemini` | Gemini Live API |
//! | `gemini-interactions` | Gemini Live Interactions API for `gemini-live-1` (the `gemini::interactions` module); Experimental |
//! | `vertex-live` | Vertex AI Live API with Application Default Credentials |
//! | `livekit` | LiveKit WebRTC bridge |
//! | `muse-voice` | Meta Muse Realtime Voice over WebSocket (the `muse` module); Experimental |
//! | `did-avatar` | D-ID video avatar, which speaks with its own model and voice |
//! | `heygen-avatar` | HeyGen video avatar; HeyGen has retired its API, so it opens no session |
//! | `integration` | `IntegratedRealtimeRunner` with sessions, memory, and plugins |
//!
//! | Feature | Enables |
//! |---------|---------|
//! | `livekit-sip` | LiveKit SIP over the server API (`telephony::livekit`): trunks, dispatch rules, verified webhooks, outbound calls, transfer, hang up; implies `telephony` |
//! | `video-avatar` | Avatar configuration and the `AvatarProvider` trait (`avatar`); `heygen-avatar` and `did-avatar` imply it |
//! | `guardrails` | `output_guardrails(GuardrailSet)` on `RealtimeAgentBuilder` and `IntegratedRealtimeRunnerBuilder`: the model's text and transcripts screened by `adk-guardrail` |
//! | `scripted` | `ScriptedRealtimeModel`, a provider-free test double that answers each client action from a script |
//! | `recovery` | `RecoverySupervisor` (the `recovery` module): opt-in, bounded reconnection of a long-lived session through a provider's `RealtimeRecovery` hook; Experimental |
//! | `record-payloads` | Bounded raw provider frames in diagnostics; without it they are redacted |
//! | `full` | `openai`, `gemini`, `vertex-live` and `livekit` |
//! | `full-webrtc` | `full` and `openai-webrtc`; needs cmake |
//!
//! No provider is enabled by default. Every tool call goes through
//! `adk_core::authorize_tool_call`: the kill switch, the `ToolPolicy`, and confirmation.
//!
//! ## Example: low-level session
//!
//! ```rust,no_run
//! # #[cfg(feature = "openai")]
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use adk_realtime::openai::OpenAIRealtimeModel;
//! use adk_realtime::{RealtimeConfig, RealtimeModel, ServerEvent};
//!
//! let model = OpenAIRealtimeModel::new(std::env::var("OPENAI_API_KEY")?, "gpt-realtime-2.1");
//! let config = RealtimeConfig::default()
//!     .with_instruction("Answer in one sentence.")
//!     .with_modalities(vec!["text".to_string()]);
//!
//! let session = model.connect(config).await?;
//! session.send_text("Name one planet.").await?;
//! session.create_response().await?;
//! while let Some(event) = session.next_event().await {
//!     match event? {
//!         ServerEvent::TextDelta { delta, .. } => print!("{delta}"),
//!         ServerEvent::ResponseDone { .. } => break,
//!         _ => {}
//!     }
//! }
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "openai"))]
//! # fn main() {}
//! ```
//!
//! ## Example: RealtimeAgent
//!
//! ```rust,no_run
//! # #[cfg(feature = "openai")]
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use adk_realtime::RealtimeAgent;
//! use adk_realtime::openai::OpenAIRealtimeModel;
//! use std::sync::Arc;
//!
//! let model = Arc::new(OpenAIRealtimeModel::new("sk-...", "gpt-realtime-2.1"));
//! let agent = RealtimeAgent::builder("voice_assistant")
//!     .model(model)
//!     .instruction("You are a helpful voice assistant.")
//!     .voice("alloy")
//!     .server_vad()
//!     .build()?;
//! # let _ = agent;
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "openai"))]
//! # fn main() {}
//! ```

#![allow(clippy::result_large_err)]

mod admission;
pub mod agent;
pub mod audio;
pub mod config;
mod dispatch;
pub mod error;
pub mod events;
mod follow_up;
pub mod model;
mod playback;
pub mod runner;
pub mod session;

// Provider implementations
#[cfg(feature = "openai")]
pub mod openai;

#[cfg(any(feature = "gemini", feature = "gemini-interactions"))]
pub mod gemini;

#[cfg(feature = "livekit")]
pub mod livekit;

#[cfg(feature = "muse-voice")]
pub mod muse;

#[cfg(feature = "video-avatar")]
pub mod avatar;

#[cfg(feature = "telephony")]
pub mod telephony;

#[cfg(feature = "integration")]
pub mod integration;

#[cfg(feature = "integration")]
pub use integration::{
    AggregatedEvent, CompletedToolCall, DefaultToolContextFactory, IntegratedRealtimeRunner,
    IntegratedRealtimeRunnerBuilder, IntegrationConfig, RealtimeToolContext, ResumedToolCall,
    SessionIdentity, ToolBridgeAdapter, TranscriptAggregator,
};

pub mod metering;
pub use metering::{DurationPricing, DurationUsage, RealtimePricing, RealtimeUsage};

#[cfg(feature = "scripted")]
pub mod scripted;

#[cfg(feature = "recovery")]
pub mod recovery;
#[cfg(feature = "scripted")]
pub use scripted::{ScriptedRealtimeModel, ScriptedReply, ScriptedStep};

// Re-exports
pub use agent::{RealtimeAgent, RealtimeAgentBuilder};
pub use audio::{AudioEncoding, AudioFormat};
pub use config::{
    InterruptionDetection, RealtimeConfig, RealtimeConfigBuilder, VadConfig, VadMode,
};
pub use error::{RealtimeError, Result};
pub use events::{ClientEvent, ServerEvent, ToolCall, ToolResponse};
pub use model::{BoxedModel, RealtimeModel};
pub use runner::RealtimeRunner;
pub use session::{BoxedSession, DisconnectReason, RealtimeSession, RealtimeSessionExt};
