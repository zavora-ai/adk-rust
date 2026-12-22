//! Gemini Live session implementation.
//!
//! Manages a WebSocket connection to Google's Gemini Live API with support
//! for both AI Studio (API key) and Vertex AI (OAuth/ADC) backends.

use crate::audio::{AudioChunk, AudioEncoding, AudioFormat};
use crate::config::{RealtimeConfig, ToolBehavior, ToolDefinition, VadMode};
use crate::error::{RealtimeError, Result};
use crate::events::{ClientEvent, ServerEvent, ToolResponse};
use crate::session::{ContextMutationOutcome, RealtimeSession};
use async_trait::async_trait;
use base64::Engine;
use bytes::{BufMut, Bytes, BytesMut};
use futures::stream::Stream;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex as ParkingMutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{connect_async, tungstenite::Message};

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type WsSource = futures::stream::SplitStream<WsStream>;
const WRITER_CHANNEL_CAPACITY: usize = 64;
const AUDIO_FLUSH_TARGET_MS: usize = 40;

/// Backend configuration for Gemini Live connections.
///
/// Determines how to authenticate and which endpoint to connect to. The API key and the
/// credentials are redacted from `Debug` output.
#[derive(Clone)]
pub enum GeminiLiveBackend {
    /// AI Studio with API key authentication.
    Studio { api_key: String },

    /// Vertex AI with OAuth2/ADC authentication.
    #[cfg(feature = "vertex-live")]
    Vertex {
        /// Google Cloud credentials for OAuth2 token generation.
        credentials: google_cloud_auth::credentials::Credentials,
        /// Google Cloud region (e.g., "us-central1").
        region: String,
        /// Google Cloud project ID.
        project_id: String,
    },
}

impl std::fmt::Debug for GeminiLiveBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Studio { .. } => {
                f.debug_struct("Studio").field("api_key", &"[REDACTED]").finish()
            }
            #[cfg(feature = "vertex-live")]
            Self::Vertex { region, project_id, .. } => f
                .debug_struct("Vertex")
                .field("credentials", &"[REDACTED]")
                .field("region", region)
                .field("project_id", project_id)
                .finish(),
        }
    }
}

impl GeminiLiveBackend {
    /// Create a Studio backend with API key authentication.
    pub fn studio(api_key: impl Into<String>) -> Self {
        Self::Studio { api_key: api_key.into() }
    }

    /// Create a Vertex AI backend using Application Default Credentials (ADC).
    ///
    /// This is the most ergonomic way to connect to Vertex AI Live. It
    /// automatically discovers credentials from the environment using
    /// `google-cloud-auth`'s default credential chain (environment variables,
    /// `gcloud auth application-default login`, service account files, etc.).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let backend = GeminiLiveBackend::vertex_adc("my-project", "us-central1")?;
    /// let model = GeminiRealtimeModel::new(backend, "gemini-3.8-live");
    /// ```
    #[cfg(feature = "vertex-live")]
    pub fn vertex_adc(project_id: impl Into<String>, region: impl Into<String>) -> Result<Self> {
        let credentials =
            google_cloud_auth::credentials::Builder::default().build().map_err(|e| {
                RealtimeError::AuthError(format!(
                    "Failed to discover Application Default Credentials: {e}"
                ))
            })?;
        Ok(Self::Vertex { credentials, region: region.into(), project_id: project_id.into() })
    }
}

// ── Wire format types ───────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GeminiClientMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    setup: Option<GeminiSetup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    realtime_input: Option<GeminiRealtimeInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_response: Option<GeminiToolResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_content: Option<GeminiClientContent>,
}

/// Configuration for Gemini 2.5 Live session resumption.
///
/// See the official documentation for details:
/// https://ai.google.dev/gemini-api/docs/live-api/session-management
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResumptionConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiSetup {
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_instruction: Option<GeminiContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation_config: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cached_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_resumption: Option<SessionResumptionConfig>,
    /// Enable transcription of the user's input audio (empty object = on).
    #[serde(skip_serializing_if = "Option::is_none")]
    input_audio_transcription: Option<Value>,
    /// Enable transcription of the model's spoken output (empty object = on).
    #[serde(skip_serializing_if = "Option::is_none")]
    output_audio_transcription: Option<Value>,
    /// Only sent when the caller asked for manual activity detection. Left
    /// absent otherwise so the server keeps its own default, which is what
    /// every existing server-VAD session relies on.
    #[serde(skip_serializing_if = "Option::is_none")]
    realtime_input_config: Option<GeminiRealtimeInputConfig>,
    /// Only sent when the caller asked for it
    /// ([`RealtimeConfig::with_context_window_compression`]). Google documents that without
    /// it a session ends after about 2 minutes with video and about 15 audio-only.
    #[serde(skip_serializing_if = "Option::is_none")]
    context_window_compression: Option<GeminiContextWindowCompression>,
}

/// `setup.contextWindowCompression`.
///
/// `slidingWindow` is the only mechanism Google defines; an empty one keeps the server's
/// defaults (compress at 80% of the context window, cut back to half of that).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiContextWindowCompression {
    sliding_window: GeminiSlidingWindow,
    #[serde(skip_serializing_if = "Option::is_none")]
    trigger_tokens: Option<u64>,
}

/// `setup.contextWindowCompression.slidingWindow`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiSlidingWindow {
    #[serde(skip_serializing_if = "Option::is_none")]
    target_tokens: Option<u64>,
}

impl GeminiContextWindowCompression {
    /// Reads `extra.context_window_compression`: `true` for the server defaults, or an object
    /// with optional `trigger_tokens` / `target_tokens`. Anything else leaves it off.
    fn from_extra(extra: Option<&Value>) -> Option<Self> {
        match extra?.get("context_window_compression")? {
            Value::Bool(true) => Some(Self::default()),
            Value::Object(opts) => Some(Self {
                sliding_window: GeminiSlidingWindow {
                    target_tokens: opts.get("target_tokens").and_then(Value::as_u64),
                },
                trigger_tokens: opts.get("trigger_tokens").and_then(Value::as_u64),
            }),
            _ => None,
        }
    }
}

/// `setup.realtimeInputConfig`.
///
/// Only the automatic-detection switch is modelled. `activityHandling` is
/// deliberately left off the wire: its default,
/// `START_OF_ACTIVITY_INTERRUPTS`, is the behaviour
/// [`ActivitySignaller::start`] depends on, and sending the field would mean
/// offering callers a way to turn barge-in off without any of the plumbing
/// that would make that coherent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiRealtimeInputConfig {
    automatic_activity_detection: GeminiAutomaticActivityDetection,
}

/// `setup.realtimeInputConfig.automaticActivityDetection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiAutomaticActivityDetection {
    disabled: bool,
}

/// `activityStart` / `activityEnd`.
///
/// Both are documented as having no fields, so they serialize as `{}`. The
/// marker exists only so the `Option` in [`GeminiRealtimeInput`] can be `Some`
/// without inventing a field Google does not define.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct GeminiActivityMarker {}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GeminiContent {
    parts: Vec<GeminiPart>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GeminiPart {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inline_data: Option<GeminiInlineData>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiInlineData {
    mime_type: String,
    data: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiRealtimeInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    audio: Option<GeminiMediaChunk>,
    /// Camera / screen frames. Not the deprecated `mediaChunks`: `gemini-3.8-live` drops
    /// images sent there without an error, and the model reports seeing nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    video: Option<GeminiMediaChunk>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    /// The user has started speaking. Only legal while automatic activity
    /// detection is disabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    activity_start: Option<GeminiActivityMarker>,
    /// The user has stopped speaking. Only legal while automatic activity
    /// detection is disabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    activity_end: Option<GeminiActivityMarker>,
    /// The audio stream has paused: the server flushes the audio it cached, so its
    /// activity detection can close the turn. Sent while automatic detection is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_stream_end: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiMediaChunk {
    mime_type: String,
    data: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiToolResponse {
    function_responses: Vec<GeminiFunctionResponse>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiFunctionResponse {
    id: String,
    response: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiClientContent {
    turns: Vec<GeminiTurn>,
    turn_complete: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiTurn {
    role: String,
    parts: Vec<GeminiPart>,
}

// ── Activity detection ──────────────────────────────────────────────────

/// Which side of the connection decides when the user is speaking.
///
/// Gemini Live treats this as a single choice, not two independent switches:
/// `activityStart` and `activityEnd` "can only be sent if automatic (i.e.
/// server-side) activity detection is disabled". Enabling client signalling is
/// therefore not an addition to server VAD, it is a transfer of ownership, and
/// this enum is the record of who holds it for the life of a session.
///
/// The mode is fixed at connect time because it is carried in the `setup`
/// frame, which Gemini Live accepts exactly once per connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivityDetection {
    /// Gemini's own VAD segments turns. This is the API default and what every
    /// session gets unless it explicitly asks otherwise.
    ///
    /// Client activity frames are rejected by the server in this mode, so
    /// [`GeminiRealtimeSession::activity_signaller`] yields nothing here.
    #[default]
    Automatic,
    /// `setup.realtimeInputConfig.automaticActivityDetection.disabled = true`.
    ///
    /// The server performs no turn detection at all; the client must send
    /// `activityStart` and `activityEnd` itself. Selecting this without
    /// actually sending those frames leaves the session with no turn detection
    /// on either side.
    Manual,
}

impl ActivityDetection {
    /// Resolve the mode a config asks for.
    ///
    /// [`VadMode::None`] is the only way to reach [`Manual`](Self::Manual):
    /// it is already the crate's provider-agnostic word for "no automatic turn
    /// detection", and honouring it here is what stops it being a request that
    /// silently does nothing on Gemini.
    fn from_config(config: &RealtimeConfig) -> Self {
        match config.turn_detection.as_ref().map(|vad| vad.mode) {
            Some(VadMode::None) => Self::Manual,
            // Absent config, `ServerVad` and `SemanticVad` all leave detection
            // with the server. `SemanticVad` has no Gemini equivalent, and
            // downgrading it to the server default is strictly closer to its
            // intent than disabling detection entirely.
            _ => Self::Automatic,
        }
    }

    fn realtime_input_config(self) -> Option<GeminiRealtimeInputConfig> {
        match self {
            // Say nothing, so the server applies its own default. A session
            // that does not ask for manual detection must serialize exactly as
            // it did before this field existed.
            Self::Automatic => None,
            Self::Manual => Some(GeminiRealtimeInputConfig {
                automatic_activity_detection: GeminiAutomaticActivityDetection { disabled: true },
            }),
        }
    }
}

/// What an activity signal actually did.
///
/// Returned rather than swallowed because "the frame went out" and "the
/// session was already in that state" are different facts, and a caller that
/// records one as the other is claiming to have told the server something it
/// never said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum ActivitySignalOutcome {
    /// The frame was written to the connection.
    Sent,
    /// Nothing was sent: the session was already in the requested state, so
    /// this was a duplicate report of one activity transition.
    Redundant,
}

/// Permission to send `activityStart` / `activityEnd` on a session that
/// negotiated [`ActivityDetection::Manual`].
///
/// This type exists so the protocol's exclusivity rule is enforced by
/// construction rather than by remembering to check. It is reachable only
/// through [`GeminiRealtimeSession::activity_signaller`], which returns `None`
/// for an automatic-detection session, so there is no way to hold one for a
/// session whose server would reject the frames.
///
/// # One transition, one frame
///
/// `start` and `end` are edge-triggered against a per-session activity state,
/// so calling `start` twice without an intervening `end` sends one frame and
/// reports [`ActivitySignalOutcome::Redundant`] for the second.
///
/// This is deliberate. A caller that fuses several detectors, or that reacts
/// both to its own detector and to inbound `serverContent.interrupted`, has
/// more signals than there are transitions. RFC 6787 §6.2.4 exists because a
/// duplicate cancel for a *single* barge-in cancels the *next* prompt, and the
/// cheapest place to stop that is where the frames are written.
///
/// The de-duplication is per state transition on this session, which is only
/// the outbound half. It cannot tell whether an inbound interruption report was
/// caused by a frame sent here — Gemini's `activityStart` carries no fields and
/// `serverContent.interrupted` carries no correlation id, so nothing in the
/// protocol supports that inference and this type does not fake one.
///
/// # Example
///
/// ```rust,ignore
/// // `None` on a server-VAD session — the frames would be rejected.
/// if let Some(activity) = session.activity_signaller() {
///     activity.start().await?;
///     session.send_audio(&chunk).await?;
///     activity.end().await?;
/// }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct ActivitySignaller<'a> {
    session: &'a GeminiRealtimeSession,
}

impl ActivitySignaller<'_> {
    /// Report that the user has started speaking.
    ///
    /// Google documents `activityStart` as interrupting the model's response
    /// under the default `activityHandling` of `START_OF_ACTIVITY_INTERRUPTS`.
    /// What this method guarantees is narrower and is all it will claim: the
    /// frame was written to the connection. Whether the server then stopped
    /// generating, and whether it reports that back as
    /// `serverContent.interrupted`, is the server's behaviour and is not
    /// observed here.
    ///
    /// Audio that arrives before this frame is not attributed to the turn, so
    /// send a little leading context after it rather than clipping to the
    /// exact speech onset.
    pub async fn start(&self) -> Result<ActivitySignalOutcome> {
        self.session.send_activity(ActivitySignal::Start).await
    }

    /// Report that the user has stopped speaking, ending the turn.
    pub async fn end(&self) -> Result<ActivitySignalOutcome> {
        self.session.send_activity(ActivitySignal::End).await
    }
}

/// Which of the two activity frames to emit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivitySignal {
    Start,
    End,
}

impl ActivitySignal {
    fn into_realtime_input(self) -> GeminiRealtimeInput {
        let marker = Some(GeminiActivityMarker {});
        match self {
            Self::Start => GeminiRealtimeInput { activity_start: marker, ..Default::default() },
            Self::End => GeminiRealtimeInput { activity_end: marker, ..Default::default() },
        }
    }

    /// The activity state this signal moves the session into.
    fn target_state(self) -> bool {
        matches!(self, Self::Start)
    }
}

// ── Session implementation ──────────────────────────────────────────────

/// Microphone audio waiting to be framed, all at one sample rate.
#[derive(Default)]
struct AudioBuffer {
    data: BytesMut,
    sample_rate: u32,
}

impl AudioBuffer {
    /// Empties the buffer, returning its audio and rate unless there is none.
    fn take(&mut self) -> Option<(Bytes, u32)> {
        (!self.data.is_empty()).then(|| (std::mem::take(&mut self.data).freeze(), self.sample_rate))
    }
}

/// Gemini Live session.
///
/// Manages a WebSocket connection to Google's Gemini Live API.
pub struct GeminiRealtimeSession {
    session_id: String,
    connected: Arc<AtomicBool>,
    outbound_tx: mpsc::Sender<Message>,
    writer_task: Arc<Mutex<Option<JoinHandle<()>>>>,
    receiver: Arc<Mutex<WsSource>>,
    audio_buffer: Arc<ParkingMutex<AudioBuffer>>,
    event_queue: Arc<Mutex<std::collections::VecDeque<ServerEvent>>>,
    /// The close frame the server sent, if it sent one.
    ///
    /// Recorded because the event stream reports a deliberate server-side
    /// close and a dead socket as the same `None`, so a polling caller cannot
    /// tell an aborted session from a broken one without it.
    last_disconnect: Arc<ParkingMutex<Option<crate::session::DisconnectReason>>>,
    /// Who owns turn detection on this connection.
    ///
    /// Derived from the same config that produced the `setup` frame, so it
    /// cannot disagree with what the server was told.
    activity_detection: ActivityDetection,
    /// Whether an `activityStart` is currently outstanding (manual mode only).
    ///
    /// Makes the outbound signal edge-triggered: several observers of one
    /// barge-in collapse to a single frame. See [`ActivitySignaller`].
    activity_open: Arc<AtomicBool>,
    /// Which function-declaration field tool schemas are posted under.
    ///
    /// Held on the session because the setup frame is built from `&self`, and
    /// because it must match the dialect the caller reduced its schemas to —
    /// posting a schema that kept `additionalProperties` under the legacy
    /// `parameters` field closes the socket with WS 1007.
    schema_dialect: adk_gemini::GeminiSchemaDialect,
    /// The latest `usageMetadata` the server sent on a message that carried nothing else,
    /// attached to the next `ResponseDone` so a usage report separate from the turn is not
    /// lost.
    last_usage: Arc<ParkingMutex<Option<Value>>>,
    /// Whether `voiceActivity` reported the user's speech onset and not yet its end, so the
    /// `interrupted` report of the same speech is not a second speech event.
    speech_active: Arc<AtomicBool>,
}

impl GeminiRealtimeSession {
    fn flush_threshold_bytes(format: &AudioFormat) -> usize {
        let bytes_per_second = format.bytes_per_second() as usize;
        // Compute target bytes for a 40ms chunk and round up so we don't under-buffer.
        // `max(1)` keeps the threshold valid even for pathological/invalid formats.
        bytes_per_second.saturating_mul(AUDIO_FLUSH_TARGET_MS).div_ceil(1000).max(1)
    }

    /// Connect to Gemini Live API using the specified backend.
    ///
    /// On AI Studio a bare model id such as `gemini-3.1-flash-live-preview` is sent as
    /// `models/gemini-3.1-flash-live-preview`, the resource name the setup requires.
    pub async fn connect(
        backend: GeminiLiveBackend,
        model: &str,
        config: RealtimeConfig,
    ) -> Result<Self> {
        Self::connect_with_dialect(backend, model, config, Default::default()).await
    }

    /// Connect, declaring which schema dialect the caller reduced its tool
    /// schemas to.
    ///
    /// Use this when tool schemas were produced by
    /// [`GeminiSchemaAdapter::json_schema()`](adk_gemini::GeminiSchemaAdapter::json_schema):
    /// their constraints survive only if they are posted under
    /// `parametersJsonSchema`, and this is what selects that field.
    /// [`connect`](Self::connect) keeps the legacy `parameters` field, so
    /// existing callers are unaffected.
    pub async fn connect_with_dialect(
        backend: GeminiLiveBackend,
        model: &str,
        config: RealtimeConfig,
        schema_dialect: adk_gemini::GeminiSchemaDialect,
    ) -> Result<Self> {
        adk_core::ensure_crypto_provider();
        let model = live_model_name(&backend, model);
        let ws_stream = match &backend {
            GeminiLiveBackend::Studio { api_key } => {
                let url = format!(
                    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1alpha.GenerativeService.BidiGenerateContent?key={}",
                    api_key
                );
                let request = url.into_client_request().map_err(|e| {
                    RealtimeError::connection(format!("Failed to create request: {}", e))
                })?;
                let (ws, response) = connect_async(request).await.map_err(|e| {
                    RealtimeError::connection(format!("WebSocket connect error: {}", e))
                })?;
                tracing::info!(status = ?response.status(), "Gemini WebSocket handshake successful");
                ws
            }
            #[cfg(feature = "vertex-live")]
            GeminiLiveBackend::Vertex { credentials, region, project_id } => {
                let url = build_vertex_live_url(region, project_id)?;

                // Obtain OAuth2 bearer token from ADC credentials
                let header_map =
                    match credentials.headers(Default::default()).await.map_err(|e| {
                        RealtimeError::AuthError(format!(
                            "Failed to obtain OAuth2 token from ADC credentials: {e}"
                        ))
                    })? {
                        google_cloud_auth::credentials::CacheableResource::New { data, .. } => data,
                        google_cloud_auth::credentials::CacheableResource::NotModified => {
                            return Err(RealtimeError::AuthError(
                            "ADC credentials returned NotModified with no cached token available"
                                .to_string(),
                        ));
                        }
                    };

                // Extract the Authorization header value
                let auth_value = header_map
                    .get("authorization")
                    .ok_or_else(|| {
                        RealtimeError::AuthError(
                            "ADC credentials did not produce an Authorization header".to_string(),
                        )
                    })?
                    .to_str()
                    .map_err(|e| {
                        RealtimeError::AuthError(format!(
                            "Authorization header contains non-ASCII characters: {e}"
                        ))
                    })?
                    .to_string();

                // Build a WebSocket request with the Authorization header
                let mut request = url.into_client_request().map_err(|e| {
                    RealtimeError::connection(format!("Failed to create request: {e}"))
                })?;
                request.headers_mut().insert(
                    "Authorization",
                    auth_value.parse().map_err(
                        |e: tokio_tungstenite::tungstenite::http::header::InvalidHeaderValue| {
                            RealtimeError::AuthError(format!(
                                "Failed to parse Authorization header value: {e}"
                            ))
                        },
                    )?,
                );

                let (ws, _) = connect_async(request).await.map_err(|e| {
                    RealtimeError::connection(format!(
                        "Vertex AI Live WebSocket connect error: {e}"
                    ))
                })?;
                ws
            }
        };

        let (mut sink, source) = ws_stream.split();
        let connected = Arc::new(AtomicBool::new(true));
        let (outbound_tx, mut outbound_rx) = mpsc::channel(WRITER_CHANNEL_CAPACITY);
        let writer_connected = Arc::clone(&connected);
        let writer_task = tokio::spawn(async move {
            while let Some(message) = outbound_rx.recv().await {
                // Close frames are terminal for the writer lifecycle: send once then stop.
                let should_close = matches!(message, Message::Close(_));
                if let Err(error) = sink.send(message).await {
                    writer_connected.store(false, Ordering::SeqCst);
                    tracing::warn!(error = %error, "gemini websocket writer send failed");
                    break;
                }
                if should_close {
                    break;
                }
            }
            // Mark disconnected on *any* writer exit path (error, close, channel shutdown).
            writer_connected.store(false, Ordering::SeqCst);
        });

        let session_id = uuid::Uuid::new_v4().to_string();
        let activity_detection = ActivityDetection::from_config(&config);

        let session = Self {
            session_id,
            connected,
            outbound_tx,
            writer_task: Arc::new(Mutex::new(Some(writer_task))),
            receiver: Arc::new(Mutex::new(source)),
            audio_buffer: Arc::new(ParkingMutex::new(AudioBuffer::default())),
            last_disconnect: Arc::new(ParkingMutex::new(None)),
            event_queue: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            activity_detection,
            activity_open: Arc::new(AtomicBool::new(false)),
            schema_dialect,
            last_usage: Arc::new(ParkingMutex::new(None)),
            speech_active: Arc::new(AtomicBool::new(false)),
        };

        session.send_setup(&model, config).await?;
        Ok(session)
    }

    /// Who owns turn detection on this session.
    pub fn activity_detection(&self) -> ActivityDetection {
        self.activity_detection
    }

    /// Permission to send `activityStart` / `activityEnd`, or `None` if the
    /// server is doing its own activity detection and would reject them.
    ///
    /// See [`ActivitySignaller`].
    pub fn activity_signaller(&self) -> Option<ActivitySignaller<'_>> {
        match self.activity_detection {
            ActivityDetection::Manual => Some(ActivitySignaller { session: self }),
            ActivityDetection::Automatic => None,
        }
    }

    /// Emit one activity frame, if it is a real state transition.
    ///
    /// The mode check is redundant for callers coming through
    /// [`ActivitySignaller`], which cannot exist in automatic mode. It is here
    /// because the alternative to a loud error on the in-crate paths — such as
    /// [`interrupt`](RealtimeSession::interrupt) — is a frame the server
    /// rejects, arriving as an unexplained protocol error later in the stream.
    async fn send_activity(&self, signal: ActivitySignal) -> Result<ActivitySignalOutcome> {
        if self.activity_detection != ActivityDetection::Manual {
            return Err(RealtimeError::config(format!(
                "cannot send {signal:?} activity signal: Gemini Live accepts activityStart/activityEnd \
                 only while automatic activity detection is disabled. Connect with \
                 `RealtimeConfig::without_vad()` to take ownership of turn detection."
            )));
        }

        // Claim the transition before sending, so two tasks reporting the same
        // barge-in produce one frame rather than racing to write two.
        let target = signal.target_state();
        if self
            .activity_open
            .compare_exchange(!target, target, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            tracing::debug!(
                session_id = %self.session_id,
                signal = ?signal,
                "activity signal suppressed: session is already in that state"
            );
            return Ok(ActivitySignalOutcome::Redundant);
        }

        let msg = GeminiClientMessage {
            realtime_input: Some(signal.into_realtime_input()),
            ..Default::default()
        };

        match self.send_raw(&msg).await {
            Ok(()) => Ok(ActivitySignalOutcome::Sent),
            Err(e) => {
                // The frame never reached the connection, so the session did
                // not make the transition. Leaving the flag claimed would
                // silently drop the caller's next, genuine signal.
                self.activity_open.store(!target, Ordering::SeqCst);
                Err(e)
            }
        }
    }

    /// Flush any buffered audio to the server.
    async fn flush_audio(&self) -> Result<()> {
        let buffered = self.audio_buffer.lock().take();
        if let Some((data, sample_rate)) = buffered {
            self.send_pcm(&data, sample_rate).await?;
        }
        Ok(())
    }

    /// Sends PCM16 audio, declaring its rate: Gemini Live resamples from the declared rate.
    async fn send_pcm(&self, audio: &[u8], sample_rate: u32) -> Result<()> {
        let data = base64::engine::general_purpose::STANDARD.encode(audio);
        self.send_raw(&audio_message(data, sample_rate)).await
    }

    /// Send initial setup message.
    async fn send_setup(&self, model: &str, config: RealtimeConfig) -> Result<()> {
        let setup = Self::build_setup_message(model, config, self.schema_dialect);

        if self.activity_detection == ActivityDetection::Manual {
            // Loud, because this is the configuration in which the server does
            // nothing on its own: a caller that disables automatic detection
            // and never signals gets a session that never takes a turn, and
            // the symptom (a model that simply does not answer) points nowhere
            // near the cause.
            tracing::warn!(
                session_id = %self.session_id,
                "Gemini server-side activity detection disabled; this session will not detect \
                 turns until the client sends activityStart/activityEnd via `activity_signaller()`"
            );
        }

        tracing::info!(model_id = %model, "Sending Gemini Live setup");
        self.send_raw(&setup).await
    }

    /// Build the `setup` frame for a config.
    ///
    /// Split out from [`send_setup`](Self::send_setup) so the serialized shape
    /// can be asserted without a socket — the setup frame is the only place a
    /// session states who owns turn detection, and getting it wrong is not
    /// visible until a live call misbehaves.
    fn build_setup_message(
        model: &str,
        config: RealtimeConfig,
        dialect: adk_gemini::GeminiSchemaDialect,
    ) -> GeminiClientMessage {
        let realtime_input_config = ActivityDetection::from_config(&config).realtime_input_config();

        let mut generation_config = json!({
            "responseModalities": config.modalities.unwrap_or_else(|| vec!["AUDIO".to_string()]),
        });

        if let Some(voice) = &config.voice {
            generation_config["speechConfig"] = json!({
                "voiceConfig": {
                    "prebuiltVoiceConfig": {
                        "voiceName": voice
                    }
                }
            });
        }

        // Spoken language (`RealtimeConfig::with_language`). Without it the model detects the
        // language per turn, and short or accented utterances are transcribed in the wrong one.
        if let Some(code) = config
            .extra
            .as_ref()
            .and_then(|ext| ext.get("language_code"))
            .and_then(|val| val.as_str())
            .filter(|code| !code.is_empty())
        {
            generation_config["speechConfig"]["languageCode"] = json!(code);
        }

        if let Some(temp) = config.temperature {
            generation_config["temperature"] = json!(temp);
        }

        // Emotion-aware ("affective") dialog — a generationConfig field, honored
        // by native-audio models on the v1alpha endpoint.
        if config.affective_dialog == Some(true) {
            generation_config["enableAffectiveDialog"] = json!(true);
        }

        // Per Google's Live model comparison: Gemini 3.8 Live closes the socket with 1007 on a
        // thinking level and runs a call without a `behavior` non-blocking. Its
        // extended-thinking sibling refuses blocking calls, and although Google's guide lists
        // its level as configuration, the server closes a setup without one with 1007
        // ("Thinking level must be specified for this model."). `gemini-live-1` without a
        // level answers a result only to a `BLOCKING` call, and with a level closes the socket
        // with 1007 on one ("BLOCKING function calls are not supported for this model."),
        // as recorded on 2026-12-20. Other models keep their defaults. A Vertex AI resource
        // name ends in the same model id as `models/{id}`.
        let set_level = config.extra.as_ref().and_then(|ext| ext.get("thinking_level")).cloned();
        let (accepts_thinking_level, default_thinking_level, default_tool_behavior) =
            match model.rsplit('/').next().unwrap_or(model) {
                GEMINI_38_LIVE => (false, None, Some(ToolBehavior::Blocking)),
                GEMINI_38_LIVE_EXTENDED_THINKING => {
                    (true, Some(adk_core::Effort::Medium.as_str()), Some(ToolBehavior::NonBlocking))
                }
                GEMINI_LIVE_1 if set_level.is_some() => {
                    (true, None, Some(ToolBehavior::NonBlocking))
                }
                GEMINI_LIVE_1 => (true, None, Some(ToolBehavior::Blocking)),
                _ => (true, None, None),
            };
        let thinking_level = match (set_level, default_thinking_level) {
            (Some(level), _) => Some(level),
            (None, Some(level)) => {
                tracing::debug!(
                    model_id = %model,
                    thinking_level = level,
                    "model requires a thinking level and none is set, so the default is sent"
                );
                Some(json!(level))
            }
            (None, None) => None,
        };
        if let Some(thinking_level) = thinking_level {
            if accepts_thinking_level {
                generation_config["thinkingConfig"] = json!({ "thinkingLevel": thinking_level });
            } else {
                tracing::warn!(
                    model_id = %model,
                    "model refuses a thinking level, so thinking_level is not sent"
                );
            }
        }

        let system_instruction = config.instruction.map(|text| GeminiContent {
            parts: vec![GeminiPart { text: Some(text), inline_data: None }],
        });

        let tools = convert_tools(config.tools, dialect, default_tool_behavior);

        let context_window_compression =
            GeminiContextWindowCompression::from_extra(config.extra.as_ref());

        // Functionally extract the token if it exists in the prior state map
        let handle = config
            .extra
            .as_ref()
            .and_then(|ext| ext.get("resumeToken"))
            .and_then(|val| val.as_str())
            .map(|s| s.to_string());

        let session_resumption = Some(SessionResumptionConfig { handle });

        // When transcription is requested, enable both input (user speech) and
        // output (model speech) transcription so consumers get clean text for
        // native-audio turns. An empty object turns the feature on.
        let transcription = config.input_audio_transcription.as_ref().map(|_| json!({}));

        GeminiClientMessage {
            setup: Some(GeminiSetup {
                model: model.to_string(),
                system_instruction,
                generation_config: Some(generation_config),
                tools,
                cached_content: config.cached_content,
                session_resumption,
                input_audio_transcription: transcription.clone(),
                output_audio_transcription: transcription,
                realtime_input_config,
                context_window_compression,
            }),
            ..Default::default()
        }
    }

    /// Send a raw message.
    async fn send_raw<T: Serialize>(&self, value: &T) -> Result<()> {
        let msg = serde_json::to_string(value)
            .map_err(|e| RealtimeError::protocol(format!("JSON serialize error: {}", e)))?;

        self.outbound_tx
            .send(Message::Text(msg.into()))
            .await
            .map_err(|e| RealtimeError::connection(format!("Send queue error: {e}")))?;

        Ok(())
    }

    /// Receive and parse the next message.
    async fn receive_raw(&self) -> Option<Result<ServerEvent>> {
        // First check if there's anything in the queue
        {
            let mut queue = self.event_queue.lock().await;
            if let Some(event) = queue.pop_front() {
                return Some(Ok(event));
            }
        }

        let mut receiver = self.receiver.lock().await;

        match receiver.next().await {
            Some(Ok(Message::Text(text))) => match self.translate_gemini_event(&text) {
                Ok(events) => {
                    let mut queue = self.event_queue.lock().await;
                    let mut iter = events.into_iter();
                    let first = iter.next();
                    for event in iter {
                        queue.push_back(event);
                    }
                    first.map(Ok)
                }
                Err(e) => Some(Err(e)),
            },
            Some(Ok(Message::Binary(bytes))) => match String::from_utf8(bytes.to_vec()) {
                Ok(text) => match self.translate_gemini_event(&text) {
                    Ok(events) => {
                        let mut queue = self.event_queue.lock().await;
                        let mut iter = events.into_iter();
                        let first = iter.next();
                        for event in iter {
                            queue.push_back(event);
                        }
                        first.map(Ok)
                    }
                    Err(e) => Some(Err(e)),
                },
                Err(e) => Some(Err(RealtimeError::protocol(format!(
                    "Invalid UTF-8 in binary message: {}",
                    e
                )))),
            },
            Some(Ok(Message::Close(close_frame))) => {
                // Structured, because a server-initiated close and a dead
                // transport both surface downstream as the same `None` and get
                // the same terminal reason. The code and reason are the only
                // thing distinguishing "the provider aborted an idle session"
                // from "the network dropped", and `{:?}` on the whole frame
                // buries both inside a Debug string nothing can filter on.
                tracing::error!(
                    close_code =
                        close_frame.as_ref().map(|frame| u16::from(frame.code)).unwrap_or_default(),
                    close_reason =
                        close_frame.as_ref().map(|frame| frame.reason.as_ref()).unwrap_or(""),
                    "WebSocket closed by server"
                );
                *self.last_disconnect.lock() = Some(crate::session::DisconnectReason {
                    code: close_frame.as_ref().map(|frame| u16::from(frame.code)),
                    reason: close_frame
                        .as_ref()
                        .map(|frame| frame.reason.to_string())
                        .unwrap_or_default(),
                });
                self.connected.store(false, Ordering::SeqCst);
                None
            }
            Some(Ok(msg)) => {
                tracing::warn!("Received unhandled tungstenite message: {:?}", msg);
                Some(Ok(ServerEvent::Unknown))
            }
            Some(Err(e)) => {
                self.connected.store(false, Ordering::SeqCst);
                Some(Err(RealtimeError::connection(format!("Receive error: {}", e))))
            }
            None => {
                self.connected.store(false, Ordering::SeqCst);
                None
            }
        }
    }

    /// Translate Gemini-specific events to unified format.
    fn translate_gemini_event(&self, raw: &str) -> Result<Vec<ServerEvent>> {
        tracing::debug!(%raw, "Translating Gemini event");
        let value: Value = serde_json::from_str(raw)
            .map_err(|e| RealtimeError::protocol(format!("Parse error: {}, raw: {}", e, raw)))?;

        // `voiceActivity` is outside the message's union, so it arrives beside the
        // `serverContent.speechState` that carries nothing else.
        let Some(activity) = voice_activity_event(&value) else {
            return self.translate_gemini_message(value);
        };
        self.speech_active
            .store(matches!(activity, ServerEvent::SpeechStarted { .. }), Ordering::SeqCst);
        let rest = self.translate_gemini_message(value)?;
        Ok(std::iter::once(activity)
            .chain(rest.into_iter().filter(|event| !matches!(event, ServerEvent::Unknown)))
            .collect())
    }

    /// Translate one parsed Gemini server message, apart from its `voiceActivity`.
    fn translate_gemini_message(&self, value: Value) -> Result<Vec<ServerEvent>> {
        // Check for setup completion
        if let Some(_setup_complete) = value.get("setupComplete") {
            return Ok(vec![ServerEvent::SessionCreated {
                event_id: uuid::Uuid::new_v4().to_string(),
                session: value.clone(),
            }]);
        }

        // Check for server content (audio/text)
        if let Some(content) = value.get("serverContent") {
            let mut events = Vec::new();

            // The user's speech cut the model's reply off: the barge-in signal OpenAI sends as
            // `speech_started`. Speech whose onset `voiceActivity` already reported is reported
            // once; without one there is no offset, so `audio_start_ms` is 0.
            if content.get("interrupted").and_then(Value::as_bool) == Some(true)
                && !self.speech_active.load(Ordering::SeqCst)
            {
                events.push(ServerEvent::SpeechStarted {
                    event_id: uuid::Uuid::new_v4().to_string(),
                    audio_start_ms: 0,
                });
            }

            if let Some(parts) = content.get("modelTurn").and_then(|t| t.get("parts"))
                && let Some(parts_arr) = parts.as_array()
            {
                for part in parts_arr {
                    // Audio output — decode base64 to raw bytes
                    if let Some(inline_data) = part.get("inlineData")
                        && let Some(data) = inline_data.get("data").and_then(|d| d.as_str())
                    {
                        let decoded = base64::engine::general_purpose::STANDARD
                            .decode(data)
                            .unwrap_or_default();
                        events.push(ServerEvent::AudioDelta {
                            event_id: uuid::Uuid::new_v4().to_string(),
                            response_id: String::new(),
                            item_id: String::new(),
                            output_index: 0,
                            content_index: 0,
                            delta: decoded,
                        });
                    }
                    // Text output
                    if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                        events.push(ServerEvent::TextDelta {
                            event_id: uuid::Uuid::new_v4().to_string(),
                            response_id: String::new(),
                            item_id: String::new(),
                            output_index: 0,
                            content_index: 0,
                            delta: text.to_string(),
                        });
                    }
                }
            }

            // Output transcription: the model's spoken words as text (enabled via
            // outputAudioTranscription). Surfaced as a transcript delta so it
            // reads the same as OpenAI's audio transcript.
            if let Some(text) = content
                .get("outputTranscription")
                .and_then(|o| o.get("text"))
                .and_then(|t| t.as_str())
                && !text.is_empty()
            {
                events.push(ServerEvent::TranscriptDelta {
                    event_id: uuid::Uuid::new_v4().to_string(),
                    response_id: String::new(),
                    item_id: String::new(),
                    output_index: 0,
                    content_index: 0,
                    delta: text.to_string(),
                });
            }

            // Input transcription: the user's speech as text (streamed in chunks).
            if let Some(text) = content
                .get("inputTranscription")
                .and_then(|o| o.get("text"))
                .and_then(|t| t.as_str())
                && !text.is_empty()
            {
                events.push(ServerEvent::InputTranscriptDelta {
                    item_id: String::new(),
                    content_index: 0,
                    delta: text.to_string(),
                });
            }

            if let Some(turn_complete) = content.get("turnComplete")
                && turn_complete.as_bool().unwrap_or(false)
            {
                // The usage report may ride on this message or on one of its own just
                // before it; either way it belongs to the response that closes here.
                let mut response = value.clone();
                if response.get("usageMetadata").is_none()
                    && let Some(usage) = self.last_usage.lock().take()
                {
                    response["usageMetadata"] = usage;
                }
                events.push(ServerEvent::ResponseDone {
                    event_id: uuid::Uuid::new_v4().to_string(),
                    response,
                });
            } else if let Some(usage) = value.get("usageMetadata") {
                *self.last_usage.lock() = Some(usage.clone());
            }

            if !events.is_empty() {
                return Ok(events);
            }
        }

        // A usage report on a message of its own belongs to the response that closes next.
        if let Some(usage) = value.get("usageMetadata")
            && value.get("serverContent").is_none()
            && value.get("toolCall").is_none()
        {
            *self.last_usage.lock() = Some(usage.clone());
        }

        // The server sends the handle as `newHandle`, empty while `resumable` is false (during a
        // tool call or generation); `resumptionToken` is read when `newHandle` is absent.
        // Reference: https://ai.google.dev/gemini-api/docs/live-api/session-management
        if let Some(resumption_update) = value.get("sessionResumptionUpdate")
            && resumption_update.get("resumable").and_then(Value::as_bool) != Some(false)
            && let Some(token) = resumption_update
                .get("newHandle")
                .or_else(|| resumption_update.get("resumptionToken"))
                .and_then(Value::as_str)
                .filter(|token| !token.is_empty())
        {
            tracing::debug!("received a Gemini Live session resumption handle");
            return Ok(vec![ServerEvent::SessionUpdated {
                event_id: uuid::Uuid::new_v4().to_string(),
                session: json!({ "resumeToken": token }),
            }]);
        }

        // `goAway` announces the connection's end (`timeLeft`), so a supervisor can rotate
        // to a resumed connection before it.
        if let Some(go_away) = value.get("goAway") {
            tracing::debug!("received a Gemini Live goAway");
            return Ok(vec![ServerEvent::SessionUpdated {
                event_id: uuid::Uuid::new_v4().to_string(),
                session: json!({ "goAway": go_away }),
            }]);
        }

        // Check for tool calls
        if let Some(tool_call) = value.get("toolCall")
            && let Some(calls) = tool_call.get("functionCalls").and_then(|c| c.as_array())
            && !calls.is_empty()
        {
            // Gemini batches parallel function calls in one frame; emit one
            // event per call — dropping any leaves the model waiting forever
            // for the missing function response.
            return Ok(calls
                .iter()
                .enumerate()
                .map(|(idx, call)| {
                    let name = call.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    let id = call.get("id").and_then(|i| i.as_str()).unwrap_or("");
                    let args = call.get("args").cloned().unwrap_or(json!({}));
                    ServerEvent::FunctionCallDone {
                        event_id: uuid::Uuid::new_v4().to_string(),
                        response_id: String::new(),
                        item_id: String::new(),
                        output_index: idx as u32,
                        call_id: id.to_string(),
                        name: name.to_string(),
                        arguments: serde_json::to_string(&args).unwrap_or_default(),
                    }
                })
                .collect());
        }

        Ok(vec![ServerEvent::Unknown])
    }
}

#[async_trait]
impl RealtimeSession for GeminiRealtimeSession {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn disconnect_reason(&self) -> Option<crate::session::DisconnectReason> {
        self.last_disconnect.lock().clone()
    }

    async fn send_audio(&self, audio: &AudioChunk) -> Result<()> {
        let AudioFormat { sample_rate, channels, encoding, .. } = audio.format;
        if encoding != AudioEncoding::Pcm16 || channels != 1 {
            return Err(RealtimeError::audio(format!(
                "Gemini Live takes mono PCM16 input, not {encoding} with {channels} channel(s); \
                 transcode before sending"
            )));
        }
        // Format-aware threshold (sample rate/channels/bit depth), avoids hardcoded 16k assumptions.
        let flush_threshold_bytes = Self::flush_threshold_bytes(&audio.format);

        // Smart Audio Buffering: buffer small chunks to avoid overhead
        let (other_rate, full) = {
            let mut buffer = self.audio_buffer.lock();
            // A frame has one rate, so a tail at another rate goes out on its own.
            let other_rate = if buffer.sample_rate == sample_rate { None } else { buffer.take() };
            buffer.sample_rate = sample_rate;
            buffer.data.put_slice(&audio.data);
            let full =
                if buffer.data.len() >= flush_threshold_bytes { buffer.take() } else { None };
            (other_rate, full)
        };

        for (data, sample_rate) in other_rate.into_iter().chain(full) {
            self.send_pcm(&data, sample_rate).await?;
        }
        Ok(())
    }

    /// Sends PCM16 at 16 kHz, Gemini Live's native input rate: the string carries no format.
    /// [`send_audio`](Self::send_audio) takes any rate.
    async fn send_audio_base64(&self, audio_base64: &str) -> Result<()> {
        self.send_raw(&audio_message(audio_base64.to_string(), 16_000)).await
    }

    async fn send_video_frame(&self, mime_type: &str, data_base64: &str) -> Result<()> {
        self.send_raw(&video_frame_message(mime_type, data_base64)).await
    }

    async fn send_text(&self, text: &str) -> Result<()> {
        // Use client_content with turns (correct Gemini Live API format)
        let msg = GeminiClientMessage {
            client_content: Some(GeminiClientContent {
                turns: vec![GeminiTurn {
                    role: "user".to_string(),
                    parts: vec![GeminiPart { text: Some(text.to_string()), inline_data: None }],
                }],
                turn_complete: true,
            }),
            ..Default::default()
        };
        self.send_raw(&msg).await
    }

    async fn send_tool_response(&self, response: ToolResponse) -> Result<()> {
        let output = match &response.output {
            Value::String(s) => json!({ "result": s }),
            other => other.clone(),
        };

        let msg = GeminiClientMessage {
            tool_response: Some(GeminiToolResponse {
                function_responses: vec![GeminiFunctionResponse {
                    id: response.call_id,
                    response: output,
                }],
            }),
            ..Default::default()
        };
        self.send_raw(&msg).await
    }

    async fn commit_audio(&self) -> Result<()> {
        self.flush_audio().await?;
        // Under automatic detection the server caches the tail of the stream and closes the
        // turn only once more audio or `audioStreamEnd` arrives; a client that has stopped
        // sending would otherwise leave the user's turn open indefinitely.
        if self.activity_detection == ActivityDetection::Automatic {
            let msg = GeminiClientMessage {
                realtime_input: Some(GeminiRealtimeInput {
                    audio_stream_end: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            };
            self.send_raw(&msg).await?;
        }
        Ok(())
    }

    async fn clear_audio(&self) -> Result<()> {
        self.audio_buffer.lock().data.clear();
        Ok(())
    }

    async fn create_response(&self) -> Result<()> {
        Ok(()) // Gemini auto-generates responses
    }

    async fn interrupt(&self) -> Result<()> {
        // Either way, drop audio we buffered but never framed: it belongs to
        // the turn being abandoned.
        self.clear_audio().await?;

        match self.activity_detection {
            ActivityDetection::Manual => {
                // With automatic detection disabled the server has no way to
                // learn the user has taken the turn, so `activityStart` is the
                // only thing that can carry a barge-in. Google documents it as
                // interrupting the model's response under the default
                // `activityHandling`; what is asserted here is that the frame
                // was sent, not what the server did with it.
                let outcome = self.send_activity(ActivitySignal::Start).await?;
                tracing::debug!(
                    session_id = %self.session_id,
                    ?outcome,
                    "interrupt sent activityStart"
                );
                Ok(())
            }
            ActivityDetection::Automatic => {
                // Deliberately not an error: this is the default configuration
                // and an interruption really is performed here, by the
                // server's own VAD on speech onset. What this call cannot do
                // is *initiate* one — Gemini Live has no client-side response
                // cancel, and `activityStart` is rejected while server-side
                // detection is enabled. So nothing goes to the server, and the
                // log says so rather than the return value implying otherwise.
                tracing::debug!(
                    session_id = %self.session_id,
                    "interrupt sent nothing to the server: Gemini's server-side activity detection \
                     owns barge-in in this configuration, and client activity frames are only legal \
                     with it disabled. Only unsent local audio was discarded."
                );
                Ok(())
            }
        }
    }

    async fn send_event(&self, event: ClientEvent) -> Result<()> {
        match event {
            // Intercept standard messages from the orchestrator
            ClientEvent::Message { role, parts } => {
                let msg = translate_client_message(&role, parts);
                tracing::info!(role = ?role, "Injecting mid-flight context via native adk-rust types");
                self.send_raw(&msg).await
            }

            // Explicitly handle all other unified ClientEvent variants.
            // Returning Ok(()) silently for unsupported features is an anti-pattern.
            // We log a clear warning that Gemini does not natively support this specific control event.
            ClientEvent::AudioDelta { .. } => {
                tracing::warn!(
                    "AudioDelta is explicitly handled via `send_audio`, not `send_event`. Dropping event."
                );
                Ok(())
            }
            ClientEvent::InputAudioBufferCommit => {
                tracing::warn!(
                    "Gemini Live API does not support manual audio buffer commits. Dropping event."
                );
                Ok(())
            }
            ClientEvent::InputAudioBufferClear => {
                tracing::warn!(
                    "Gemini Live API does not support manual audio buffer clears via wire events. Dropping event."
                );
                Ok(())
            }
            ClientEvent::ConversationItemTruncate { .. } | ClientEvent::OutputAudioBufferClear => {
                tracing::warn!(
                    "Gemini Live has no truncate or output clear event: it keeps what it had sent before an interruption. Dropping event."
                );
                Ok(())
            }
            ClientEvent::ConversationItemCreate { .. } => {
                tracing::warn!(
                    "Raw ConversationItemCreate is an OpenAI construct. Use ClientEvent::Message instead for Gemini. Dropping event."
                );
                Ok(())
            }
            ClientEvent::ResponseCreate { .. } => {
                tracing::warn!(
                    "Gemini Live API automatically generates responses based on VAD/turns. Manual ResponseCreate is unsupported. Dropping event."
                );
                Ok(())
            }
            ClientEvent::ResponseCancel => match self.activity_detection {
                // Actionable here: with server-side detection off, `activityStart`
                // is the cancel, so honour the event instead of dropping it.
                ActivityDetection::Manual => self.interrupt().await,
                ActivityDetection::Automatic => {
                    tracing::warn!(
                        "Gemini Live API has no client-side response cancel while server-side \
                         activity detection is enabled; it interrupts on its own VAD. Connect with \
                         `RealtimeConfig::without_vad()` to drive interruption from the client. \
                         Dropping event."
                    );
                    Ok(())
                }
            },
            ClientEvent::SessionUpdate { .. } => {
                tracing::warn!(
                    "Raw SessionUpdate is an OpenAI construct. Use RealtimeRunner's `update_session` for provider-agnostic Context Mutation. Dropping event."
                );
                Ok(())
            }
            ClientEvent::UpdateSession { .. } => {
                tracing::error!(
                    "Internal UpdateSession intent leaked to the Gemini transport socket. This should have been intercepted by the RealtimeRunner."
                );
                Err(RealtimeError::ProviderError("Internal intent leaked to transport".to_string()))
            }
        }
    }

    async fn next_event(&self) -> Option<Result<ServerEvent>> {
        self.receive_raw().await
    }

    fn events(&self) -> Pin<Box<dyn Stream<Item = Result<ServerEvent>> + Send + '_>> {
        Box::pin(async_stream::stream! {
            while self.is_connected() {
                match self.receive_raw().await {
                    Some(Ok(event)) => yield Ok(event),
                    Some(Err(e)) => yield Err(e),
                    None => break,
                }
            }
        })
    }

    async fn close(&self) -> Result<()> {
        self.connected.store(false, Ordering::SeqCst);
        // Route close through the same channel as normal writes so ordering is preserved.
        let _ = self.outbound_tx.send(Message::Close(None)).await;

        let mut writer_task = self.writer_task.lock().await;
        if let Some(handle) = writer_task.take() {
            // Ensure deterministic teardown: don't return until the writer released the sink.
            let _ = handle.await;
        }
        Ok(())
    }

    async fn mutate_context(
        &self,
        config: crate::config::RealtimeConfig,
    ) -> Result<ContextMutationOutcome> {
        tracing::info!(
            "Gemini API does not support native mid-flight context swaps; signalling resumption needed."
        );
        Ok(ContextMutationOutcome::RequiresResumption(Box::new(config)))
    }
}

impl std::fmt::Debug for GeminiRealtimeSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiRealtimeSession")
            .field("session_id", &self.session_id)
            .field("connected", &self.connected.load(Ordering::SeqCst))
            .finish()
    }
}

/// Construct the Vertex AI Live WebSocket URL from region and project ID.
///
/// Returns `RealtimeError::ConfigError` if region or project_id is empty.
#[cfg(feature = "vertex-live")]
pub fn build_vertex_live_url(region: &str, project_id: &str) -> Result<String> {
    if region.is_empty() {
        return Err(RealtimeError::config("Vertex AI Live requires a non-empty region"));
    }
    if project_id.is_empty() {
        return Err(RealtimeError::config("Vertex AI Live requires a non-empty project_id"));
    }
    Ok(format!(
        "wss://{region}-aiplatform.googleapis.com/ws/\
         google.cloud.aiplatform.v1beta1.LlmBidiService/BidiGenerateContent\
         ?project_id={project_id}",
    ))
}

/// The Live model that reasons on its own and refuses a thinking level.
const GEMINI_38_LIVE: &str = "gemini-3.8-live";

/// The Live model with configurable reasoning, which requires a thinking level and accepts
/// only non-blocking tools.
const GEMINI_38_LIVE_EXTENDED_THINKING: &str = "gemini-3.8-live-extended-thinking";

/// The GA Live model: blocking tools without a thinking level, only non-blocking ones with one.
const GEMINI_LIVE_1: &str = "gemini-live-1";

/// The `setup.model` resource name for `model` on `backend`.
///
/// AI Studio accepts only `models/{model}` and closes the socket with 1007 ("unexpected model
/// name format") on a bare id, so a bare id gains the prefix there. A name with a collection
/// (`models/…`, `tunedModels/…`) and every Vertex AI name pass unchanged.
pub(crate) fn live_model_name(backend: &GeminiLiveBackend, model: &str) -> String {
    match backend {
        GeminiLiveBackend::Studio { .. } if !model.contains('/') => format!("models/{model}"),
        _ => model.to_string(),
    }
}

/// The speech event a server message's `voiceActivity` reports, if it reports one.
///
/// The server's activity detection sends `voiceActivity {type, audioOffset}` at the user's
/// speech onset (`ACTIVITY_START`) and end (`ACTIVITY_END`), whether or not the model is
/// speaking, so it maps to [`ServerEvent::SpeechStarted`] / [`ServerEvent::SpeechStopped`]
/// as OpenAI's `input_audio_buffer.speech_started` / `speech_stopped` do. `audioOffset`, a
/// protobuf duration such as `"7.280s"`, is measured from the start of the audio stream.
fn voice_activity_event(value: &Value) -> Option<ServerEvent> {
    let activity = value.get("voiceActivity")?;
    let offset_ms = activity
        .get("audioOffset")
        .and_then(Value::as_str)
        .and_then(|offset| offset.strip_suffix('s')?.parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map_or(0, |seconds| (seconds * 1000.0).round() as u64);
    let event_id = uuid::Uuid::new_v4().to_string();
    match activity.get("type").and_then(Value::as_str)? {
        "ACTIVITY_START" => {
            Some(ServerEvent::SpeechStarted { event_id, audio_start_ms: offset_ms })
        }
        "ACTIVITY_END" => Some(ServerEvent::SpeechStopped { event_id, audio_end_ms: offset_ms }),
        _ => None,
    }
}

/// The `realtimeInput` frame of base64 PCM16 audio at `sample_rate`.
fn audio_message(data: String, sample_rate: u32) -> GeminiClientMessage {
    GeminiClientMessage {
        realtime_input: Some(GeminiRealtimeInput {
            audio: Some(GeminiMediaChunk {
                mime_type: format!("audio/pcm;rate={sample_rate}"),
                data,
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// One camera or screen frame as `realtimeInput.video`.
fn video_frame_message(mime_type: &str, data_base64: &str) -> GeminiClientMessage {
    GeminiClientMessage {
        realtime_input: Some(GeminiRealtimeInput {
            video: Some(GeminiMediaChunk {
                mime_type: mime_type.to_string(),
                data: data_base64.to_string(),
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Pure translation function for converting a standard `adk_core` message into
/// Gemini Live API's native `clientContent` payload.
pub(crate) fn translate_client_message(
    role: &str,
    parts: Vec<adk_core::types::Part>,
) -> GeminiClientMessage {
    // 1. Translate the polymorphic `adk_core::types::Part` elements into strictly-typed `GeminiPart` structures.
    let mut gemini_parts: Vec<GeminiPart> = Vec::new();
    for p in parts {
        match p {
            adk_core::types::Part::Text { text } => {
                gemini_parts.push(GeminiPart { text: Some(text), inline_data: None });
            }
            adk_core::types::Part::InlineData { mime_type, data, .. } => {
                // Gemini natively encodes binary artifacts (images/audio) via a base64 payload envelope.
                let encoded = base64::engine::general_purpose::STANDARD.encode(&data);
                gemini_parts.push(GeminiPart {
                    text: None,
                    inline_data: Some(GeminiInlineData { mime_type, data: encoded }),
                });
            }

            // 2. Gracefully skip semantic elements that Google's Live API `clientContent` turn does not support
            // using `tracing::warn!`, avoiding "silent data loss" or injecting empty string placeholders.
            adk_core::types::Part::FileData { file_uri, .. } => {
                tracing::warn!(
                    "Dropping unsupported FileData part in Gemini session: {}",
                    file_uri
                );
            }
            adk_core::types::Part::Thinking { .. } => {
                tracing::warn!("Dropping unsupported Thinking part in Gemini session");
            }
            adk_core::types::Part::FunctionCall { name, .. } => {
                tracing::warn!(
                    "Dropping unsupported FunctionCall part in Gemini session: {}",
                    name
                );
            }
            adk_core::types::Part::FunctionResponse { .. } => {
                tracing::warn!("Dropping unsupported FunctionResponse part in Gemini session");
            }
            adk_core::types::Part::ServerToolCall { .. } => {
                tracing::warn!("Dropping unsupported ServerToolCall part in Gemini session");
            }
            adk_core::types::Part::ServerToolResponse { .. } => {
                tracing::warn!("Dropping unsupported ServerToolResponse part in Gemini session");
            }
            adk_core::types::Part::EmbeddedResource { resource } => {
                tracing::warn!(
                    "Dropping unsupported EmbeddedResource part in Gemini session: {}",
                    resource.uri()
                );
            }
        }
    }

    // 3. Coerce the `Role`.
    // Gemini Live's bidirectional socket strongly rejects `system` or `developer` roles
    // inside mid-flight `clientContent` turns. To support Cognitive Handoffs, we intercept
    // the system instruction and safely masquerade it as a high-priority "user" turn.
    let (gemini_role, final_parts) = match role {
        "system" | "developer" => {
            let mut modified_parts = gemini_parts;
            let mut text_injected = false;

            // Iterate to find the first actual text element in the user's prompt (avoiding images/audio arrays)
            // to safely inject the system prefix.
            for part in modified_parts.iter_mut() {
                if let Some(ref mut text) = part.text {
                    *text = format!("[CRITICAL SYSTEM DIRECTIVE OVERRIDE]\n{}", text);
                    text_injected = true;
                    break;
                }
            }

            // If the orchestrator sent a `system` role containing exclusively non-text data (e.g., just an image),
            // construct a synthetic text part to carry the directive.
            if !text_injected {
                modified_parts.insert(
                    0,
                    GeminiPart {
                        text: Some("[CRITICAL SYSTEM DIRECTIVE OVERRIDE]".to_string()),
                        inline_data: None,
                    },
                );
            }

            ("user".to_string(), modified_parts)
        }
        "user" => ("user".to_string(), gemini_parts),
        "model" | "assistant" => ("model".to_string(), gemini_parts),
        _ => ("user".to_string(), gemini_parts), // Default fallback for custom orchestrator roles
    };

    // 4. Construct the native `GeminiClientContent` wire envelope.
    GeminiClientMessage {
        client_content: Some(GeminiClientContent {
            turns: vec![GeminiTurn { role: gemini_role, parts: final_parts }],
            turn_complete: true,
        }),
        ..Default::default()
    }
}

/// Convert ADK tool definitions to Gemini format.
///
/// `dialect` decides the field the schema is posted under. It is a parameter
/// rather than a constant because Gemini's two schema fields are mutually
/// exclusive and express different things: `parameters` takes an OpenAPI
/// subset, `parametersJsonSchema` takes standard JSON Schema. Hardcoding the
/// legacy field silently discards every constraint the subset cannot carry —
/// `additionalProperties`, `allOf`, `if`/`then`, the exclusive bounds — leaving
/// the model to guess at rules the caller still enforces.
///
/// A declaration states the tool's own `behavior`, else `default_behavior`, else none so
/// the model's default applies. Gemini 3.8 Live runs a call without one non-blocking, so
/// its turn ends before the result that a caller waiting on the tool loop expects.
fn convert_tools(
    tools: Option<Vec<ToolDefinition>>,
    dialect: adk_gemini::GeminiSchemaDialect,
    default_behavior: Option<ToolBehavior>,
) -> Option<Vec<Value>> {
    let field = dialect.parameters_field();
    tools.map(|tools| {
        vec![json!({
            "functionDeclarations": tools.iter().map(|t| {
                let mut decl = json!({ "name": t.name });
                if let Some(desc) = &t.description {
                    decl["description"] = json!(desc);
                }
                if let Some(params) = &t.parameters {
                    decl[field] = params.clone();
                }
                match t.behavior.or(default_behavior) {
                    Some(ToolBehavior::Blocking) => decl["behavior"] = json!("BLOCKING"),
                    Some(ToolBehavior::NonBlocking) => decl["behavior"] = json!("NON_BLOCKING"),
                    None => {}
                }
                decl
            }).collect::<Vec<_>>()
        })]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::types::Part;

    #[test]
    fn debug_output_redacts_the_studio_api_key() {
        let backend = GeminiLiveBackend::studio("AIza-secret-key-456");
        let rendered = format!("{backend:?}");
        assert!(!rendered.contains("AIza-secret-key-456"), "{rendered}");
        assert!(rendered.contains("[REDACTED]"), "{rendered}");

        let model =
            crate::gemini::GeminiRealtimeModel::new(backend, "gemini-3.1-flash-live-preview");
        let rendered = format!("{model:?}");
        assert!(!rendered.contains("AIza-secret-key-456"), "{rendered}");
    }

    #[test]
    fn test_gemini_translate_text_only() {
        let parts = vec![Part::Text { text: "Hello".to_string() }];
        let msg = translate_client_message("user", parts);

        let content = msg.client_content.unwrap();
        assert_eq!(content.turns.len(), 1);
        assert_eq!(content.turns[0].role, "user");

        let gemini_parts = &content.turns[0].parts;
        assert_eq!(gemini_parts.len(), 1);
        assert_eq!(gemini_parts[0].text.as_deref(), Some("Hello"));
        assert!(gemini_parts[0].inline_data.is_none());
    }

    #[test]
    fn test_gemini_translate_text_and_inline_data() {
        let parts = vec![
            Part::Text { text: "Look:".to_string() },
            Part::inline_data("image/png", vec![0x1, 0x2]),
        ];
        let msg = translate_client_message("user", parts);

        let content = msg.client_content.unwrap();
        let gemini_parts = &content.turns[0].parts;
        assert_eq!(gemini_parts.len(), 2);

        assert_eq!(gemini_parts[0].text.as_deref(), Some("Look:"));

        let inline = gemini_parts[1].inline_data.as_ref().unwrap();
        assert_eq!(inline.mime_type, "image/png");
        assert_eq!(inline.data, "AQI="); // base64 encoded [1,2]
    }

    #[test]
    fn test_gemini_system_override_text_first() {
        let parts = vec![Part::Text { text: "Be helpful".to_string() }];
        let msg = translate_client_message("system", parts);

        let content = msg.client_content.unwrap();
        assert_eq!(content.turns[0].role, "user"); // coerced

        let gemini_parts = &content.turns[0].parts;
        assert_eq!(gemini_parts.len(), 1);
        assert_eq!(
            gemini_parts[0].text.as_deref(),
            Some("[CRITICAL SYSTEM DIRECTIVE OVERRIDE]\nBe helpful")
        );
    }

    #[test]
    fn test_gemini_system_override_non_text_first() {
        let parts = vec![
            Part::inline_data("image/png", vec![0x1]),
            Part::Text { text: "Analyze this".to_string() },
        ];
        let msg = translate_client_message("system", parts);

        let content = msg.client_content.unwrap();
        let gemini_parts = &content.turns[0].parts;
        assert_eq!(gemini_parts.len(), 2);

        // Ensure the directive was applied to the FIRST text part, despite being index 1
        assert!(gemini_parts[0].inline_data.is_some());
        assert_eq!(
            gemini_parts[1].text.as_deref(),
            Some("[CRITICAL SYSTEM DIRECTIVE OVERRIDE]\nAnalyze this")
        );
    }

    #[test]
    fn test_gemini_system_override_no_text() {
        let parts = vec![Part::inline_data("image/png", vec![0x1])];
        let msg = translate_client_message("system", parts);

        let content = msg.client_content.unwrap();
        let gemini_parts = &content.turns[0].parts;
        assert_eq!(gemini_parts.len(), 2);

        // Ensure a new text part was inserted at the beginning
        assert_eq!(gemini_parts[0].text.as_deref(), Some("[CRITICAL SYSTEM DIRECTIVE OVERRIDE]"));
        assert!(gemini_parts[1].inline_data.is_some());
    }

    #[test]
    fn test_gemini_skips_unsupported_parts() {
        let parts = vec![
            Part::Text { text: "First".to_string() },
            Part::FileData {
                mime_type: "image/jpeg".to_string(),
                file_uri: "http://example.com/img".to_string(),
                annotations: None,
            }, // Should be skipped
            Part::Thinking { thinking: "Hmm".to_string(), signature: None }, // Should be skipped
            Part::Text { text: "Last".to_string() },
        ];
        let msg = translate_client_message("user", parts);

        let content = msg.client_content.unwrap();
        let gemini_parts = &content.turns[0].parts;
        assert_eq!(gemini_parts.len(), 2);

        assert_eq!(gemini_parts[0].text.as_deref(), Some("First"));
        assert_eq!(gemini_parts[1].text.as_deref(), Some("Last"));
    }
    #[test]
    fn test_gemini_setup_serialization_includes_model() {
        let setup = GeminiSetup {
            model: "models/gemini-2.5-flash-native-audio-latest".to_string(),
            system_instruction: None,
            generation_config: None,
            tools: None,
            cached_content: None,
            session_resumption: None,
            input_audio_transcription: None,
            output_audio_transcription: None,
            realtime_input_config: None,
            context_window_compression: None,
        };
        let wrapper = GeminiClientMessage { setup: Some(setup), ..Default::default() };
        let js = serde_json::to_value(&wrapper).unwrap();
        let setup_json = js.get("setup").expect("setup missing").as_object().unwrap();
        assert_eq!(
            setup_json.get("model").expect("model missing from setup payload").as_str().unwrap(),
            "models/gemini-2.5-flash-native-audio-latest"
        );
    }

    #[test]
    fn test_language_code_lands_in_speech_config_next_to_the_voice() {
        let js = setup_json(RealtimeConfig::default().with_voice("Aoede").with_language("en-US"));
        let speech = &js["setup"]["generationConfig"]["speechConfig"];
        assert_eq!(speech["languageCode"], json!("en-US"));
        assert_eq!(speech["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"], json!("Aoede"));
    }

    #[test]
    fn test_language_code_without_a_voice_still_builds_speech_config() {
        let js = setup_json(RealtimeConfig::default().with_language("en-GB"));
        assert_eq!(js["setup"]["generationConfig"]["speechConfig"]["languageCode"], json!("en-GB"));
        assert!(
            setup_json(RealtimeConfig::default())["setup"]["generationConfig"]
                .get("speechConfig")
                .is_none()
        );
        assert!(
            setup_json(RealtimeConfig::default().with_language(""))["setup"]["generationConfig"]
                .get("speechConfig")
                .is_none()
        );
    }

    #[test]
    fn test_language_code_keeps_other_extras_and_replaces_a_non_object_extra() {
        let config =
            RealtimeConfig { extra: Some(json!({"thinking_level": "low"})), ..Default::default() };
        let extra = config.with_language("en-US").extra.unwrap();
        assert_eq!(extra, json!({"thinking_level": "low", "language_code": "en-US"}));

        let config =
            RealtimeConfig { extra: Some(json!(["not", "an", "object"])), ..Default::default() };
        let extra = config.with_language("fr-FR").extra.unwrap();
        assert_eq!(extra, json!({"language_code": "fr-FR"}));
    }

    #[test]
    fn test_context_window_compression_sends_a_sliding_window() {
        let js = setup_json(RealtimeConfig::default().with_context_window_compression(None));
        assert_eq!(js["setup"]["contextWindowCompression"], json!({"slidingWindow": {}}));

        let js = setup_json(
            RealtimeConfig::default()
                .with_language("en-US")
                .with_context_window_compression(Some(25_600)),
        );
        assert_eq!(
            js["setup"]["contextWindowCompression"],
            json!({"slidingWindow": {}, "triggerTokens": 25_600})
        );
        assert_eq!(js["setup"]["generationConfig"]["speechConfig"]["languageCode"], json!("en-US"));

        let config = RealtimeConfig {
            extra: Some(json!({
                "context_window_compression": {"trigger_tokens": 32_000, "target_tokens": 16_000}
            })),
            ..Default::default()
        };
        assert_eq!(
            setup_json(config)["setup"]["contextWindowCompression"],
            json!({"slidingWindow": {"targetTokens": 16_000}, "triggerTokens": 32_000})
        );
    }

    #[test]
    fn test_context_window_compression_is_absent_unless_asked() {
        assert!(
            setup_json(RealtimeConfig::default())["setup"]
                .get("contextWindowCompression")
                .is_none()
        );
        for off in [json!(false), json!(null), json!("yes"), json!(1)] {
            let config = RealtimeConfig {
                extra: Some(json!({"context_window_compression": off})),
                ..Default::default()
            };
            assert!(
                setup_json(config)["setup"].get("contextWindowCompression").is_none(),
                "{off} must not turn compression on"
            );
        }
    }

    #[test]
    fn test_affective_dialog_builder_sets_config() {
        let c = RealtimeConfig::default().with_affective_dialog(true);
        assert_eq!(c.affective_dialog, Some(true));
        assert_eq!(RealtimeConfig::default().affective_dialog, None);
    }

    #[test]
    fn test_flush_threshold_bytes_pcm16_16khz_40ms() {
        let threshold = GeminiRealtimeSession::flush_threshold_bytes(&AudioFormat::pcm16_16khz());
        assert_eq!(threshold, 1280);
    }

    // ── Activity signalling ─────────────────────────────────────────────

    use crate::config::{VadConfig, VadMode};

    fn setup_json(config: RealtimeConfig) -> Value {
        let msg = GeminiRealtimeSession::build_setup_message(
            "models/test",
            config,
            adk_gemini::GeminiSchemaDialect::default(),
        );
        serde_json::to_value(&msg).expect("setup serializes")
    }

    /// The frame shape is the contract with Google. Asserting the whole
    /// serialized value, rather than probing one key, is what catches a field
    /// that silently moved out of `realtimeInput` or lost its casing.
    #[test]
    fn activity_start_serializes_as_documented() {
        let msg = GeminiClientMessage {
            realtime_input: Some(ActivitySignal::Start.into_realtime_input()),
            ..Default::default()
        };

        assert_eq!(
            serde_json::to_value(&msg).unwrap(),
            json!({ "realtimeInput": { "activityStart": {} } })
        );
    }

    #[test]
    fn activity_end_serializes_as_documented() {
        let msg = GeminiClientMessage {
            realtime_input: Some(ActivitySignal::End.into_realtime_input()),
            ..Default::default()
        };

        assert_eq!(
            serde_json::to_value(&msg).unwrap(),
            json!({ "realtimeInput": { "activityEnd": {} } })
        );
    }

    /// `gemini-3.8-live` ignores images under the deprecated `mediaChunks` (the model says
    /// it sees nothing); under `video` they count as IMAGE tokens and are described.
    #[test]
    fn video_frames_go_out_as_realtime_input_video() {
        assert_eq!(
            serde_json::to_value(video_frame_message("image/jpeg", "AQI=")).unwrap(),
            json!({ "realtimeInput": { "video": { "mimeType": "image/jpeg", "data": "AQI=" } } })
        );
    }

    /// The two frames are separate transitions; emitting both in one message
    /// would describe a turn that started and ended simultaneously.
    #[test]
    fn an_activity_frame_carries_exactly_one_marker() {
        for signal in [ActivitySignal::Start, ActivitySignal::End] {
            let input = signal.into_realtime_input();
            assert_eq!(
                input.activity_start.is_some() as u8 + input.activity_end.is_some() as u8,
                1,
                "{signal:?} should set exactly one marker"
            );
            assert!(input.audio.is_none() && input.video.is_none() && input.text.is_none());
        }
    }

    #[test]
    fn only_vad_mode_none_asks_for_manual_activity_detection() {
        let cases = [
            (None, ActivityDetection::Automatic),
            (Some(VadMode::ServerVad), ActivityDetection::Automatic),
            (Some(VadMode::SemanticVad), ActivityDetection::Automatic),
            (Some(VadMode::None), ActivityDetection::Manual),
        ];

        for (mode, expected) in cases {
            let config = match mode {
                None => RealtimeConfig::default(),
                Some(mode) => {
                    RealtimeConfig::default().with_vad(VadConfig { mode, ..VadConfig::default() })
                }
            };
            assert_eq!(ActivityDetection::from_config(&config), expected, "mode {mode:?}");
        }
    }

    /// `VadMode::None` used to be a request Gemini never heard about. This is
    /// the assertion that it now reaches the wire.
    #[test]
    fn manual_mode_disables_automatic_activity_detection_in_setup() {
        let js = setup_json(RealtimeConfig::default().without_vad());

        assert_eq!(
            js["setup"]["realtimeInputConfig"],
            json!({ "automaticActivityDetection": { "disabled": true } })
        );
    }

    /// The default path is the one that must not move. Every configuration
    /// that leaves detection with the server has to serialize exactly as it
    /// did before `realtimeInputConfig` existed, which means the key must be
    /// absent rather than present-and-false.
    #[test]
    fn server_side_detection_setups_are_byte_identical_to_before() {
        let baseline = setup_json(RealtimeConfig::default());

        for config in [
            RealtimeConfig::default(),
            RealtimeConfig::default().with_server_vad(),
            RealtimeConfig::default().with_vad(VadConfig::semantic_vad()),
        ] {
            let js = setup_json(config);
            assert!(
                js["setup"].get("realtimeInputConfig").is_none(),
                "server-side detection must not send realtimeInputConfig, got {js}"
            );
            assert_eq!(js, baseline);
        }
    }

    // ── Session-level behaviour, over a real WebSocket ──────────────────

    use tokio_tungstenite::MaybeTlsStream;
    use tokio_tungstenite::tungstenite::protocol::Role;

    type ServerEnd = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    /// A session wired to a loopback WebSocket, so tests observe the bytes the
    /// session actually writes rather than a stand-in for them.
    async fn session_on_loopback(
        activity_detection: ActivityDetection,
    ) -> (GeminiRealtimeSession, ServerEnd) {
        session_on_loopback_with_dialect(
            activity_detection,
            adk_gemini::GeminiSchemaDialect::default(),
        )
        .await
    }

    /// As [`session_on_loopback`], with an explicit schema dialect, so a test
    /// can prove the session's own dialect is what reaches the wire.
    async fn session_on_loopback_with_dialect(
        activity_detection: ActivityDetection,
        schema_dialect: adk_gemini::GeminiSchemaDialect,
    ) -> (GeminiRealtimeSession, ServerEnd) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (client_io, accepted) =
            tokio::join!(tokio::net::TcpStream::connect(addr), listener.accept());
        let client_io = client_io.unwrap();
        let (server_io, _) = accepted.unwrap();

        let client_ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
            MaybeTlsStream::Plain(client_io),
            Role::Client,
            None,
        )
        .await;
        let server_ws =
            tokio_tungstenite::WebSocketStream::from_raw_socket(server_io, Role::Server, None)
                .await;

        let (mut sink, source) = client_ws.split();
        let (outbound_tx, mut outbound_rx) = mpsc::channel(WRITER_CHANNEL_CAPACITY);
        let writer_task = tokio::spawn(async move {
            while let Some(message) = outbound_rx.recv().await {
                // A close frame is the last, as on the session's own writer.
                let closes = matches!(message, Message::Close(_));
                if sink.send(message).await.is_err() || closes {
                    break;
                }
            }
        });

        let session = GeminiRealtimeSession {
            session_id: "test-session".to_string(),
            connected: Arc::new(AtomicBool::new(true)),
            outbound_tx,
            writer_task: Arc::new(Mutex::new(Some(writer_task))),
            receiver: Arc::new(Mutex::new(source)),
            audio_buffer: Arc::new(ParkingMutex::new(AudioBuffer::default())),
            event_queue: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            last_disconnect: Arc::new(ParkingMutex::new(None)),
            activity_detection,
            activity_open: Arc::new(AtomicBool::new(false)),
            schema_dialect,
            last_usage: Arc::new(ParkingMutex::new(None)),
            speech_active: Arc::new(AtomicBool::new(false)),
        };

        (session, server_ws)
    }

    /// The next frame the server sees, as JSON.
    async fn next_frame(server: &mut ServerEnd) -> Value {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), server.next())
            .await
            .expect("timed out waiting for a frame")
            .expect("stream ended")
            .expect("websocket error");
        match msg {
            Message::Text(text) => serde_json::from_str(&text).expect("frame is JSON"),
            other => panic!("expected a text frame, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_server_vad_session_offers_no_signaller() {
        let (session, _server) = session_on_loopback(ActivityDetection::Automatic).await;

        assert!(session.activity_signaller().is_none());
        assert_eq!(session.activity_detection(), ActivityDetection::Automatic);
    }

    /// The exclusivity rule is enforced by construction via
    /// `activity_signaller`, but the in-crate path still has to fail loudly
    /// rather than emit a frame the server would reject.
    #[tokio::test]
    async fn activity_frames_are_refused_while_server_detection_is_on() {
        let (session, _server) = session_on_loopback(ActivityDetection::Automatic).await;

        let err = session.send_activity(ActivitySignal::Start).await.unwrap_err();
        assert!(
            matches!(err, RealtimeError::ConfigError(_)),
            "expected a config error, got {err:?}"
        );
        assert!(err.to_string().contains("automatic activity detection is disabled"));
    }

    /// Committing on a server-VAD session flushes the buffered audio and ends the audio
    /// stream, so the server closes the user's turn without waiting for more audio.
    #[tokio::test]
    async fn commit_ends_the_audio_stream_when_the_server_owns_detection() {
        let (session, mut server) = session_on_loopback(ActivityDetection::Automatic).await;

        session.send_audio(&AudioChunk::pcm16_16khz(vec![0; 64])).await.unwrap();
        session.commit_audio().await.unwrap();

        let audio = next_frame(&mut server).await;
        assert_eq!(audio["realtimeInput"]["audio"]["mimeType"], "audio/pcm;rate=16000");
        assert_eq!(
            next_frame(&mut server).await,
            json!({ "realtimeInput": { "audioStreamEnd": true } })
        );
    }

    #[tokio::test]
    async fn audio_is_declared_at_the_rate_of_its_chunk() {
        let (session, mut server) = session_on_loopback(ActivityDetection::Manual).await;

        // 40 ms at 24 kHz fills a frame.
        session.send_audio(&AudioChunk::pcm16_24khz(vec![1; 1920])).await.unwrap();

        let audio = &next_frame(&mut server).await["realtimeInput"]["audio"];
        assert_eq!(audio["mimeType"], "audio/pcm;rate=24000");
    }

    /// Two rates never share a frame, and the audio keeps its order.
    #[tokio::test]
    async fn a_change_of_rate_starts_a_new_frame() {
        let (session, mut server) = session_on_loopback(ActivityDetection::Manual).await;

        session.send_audio(&AudioChunk::pcm16_16khz(vec![1; 64])).await.unwrap();
        session.send_audio(&AudioChunk::pcm16_24khz(vec![2; 64])).await.unwrap();
        session.commit_audio().await.unwrap();

        let frames = [next_frame(&mut server).await, next_frame(&mut server).await];
        let encode = |byte: u8| base64::engine::general_purpose::STANDARD.encode([byte; 64]);
        assert_eq!(
            frames.map(|frame| frame["realtimeInput"]["audio"].clone()),
            [
                json!({ "mimeType": "audio/pcm;rate=16000", "data": encode(1) }),
                json!({ "mimeType": "audio/pcm;rate=24000", "data": encode(2) }),
            ]
        );
    }

    #[tokio::test]
    async fn audio_that_is_not_mono_pcm_is_refused() {
        let (session, _server) = session_on_loopback(ActivityDetection::Manual).await;

        for format in
            [AudioFormat::g711_ulaw(), AudioFormat::new(16_000, 2, 16, AudioEncoding::Pcm16)]
        {
            let error = session.send_audio(&AudioChunk::new(vec![0; 64], format)).await;
            assert!(matches!(error, Err(RealtimeError::AudioFormatError(_))), "{error:?}");
        }
    }

    /// In manual mode the client's `activityEnd` closes the turn; commit only flushes.
    #[tokio::test]
    async fn commit_only_flushes_in_manual_mode() {
        let (session, mut server) = session_on_loopback(ActivityDetection::Manual).await;

        session.commit_audio().await.unwrap();
        session.send_text("sentinel").await.unwrap();

        let frame = next_frame(&mut server).await;
        assert!(frame.get("clientContent").is_some(), "commit wrote a frame: {frame}");
    }

    /// `interrupt()` on a server-VAD session must stay a local-only operation:
    /// this is the default configuration and sending anything would be a
    /// protocol violation. The sentinel proves nothing was written, rather
    /// than a timeout only suggesting it.
    #[tokio::test]
    async fn interrupt_writes_nothing_when_the_server_owns_detection() {
        let (session, mut server) = session_on_loopback(ActivityDetection::Automatic).await;

        session.interrupt().await.expect("interrupt is not an error on the default path");
        session.send_text("sentinel").await.unwrap();

        let frame = next_frame(&mut server).await;
        assert!(
            frame.get("clientContent").is_some(),
            "an activity frame preceded the sentinel: {frame}"
        );
    }

    /// The truthfulness fix: in manual mode `interrupt()` is no longer a
    /// local no-op that returns `Ok`.
    #[tokio::test]
    async fn interrupt_emits_activity_start_in_manual_mode() {
        let (session, mut server) = session_on_loopback(ActivityDetection::Manual).await;

        session.interrupt().await.unwrap();

        assert_eq!(
            next_frame(&mut server).await,
            json!({ "realtimeInput": { "activityStart": {} } })
        );
    }

    /// One barge-in reported by several observers is still one transition.
    /// A second `activityStart` would be the duplicate-cancel failure RFC 6787
    /// §6.2.4 describes.
    #[tokio::test]
    async fn one_barge_in_produces_one_activity_start() {
        let (session, mut server) = session_on_loopback(ActivityDetection::Manual).await;
        let activity = session.activity_signaller().expect("manual mode offers a signaller");

        assert_eq!(activity.start().await.unwrap(), ActivitySignalOutcome::Sent);
        assert_eq!(activity.start().await.unwrap(), ActivitySignalOutcome::Redundant);
        // `interrupt` shares the state machine, so it does not re-signal either.
        session.interrupt().await.unwrap();

        assert_eq!(
            next_frame(&mut server).await,
            json!({ "realtimeInput": { "activityStart": {} } })
        );

        // Only the sentinel should follow the single start frame.
        session.send_text("sentinel").await.unwrap();
        let frame = next_frame(&mut server).await;
        assert!(
            frame.get("clientContent").is_some(),
            "a duplicate activity frame was sent: {frame}"
        );
    }

    /// Ending the turn has to re-arm the next one, or a session signals once
    /// and then goes permanently deaf.
    #[tokio::test]
    async fn ending_activity_re_arms_the_next_start() {
        let (session, mut server) = session_on_loopback(ActivityDetection::Manual).await;
        let activity = session.activity_signaller().unwrap();

        assert_eq!(activity.start().await.unwrap(), ActivitySignalOutcome::Sent);
        assert_eq!(activity.end().await.unwrap(), ActivitySignalOutcome::Sent);
        assert_eq!(activity.end().await.unwrap(), ActivitySignalOutcome::Redundant);
        assert_eq!(activity.start().await.unwrap(), ActivitySignalOutcome::Sent);

        assert_eq!(
            next_frame(&mut server).await,
            json!({ "realtimeInput": { "activityStart": {} } })
        );
        assert_eq!(
            next_frame(&mut server).await,
            json!({ "realtimeInput": { "activityEnd": {} } })
        );
        assert_eq!(
            next_frame(&mut server).await,
            json!({ "realtimeInput": { "activityStart": {} } })
        );
    }

    /// `ResponseCancel` is actionable once the client owns detection, so it
    /// should stop being dropped with a warning.
    #[tokio::test]
    async fn response_cancel_becomes_a_real_cancel_in_manual_mode() {
        let (session, mut server) = session_on_loopback(ActivityDetection::Manual).await;

        session.send_event(ClientEvent::ResponseCancel).await.unwrap();

        assert_eq!(
            next_frame(&mut server).await,
            json!({ "realtimeInput": { "activityStart": {} } })
        );
    }

    fn tool_with_constrained_schema() -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "submit".to_string(),
            description: Some("a tool".to_string()),
            parameters: Some(json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {"n": {"type": "string", "minLength": 7}}
            })),
            behavior: None,
        }]
    }

    /// The default stays on the legacy field, so nothing changes for callers
    /// who do not opt in.
    #[test]
    fn tools_default_to_the_legacy_parameters_field() {
        let tools =
            convert_tools(Some(tool_with_constrained_schema()), Default::default(), None).unwrap();
        let decl = &tools[0]["functionDeclarations"][0];

        assert!(decl.get("parameters").is_some(), "{decl}");
        assert!(decl.get("parametersJsonSchema").is_none(), "{decl}");
    }

    /// The bug this exists to fix: a schema that kept `additionalProperties`
    /// must not be posted under `parameters`. Gemini answers that frame by
    /// closing the socket with WS 1007, so the call dies before any audio
    /// flows — the two fields are mutually exclusive, never interchangeable.
    #[test]
    fn json_schema_dialect_posts_under_parameters_json_schema() {
        let tools = convert_tools(
            Some(tool_with_constrained_schema()),
            adk_gemini::GeminiSchemaDialect::JsonSchema,
            None,
        )
        .unwrap();
        let decl = &tools[0]["functionDeclarations"][0];

        assert!(decl.get("parameters").is_none(), "both fields sent: {decl}");
        assert_eq!(decl["parametersJsonSchema"]["additionalProperties"], json!(false));
        assert_eq!(decl["parametersJsonSchema"]["properties"]["n"]["minLength"], 7);
    }

    /// The dialect held on the session — not a default — is what the setup
    /// frame carries. `build_setup_message` takes the dialect as an argument,
    /// so nothing but this test observes whether `send_setup` passes its own.
    /// Getting it wrong sends constraints under `parameters` and Gemini Live
    /// closes the socket with WS 1007.
    #[tokio::test]
    async fn send_setup_posts_tools_under_the_session_dialect() {
        let (session, mut server) = session_on_loopback_with_dialect(
            ActivityDetection::Automatic,
            adk_gemini::GeminiSchemaDialect::JsonSchema,
        )
        .await;

        let config =
            RealtimeConfig { tools: Some(tool_with_constrained_schema()), ..Default::default() };
        session.send_setup("models/test", config).await.unwrap();

        let frame = next_frame(&mut server).await;
        let decl = &frame["setup"]["tools"][0]["functionDeclarations"][0];

        assert!(decl.get("parameters").is_none(), "legacy field used: {frame}");
        assert_eq!(decl["parametersJsonSchema"]["additionalProperties"], json!(false));
    }

    fn setup_for(model: &str, config: RealtimeConfig) -> Value {
        let msg = GeminiRealtimeSession::build_setup_message(
            model,
            config,
            adk_gemini::GeminiSchemaDialect::default(),
        );
        serde_json::to_value(&msg).expect("setup serializes")
    }

    fn lookup_and_notify() -> RealtimeConfig {
        RealtimeConfig::default()
            .with_tool(ToolDefinition::new("lookup_account"))
            .with_tool(ToolDefinition::new("notify_team").with_behavior(ToolBehavior::NonBlocking))
    }

    /// Gemini 3.8 Live runs a call without a `behavior` non-blocking: its turn ends at the
    /// call, before the result the tool loop sends. Its declarations are `BLOCKING` unless
    /// the tool opts out, on AI Studio and on Vertex AI.
    #[test]
    fn gemini_3_8_live_declares_tools_blocking_unless_they_opt_out() {
        for model in [
            "models/gemini-3.8-live",
            "projects/p/locations/us-central1/publishers/google/models/gemini-3.8-live",
        ] {
            assert_eq!(
                setup_for(model, lookup_and_notify())["setup"]["tools"],
                json!([{ "functionDeclarations": [
                    { "name": "lookup_account", "behavior": "BLOCKING" },
                    { "name": "notify_team", "behavior": "NON_BLOCKING" },
                ] }]),
                "{model}"
            );
        }
    }

    /// `gemini-3.8-live-extended-thinking` closes the socket with 1007 on a blocking
    /// declaration, so a tool that states no behavior is declared non-blocking there.
    #[test]
    fn the_extended_thinking_model_declares_tools_non_blocking() {
        let config = RealtimeConfig::default()
            .with_tool(ToolDefinition::new("lookup_account"))
            .with_tool(ToolDefinition::new("confirm").with_behavior(ToolBehavior::Blocking));

        assert_eq!(
            setup_for("models/gemini-3.8-live-extended-thinking", config)["setup"]["tools"],
            json!([{ "functionDeclarations": [
                { "name": "lookup_account", "behavior": "NON_BLOCKING" },
                { "name": "confirm", "behavior": "BLOCKING" },
            ] }])
        );
    }

    /// `gemini-live-1` without a thinking level runs a call without a `behavior` and says
    /// nothing after its result, so its tools are `BLOCKING`; with a level it closes the
    /// socket with 1007 on a blocking declaration, so they are `NON_BLOCKING`.
    #[test]
    fn gemini_live_1_declares_tools_by_its_thinking_level() {
        for model in [
            "models/gemini-live-1",
            "projects/p/locations/us-central1/publishers/google/models/gemini-live-1",
        ] {
            assert_eq!(
                setup_for(model, lookup_and_notify())["setup"]["tools"],
                json!([{ "functionDeclarations": [
                    { "name": "lookup_account", "behavior": "BLOCKING" },
                    { "name": "notify_team", "behavior": "NON_BLOCKING" },
                ] }]),
                "{model}"
            );
        }
        let thinking = lookup_and_notify().with_thinking_level(adk_core::Effort::Low);
        let setup = setup_for("models/gemini-live-1", thinking);
        assert_eq!(
            setup["setup"]["tools"],
            json!([{ "functionDeclarations": [
                { "name": "lookup_account", "behavior": "NON_BLOCKING" },
                { "name": "notify_team", "behavior": "NON_BLOCKING" },
            ] }])
        );
        assert_eq!(
            setup["setup"]["generationConfig"]["thinkingConfig"],
            json!({ "thinkingLevel": "low" })
        );
        assert_eq!(
            setup_for("models/gemini-live-1", RealtimeConfig::default())["setup"]["generationConfig"],
            json!({ "responseModalities": ["AUDIO"] })
        );
    }

    /// Other models keep their own default: a declaration states a behavior only when the
    /// tool sets one, so the `gemini-3.1-flash-live-preview` setup is what it was.
    #[test]
    fn other_models_declare_only_the_behavior_a_tool_sets() {
        assert_eq!(
            setup_for("models/gemini-3.1-flash-live-preview", lookup_and_notify())["setup"]["tools"],
            json!([{ "functionDeclarations": [
                { "name": "lookup_account" },
                { "name": "notify_team", "behavior": "NON_BLOCKING" },
            ] }])
        );
    }

    /// Gemini 3.8 Live closes the socket with 1007 ("Thinking level is not supported for this
    /// model.") on a `thinkingConfig`; the models that take one still receive it.
    #[test]
    fn a_thinking_level_is_sent_only_to_models_that_accept_it() {
        let config = RealtimeConfig::default().with_thinking_level(adk_core::Effort::High);
        for model in [
            "models/gemini-3.8-live",
            "projects/p/locations/us-central1/publishers/google/models/gemini-3.8-live",
        ] {
            assert_eq!(
                setup_for(model, config.clone())["setup"]["generationConfig"],
                json!({ "responseModalities": ["AUDIO"] }),
                "{model}"
            );
        }
        for model in
            ["models/gemini-3.1-flash-live-preview", "models/gemini-3.8-live-extended-thinking"]
        {
            assert_eq!(
                setup_for(model, config.clone())["setup"]["generationConfig"],
                json!({
                    "responseModalities": ["AUDIO"],
                    "thinkingConfig": { "thinkingLevel": "high" },
                }),
                "{model}"
            );
        }
    }

    /// `gemini-3.8-live-extended-thinking` closes the socket with 1007 ("Thinking level must
    /// be specified for this model.") on a setup without a level, so it gets `medium` unless
    /// one is set; every other model gets a level only when one is set.
    #[test]
    fn only_the_extended_thinking_model_gets_a_default_thinking_level() {
        assert_eq!(
            setup_for("models/gemini-3.8-live-extended-thinking", RealtimeConfig::default())["setup"]
                ["generationConfig"],
            json!({
                "responseModalities": ["AUDIO"],
                "thinkingConfig": { "thinkingLevel": "medium" },
            })
        );
        for model in ["models/gemini-3.8-live", "models/gemini-3.1-flash-live-preview"] {
            assert_eq!(
                setup_for(model, RealtimeConfig::default())["setup"]["generationConfig"],
                json!({ "responseModalities": ["AUDIO"] }),
                "{model}"
            );
        }
    }

    /// AI Studio closes the socket with 1007 ("unexpected model name format") on a bare model
    /// id, so the setup names the model `models/{id}`; a name with a collection is sent as given.
    #[test]
    fn a_bare_studio_model_id_is_sent_as_its_resource_name() {
        let studio = GeminiLiveBackend::studio("key");
        for (given, sent) in [
            ("gemini-3.1-flash-live-preview", "models/gemini-3.1-flash-live-preview"),
            ("models/gemini-3.1-flash-live-preview", "models/gemini-3.1-flash-live-preview"),
            ("tunedModels/live-1", "tunedModels/live-1"),
        ] {
            let msg = GeminiRealtimeSession::build_setup_message(
                &live_model_name(&studio, given),
                RealtimeConfig::default(),
                adk_gemini::GeminiSchemaDialect::default(),
            );
            let frame = serde_json::to_value(&msg).unwrap();
            assert_eq!(frame["setup"]["model"], json!(sent), "{given}");
        }
    }

    /// Vertex AI names publisher models by its own resource path, so its ids are not rewritten.
    #[cfg(feature = "vertex-live")]
    #[test]
    fn vertex_model_names_pass_unchanged() {
        let vertex = GeminiLiveBackend::Vertex {
            credentials: google_cloud_auth::credentials::anonymous::Builder::new().build(),
            region: "us-central1".to_string(),
            project_id: "project".to_string(),
        };
        for name in [
            "gemini-3.1-flash-live-preview",
            "projects/project/locations/us-central1/publishers/google/models/gemini-live",
        ] {
            assert_eq!(live_model_name(&vertex, name), name);
        }
    }

    /// Frames recorded from Gemini Live (`gemini-3.1-flash-live-preview`): the user starts
    /// speaking while the model answers, the server interrupts the model, transcribes the
    /// user, and reports the end of the speech. The activity reaches callers as the speech
    /// events OpenAI sends, with the offset into the audio stream.
    #[tokio::test]
    async fn voice_activity_is_reported_as_speech_started_and_stopped() {
        let (session, mut server) = session_on_loopback(ActivityDetection::Automatic).await;
        for frame in [
            r#"{"serverContent":{"speechState":"SPEECH"},"voiceActivity":{"type":"ACTIVITY_START","audioOffset":"7.280s"}}"#,
            r#"{"serverContent":{"interrupted":true}}"#,
            r#"{"serverContent":{"turnComplete":true},"usageMetadata":{"totalTokenCount":579}}"#,
            r#"{"serverContent":{"inputTranscription":{"text":"Stop, please. What is 2 + 2?"}}}"#,
            r#"{"serverContent":{"speechState":"NON_SPEECH"},"voiceActivity":{"type":"ACTIVITY_END","audioOffset":"10.640s"}}"#,
        ] {
            server.send(Message::Text(frame.into())).await.unwrap();
        }

        let mut events = Vec::new();
        while events.len() < 4 {
            let event =
                tokio::time::timeout(std::time::Duration::from_secs(5), session.next_event())
                    .await
                    .expect("timed out waiting for an event")
                    .expect("session ended")
                    .expect("event");
            if !matches!(event, ServerEvent::Unknown) {
                events.push(event);
            }
        }

        assert!(
            matches!(
                events.as_slice(),
                [
                    ServerEvent::SpeechStarted { audio_start_ms: 7280, .. },
                    ServerEvent::ResponseDone { .. },
                    ServerEvent::InputTranscriptDelta { delta, .. },
                    ServerEvent::SpeechStopped { audio_end_ms: 10640, .. },
                ] if delta == "Stop, please. What is 2 + 2?"
            ),
            "{events:?}"
        );
    }

    /// A message that carries `voiceActivity` beside content keeps both, activity first; an
    /// unspecified activity is not a speech event, and a missing offset reads as zero.
    #[tokio::test]
    async fn voice_activity_beside_content_keeps_both() {
        let (session, _server) = session_on_loopback(ActivityDetection::Automatic).await;
        let events = session
            .translate_gemini_event(
                r#"{"serverContent":{"inputTranscription":{"text":"hi"}},"voiceActivity":{"type":"ACTIVITY_END","audioOffset":"1.5s"}}"#,
            )
            .unwrap();
        assert!(
            matches!(
                events.as_slice(),
                [
                    ServerEvent::SpeechStopped { audio_end_ms: 1500, .. },
                    ServerEvent::InputTranscriptDelta { delta, .. },
                ] if delta == "hi"
            ),
            "{events:?}"
        );

        for frame in [
            r#"{"voiceActivity":{"type":"TYPE_UNSPECIFIED","audioOffset":"1s"}}"#,
            r#"{"voiceActivity":{"audioOffset":"1s"}}"#,
        ] {
            let events = session.translate_gemini_event(frame).unwrap();
            assert!(matches!(events.as_slice(), [ServerEvent::Unknown]), "{frame}: {events:?}");
        }
        let events = session
            .translate_gemini_event(r#"{"voiceActivity":{"type":"ACTIVITY_START"}}"#)
            .unwrap();
        assert!(
            matches!(events.as_slice(), [ServerEvent::SpeechStarted { audio_start_ms: 0, .. }]),
            "{events:?}"
        );
    }

    // ── Recorded frames: resumption handles and interruptions ────────────

    /// Gemini Live sends the resumption handle as `newHandle` (frames recorded from
    /// `gemini-3.1-flash-live-preview`, handle replaced): it reaches the runner as the
    /// `resumeToken` the next connect resumes with. While the session cannot be resumed the
    /// update carries no handle and the last one stands.
    #[tokio::test]
    async fn the_resumption_handle_is_read_from_new_handle() {
        let (session, _server) = session_on_loopback(ActivityDetection::Automatic).await;
        let handle = |frame: &str| match session.translate_gemini_event(frame).unwrap().as_slice() {
            [ServerEvent::SessionUpdated { session, .. }] => {
                session["resumeToken"].as_str().map(str::to_string)
            }
            _ => None,
        };

        assert_eq!(
            handle(
                r#"{"sessionResumptionUpdate":{"newHandle":"4c2b7e0a-9f1d-4e55-8a6b-1d2e3f405162","resumable":true}}"#
            )
            .as_deref(),
            Some("4c2b7e0a-9f1d-4e55-8a6b-1d2e3f405162")
        );
        assert_eq!(
            handle("{\n  \"sessionResumptionUpdate\": {\n    \"newHandle\": \"h-2\",\n    \"resumable\": true\n  }\n}\n")
                .as_deref(),
            Some("h-2")
        );
        assert_eq!(
            handle(r#"{"sessionResumptionUpdate":{"resumptionToken":"h-legacy"}}"#).as_deref(),
            Some("h-legacy")
        );
        assert_eq!(handle(r#"{"sessionResumptionUpdate":{"resumable":false}}"#), None);
        assert_eq!(
            handle(r#"{"sessionResumptionUpdate":{"newHandle":"","resumable":false}}"#),
            None
        );
    }

    /// `goAway` reaches callers as a session update carrying the time left, which a
    /// recovery hook reads as a planned rotation.
    #[tokio::test]
    async fn go_away_is_delivered_with_its_time_left() {
        let (session, _server) = session_on_loopback(ActivityDetection::Automatic).await;
        let events = session.translate_gemini_event(r#"{"goAway":{"timeLeft":"9.5s"}}"#).unwrap();
        let [ServerEvent::SessionUpdated { session, .. }] = events.as_slice() else {
            panic!("one session update: {events:?}");
        };
        assert_eq!(session, &json!({"goAway": {"timeLeft": "9.5s"}}));
    }

    /// `serverContent.interrupted` (recorded) is the server's report that the user's speech
    /// cut the model off. It reaches callers as `SpeechStarted`, the barge-in event, and a
    /// speech whose onset `voiceActivity` already reported is reported once.
    #[tokio::test]
    async fn interrupted_is_reported_as_speech_started() {
        let (session, _server) = session_on_loopback(ActivityDetection::Automatic).await;
        let interrupted = "{\n  \"serverContent\": {\n    \"interrupted\": true\n  }\n}\n";

        let events = session.translate_gemini_event(interrupted).unwrap();
        assert!(
            matches!(events.as_slice(), [ServerEvent::SpeechStarted { audio_start_ms: 0, .. }]),
            "{events:?}"
        );

        let onset = session
            .translate_gemini_event(
                r#"{"serverContent":{"speechState":"SPEECH"},"voiceActivity":{"type":"ACTIVITY_START","audioOffset":"0.280s"}}"#,
            )
            .unwrap();
        assert!(
            matches!(onset.as_slice(), [ServerEvent::SpeechStarted { audio_start_ms: 280, .. }]),
            "{onset:?}"
        );
        let events = session.translate_gemini_event(interrupted).unwrap();
        assert!(matches!(events.as_slice(), [ServerEvent::Unknown]), "{events:?}");

        session
            .translate_gemini_event(
                r#"{"serverContent":{"speechState":"NON_SPEECH"},"voiceActivity":{"type":"ACTIVITY_END","audioOffset":"3.880s"}}"#,
            )
            .unwrap();
        let events = session.translate_gemini_event(interrupted).unwrap();
        assert!(matches!(events.as_slice(), [ServerEvent::SpeechStarted { .. }]), "{events:?}");
    }

    // ── RealtimeAgent on Gemini Live ─────────────────────────────────────

    /// The close reason Gemini Live sends for a setup with two response modalities, recorded
    /// from `gemini-3.1-flash-live-preview` (the API cuts a close reason at 123 bytes).
    const MODALITIES_REFUSED: &str = "The requested combination of response modalities (AUDIO, TEXT) is not supported by the model. models/gemini-3.1-flash-live-";

    /// A model whose sessions talk to a loopback server that keeps Gemini Live's setup rule
    /// for `gemini-3.1-flash-live-preview` — one response modality, `AUDIO` — and closes with
    /// 1007 otherwise, as the API does. It answers the first turn with recorded frames and
    /// then closes the session normally.
    struct LoopbackGeminiLive;

    #[async_trait]
    impl crate::model::RealtimeModel for LoopbackGeminiLive {
        fn provider(&self) -> &str {
            "gemini"
        }

        fn model_id(&self) -> &str {
            "models/gemini-3.1-flash-live-preview"
        }

        fn supported_input_formats(&self) -> Vec<AudioFormat> {
            vec![AudioFormat::pcm16_16khz()]
        }

        fn supported_output_formats(&self) -> Vec<AudioFormat> {
            vec![AudioFormat::pcm16_24khz()]
        }

        fn available_voices(&self) -> Vec<&str> {
            vec!["Kore"]
        }

        async fn connect(&self, config: RealtimeConfig) -> Result<crate::session::BoxedSession> {
            let (session, server) =
                session_on_loopback(ActivityDetection::from_config(&config)).await;
            tokio::spawn(gemini_live_server(server));
            session.send_setup(self.model_id(), config).await?;
            Ok(Box::new(session))
        }
    }

    async fn gemini_live_server(mut server: ServerEnd) {
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

        let setup = next_frame(&mut server).await;
        let modalities = setup["setup"]["generationConfig"]["responseModalities"].as_array();
        let audio_only = matches!(
            modalities.map(Vec::as_slice),
            Some([only]) if only.as_str().is_some_and(|m| m.eq_ignore_ascii_case("audio"))
        );
        if !audio_only {
            let _ = server
                .close(Some(CloseFrame {
                    code: CloseCode::Invalid,
                    reason: MODALITIES_REFUSED.into(),
                }))
                .await;
            return;
        }
        server.send(Message::Text(r#"{"setupComplete":{}}"#.into())).await.unwrap();
        let turn = next_frame(&mut server).await;
        assert!(turn.get("clientContent").is_some(), "{turn}");
        for frame in [
            r#"{"serverContent":{"modelTurn":{"parts":[{"inlineData":{"mimeType":"audio/pcm;rate=24000","data":"AAABAAIA"}}]}}}"#,
            r#"{"serverContent":{"modelTurn":{"parts":[{"inlineData":{"mimeType":"audio/pcm;rate=24000","data":"AwAEAAUA"}}]}}}"#,
            r#"{"serverContent":{"generationComplete":true}}"#,
            r#"{"serverContent":{"turnComplete":true},"usageMetadata":{"promptTokenCount":155,"responseTokenCount":42,"totalTokenCount":197}}"#,
        ] {
            server.send(Message::Text(frame.into())).await.unwrap();
        }
        let _ = server.close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() })).await;
    }

    /// Runs `agent` once under `Runner` with a text turn; returns what the run yielded and
    /// what the session saved.
    async fn run_agent(
        agent: crate::RealtimeAgent,
    ) -> (Vec<adk_core::Result<adk_core::Event>>, Vec<adk_core::Event>) {
        use adk_session::{CreateRequest, GetRequest, InMemorySessionService, SessionService};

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
        let runner = adk_runner::Runner::builder()
            .app_name("voice-app")
            .agent(Arc::new(agent))
            .session_service(sessions.clone() as Arc<dyn SessionService>)
            .build()
            .unwrap();
        let results: Vec<_> = runner
            .run_str("ana", "s1", adk_core::Content::new("user").with_text("What is two plus two?"))
            .await
            .unwrap()
            .collect()
            .await;
        let saved = sessions
            .get(GetRequest {
                app_name: "voice-app".to_string(),
                user_id: "ana".to_string(),
                session_id: "s1".to_string(),
                num_recent_events: None,
                after: None,
            })
            .await
            .unwrap()
            .events()
            .all();
        (results, saved)
    }

    /// A `RealtimeAgent` built with default settings leaves the modalities to the provider,
    /// so Gemini Live accepts its setup and the spoken reply arrives.
    #[tokio::test]
    async fn a_default_realtime_agent_runs_on_gemini_live() {
        let agent = crate::RealtimeAgent::builder("voice")
            .model(Arc::new(LoopbackGeminiLive))
            .build()
            .unwrap();
        let (results, saved) = run_agent(agent).await;

        assert!(results.iter().all(std::result::Result::is_ok), "{results:?}");
        let audio = |events: &[adk_core::Event], kind: &str| -> Vec<Vec<u8>> {
            events
                .iter()
                .filter(|event| event.author == "voice")
                .filter_map(|event| event.llm_response.content.as_ref())
                .flat_map(|content| &content.parts)
                .filter_map(|part| match part {
                    Part::InlineData { mime_type, data, .. } if mime_type == kind => {
                        Some(data.clone())
                    }
                    _ => None,
                })
                .collect()
        };
        let yielded: Vec<_> = results.into_iter().map(std::result::Result::unwrap).collect();
        let samples = [0, 0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0];
        assert_eq!(audio(&yielded, "audio/pcm").concat(), samples);
        // The session keeps the reply once, as a WAV, and none of its chunks.
        assert_eq!(audio(&saved, "audio/pcm"), Vec::<Vec<u8>>::new());
        let stored = audio(&saved, "audio/wav");
        assert_eq!(stored.len(), 1);
        assert!(stored[0].ends_with(&samples), "{stored:?}");
    }

    /// A setup Gemini Live refuses closes the socket with 1007; the run ends with that error
    /// instead of ending as though the session had finished.
    #[tokio::test]
    async fn a_refused_setup_ends_the_run_with_the_providers_reason() {
        let agent = crate::RealtimeAgent::builder("voice")
            .model(Arc::new(LoopbackGeminiLive))
            .modalities(vec!["text".to_string(), "audio".to_string()])
            .build()
            .unwrap();
        let (results, _) = run_agent(agent).await;

        let errors: Vec<_> = results.iter().filter_map(|result| result.as_ref().err()).collect();
        assert_eq!(errors.len(), 1, "{results:?}");
        assert_eq!(errors[0].code, "model.realtime.session_closed");
        assert_eq!(errors[0].category, adk_core::ErrorCategory::InvalidInput);
        assert!(errors[0].message.contains(&format!("1007:{MODALITIES_REFUSED}")), "{}", errors[0]);
    }

    // ── Session updates on Gemini Live ───────────────────────────────────

    /// A tool turn recorded from Gemini Live: the call, its result, the spoken answer and one
    /// `turnComplete`. Nothing says that a response began.
    const TOOL_TURN: &str = include_str!(
        "../../tests/fixtures/gemini_interactions/legacy_tools_blocking_default_thinking.jsonl"
    );

    /// What the caller's voice adds ahead of a turn.
    const SPOKE: [&str; 2] = [
        r#"{"serverContent":{"speechState":"SPEECH"},"voiceActivity":{"type":"ACTIVITY_START","audioOffset":"1.2s"}}"#,
        r#"{"serverContent":{"speechState":"NON_SPEECH"},"voiceActivity":{"type":"ACTIVITY_END","audioOffset":"3.4s"}}"#,
    ];

    /// The caller speaks over the reply, as recorded.
    const BARGED_IN: [&str; 4] = [
        r#"{"serverContent":{"speechState":"SPEECH"},"voiceActivity":{"type":"ACTIVITY_START","audioOffset":"7.280s"}}"#,
        r#"{"serverContent":{"interrupted":true}}"#,
        r#"{"serverContent":{"turnComplete":true},"usageMetadata":{"totalTokenCount":579}}"#,
        r#"{"serverContent":{"inputTranscription":{"text":"Stop, please. What is 2 + 2?"}}}"#,
    ];

    /// One step of a replayed connection.
    enum Line {
        Says(String),
        /// Waits for the client's tool result.
        AwaitsResult,
        /// Waits for the test.
        AwaitsTest,
    }

    fn says(frames: &[&str]) -> Vec<Line> {
        frames.iter().map(|frame| Line::Says(frame.to_string())).collect()
    }

    /// What the provider said in `recording`, and where it had the client's tool result.
    fn recorded(recording: &str) -> Vec<Line> {
        recording
            .lines()
            .filter_map(|line| {
                let line: Value = serde_json::from_str(line).unwrap();
                let frame = &line["frame"];
                match line["dir"].as_str().unwrap() {
                    "ws.recv" if frame.get("setupComplete").is_none() => {
                        Some(Line::Says(frame.to_string()))
                    }
                    "ws.send" if frame.get("toolResponse").is_some() => Some(Line::AwaitsResult),
                    _ => None,
                }
            })
            .collect()
    }

    /// Replays its lines on the first connection; a later one only takes its setup.
    struct ReplayModel {
        lines: ParkingMutex<Vec<Line>>,
        go_on: Arc<tokio::sync::Notify>,
        /// The setup each connection was opened with.
        setups: Arc<ParkingMutex<Vec<Value>>>,
    }

    #[async_trait]
    impl crate::model::RealtimeModel for ReplayModel {
        fn provider(&self) -> &str {
            "gemini"
        }

        fn model_id(&self) -> &str {
            "models/gemini-live-1"
        }

        fn supported_input_formats(&self) -> Vec<AudioFormat> {
            vec![AudioFormat::pcm16_16khz()]
        }

        fn supported_output_formats(&self) -> Vec<AudioFormat> {
            vec![AudioFormat::pcm16_24khz()]
        }

        fn available_voices(&self) -> Vec<&str> {
            vec!["Kore"]
        }

        async fn connect(&self, config: RealtimeConfig) -> Result<crate::session::BoxedSession> {
            let (session, mut server) =
                session_on_loopback(ActivityDetection::from_config(&config)).await;
            let lines = std::mem::take(&mut *self.lines.lock());
            let (go_on, setups) = (self.go_on.clone(), self.setups.clone());
            tokio::spawn(async move {
                let setup = next_frame(&mut server).await;
                setups.lock().push(setup);
                server.send(Message::Text(r#"{"setupComplete":{}}"#.into())).await.unwrap();
                for line in lines {
                    match line {
                        Line::Says(frame) => {
                            server.send(Message::Text(frame.into())).await.unwrap();
                        }
                        Line::AwaitsResult => {
                            while next_frame(&mut server).await.get("toolResponse").is_none() {}
                        }
                        Line::AwaitsTest => go_on.notified().await,
                    }
                }
                // Open until the client leaves.
                while let Some(Ok(_)) = server.next().await {}
            });
            session.send_setup(self.model_id(), config).await?;
            Ok(Box::new(session))
        }
    }

    #[derive(Default)]
    struct Heard {
        audio: tokio::sync::Notify,
        turns: tokio::sync::Notify,
    }

    #[async_trait]
    impl crate::runner::EventHandler for Heard {
        async fn on_audio(&self, _audio: &[u8], _item_id: &str) -> Result<()> {
            self.audio.notify_one();
            Ok(())
        }
        async fn on_response_done(&self) -> Result<()> {
            self.turns.notify_one();
            Ok(())
        }
    }

    /// The `get_time` tool, which waits for the test before it answers.
    #[derive(Default)]
    struct Clock {
        asked: tokio::sync::Notify,
        answer: tokio::sync::Notify,
    }

    #[async_trait]
    impl crate::runner::ToolHandler for Arc<Clock> {
        async fn execute(&self, _call: &crate::events::ToolCall) -> Result<Value> {
            self.asked.notify_one();
            self.answer.notified().await;
            Ok(json!({ "time": "08:15" }))
        }
    }

    /// A conversation that replays `lines`, read by [`RealtimeRunner::run`].
    ///
    /// [`RealtimeRunner::run`]: crate::RealtimeRunner::run
    struct Conversation {
        runner: Arc<crate::RealtimeRunner>,
        model: Arc<ReplayModel>,
        heard: Arc<Heard>,
        clock: Arc<Clock>,
        reading: tokio::task::JoinHandle<Result<()>>,
    }

    impl Conversation {
        async fn over(lines: Vec<Line>) -> Self {
            let model = Arc::new(ReplayModel {
                lines: ParkingMutex::new(lines),
                go_on: Arc::default(),
                setups: Arc::default(),
            });
            let (heard, clock) = (Arc::new(Heard::default()), Arc::new(Clock::default()));
            let runner = Arc::new(
                crate::RealtimeRunner::builder()
                    .model(model.clone())
                    .event_handler_arc(heard.clone())
                    .tool(crate::config::ToolDefinition::new("get_time"), clock.clone())
                    .build()
                    .unwrap(),
            );
            runner.connect().await.unwrap();
            let reading = tokio::spawn({
                let runner = runner.clone();
                async move { runner.run().await }
            });
            Self { runner, model, heard, clock, reading }
        }

        async fn become_a_pirate(&self) {
            let update = RealtimeConfig::default().with_instruction("You are a pirate.");
            self.runner.update_session(crate::config::SessionUpdateConfig(update)).await.unwrap();
        }

        /// How many connections there were by now.
        fn connections(&self) -> usize {
            self.model.setups.lock().len()
        }

        /// Asserts that a second connection opens, with the new instruction.
        async fn assert_updated(self) {
            within("the update to be applied", async {
                while self.connections() < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                }
            })
            .await;
            let setup = self.model.setups.lock()[1].to_string();
            assert!(setup.contains("You are a pirate."), "{setup}");
            self.reading.abort();
        }
    }

    async fn within(what: &str, future: impl Future<Output = ()>) {
        tokio::time::timeout(std::time::Duration::from_secs(5), future)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// An update made while a tool runs is applied when that turn ends, whether the caller
    /// typed or spoke.
    #[tokio::test]
    async fn an_update_made_during_a_tool_is_applied_when_the_turn_ends() {
        for spoken in [false, true] {
            let mut lines = says(if spoken { &SPOKE } else { &[] });
            lines.extend(recorded(TOOL_TURN));
            let call = Conversation::over(lines).await;
            within("the tool", call.clock.asked.notified()).await;
            call.become_a_pirate().await;
            assert_eq!(call.connections(), 1, "a tool of this connection is running");
            call.clock.answer.notify_one();
            within("the end of the turn", call.heard.turns.notified()).await;
            call.assert_updated().await;
        }
    }

    /// Once the turn is over nothing holds an update back.
    #[tokio::test]
    async fn an_update_made_after_a_tool_turn_is_applied_at_once() {
        for spoken in [false, true] {
            let mut lines = says(if spoken { &SPOKE } else { &[] });
            lines.extend(recorded(TOOL_TURN));
            let call = Conversation::over(lines).await;
            call.clock.answer.notify_one();
            within("the end of the turn", call.heard.turns.notified()).await;
            call.become_a_pirate().await;
            call.assert_updated().await;
        }
    }

    /// The caller speaks over the reply. An update made while the model spoke is applied when
    /// the cut turn ends, and one made after it at once.
    #[tokio::test]
    async fn an_update_around_a_barge_in_is_applied() {
        for during_the_reply in [true, false] {
            let mut lines = says(&[
                r#"{"serverContent":{"modelTurn":{"parts":[{"inlineData":{"mimeType":"audio/pcm;rate=24000","data":"AAAAAAAA"}}],"role":"model"}}}"#,
            ]);
            lines.push(Line::AwaitsTest);
            lines.extend(says(&BARGED_IN));
            let call = Conversation::over(lines).await;
            within("the reply", call.heard.audio.notified()).await;
            if during_the_reply {
                call.become_a_pirate().await;
                assert_eq!(call.connections(), 1, "the model is speaking");
            }
            call.model.go_on.notify_one();
            within("the end of the turn", call.heard.turns.notified()).await;
            if !during_the_reply {
                call.become_a_pirate().await;
            }
            call.assert_updated().await;
        }
    }
}
