//! The GPT-Live client and session over the primary WebSocket.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use adk_core::{GovernanceControl, Receipt};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::StreamExt;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::timeout;
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, header::AUTHORIZATION};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};

use super::OPENAI_LIVE_URL;
use super::config::{LiveAudioFormat, LiveConfig, LiveDelegationMode};
use super::decisions::{
    DEFAULT_DECISIONS_MODEL, DecisionSets, TranscriptTrigger, modality_usage, triggers_wire,
};
use super::events::{
    CloseReason, LiveContext, LiveEvent, LiveSessionInfo, LiveUsage, ParseContext, parse,
    parse_frame,
};
use super::meter::LiveMeter;
use super::sideband::EventIds;
use super::tap::{LiveSubscription, Tap};
use super::tokens::{APPEND_TOKEN_LIMIT, estimate_tokens};
use crate::error::{RealtimeError, Result};
use crate::openai::session::{
    CLOSE_GRACE, OUTBOUND_CAPACITY, WsSource, shutdown_writer, writer_loop,
};
use crate::telephony::CallFreezeGuard;

/// Largest frame accepted in either direction. A 30 s fixture is 1.92 MB of base64.
const FRAME_LIMIT: usize = 4_000_000;
/// Bound on the WebSocket handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
/// Bound on the wait for `session.started` after `session.start`.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(12);
/// Bound on a send waiting for queue space; a queue full this long means a stalled peer.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
/// Delegation IDs a session remembers for routing results.
const DELEGATION_MEMORY: usize = 256;
/// Most characters of an `event_id` or a `delegation_id`.
const ID_LIMIT: usize = 512;
/// Most bytes of a fixture clip: 30 s of 24 kHz PCM16, 1,920,000 characters of base64.
const FIXTURE_LIMIT: usize = 30 * 24_000 * 2;
/// How long a session asked to close after a refused minute or a freeze has to report
/// `session.closed` before its transport is stopped.
const CLOSE_DEADLINE: Duration =
    if cfg!(test) { Duration::from_millis(400) } else { Duration::from_secs(10) };

/// Opens GPT-Live sessions (`/v1/live/sessions`) for one API key.
///
/// The key stays on the server: a browser joins a session the server created, never with the
/// key itself.
///
/// # Example
///
/// ```no_run
/// use adk_realtime::openai::live::{LiveConfig, LiveEvent, LiveSessions, OPENAI_LIVE_EU_URL};
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let sessions = LiveSessions::new(std::env::var("OPENAI_API_KEY")?)
///     .with_base_url(OPENAI_LIVE_EU_URL);
/// let live = sessions.connect(LiveConfig::new("Be brief.").with_model("gpt-live-1.1")).await?;
/// live.append_audio(&[0; 4_800]).await?;
/// while let Ok(event) = live.next_event().await {
///     if let LiveEvent::OutputAudio { delta } = event {
///         let _ = delta; // play in order
///     }
/// }
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct LiveSessions {
    api_key: SecretString,
    base_url: String,
}

impl std::fmt::Debug for LiveSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSessions").field("base_url", &self.base_url).finish_non_exhaustive()
    }
}

impl LiveSessions {
    /// A client for `api_key` on [`OPENAI_LIVE_URL`].
    pub fn new(api_key: impl Into<String>) -> Self {
        Self { api_key: SecretString::from(api_key.into()), base_url: OPENAI_LIVE_URL.to_string() }
    }

    /// Sets the sessions endpoint, such as [`OPENAI_LIVE_EU_URL`](super::OPENAI_LIVE_EU_URL)
    /// for EU data residency. A trailing slash is ignored.
    #[must_use]
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into().trim_end_matches('/').to_string();
        self
    }

    pub(super) fn api_key(&self) -> Result<&str> {
        let key = self.api_key.expose_secret();
        if key.trim().is_empty() {
            return Err(RealtimeError::AuthError("set an OpenAI API key for GPT-Live".into()));
        }
        Ok(key)
    }

    /// The sessions endpoint.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Opens a session on the primary WebSocket and waits for `session.started`.
    ///
    /// # Errors
    ///
    /// - [`RealtimeError::ConfigError`] when `config` holds a value the API refuses, checked
    ///   before connecting.
    /// - [`RealtimeError::AuthError`] when the API key is empty.
    /// - [`RealtimeError::ConnectionError`] when the handshake fails, with its HTTP status.
    /// - [`RealtimeError::ServerError`] when Live refuses `session.start`, with the provider's
    ///   code and the field it names.
    /// - [`RealtimeError::Timeout`] when the handshake or `session.started` takes over 12 s.
    pub async fn connect(&self, config: LiveConfig) -> Result<LiveSession> {
        let start = config.start_event()?;
        if self.is_residency_host() && config.model() == "gpt-live-1.2" {
            tracing::warn!(
                model = config.model(),
                "openai documents live data residency for gpt-live-1 and gpt-live-1.1 only; set gpt-live-1.1 for a residency deployment"
            );
        }
        let shape = Shape { format: config.audio_format(), delegation: config.delegation().kind() };
        let session = self.open(&self.base_url, start, shape).await?;
        session.remember_decisions(DecisionSets::from_config(&config));
        Ok(session)
    }

    fn is_residency_host(&self) -> bool {
        let host = self.base_url.split("://").nth(1).unwrap_or_default();
        host.starts_with("us.api.") || host.starts_with("eu.api.")
    }

    pub(crate) async fn open(&self, url: &str, start: Value, shape: Shape) -> Result<LiveSession> {
        let mut transport = self.socket(url).await?;
        let started = async {
            transport
                .outbound
                .send(Message::Text(start.to_string().into()))
                .await
                .map_err(|_| RealtimeError::SessionClosed)?;
            await_started(&mut transport.source).await
        };
        let info = match timeout(STARTUP_TIMEOUT, started).await {
            Ok(Ok(info)) => info,
            Ok(Err(error)) => {
                transport.abort.abort();
                return Err(error);
            }
            Err(_) => {
                transport.abort.abort();
                return Err(RealtimeError::Timeout("waiting for session.started".into()));
            }
        };
        tracing::debug!(session.id = %info.id, "gpt-live session started");
        // The echo is authoritative, which matters for a fork that inherits its source's.
        let shape = Shape {
            format: info.audio_format.unwrap_or(shape.format),
            delegation: match info.delegation_type.as_deref() {
                Some("client") => "client",
                Some("responses") => "responses",
                Some("decisions") => "decisions",
                _ => shape.delegation,
            },
        };
        Ok(LiveSession::new(transport, info, shape, None))
    }

    /// Opens an authenticated socket to `url` with its writer running.
    pub(crate) async fn socket(&self, url: &str) -> Result<Transport> {
        let key = self.api_key()?;
        adk_core::ensure_crypto_provider();
        let mut request = url
            .into_client_request()
            .map_err(|_| RealtimeError::config(format!("invalid GPT-Live URL {url}")))?;
        let mut auth = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| {
            RealtimeError::AuthError("the API key is not a valid header value".into())
        })?;
        auth.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, auth);
        let limits = WebSocketConfig::default()
            .max_message_size(Some(FRAME_LIMIT))
            .max_frame_size(Some(FRAME_LIMIT));
        let (ws, _) =
            timeout(CONNECT_TIMEOUT, connect_async_with_config(request, Some(limits), true))
                .await
                .map_err(|_| RealtimeError::Timeout("opening the GPT-Live socket".into()))?
                .map_err(|error| match error {
                    tungstenite::Error::Http(response) => RealtimeError::connection(format!(
                        "GPT-Live handshake failed with HTTP {}",
                        response.status()
                    )),
                    _ => RealtimeError::connection(
                        "GPT-Live handshake failed; check the network and TLS",
                    ),
                })?;
        let (sink, source) = ws.split();
        let connected = Arc::new(AtomicBool::new(true));
        let (outbound, queue) = mpsc::channel(OUTBOUND_CAPACITY);
        let (close, close_signal) = oneshot::channel();
        let writer = tokio::spawn(writer_loop(sink, queue, close_signal, Arc::clone(&connected)));
        let abort = writer.abort_handle();
        Ok(Transport { outbound, connected, close, writer, abort, source })
    }
}

/// An open socket: its reader, and the queue, state and handles of its writer.
pub(crate) struct Transport {
    outbound: mpsc::Sender<Message>,
    connected: Arc<AtomicBool>,
    close: oneshot::Sender<()>,
    writer: JoinHandle<()>,
    abort: AbortHandle,
    source: WsSource,
}

/// Reads frames until `session.started`, turning a startup `error` into an `Err`.
async fn await_started(source: &mut WsSource) -> Result<LiveSessionInfo> {
    loop {
        match source.next().await {
            Some(Ok(Message::Text(text))) => match parse(&text, false)? {
                LiveEvent::Started { session } => return Ok(session),
                LiveEvent::Error { code, param, .. } => {
                    let field = param.map(|p| format!(" at {p}")).unwrap_or_default();
                    return Err(RealtimeError::ServerError {
                        message: format!(
                            "GPT-Live refused session.start{field}; check the model, voice and session fields"
                        ),
                        code,
                    });
                }
                LiveEvent::Closed { reason, .. } => {
                    return Err(RealtimeError::connection(format!(
                        "GPT-Live closed the session before it started ({})",
                        reason.map_or("unknown", CloseReason::as_str)
                    )));
                }
                _ => {}
            },
            Some(Ok(Message::Close(_))) | None => {
                return Err(RealtimeError::connection(
                    "GPT-Live closed the socket before session.started",
                ));
            }
            Some(Err(_)) => return Err(RealtimeError::connection("GPT-Live socket read failed")),
            Some(Ok(_)) => {}
        }
    }
}

/// The delegation type of a sideband, which does not learn it.
pub(crate) const UNKNOWN_DELEGATION: &str = "unknown";

/// What a session fixed at startup and its commands are checked against.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Shape {
    pub(crate) format: LiveAudioFormat,
    /// The delegation mode's wire name.
    pub(crate) delegation: &'static str,
}

/// How a session ended, once it has.
#[derive(Debug, Default)]
struct Ending {
    reason: Option<CloseReason>,
    usage: Option<LiveUsage>,
}

/// The sending half of a session's socket and its state, shared with the tasks that close the
/// session on a refused minute or a freeze.
pub(crate) struct Link {
    outbound: mpsc::Sender<Message>,
    connected: Arc<AtomicBool>,
    closing: AtomicBool,
    ended: AtomicBool,
    close: Mutex<Option<oneshot::Sender<()>>>,
    writer: Mutex<Option<JoinHandle<()>>>,
    abort: AbortHandle,
}

impl Link {
    /// Sends `session.close` once.
    async fn request_close(&self) -> Result<()> {
        if self.ended.load(Ordering::SeqCst) || self.closing.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.enqueue(Message::Text(json!({ "type": "session.close" }).to_string().into())).await
    }

    async fn enqueue(&self, message: Message) -> Result<()> {
        if self.ended.load(Ordering::SeqCst) || !self.connected.load(Ordering::SeqCst) {
            return Err(RealtimeError::SessionClosed);
        }
        timeout(SEND_TIMEOUT, self.outbound.send(message))
            .await
            .map_err(|_| RealtimeError::Timeout("the GPT-Live outbound queue stalled".into()))?
            .map_err(|_| RealtimeError::SessionClosed)
    }

    /// Stops the writer, which closes the socket, waiting at most five seconds.
    async fn shutdown(&self) -> Result<()> {
        shutdown_writer(&self.close, &self.writer, CLOSE_GRACE).await
    }
}

/// What outlives one socket of a session. A sideband's attaches share it, since the session
/// goes on when a sideband drops; a WebSocket session has its own.
#[derive(Default)]
pub(crate) struct SessionMemory {
    /// On a sideband, the event IDs already delivered.
    delivered: std::sync::Mutex<EventIds>,
    /// The delegations the session created, newest last.
    delegations: std::sync::Mutex<VecDeque<String>>,
    /// Whether the caller shares video, as last reported, for repeating on resume.
    sharing: std::sync::Mutex<Sharing>,
    meter: std::sync::OnceLock<Arc<LiveMeter>>,
    /// Serialises attaching a meter, so two attaches cannot both start one.
    attaching: Mutex<()>,
    /// A sideband's meter, started on its first attach.
    pending_meter: std::sync::Mutex<Option<LiveMeter>>,
    /// The socket that attached last, which a refusal asks to close.
    link: std::sync::Mutex<Weak<Link>>,
    /// Set once the session ended: `session.closed` was read, or a WebSocket session's
    /// socket dropped.
    closed: AtomicBool,
    /// On a sideband, the client a session that ignores `session.close` is hung up through,
    /// since closing the sideband's own socket leaves the session running.
    hang_up: Option<LiveSessions>,
}

impl std::fmt::Debug for SessionMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionMemory")
            .field("meter", &self.meter.get())
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl SessionMemory {
    /// The memory a sideband's attaches share; a session ignoring `session.close` is hung up
    /// through `sessions`.
    pub(crate) fn sideband(sessions: LiveSessions) -> Self {
        Self { hang_up: Some(sessions), ..Self::default() }
    }

    /// Keeps `meter` to start on the sideband's first attach.
    pub(crate) fn keep_meter(&self, meter: LiveMeter) {
        *self.pending_meter.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(meter);
    }

    /// The session's meter, once one is attached.
    pub(crate) fn meter(&self) -> Option<&Arc<LiveMeter>> {
        self.meter.get()
    }

    fn link(&self) -> Option<Arc<Link>> {
        self.link.lock().unwrap_or_else(std::sync::PoisonError::into_inner).upgrade()
    }

    /// Once `meter` refuses, asks the attached socket to close, and stops the session when
    /// it has not ended after [`CLOSE_DEADLINE`]: a WebSocket session by closing its socket, a
    /// sideband's by hanging it up. The task holds the memory weakly, so it ends with it.
    fn watch_refusal(self: &Arc<Self>, meter: &LiveMeter, session_id: String) {
        let mut refusals = meter.refusals();
        let memory = Arc::downgrade(self);
        tokio::spawn(async move {
            if refusals.wait_for(Option::is_some).await.is_err() {
                return;
            }
            drop(refusals);
            let Some(memory) = memory.upgrade() else { return };
            if let Some(link) = memory.link() {
                let _ = link.request_close().await;
            }
            tokio::time::sleep(CLOSE_DEADLINE).await;
            if memory.closed.load(Ordering::SeqCst) {
                return;
            }
            tracing::error!(session.id = %session_id, "gpt-live session did not close after refused spend; stopping it");
            memory.stop(&session_id).await;
            if let Some(meter) = memory.meter.get() {
                meter.finish(None).await;
            }
        });
    }

    /// Stops the session: closes the attached socket, and hangs up a sideband's session,
    /// which its socket does not end.
    async fn stop(&self, session_id: &str) {
        if let Some(link) = self.link() {
            if let Err(error) = link.shutdown().await {
                tracing::warn!(session.id = %session_id, error.kind = error.kind(), "gpt-live socket abandoned");
            }
            link.abort.abort();
        }
        if let Some(sessions) = &self.hang_up
            && let Err(error) = sessions.hang_up_call(session_id).await
        {
            tracing::error!(session.id = %session_id, error = %error, "gpt-live session could not be hung up");
        }
    }
}

/// A GPT-Live session on the primary WebSocket.
///
/// One task reads events with [`next_event`](Self::next_event) while others send: a dedicated
/// writer owns the socket's sink, so no send waits on another. Stream input audio
/// continuously, silence included; Live takes turns on its own and has no commit. Dropping
/// the session aborts its transport.
///
/// To end the session with confirmed usage, call [`request_close`](Self::request_close), read
/// events until [`LiveEvent::Closed`], then [`close`](Self::close).
pub struct LiveSession {
    info: LiveSessionInfo,
    shape: Shape,
    link: Arc<Link>,
    source: Mutex<WsSource>,
    tap: Tap,
    ending: std::sync::Mutex<Ending>,
    memory: Arc<SessionMemory>,
    /// Whether this socket is a sideband on a session another transport carries.
    sideband: bool,
    /// The questions `decision.event`s answer.
    decisions: std::sync::Mutex<DecisionSets>,
}

/// The video-sharing state the session told Live, and whether a change on standby still has
/// to be repeated when the session resumes.
#[derive(Debug, Default)]
struct Sharing {
    on: Option<bool>,
    paused: bool,
    repeat_on_resume: bool,
}

/// The silent instructions the live-conversations guide sends when sharing stops and resumes.
const SHARING_STOPPED: &str = "The camera is off. Treat earlier images as history, not as what \
     the caller shows now. Don't announce this change.";
const SHARING_RESUMED: &str = "Sharing has resumed. Use the current images for what the caller \
     shows now. Don't announce this change.";

impl std::fmt::Debug for LiveSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSession")
            .field("id", &self.info.id)
            .field("model", &self.info.model)
            .field("ended", &self.link.ended.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl LiveSession {
    /// A session on `transport`; with `sideband`, a sideband sharing what every attach of the
    /// same [`LiveSideband`](super::LiveSideband) shares.
    pub(crate) fn new(
        transport: Transport,
        info: LiveSessionInfo,
        shape: Shape,
        sideband: Option<Arc<SessionMemory>>,
    ) -> Self {
        let Transport { outbound, connected, close, writer, abort, source } = transport;
        let link = Link {
            outbound,
            connected,
            closing: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            close: Mutex::new(Some(close)),
            writer: Mutex::new(Some(writer)),
            abort,
        };
        let link = Arc::new(link);
        let memory = sideband.clone().unwrap_or_default();
        *memory.link.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Arc::downgrade(&link);
        Self {
            info,
            shape,
            link,
            source: Mutex::new(source),
            tap: Tap::default(),
            ending: std::sync::Mutex::new(Ending::default()),
            sideband: sideband.is_some(),
            memory,
            decisions: std::sync::Mutex::new(DecisionSets::default()),
        }
    }

    /// Sets the questions `decision.event`s are read against.
    pub(crate) fn remember_decisions(&self, sets: DecisionSets) {
        *self.decisions.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = sets;
    }

    /// The session's ID.
    pub fn id(&self) -> &str {
        &self.info.id
    }

    /// Whether this is a sideband attached to a session another transport carries
    /// ([`LiveSideband`](super::LiveSideband)).
    pub fn is_sideband(&self) -> bool {
        self.sideband
    }

    fn refuse_audio_on_sideband(&self) -> Result<()> {
        if self.is_sideband() {
            return Err(RealtimeError::config(
                "a GPT-Live sideband carries no audio; send it on the session's own transport",
            ));
        }
        Ok(())
    }

    /// What `session.started` reported.
    pub fn info(&self) -> &LiveSessionInfo {
        &self.info
    }

    /// Why the session ended: the reason `session.closed` gave, or
    /// [`CloseReason::ConnectionLost`] when the socket closed first. `None` while it runs.
    pub fn close_reason(&self) -> Option<CloseReason> {
        self.ending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).reason
    }

    /// The final usage `session.closed` confirmed. `None` until then, and for good when the
    /// socket closed first, in which case the final usage is unconfirmed.
    pub fn final_usage(&self) -> Option<LiveUsage> {
        self.ending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).usage
    }

    /// Whether this socket ended: it read `session.closed`, or it dropped.
    pub(crate) fn has_ended(&self) -> bool {
        self.link.ended.load(Ordering::SeqCst)
    }

    /// Whether this socket saw the session end: it read `session.closed`, or it is a
    /// WebSocket session's own socket and dropped.
    fn saw_the_end(&self) -> bool {
        self.has_ended() && self.memory.closed.load(Ordering::SeqCst)
    }

    /// Whether the session can still take commands.
    pub fn is_open(&self) -> bool {
        self.link.connected.load(Ordering::SeqCst)
            && !self.link.closing.load(Ordering::SeqCst)
            && !self.link.ended.load(Ordering::SeqCst)
    }

    /// The session's audio format, in and out.
    pub fn audio_format(&self) -> LiveAudioFormat {
        self.shape.format
    }

    /// Queues one block of input audio in the session's format, up to one second. Pace input
    /// in real time, silence included.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::AudioFormatError`] for an empty block, one that splits a sample, or
    /// one over a second; [`RealtimeError::ConfigError`] on a sideband;
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn append_audio(&self, audio: &[u8]) -> Result<()> {
        self.refuse_audio_on_sideband()?;
        let format = self.shape.format;
        let per_second = format.sample_rate() as usize * format.bytes_per_sample();
        if audio.is_empty()
            || !audio.len().is_multiple_of(format.bytes_per_sample())
            || audio.len() > per_second
        {
            return Err(RealtimeError::audio(format!(
                "send 1 to {} whole samples of {format:?} audio per GPT-Live block",
                format.sample_rate()
            )));
        }
        self.send(json!({ "type": "session.input_audio.append", "audio": STANDARD.encode(audio) }))
            .await
    }

    /// Queues a context append and returns its event ID, which the matching
    /// [`LiveEvent::Appended`] or [`LiveEvent::Error`] carries as `client_event_id`.
    ///
    /// `delegation_id` ties the append to one delegated task; `None` makes it session-wide.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] when the content is empty (allowed for
    /// [`LiveContext::Thinking`] only, see [`suppress_acknowledgement`](Self::suppress_acknowledgement)),
    /// when its estimated size passes 500 tokens ([`estimate_tokens`]), or when the delegation
    /// ID is empty or over 512 characters.
    pub async fn append_context(
        &self,
        kind: LiveContext,
        content: &str,
        delegation_id: Option<&str>,
    ) -> Result<String> {
        self.append_context_with_event_id(kind, content, delegation_id, None).await
    }

    /// As [`append_context`](Self::append_context), with the caller's own event ID (1–512
    /// characters) instead of a generated one, so a retry or a sideband replay can be matched.
    ///
    /// # Errors
    ///
    /// As [`append_context`](Self::append_context), and [`RealtimeError::ConfigError`] for an
    /// event ID out of range or a delegation ID under Responses delegation, which the API
    /// refuses.
    pub async fn append_context_with_event_id(
        &self,
        kind: LiveContext,
        content: &str,
        delegation_id: Option<&str>,
        event_id: Option<&str>,
    ) -> Result<String> {
        if content.trim().is_empty() && kind != LiveContext::Thinking {
            return Err(RealtimeError::config(
                "a GPT-Live commentary or instructions append needs content",
            ));
        }
        let tokens = estimate_tokens(content);
        if tokens > APPEND_TOKEN_LIMIT {
            return Err(RealtimeError::config(format!(
                "the append is an estimated {tokens} tokens; GPT-Live takes at most {APPEND_TOKEN_LIMIT} per append, so summarize it or split it over several appends"
            )));
        }
        if let Some(id) = delegation_id {
            if self.shape.delegation == "responses" {
                return Err(RealtimeError::config(
                    "GPT-Live refuses a delegation ID under Responses delegation; send the append session-wide",
                ));
            }
            check_id("delegation ID", id)?;
        }
        let event_id = event_id_or_new(event_id)?;
        self.send(json!({
            "type": kind.append_type(),
            "event_id": event_id,
            "content": content,
            "delegation_id": delegation_id,
        }))
        .await?;
        Ok(event_id)
    }

    /// Mutes input: Live hears silence until [`unmute_input`](Self::unmute_input) and keeps
    /// talking. Returns the event ID [`LiveEvent::InputMuted`] carries. A muted session is
    /// billed as active.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn mute_input(&self) -> Result<String> {
        self.command(json!({ "type": "session.input_audio.mute" })).await
    }

    /// Unmutes input. Returns the event ID [`LiveEvent::InputUnmuted`] carries.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn unmute_input(&self) -> Result<String> {
        self.command(json!({ "type": "session.input_audio.unmute" })).await
    }

    /// Plays a recorded clip verbatim: mono 24 kHz PCM16, at most 30 seconds. Live validates
    /// it, interrupts its own speech, and mutes input while it plays; one clip plays at a
    /// time. Returns the event ID [`LiveEvent::FixturePlaying`] and
    /// [`LiveEvent::FixturePlayed`] carry.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::AudioFormatError`] for an empty clip, one that splits a sample, or
    /// one over 30 seconds (1,920,000 characters of base64); [`RealtimeError::ConfigError`] on
    /// a sideband.
    pub async fn play_fixture(&self, pcm: &[u8]) -> Result<String> {
        self.refuse_audio_on_sideband()?;
        if pcm.is_empty() || !pcm.len().is_multiple_of(2) || pcm.len() > FIXTURE_LIMIT {
            return Err(RealtimeError::audio(
                "a GPT-Live fixture is 1 to 720,000 whole samples (30 s) of 24 kHz PCM16",
            ));
        }
        self.command(
            json!({ "type": "session.output_audio.fixture.play", "audio": STANDARD.encode(pcm) }),
        )
        .await
    }

    /// Replaces the delegation settings (`session.update`). The mode itself is fixed: the
    /// update keeps the session's delegation type. Returns the event ID
    /// [`LiveEvent::Updated`] carries; Responses settings are validated after the update, so
    /// a [`LiveEvent::Error`] with `responses_validation_failed` can follow, and Live keeps
    /// the new settings regardless. Replacing MCP tools needs their credentials again.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] for another delegation type, an invalid setting, or a
    /// Responses backend that sets [`include_input_audio`](super::ResponsesBackend::include_input_audio),
    /// which is fixed at creation.
    pub async fn update_delegation(&self, delegation: &LiveDelegationMode) -> Result<String> {
        if self.shape.delegation != UNKNOWN_DELEGATION && delegation.kind() != self.shape.delegation
        {
            return Err(RealtimeError::config(format!(
                "the session uses {} delegation, which is fixed; start a new session for {} delegation",
                self.shape.delegation,
                delegation.kind()
            )));
        }
        if let LiveDelegationMode::Responses(backend) = delegation {
            backend.check_unchanged_input_audio("a delegation update")?;
        }
        let event_id = self
            .command(json!({
                "type": "session.update",
                "session": { "delegation": delegation.to_wire()? },
            }))
            .await?;
        self.decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_delegation(delegation);
        Ok(event_id)
    }

    /// Replaces the transcript triggers (`session.update`); an empty list removes them.
    /// Returns the event ID [`LiveEvent::Updated`] carries.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] for more than two triggers, two on one transcript, or
    /// questions Live refuses.
    pub async fn set_triggers(&self, triggers: &[TranscriptTrigger]) -> Result<String> {
        let event_id = self
            .command(json!({
                "type": "session.update",
                "session": { "triggers": triggers_wire(triggers)? },
            }))
            .await?;
        self.decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_triggers(triggers);
        Ok(event_id)
    }

    /// Sends DTMF tones on the SIP call this sideband is attached to, one
    /// `transport.dtmf.send` per tone sent back to back, and returns their event IDs. Live
    /// paces the tones it plays; [`LiveEvent::CallProgress`] reports each tone as sent.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] on a session that is not a sideband, since Live takes
    /// DTMF only on a SIP call's sideband; [`RealtimeError::SessionClosed`] once it is closing,
    /// before any tone was sent; [`RealtimeError::ProviderError`] naming the event IDs of the
    /// tones already sent when a later one fails, since those tones play anyway.
    pub async fn send_dtmf(&self, tones: &crate::telephony::DtmfTones) -> Result<Vec<String>> {
        if !self.is_sideband() {
            return Err(RealtimeError::config(
                "GPT-Live takes DTMF on a SIP call's sideband; attach a LiveSideband to the call",
            ));
        }
        let mut sent = Vec::with_capacity(tones.as_str().len());
        for tone in tones.as_str().chars() {
            let event = json!({ "type": "transport.dtmf.send", "event": tone.to_string() });
            match self.command(event).await {
                Ok(event_id) => sent.push(event_id),
                Err(error) if sent.is_empty() => return Err(error),
                Err(error) => {
                    return Err(RealtimeError::provider(format!(
                        "GPT-Live took {} of {} DTMF tones ({}) before failing: {error}",
                        sent.len(),
                        tones.as_str().len(),
                        sent.join(", ")
                    )));
                }
            }
        }
        Ok(sent)
    }

    /// Queues an input item for the Responses backend (`response.item.create`), such as the
    /// `function_call_output` answering a call the backend left to the client, and returns its
    /// event ID. The backend reads it on the next `response.create`
    /// ([`force_delegation`](Self::force_delegation)).
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] when the item is not an object with a `type`, or when
    /// the session uses another delegation type; [`RealtimeError::SessionClosed`] once the
    /// session is closing.
    pub async fn create_response_item(&self, item: Value) -> Result<String> {
        if !matches!(self.shape.delegation, "responses" | UNKNOWN_DELEGATION) {
            return Err(RealtimeError::config(format!(
                "the session uses {} delegation; response.item.create needs Responses delegation",
                self.shape.delegation
            )));
        }
        if item.get("type").and_then(Value::as_str).is_none() {
            return Err(RealtimeError::config("a Responses input item is an object with a type"));
        }
        // The notes document the event and its item types, not the field that carries the
        // item; `item` follows every other `*.item.create` event of OpenAI's realtime APIs.
        self.command(json!({ "type": "response.item.create", "item": item })).await
    }

    /// Asks Live to delegate now (`response.create`), as when a trigger says the caller wants
    /// something done that Live would otherwise answer itself, or lets a waiting Responses
    /// delegation continue once every output it needs is queued. Returns the event ID.
    /// [`ForceDelegation`](super::ForceDelegation) decides when, at most once per utterance.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn force_delegation(&self) -> Result<String> {
        self.command(json!({ "type": "response.create" })).await
    }

    /// Asks Decisions the configured questions now, over the conversation so far
    /// (`decision.create`). Returns the event's ID, new for every call since Live refuses a
    /// reused one; the answers arrive as a [`LiveEvent::Decision`].
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn create_decision(&self) -> Result<String> {
        self.command(json!({ "type": "decision.create" })).await
    }

    /// Tells Live that the caller started or stopped sharing video, with the silent
    /// `session.instructions.append` the live-conversations guide recommends, and starts or
    /// stops an attached [`LiveMeter`]'s video clock, since Live reports no video time.
    /// Returns the event ID.
    ///
    /// Video is an H.264 track the browser negotiated when the session was created
    /// ([`WebRtcOffer`](super::WebRtcOffer)); call this when the page attaches a track to its
    /// video sender or detaches it. A change made on standby ([`LiveEvent::Paused`]) is sent
    /// again when the session resumes.
    ///
    /// # Errors
    ///
    /// As [`append_context`](Self::append_context).
    pub async fn video_sharing_changed(&self, on: bool) -> Result<String> {
        {
            let mut sharing =
                self.memory.sharing.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            sharing.on = Some(on);
            sharing.repeat_on_resume = sharing.paused;
        }
        let event_id = self.append_sharing(on).await?;
        // The clock moves once Live was told, so a refused append bills no video.
        if let Some(meter) = self.memory.meter.get() {
            meter.video_sharing(on).await;
        }
        Ok(event_id)
    }

    async fn append_sharing(&self, on: bool) -> Result<String> {
        let content = if on { SHARING_RESUMED } else { SHARING_STOPPED };
        self.append_context(LiveContext::Instructions, content, None).await
    }

    /// Follows standby, and repeats on resume a sharing change made on standby.
    async fn follow_standby(&self, event: &LiveEvent) {
        let repeat = {
            let mut sharing =
                self.memory.sharing.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match event {
                LiveEvent::Paused => {
                    sharing.paused = true;
                    None
                }
                LiveEvent::Resumed => {
                    sharing.paused = false;
                    std::mem::take(&mut sharing.repeat_on_resume).then_some(sharing.on).flatten()
                }
                _ => None,
            }
        };
        if let Some(on) = repeat
            && let Err(error) = self.append_sharing(on).await
        {
            tracing::warn!(session.id = %self.info.id, error.kind = error.kind(), "video sharing state not repeated");
        }
    }

    /// Sends a command with a generated event ID and returns the ID.
    async fn command(&self, mut payload: Value) -> Result<String> {
        let event_id = event_id_or_new(None)?;
        payload["event_id"] = json!(event_id);
        self.send(payload).await?;
        Ok(event_id)
    }

    /// Sends an empty thinking append, which cancels a pending automatic acknowledgement.
    /// Any thinking or commentary append cancels every pending acknowledgement.
    ///
    /// # Errors
    ///
    /// As [`append_context`](Self::append_context).
    pub async fn suppress_acknowledgement(&self, delegation_id: Option<&str>) -> Result<String> {
        self.append_context(LiveContext::Thinking, "", delegation_id).await
    }

    /// Reads the next server event.
    ///
    /// A nonfatal [`LiveEvent::Error`] leaves the session open. After [`LiveEvent::Closed`],
    /// or when the socket closes, further reads return [`RealtimeError::SessionClosed`].
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session ended;
    /// [`RealtimeError::ConnectionError`] when the socket fails;
    /// [`RealtimeError::MessageError`] for a frame that is not a typed JSON event;
    /// [`RealtimeError::SpendRefused`] in place of every event but [`LiveEvent::Closed`] once
    /// an attached [`LiveMeter`] was refused spend, while the session closes.
    pub async fn next_event(&self) -> Result<LiveEvent> {
        let (event, decision) = match self.read_event().await {
            Ok((event, decision)) => (Ok(event), decision),
            Err(error) => (Err(error), None),
        };
        if let Ok(event @ (LiveEvent::Paused | LiveEvent::Resumed)) = &event {
            self.follow_standby(event).await;
        }
        let Some(meter) = self.memory.meter.get() else { return event };
        if let Ok(LiveEvent::UsageUpdated { usage, .. }) = &event {
            // A refusal reaches the reader below, and the session's watcher closes it.
            let _ = meter.observe(usage).await;
        }
        if let Some(receipt) = decision {
            meter.record_decision(&receipt).await;
        }
        // Finished by the socket that saw the end, which holds the final usage.
        if self.saw_the_end() {
            meter.finish(self.final_usage()).await;
        }
        match (event, meter.refused_error()) {
            (Ok(LiveEvent::Closed { reason, usage, session }), _) => {
                Ok(LiveEvent::Closed { reason, usage, session })
            }
            (Ok(_), Some(refused)) => {
                let _ = self.link.request_close().await;
                Err(refused)
            }
            (event, _) => event,
        }
    }

    /// Whether this session created delegation `delegation_id`, among its last 256.
    pub fn knows_delegation(&self, delegation_id: &str) -> bool {
        self.memory
            .delegations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|id| id == delegation_id)
    }

    /// Sends the result of a delegated task as a commentary append and returns its event ID.
    ///
    /// A result for a delegation this session created goes with its delegation ID. A late
    /// result for a delegation of an earlier session, such as one that ended before a
    /// [`reconnect`](LiveSessions::reconnect), goes session-wide (`delegation_id: null`),
    /// since this session has no such delegation; so does every result under Responses
    /// delegation.
    ///
    /// # Errors
    ///
    /// As [`append_context`](Self::append_context).
    pub async fn append_result(&self, delegation_id: &str, content: &str) -> Result<String> {
        let routed = matches!(self.shape.delegation, "client" | "decisions" | UNKNOWN_DELEGATION)
            && self.knows_delegation(delegation_id);
        if !routed {
            tracing::debug!(session.id = %self.info.id, "gpt-live result re-routed session-wide");
        }
        self.append_context(LiveContext::Commentary, content, routed.then_some(delegation_id)).await
    }

    /// Meters the session's time with `meter` from now on ([`LiveMeter`]).
    ///
    /// On a sideband the meter belongs to the session, not to this socket: every attach of
    /// the same [`LiveSideband`](super::LiveSideband) shares it, and
    /// [`LiveSideband::with_meter`](super::LiveSideband::with_meter) attaches one on the
    /// first attach.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SpendRefused`] when the first minute is refused, after which the
    /// session is closing and every read returns the refusal;
    /// [`RealtimeError::ConfigError`] when the session already has a meter.
    pub async fn attach_meter(&self, meter: LiveMeter) -> Result<()> {
        let _attaching = self.memory.attaching.lock().await;
        if self.memory.meter.get().is_some() {
            return Err(RealtimeError::config("the GPT-Live session already has a meter"));
        }
        let meter = Arc::new(meter);
        let started = meter.start(&self.info.id, self.info.model.as_deref()).await;
        // Kept even when refused, so the session cannot go on unmetered.
        self.memory.watch_refusal(&meter, self.info.id.clone());
        let _ = self.memory.meter.set(meter);
        if started.is_err() {
            let _ = self.link.request_close().await;
        }
        started
    }

    /// Attaches the meter a sideband kept for its first attach.
    pub(crate) async fn attach_kept_meter(&self) -> Result<()> {
        let kept = self
            .memory
            .pending_meter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        match kept {
            Some(meter) => self.attach_meter(meter).await,
            None => Ok(()),
        }
    }

    /// The meter the session's time is metered with, once one is attached.
    pub fn meter(&self) -> Option<&Arc<LiveMeter>> {
        self.memory.meter()
    }

    /// Reads the next event, with the receipt of a decision Live asked whose questions this
    /// session does not know, which reads as [`LiveEvent::Other`] but still billed tokens.
    async fn read_event(&self) -> Result<(LiveEvent, Option<Receipt>)> {
        if self.link.ended.load(Ordering::SeqCst) {
            return Err(RealtimeError::SessionClosed);
        }
        let mut source = self.source.lock().await;
        // Another reader may have seen the end while this one waited for the lock.
        if self.link.ended.load(Ordering::SeqCst) {
            return Err(RealtimeError::SessionClosed);
        }
        loop {
            match source.next().await {
                Some(Ok(Message::Text(text))) => {
                    let frame = {
                        let decisions = self
                            .decisions
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let context = ParseContext {
                            started: true,
                            sideband: self.is_sideband(),
                            decisions: Some(&*decisions),
                        };
                        parse_frame(&text, context)?
                    };
                    if self.sideband
                        && let Some(id) = &frame.event_id
                    {
                        let first = self
                            .memory
                            .delivered
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .first(id);
                        if !first {
                            tracing::debug!("gpt-live sideband replay skipped");
                            continue;
                        }
                    }
                    let event = frame.event;
                    let mut decision = None;
                    match &event {
                        LiveEvent::Closed { reason, usage, .. } => self.end(*reason, *usage, true),
                        // Recorded before subscribers see it, so no result outruns its routing.
                        LiveEvent::DelegationCreated { delegation, .. } => {
                            let mut seen = self
                                .memory
                                .delegations
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if seen.len() == DELEGATION_MEMORY {
                                seen.pop_front();
                            }
                            seen.push_back(delegation.id.clone());
                        }
                        LiveEvent::Decision(answered) => {
                            decision = Some(answered.response.receipt.clone());
                        }
                        LiveEvent::Other { event_type } if event_type == "decision.event" => {
                            decision = unread_decision_receipt(&text);
                        }
                        _ => {}
                    }
                    if self.tap.has_subscribers()
                        && !matches!(
                            event,
                            LiveEvent::OutputAudio { .. } | LiveEvent::ReflectedAudio { .. }
                        )
                        && !self.tap.send(&event)
                    {
                        tracing::error!(session.id = %self.info.id, "a gpt-live subscriber fell too far behind and lost control events; closing the session");
                        let _ = self.link.request_close().await;
                    }
                    if matches!(event, LiveEvent::Closed { .. }) {
                        self.tap.close();
                    }
                    return Ok((event, decision));
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                Some(Ok(Message::Binary(_))) => {
                    tracing::warn!("gpt-live sent a binary frame; skipped");
                }
                Some(Ok(Message::Close(_))) | None => {
                    self.lost();
                    return Err(RealtimeError::SessionClosed);
                }
                Some(Err(_)) => {
                    self.lost();
                    return Err(RealtimeError::connection("GPT-Live socket read failed"));
                }
            }
        }
    }

    /// Every event a reader of this session takes from then on, audio excepted, so a
    /// delegation handler or a logger sees delegations,
    /// transcripts and usage while another task drives the session, including through the
    /// [`RealtimeSession`](crate::RealtimeSession) interface, which has no place for them.
    ///
    /// A subscriber never loses a control event: one that falls behind loses the oldest data
    /// events — deltas, video chunks, usage totals — and one too far behind on control
    /// events is cut off and the session closed ([`LiveSubscription`]). A lost socket
    /// reaches subscribers as [`LiveEvent::Closed`] with [`CloseReason::ConnectionLost`];
    /// after the close the subscription ends.
    pub fn subscribe(&self) -> LiveSubscription {
        self.tap.subscribe()
    }

    /// Ends this socket, telling subscribers as `session.closed` would. A WebSocket session
    /// ends with its socket; a sideband's session goes on.
    fn lost(&self) {
        if !self.link.ended.load(Ordering::SeqCst) {
            let reason = Some(CloseReason::ConnectionLost);
            self.end(reason, None, !self.sideband);
            self.tap.send(&LiveEvent::Closed { reason, usage: None, session: None });
            self.tap.close();
        }
    }

    /// Ends this socket; with `session_ended`, the session too.
    fn end(&self, reason: Option<CloseReason>, usage: Option<LiveUsage>, session_ended: bool) {
        if self.link.ended.swap(true, Ordering::SeqCst) {
            return;
        }
        if session_ended {
            self.memory.closed.store(true, Ordering::SeqCst);
        }
        let mut ending = self.ending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ending.reason = reason;
        ending.usage = usage;
    }

    /// Sends `session.close`, which asks Live to finish and report final usage. Live cancels
    /// queued backend work and refuses further commands. Keep reading events until
    /// [`LiveEvent::Closed`], then call [`close`](Self::close).
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] when the transport is already gone.
    pub async fn request_close(&self) -> Result<()> {
        self.link.request_close().await
    }

    /// Closes the session as soon as any of `controls` is frozen, while the returned guard is
    /// held: sends `session.close`, and stops the session when it has not ended ten seconds
    /// later — a WebSocket session by closing its socket, a sideband's session by hanging it
    /// up (`POST …/hangup`), since the sideband's socket does not end it.
    ///
    /// Pass the controls the run checks — `Runner::governance()`, `RealtimeRunner::governance()`
    /// and any in `RunConfig::governance` — so one freeze refuses the delegated work and ends
    /// the conversation. With no controls the guard never acts. On a sideband the guard
    /// follows whichever attach of the same [`LiveSideband`](super::LiveSideband) is current.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use adk_core::GovernanceControl;
    /// use adk_realtime::openai::live::{LiveConfig, LiveSessions};
    ///
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// let kill_switch = GovernanceControl::new();
    /// let live = LiveSessions::new(std::env::var("OPENAI_API_KEY")?)
    ///     .connect(LiveConfig::new("Be brief."))
    ///     .await?;
    /// let _guard = live.close_on_freeze([kill_switch.clone()]);
    /// kill_switch.freeze("incident 4103");
    /// # Ok(()) }
    /// ```
    pub fn close_on_freeze(
        &self,
        controls: impl IntoIterator<Item = GovernanceControl>,
    ) -> CallFreezeGuard {
        let controls: Vec<GovernanceControl> = controls.into_iter().collect();
        let memory = Arc::downgrade(&self.memory);
        let session_id = self.info.id.clone();
        let task = tokio::spawn(async move {
            if controls.is_empty() {
                return std::future::pending().await;
            }
            let refusals = controls.iter().map(|control| Box::pin(control.refused()));
            let (refusal, _, _) = futures::future::select_all(refusals).await;
            tracing::warn!(session.id = %session_id, error = %refusal.diagnostics(), "governance froze; closing the gpt-live session");
            let Some(memory) = memory.upgrade() else { return };
            if let Some(link) = memory.link() {
                let _ = link.request_close().await;
            }
            tokio::time::sleep(CLOSE_DEADLINE).await;
            if !memory.closed.load(Ordering::SeqCst) {
                tracing::error!(session.id = %session_id, "gpt-live session did not close after a freeze; stopping it");
                memory.stop(&session_id).await;
            }
        });
        CallFreezeGuard::new(task)
    }

    /// Stops the transport, waiting at most five seconds for the writer.
    ///
    /// On a WebSocket session this ends the session, and an attached [`LiveMeter`] commits
    /// its last time. A sideband's session goes on without it: its meter keeps the session's
    /// time until a socket reads [`LiveEvent::Closed`] or the last attach and the
    /// [`LiveSideband`](super::LiveSideband) are dropped.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConnectionError`] when the writer had to be abandoned.
    pub async fn close(&self) -> Result<()> {
        if (!self.sideband || self.saw_the_end())
            && let Some(meter) = self.memory.meter.get()
        {
            meter.finish(self.final_usage()).await;
        }
        self.link.shutdown().await
    }

    pub(crate) async fn send(&self, payload: Value) -> Result<()> {
        if self.link.closing.load(Ordering::SeqCst) {
            return Err(RealtimeError::SessionClosed);
        }
        self.link.enqueue(Message::Text(payload.to_string().into())).await
    }
}

/// The receipt of a completed decision whose questions the session does not know, from the
/// raw `decision.event`: its tokens were billed even though its answers cannot be read.
fn unread_decision_receipt(text: &str) -> Option<Receipt> {
    let frame: Value = serde_json::from_str(text).ok()?;
    let event = frame.get("event")?;
    if event.get("type").and_then(Value::as_str) != Some("decision.completed") {
        return None;
    }
    let decision = event.get("decision")?;
    let usage = decision.get("usage").filter(|usage| usage.is_object())?;
    let mut receipt = Receipt::new(DEFAULT_DECISIONS_MODEL, Receipt::digest_json(event))
        .with_provider("openai-decisions")
        .with_usage(modality_usage(usage));
    if let Some(model) = decision.get("model").and_then(Value::as_str) {
        receipt = receipt.with_served_model(model);
    }
    Some(receipt)
}

/// The caller's event ID, checked, or a new one.
fn event_id_or_new(event_id: Option<&str>) -> Result<String> {
    match event_id {
        Some(id) => check_id("event ID", id).map(|()| id.to_string()),
        None => Ok(format!("evt_{}", uuid::Uuid::new_v4().simple())),
    }
}

fn check_id(what: &str, id: &str) -> Result<()> {
    if id.trim().is_empty() || id.chars().count() > ID_LIMIT {
        return Err(RealtimeError::config(format!("a {what} is 1 to {ID_LIMIT} characters")));
    }
    Ok(())
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.link.abort.abort();
        self.tap.close();
        // A WebSocket session ends with its socket and still commits the time it was billed;
        // a sideband's session goes on, and so does its meter.
        if self.sideband && !self.saw_the_end() {
            return;
        }
        if let Some(meter) = self.memory.meter.get().cloned()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let usage = self.final_usage();
            runtime.spawn(async move { meter.finish(usage).await });
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::openai::live::LiveDelegation;
    use futures::SinkExt;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::{WebSocketStream, accept_async};

    pub(crate) type Peer = WebSocketStream<TcpStream>;

    pub(crate) async fn receive(peer: &mut Peer) -> Value {
        loop {
            match peer.next().await.expect("client frame").expect("readable frame") {
                Message::Text(text) => return serde_json::from_str(&text).expect("json frame"),
                Message::Close(_) => return json!({ "type": "<close>" }),
                _ => {}
            }
        }
    }

    pub(crate) async fn reply(peer: &mut Peer, event: Value) {
        peer.send(Message::text(event.to_string())).await.expect("server send");
    }

    /// A local server that accepts one socket, checks the start event and starts the session.
    pub(crate) async fn mock<F, Fut>(script: F) -> (String, JoinHandle<()>)
    where
        F: FnOnce(Peer, Value) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("ws://{}/v1/live/sessions", listener.local_addr().expect("addr"));
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut peer = accept_async(stream).await.expect("handshake");
            let start = receive(&mut peer).await;
            script(peer, start).await;
        });
        (url, server)
    }

    pub(crate) async fn started(peer: &mut Peer) {
        reply(peer, json!({"type": "session.started", "event_id": "e0",
            "session": {"id": "live_test1", "model": "gpt-live-1.2", "expires_at": 1, "status": "active"}}))
        .await;
    }

    pub(crate) fn client(url: &str) -> LiveSessions {
        LiveSessions::new("sk-local").with_base_url(url)
    }

    #[tokio::test]
    async fn a_session_round_trip_with_appends_and_final_usage() {
        let (url, server) = mock(|mut peer, start| async move {
            assert_eq!(start["type"], "session.start");
            assert_eq!(start["session"]["model"], "gpt-live-1.2");
            started(&mut peer).await;
            assert_eq!(receive(&mut peer).await, json!({"type": "session.input_audio.append", "audio": "AAE="}));
            let note = receive(&mut peer).await;
            assert_eq!(note["type"], "session.commentary.append");
            assert!(note["delegation_id"].is_null());
            let task = receive(&mut peer).await;
            assert_eq!((task["type"].as_str(), task["delegation_id"].as_str()), (Some("session.thinking.append"), Some("del_1")));
            let quiet = receive(&mut peer).await;
            assert_eq!((quiet["content"].as_str(), quiet["type"].as_str()), (Some(""), Some("session.thinking.append")));
            reply(&mut peer, json!({"type": "session.delegation.created", "offset_ms": 40,
                "delegation": {"id": "del_1", "type": "delegation", "target": "client"}})).await;
            reply(&mut peer, json!({"type": "session.commentary.appended", "client_event_id": note["event_id"], "start_ms": 1, "end_ms": 2})).await;
            reply(&mut peer, json!({"type": "session.usage.updated", "usage": {"seconds": 3, "active_seconds": 3, "paused_seconds": 0}})).await;
            assert_eq!(receive(&mut peer).await["type"], "session.close");
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested",
                "usage": {"seconds": 4, "active_seconds": 4, "paused_seconds": 0}})).await;
            assert_eq!(receive(&mut peer).await["type"], "<close>");
        })
        .await;
        timeout(Duration::from_secs(5), async {
            let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
            assert_eq!(live.id(), "live_test1");
            assert!(live.append_audio(&[0]).await.is_err());
            live.append_audio(&[0, 1]).await.unwrap();
            let note = live.append_context(LiveContext::Commentary, "The cake is ready.", None).await.unwrap();
            live.append_context(LiveContext::Thinking, "Checking stock.", Some("del_1")).await.unwrap();
            live.suppress_acknowledgement(None).await.unwrap();
            assert_eq!(
                live.next_event().await.unwrap(),
                LiveEvent::DelegationCreated { delegation: LiveDelegation::client("del_1"), offset_ms: Some(40) }
            );
            assert!(matches!(live.next_event().await.unwrap(),
                LiveEvent::Appended { kind: LiveContext::Commentary, client_event_id: Some(id), .. } if id == note));
            assert!(matches!(live.next_event().await.unwrap(), LiveEvent::UsageUpdated { .. }));
            live.request_close().await.unwrap();
            live.request_close().await.unwrap();
            assert!(matches!(live.append_audio(&[0, 0]).await, Err(RealtimeError::SessionClosed)));
            assert!(matches!(live.next_event().await.unwrap(), LiveEvent::Closed { reason: Some(CloseReason::Requested), .. }));
            assert_eq!(live.close_reason(), Some(CloseReason::Requested));
            assert_eq!(live.final_usage(), Some(LiveUsage::new(4).with_split(4, 0)));
            assert!(matches!(live.next_event().await, Err(RealtimeError::SessionClosed)));
            live.close().await.unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_append_guard_counts_tokens_before_sending() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            let only = receive(&mut peer).await;
            assert_eq!(only["content"], "ok");
        })
        .await;
        let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
        // 600 short words: about 600 real tokens, well past the 500-token limit, in far fewer
        // than the 8,192 bytes the earlier byte check allowed.
        let long = "word ".repeat(600);
        assert!(long.len() < 8_192);
        let refused = live.append_context(LiveContext::Commentary, &long, None).await;
        assert!(
            matches!(refused, Err(RealtimeError::ConfigError(message)) if message.contains("500"))
        );
        assert!(live.append_context(LiveContext::Commentary, " ", None).await.is_err());
        assert!(live.append_context(LiveContext::Thinking, "x", Some("")).await.is_err());
        live.append_context(LiveContext::Commentary, "ok", None).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_nonfatal_error_keeps_the_session_open() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            reply(
                &mut peer,
                json!({"type": "error", "event_id": "e1", "error": {"code": "moderation_cut",
                "type": "invalid_request_error", "message": "private words"}}),
            )
            .await;
            reply(&mut peer, json!({"type": "session.output_audio.delta", "delta": "AAE="})).await;
            let append = receive(&mut peer).await;
            assert_eq!(append["type"], "session.thinking.append");
            peer.close(None).await.unwrap();
        })
        .await;
        let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
        assert!(
            matches!(live.next_event().await.unwrap(), LiveEvent::Error { fatal: false, code, .. } if code == "moderation_cut")
        );
        assert!(
            matches!(live.next_event().await.unwrap(), LiveEvent::OutputAudio { delta } if delta[..] == [0, 1])
        );
        live.append_context(LiveContext::Thinking, "still here", None).await.unwrap();
        assert!(matches!(live.next_event().await, Err(RealtimeError::SessionClosed)));
        assert_eq!(
            (live.close_reason(), live.final_usage()),
            (Some(CloseReason::ConnectionLost), None)
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_startup_error_fails_connect_without_the_provider_message() {
        let (url, server) = mock(|mut peer, _| async move {
            reply(
                &mut peer,
                json!({"type": "error", "error": {"code": "model_not_found",
                "type": "invalid_request_error", "param": "session.model", "message": "private"}}),
            )
            .await;
        })
        .await;
        let refused = client(&url).connect(LiveConfig::new("hi").with_model("gpt-live-9")).await;
        let Err(RealtimeError::ServerError { code, message }) = refused else {
            panic!("{refused:?}")
        };
        assert_eq!(code, "model_not_found");
        assert!(message.contains("session.model") && !message.contains("private"));
        server.await.unwrap();
        let empty = LiveSessions::new(" ").connect(LiveConfig::new("hi")).await;
        assert!(matches!(empty, Err(RealtimeError::AuthError(_))));
    }

    #[tokio::test]
    async fn session_controls_carry_their_event_ids() {
        let (url, server) = mock(|mut peer, start| async move {
            assert_eq!(start["session"]["audio"]["format"], json!({"type": "audio/pcmu", "rate": 8000}));
            started(&mut peer).await;
            assert_eq!(receive(&mut peer).await["audio"], "AQ==");
            let own = receive(&mut peer).await;
            assert_eq!((own["event_id"].as_str(), own["delegation_id"].as_str()), (Some("mine-1"), Some("del_9")));
            let mute = receive(&mut peer).await;
            assert_eq!(mute["type"], "session.input_audio.mute");
            reply(&mut peer, json!({"type": "session.input_audio.muted", "client_event_id": mute["event_id"]})).await;
            assert_eq!(receive(&mut peer).await["type"], "session.input_audio.unmute");
            let fixture = receive(&mut peer).await;
            assert_eq!((fixture["type"].as_str(), fixture["audio"].as_str()), (Some("session.output_audio.fixture.play"), Some("AAAAAA==")));
            let update = receive(&mut peer).await;
            assert_eq!(update["session"], json!({"delegation": {"type": "client", "acknowledgement_delay_ms": 600}}));
            reply(&mut peer, json!({"type": "session.updated", "client_event_id": update["event_id"], "session": {"id": "live_test1"}})).await;
        })
        .await;
        let config = LiveConfig::new("hi").with_audio_format(LiveAudioFormat::Pcmu);
        let live = client(&url).connect(config).await.unwrap();
        // G.711 is one byte per sample, 8,000 per second.
        live.append_audio(&[1]).await.unwrap();
        assert!(live.append_audio(&[0; 8_001]).await.is_err());
        let own = live
            .append_context_with_event_id(
                LiveContext::Commentary,
                "Ready.",
                Some("del_9"),
                Some("mine-1"),
            )
            .await
            .unwrap();
        assert_eq!(own, "mine-1");
        assert!(
            live.append_context_with_event_id(
                LiveContext::Commentary,
                "x",
                None,
                Some(&"e".repeat(513))
            )
            .await
            .is_err()
        );
        let mute = live.mute_input().await.unwrap();
        live.unmute_input().await.unwrap();
        assert!(live.play_fixture(&[0; FIXTURE_LIMIT + 2]).await.is_err());
        live.play_fixture(&[0; 4]).await.unwrap();
        let other =
            LiveDelegationMode::Responses(crate::openai::live::ResponsesBackend::new("gpt-6-luna"));
        assert!(live.update_delegation(&other).await.is_err());
        let output = json!({"type": "function_call_output", "call_id": "call_1", "output": "x"});
        assert!(live.create_response_item(output).await.is_err());
        let update = live
            .update_delegation(&LiveDelegationMode::Client { ack_delay_ms: Some(600) })
            .await
            .unwrap();
        assert_eq!(
            live.next_event().await.unwrap(),
            LiveEvent::InputMuted { client_event_id: Some(mute) }
        );
        assert!(
            matches!(live.next_event().await.unwrap(), LiveEvent::Updated { client_event_id: Some(id), .. } if id == update)
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn responses_delegation_refuses_a_delegation_id() {
        let (url, server) = mock(|mut peer, start| async move {
            assert_eq!(start["session"]["delegation"]["type"], "responses");
            started(&mut peer).await;
            assert!(receive(&mut peer).await["delegation_id"].is_null());
        })
        .await;
        let backend = crate::openai::live::ResponsesBackend::new("gpt-6-luna");
        let live = client(&url)
            .connect(LiveConfig::new("hi").with_delegation(LiveDelegationMode::Responses(backend)))
            .await
            .unwrap();
        let refused =
            live.append_context(LiveContext::Thinking, "The page changed.", Some("del_1")).await;
        assert!(
            matches!(refused, Err(RealtimeError::ConfigError(message)) if message.contains("Responses"))
        );
        // Caller audio is fixed at creation: an update refuses it, even `false`, unsent.
        let fixed =
            crate::openai::live::ResponsesBackend::new("gpt-6.3-astra").include_input_audio(false);
        assert!(matches!(
            live.update_delegation(&LiveDelegationMode::Responses(fixed)).await,
            Err(RealtimeError::ConfigError(_))
        ));
        assert!(live.create_response_item(json!({"call_id": "call_1"})).await.is_err());
        live.append_context(LiveContext::Thinking, "The page changed.", None).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn video_sharing_is_told_silently_and_repeated_after_standby() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            let on = receive(&mut peer).await;
            assert_eq!(
                (&on["type"], &on["delegation_id"]),
                (&json!("session.instructions.append"), &Value::Null)
            );
            let content = on["content"].as_str().unwrap();
            assert!(
                content.starts_with("Sharing has resumed") && content.contains("Don't announce")
            );
            reply(&mut peer, json!({"type": "session.paused"})).await;
            let off = receive(&mut peer).await;
            assert!(off["content"].as_str().unwrap().starts_with("The camera is off"));
            reply(&mut peer, json!({"type": "session.resumed"})).await;
            // The change made on standby is told again once the session resumes.
            let repeated = receive(&mut peer).await;
            assert_eq!(repeated["content"], off["content"]);
            assert_ne!(repeated["event_id"], off["event_id"]);
            reply(&mut peer, json!({"type": "session.paused"})).await;
            reply(&mut peer, json!({"type": "session.resumed"})).await;
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;
        let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
        live.video_sharing_changed(true).await.unwrap();
        assert_eq!(live.next_event().await.unwrap(), LiveEvent::Paused);
        live.video_sharing_changed(false).await.unwrap();
        assert_eq!(live.next_event().await.unwrap(), LiveEvent::Resumed);
        // A standby without a change repeats nothing.
        assert_eq!(live.next_event().await.unwrap(), LiveEvent::Paused);
        assert_eq!(live.next_event().await.unwrap(), LiveEvent::Resumed);
        assert!(matches!(live.next_event().await.unwrap(), LiveEvent::Closed { .. }));
        server.await.unwrap();
    }

    #[test]
    fn the_base_url_selects_residency_hosts() {
        let eu =
            LiveSessions::new("k").with_base_url(format!("{}/", super::super::OPENAI_LIVE_EU_URL));
        assert_eq!(eu.base_url(), "wss://eu.api.openai.com/v1/live/sessions");
        assert!(eu.is_residency_host());
        assert!(!LiveSessions::new("k").is_residency_host());
        assert!(!format!("{eu:?}").contains("\"k\""));
    }

    fn capped(
        limit: u64,
    ) -> (
        adk_core::ModelCallScope,
        Arc<adk_core::InMemorySpendLedger>,
        Arc<adk_core::InMemoryReceiptSink>,
    ) {
        use adk_core::{InMemorySpendLedger, SpendKey, SpendLimits, SpendPeriod};
        let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), limit);
        let ledger = Arc::new(InMemorySpendLedger::new(limits));
        let sink = Arc::new(adk_core::InMemoryReceiptSink::new());
        let scope = adk_core::ModelCallScope::new()
            .with_spend_ledger(ledger.clone(), "acme")
            .with_receipt_sink(sink.clone());
        (scope, ledger, sink)
    }

    async fn spent(ledger: &adk_core::InMemorySpendLedger) -> u64 {
        use adk_core::{SpendKey, SpendLedger, SpendPeriod};
        ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap()
    }

    /// A refused minute asks Live to close and replaces every later event with the refusal; a
    /// session that does not report `session.closed` in time has its socket closed, and the
    /// time it used is still committed.
    #[tokio::test]
    async fn a_refused_session_that_ignores_the_close_is_stopped() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            let usage = json!({"seconds": 61, "active_seconds": 61, "paused_seconds": 0});
            reply(&mut peer, json!({"type": "session.usage.updated", "usage": usage})).await;
            reply(
                &mut peer,
                json!({"type": "session.output_transcript.delta", "delta": "more",
                "start_ms": 0, "end_ms": 1}),
            )
            .await;
            assert_eq!(receive(&mut peer).await["type"], "session.close");
            assert_eq!(receive(&mut peer).await["type"], "<close>");
        })
        .await;
        let (scope, ledger, _) = capped(90_000);
        let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
        live.attach_meter(LiveMeter::new(scope, "gpt-live-1.2")).await.unwrap();
        assert!(matches!(live.next_event().await, Err(RealtimeError::SpendRefused(_))));
        assert!(matches!(live.next_event().await, Err(RealtimeError::SpendRefused(_))));
        tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while spent(&ledger).await != 50_834 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the 61 seconds used are committed");
    }

    /// A freeze sends `session.close`, and a session still open after the deadline has its
    /// socket closed.
    #[tokio::test]
    async fn a_freeze_closes_the_session_and_stops_one_that_ignores_it() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            assert_eq!(receive(&mut peer).await["type"], "session.close");
            assert_eq!(receive(&mut peer).await["type"], "<close>");
        })
        .await;
        let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
        let control = GovernanceControl::new();
        let guard = live.close_on_freeze([control.clone()]);
        assert!(!guard.is_finished());
        control.freeze("incident 4104");
        tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
        assert!(!live.is_open());
    }

    /// The tokens of a decision Live asked are committed as they are read, even when the
    /// session does not know its questions.
    #[tokio::test]
    async fn decision_tokens_are_metered_where_the_session_reads_them() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            reply(&mut peer, json!({"type": "decision.event", "trigger_id": "trg_9",
                "event": {"type": "decision.completed", "decision": {"model": "gpt-6-luna-2026-12-01",
                    "answers": [{"type": "predicate", "name": "unknown", "probability": 0.4}],
                    "usage": {"input_tokens": 1_000_000, "output_tokens": 0,
                        "input_tokens_details": {"cached_tokens": 400_000}}}}}))
            .await;
            let usage = json!({"seconds": 30, "active_seconds": 30, "paused_seconds": 0});
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested", "usage": usage}))
                .await;
        })
        .await;
        let (scope, ledger, sink) = capped(10_000_000);
        let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
        live.attach_meter(LiveMeter::new(scope, "gpt-live-1.2")).await.unwrap();
        assert!(
            matches!(live.next_event().await.unwrap(), LiveEvent::Other { event_type } if event_type == "decision.event")
        );
        assert!(matches!(live.next_event().await.unwrap(), LiveEvent::Closed { .. }));
        assert_eq!(spent(&ledger).await, 64_000 + 25_000);
        let receipts: Vec<_> = sink
            .receipts()
            .await
            .into_iter()
            .map(|receipt| (receipt.provider, receipt.served_model, receipt.cost_micro_usd))
            .collect();
        assert_eq!(
            receipts,
            [
                (
                    Some("openai-decisions".to_string()),
                    Some("gpt-6-luna-2026-12-01".to_string()),
                    Some(64_000)
                ),
                (Some("openai-live".to_string()), Some("gpt-live-1.2".to_string()), Some(25_000)),
            ]
        );
        server.await.unwrap();
    }

    /// The video clock starts only once Live was told sharing began, so a refused append
    /// bills no video.
    #[tokio::test]
    async fn video_is_not_billed_when_the_sharing_append_fails() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            assert_eq!(receive(&mut peer).await["type"], "session.close");
            let usage = json!({"seconds": 60, "active_seconds": 60, "paused_seconds": 0});
            reply(
                &mut peer,
                json!({"type": "session.closed", "reason": "close_requested", "usage": usage}),
            )
            .await;
        })
        .await;
        let (scope, ledger, _) = capped(10_000_000);
        let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
        live.attach_meter(LiveMeter::new(scope, "gpt-live-1.2")).await.unwrap();
        live.request_close().await.unwrap();
        assert!(live.video_sharing_changed(true).await.is_err());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(matches!(live.next_event().await.unwrap(), LiveEvent::Closed { .. }));
        assert_eq!(spent(&ledger).await, 50_000);
        server.await.unwrap();
    }

    /// A subscriber that never reads still receives every delegation, in order, after a burst
    /// of transcript deltas far past its data bound.
    #[tokio::test]
    async fn a_lagging_subscriber_still_receives_every_delegation() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            for word in 0..2_000 {
                reply(&mut peer, json!({"type": "session.output_transcript.delta",
                    "delta": format!("w{word} "), "start_ms": word, "end_ms": word + 1}))
                .await;
                if word % 500 == 0 {
                    reply(&mut peer, json!({"type": "session.delegation.created",
                        "delegation": {"id": format!("del_{word}"), "type": "delegation", "target": "client"}}))
                    .await;
                }
            }
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;
        let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
        let mut events = live.subscribe();
        while live.next_event().await.is_ok() {}
        let mut delegations = Vec::new();
        let mut lagged = 0;
        loop {
            match events.recv().await {
                Ok(LiveEvent::DelegationCreated { delegation, .. }) => {
                    delegations.push(delegation.id)
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => lagged += missed,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        assert_eq!(delegations, ["del_0", "del_500", "del_1000", "del_1500"]);
        assert!(lagged > 0);
        server.await.unwrap();
    }

    /// A DTMF sequence that fails part-way reports the event IDs of the tones already sent,
    /// since those tones play anyway.
    #[tokio::test]
    async fn a_dtmf_sequence_that_fails_part_way_names_the_tones_sent() {
        let (url, _server) = mock(|_, _| async {}).await;
        let mut transport = client(&url).socket(&url).await.unwrap();
        // A queue with room for one tone and no writer: the second waits, then times out.
        let (outbound, _queue) = mpsc::channel(1);
        transport.outbound = outbound;
        let info = LiveSessionInfo { id: "live_out1".to_string(), ..LiveSessionInfo::default() };
        let shape = Shape { format: LiveAudioFormat::Pcm24k, delegation: UNKNOWN_DELEGATION };
        let live = LiveSession::new(transport, info, shape, Some(Arc::default()));
        let error = live.send_dtmf(&crate::telephony::DtmfTones::parse("12").unwrap()).await;
        assert!(
            matches!(&error, Err(RealtimeError::ProviderError(message)) if message.contains("1 of 2 DTMF tones (evt_")),
            "{error:?}"
        );
    }
}
