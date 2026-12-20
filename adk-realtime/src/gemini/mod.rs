//! Gemini Live API provider.
//!
//! This module provides the Gemini implementation of the realtime traits,
//! connecting to Google's WebSocket-based Live API.
//!
//! | Feature | Transport | Items |
//! |---------|-----------|-------|
//! | `gemini` | `BidiGenerateContent` over WebSocket | `GeminiRealtimeModel`, `GeminiRealtimeSession` |
//! | `gemini-interactions` | The Live Interactions API: `POST /v1beta/interactions`, then the `interactions/live` WebSocket | the `interactions` module |
//!
//! # Status
//!
//! This provider is currently a work in progress. The Gemini Live API has
//! some differences from OpenAI's Realtime API:
//!
//! - Input audio: 16kHz mono PCM
//! - Output audio: 24kHz mono PCM
//! - Different VAD settings
//! - Different tool calling format
//!
//! # Example
//!
//! ```rust,ignore
//! use adk_realtime::gemini::{GeminiRealtimeModel, GeminiLiveBackend};
//! use adk_realtime::{RealtimeModel, RealtimeConfig};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let backend = GeminiLiveBackend::Studio {
//!         api_key: std::env::var("GOOGLE_API_KEY")?
//!     };
//!
//!     let model = GeminiRealtimeModel::new(
//!         backend,
//!         "models/gemini-3.1-flash-live-preview",
//!     );
//!
//!     let config = RealtimeConfig::default()
//!         .with_instruction("You are a helpful assistant.");
//!
//!     let session = model.connect(config).await?;
//!
//!     // Use the session...
//!     session.close().await?;
//!     Ok(())
//! }
//! ```

#[cfg(feature = "gemini-interactions")]
pub mod interactions;
#[cfg(feature = "gemini")]
mod model;
#[cfg(feature = "gemini")]
mod session;

#[cfg(feature = "gemini")]
pub use model::GeminiRealtimeModel;
#[cfg(feature = "gemini")]
pub use session::{
    ActivityDetection, ActivitySignalOutcome, ActivitySignaller, GeminiLiveBackend,
    GeminiRealtimeSession,
};

#[cfg(feature = "vertex-live")]
pub use session::build_vertex_live_url;

/// Gemini Live API WebSocket URL template.
#[cfg(feature = "gemini")]
pub const GEMINI_LIVE_URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// URL template for Vertex AI Live WebSocket endpoint.
/// Use `build_vertex_live_url()` to construct the full URL with region and project ID.
#[cfg(feature = "vertex-live")]
pub const VERTEX_LIVE_URL_TEMPLATE: &str = "wss://{region}-aiplatform.googleapis.com/ws/google.cloud.aiplatform.v1beta1.LlmBidiService/BidiGenerateContent?project_id={project_id}";

/// Default model for Gemini Live: `gemini-live-1` as the AI Studio resource name its setup takes.
///
/// [`GeminiRealtimeModel::with_default_model`] connects to it. A Vertex AI session names its
/// model instead; `adk_model::catalog::GEMINI_LIVE_DEFAULT` is the same model as a bare id.
#[cfg(feature = "gemini")]
pub const DEFAULT_MODEL: &str = "models/gemini-live-1";

/// Available voices for Gemini Live (varies by model).
pub const GEMINI_VOICES: &[&str] = &["Puck", "Charon", "Kore", "Fenrir", "Aoede"];
