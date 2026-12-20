//! Gemini Live over the Interactions API: `gemini-live-1` as a stateful interaction.
//!
//! A session is created with `POST /v1beta/interactions` and attached to with
//! `interaction.connect` on the `v1beta/interactions/live` WebSocket.
//! [`GeminiInteractionsModel`] implements [`RealtimeModel`], so
//! [`RealtimeAgent`](crate::RealtimeAgent) and [`RealtimeRunner`](crate::RealtimeRunner) host
//! it as they host Gemini Live, tools included: calls reach the run's tools through the same
//! governed path.
//!
//! # Differences from Gemini Live (`BidiGenerateContent`)
//!
//! Recorded against the service on 2026-12-20 (`tests/fixtures/gemini_interactions/`):
//!
//! | Area | Gemini Live | Live Interactions |
//! |------|-------------|-------------------|
//! | Setup | `setup` frame | REST create with `store: false` (required), then `interaction.connect {id}` |
//! | Voice | `speechConfig.voiceConfig` | `speech_config: [{voice, language}]`, a one-element list |
//! | Tools | `behavior` per declaration | No `behavior`, no result `scheduling`: the service refuses both |
//! | Output | `serverContent` parts | `output.audio.*` and `output.transcript.*` (`source` `model` or `user`) |
//! | Barge-in | `interrupted` | `output.interrupted` |
//! | Usage | `usageMetadata` per turn | Running totals on `interaction.status_update` and on the terminal frames |
//! | Ending | Socket close | `interaction.complete` or `interaction.cancel`, answered by `interaction.completed` or `interaction.cancelled` |
//!
//! # Metering
//!
//! A session connected in a metered [`ModelCallScope`](adk_core::ModelCallScope) — the scope
//! `RealtimeAgent` and `RealtimeRunner` connect in, or one given with
//! [`GeminiInteractionsModel::with_scope`] — meters its own tokens at the model's prices
//! ([`InteractionsPricing`]):
//!
//! | Event | What the session does |
//! |-------|-----------------------|
//! | connect | Reserves a hold of 4,096 tokens at the card's highest rate before creating the interaction; a refusal fails the connect, and a model with no prices is refused by any cost cap |
//! | a running total | Reserves the next hold, then commits what the total adds, with a receipt naming the interaction |
//! | a refused hold | Returns [`RealtimeError::SpendRefused`](crate::RealtimeError::SpendRefused) once, sends `interaction.cancel`, and keeps the open hold for the rest |
//! | an end mid-turn with no final total | Commits the open hold's bound for the unreported output |
//! | an end with nothing unreported | Releases the open hold |
//!
//! Each [`ServerEvent::ResponseDone`](crate::ServerEvent::ResponseDone) carries the usage the
//! response added as `usageMetadata`, marked `adk.sessionMetered` when the session committed
//! it, so the runner's response meter does not commit it again.
//!
//! # Example
//!
//! ```no_run
//! use adk_realtime::gemini::interactions::GeminiInteractionsModel;
//! use adk_realtime::{RealtimeConfig, RealtimeModel, ServerEvent};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let model = GeminiInteractionsModel::new(std::env::var("GEMINI_API_KEY")?, "gemini-live-1");
//! let session = model
//!     .connect(RealtimeConfig::default().with_instruction("Answer in one sentence."))
//!     .await?;
//! session.send_text("What is the capital of Kenya?").await?;
//! while let Some(event) = session.next_event().await {
//!     match event? {
//!         ServerEvent::TranscriptDelta { delta, .. } => print!("{delta}"),
//!         ServerEvent::ResponseDone { .. } => break,
//!         _ => {}
//!     }
//! }
//! session.close().await?;
//! # Ok(()) }
//! ```

mod meter;
mod protocol;
mod request;
mod session;
mod usage;
mod wire;

use std::time::Duration;

use adk_core::ModelCallScope;
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};

use crate::audio::AudioFormat;
use crate::config::RealtimeConfig;
use crate::error::{RealtimeError, Result};
use crate::model::RealtimeModel;
use crate::session::BoxedSession;

pub use session::GeminiInteractionsSession;
pub use usage::{InteractionUsage, InteractionsPricing};

/// The model sessions use when none is named.
pub const DEFAULT_MODEL: &str = "gemini-live-1";
/// The REST base of the Interactions API; interactions are created at `{base}/interactions`.
pub const INTERACTIONS_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
/// The live socket of the Interactions API.
pub const INTERACTIONS_LIVE_URL: &str =
    "wss://generativelanguage.googleapis.com/v1beta/interactions/live";
/// Voices `gemini-live-1` speaks in.
pub const VOICES: &[&str] = &["Puck", "Charon", "Kore", "Fenrir", "Aoede"];

pub(crate) const API_KEY_HEADER: &str = "x-goog-api-key";
/// The whole create request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// A Gemini model served over the Live Interactions API.
///
/// The API key is sent in the `x-goog-api-key` header, never in a URL, and `Debug` redacts
/// it. The model's prices come from [`InteractionsPricing::for_model`]; set others with
/// [`with_pricing`](Self::with_pricing).
///
/// # Example
///
/// ```
/// use adk_realtime::RealtimeModel;
/// use adk_realtime::gemini::interactions::GeminiInteractionsModel;
///
/// let model = GeminiInteractionsModel::new("my-key", "gemini-live-1");
/// assert_eq!(model.model_id(), "gemini-live-1");
/// assert!(!format!("{model:?}").contains("my-key"));
/// ```
#[derive(Clone)]
pub struct GeminiInteractionsModel {
    api_key: SecretString,
    pub(crate) model_id: String,
    pub(crate) rest_base: String,
    pub(crate) live_url: String,
    pub(crate) pricing: Option<InteractionsPricing>,
    pub(crate) scope: Option<ModelCallScope>,
    pub(crate) http: reqwest::Client,
}

impl std::fmt::Debug for GeminiInteractionsModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiInteractionsModel")
            .field("api_key", &"[REDACTED]")
            .field("model_id", &self.model_id)
            .field("rest_base", &self.rest_base)
            .field("live_url", &self.live_url)
            .field("pricing", &self.pricing)
            .finish_non_exhaustive()
    }
}

impl GeminiInteractionsModel {
    /// A model with a Gemini API key; `model` may carry the `models/` prefix.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        let model = model.into();
        let model_id = model.strip_prefix("models/").unwrap_or(&model).to_string();
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(session::CONNECT_TIMEOUT)
            .build()
            .unwrap_or_default();
        Self {
            api_key: SecretString::from(api_key.into()),
            pricing: InteractionsPricing::for_model(&model_id),
            model_id,
            rest_base: INTERACTIONS_URL.to_string(),
            live_url: INTERACTIONS_LIVE_URL.to_string(),
            scope: None,
            http,
        }
    }

    /// [`DEFAULT_MODEL`] with a Gemini API key.
    pub fn with_api_key(api_key: impl Into<String>) -> Self {
        Self::new(api_key, DEFAULT_MODEL)
    }

    /// Sends the create request to `rest_base` and opens the socket at `live_url`, such as a
    /// regional endpoint or a proxy.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_realtime::gemini::interactions::GeminiInteractionsModel;
    ///
    /// let model = GeminiInteractionsModel::with_api_key("my-key")
    ///     .with_endpoints("http://127.0.0.1:8080/v1beta", "ws://127.0.0.1:8081/live");
    /// # let _ = model;
    /// ```
    #[must_use]
    pub fn with_endpoints(
        mut self,
        rest_base: impl Into<String>,
        live_url: impl Into<String>,
    ) -> Self {
        self.rest_base = rest_base.into().trim_end_matches('/').to_string();
        self.live_url = live_url.into();
        self
    }

    /// Replaces the prices the session meters at, such as a negotiated rate.
    #[must_use]
    pub fn with_pricing(mut self, pricing: InteractionsPricing) -> Self {
        self.pricing = Some(pricing);
        self
    }

    /// Meters sessions in `scope` instead of the scope current when they connect.
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    /// use adk_core::{InMemorySpendLedger, ModelCallScope, SpendKey, SpendLimits, SpendPeriod};
    /// use adk_realtime::gemini::interactions::GeminiInteractionsModel;
    ///
    /// let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), 5_000_000);
    /// let scope = ModelCallScope::new()
    ///     .with_spend_ledger(Arc::new(InMemorySpendLedger::new(limits)), "acme");
    /// let model = GeminiInteractionsModel::with_api_key("my-key").with_scope(scope);
    /// # let _ = model;
    /// ```
    #[must_use]
    pub fn with_scope(mut self, scope: ModelCallScope) -> Self {
        self.scope = Some(scope);
        self
    }

    /// The prices sessions meter at, `None` for a model with no published prices.
    pub fn pricing(&self) -> Option<InteractionsPricing> {
        self.pricing
    }

    pub(crate) fn api_key(&self) -> &str {
        self.api_key.expose_secret()
    }

    /// Creates an interaction for `config` and attaches a session to it.
    ///
    /// # Errors
    ///
    /// | Error | When |
    /// |-------|------|
    /// | [`RealtimeError::ConfigError`] | `config` asks for text-only output or G.711 audio |
    /// | [`RealtimeError::SpendRefused`] | the scope refused the first hold; nothing was sent |
    /// | [`RealtimeError::AuthError`] | the service refused the API key |
    /// | [`RealtimeError::ServerError`] | the service refused the create request or the connect frame, with its code |
    /// | [`RealtimeError::Timeout`], [`RealtimeError::ConnectionError`] | the network failed |
    pub async fn connect_session(
        &self,
        config: RealtimeConfig,
    ) -> Result<GeminiInteractionsSession> {
        if self.api_key.expose_secret().is_empty() {
            return Err(RealtimeError::AuthError(
                "Gemini Live Interactions needs an API key; set GEMINI_API_KEY or GOOGLE_API_KEY"
                    .into(),
            ));
        }
        GeminiInteractionsSession::connect(self, config).await
    }
}

#[async_trait]
impl RealtimeModel for GeminiInteractionsModel {
    fn provider(&self) -> &str {
        "gemini"
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    /// The service answers a typed turn and every tool result on its own; the session's
    /// `create_response` sends nothing.
    fn answers_on_its_own(&self) -> bool {
        true
    }

    fn supported_input_formats(&self) -> Vec<AudioFormat> {
        vec![AudioFormat::pcm16_16khz()]
    }

    fn supported_output_formats(&self) -> Vec<AudioFormat> {
        vec![AudioFormat::pcm16_24khz()]
    }

    fn available_voices(&self) -> Vec<&str> {
        VOICES.to_vec()
    }

    async fn connect(&self, config: RealtimeConfig) -> Result<BoxedSession> {
        Ok(Box::new(self.connect_session(config).await?))
    }
}
