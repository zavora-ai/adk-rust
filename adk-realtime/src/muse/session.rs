//! The Muse Realtime Voice client and session.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, PoisonError};
use std::time::Duration;

use adk_core::GovernanceControl;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::{Sink, SinkExt, StreamExt};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::{Instant, timeout};
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};

use super::MUSE_VOICE_URL;
use super::config::{ITEM_TOKEN_LIMIT, MuseDelegation, MuseVoiceConfig, TurnDetection};
use super::events::{MuseSessionInfo, MuseVoiceEvent, parse};
use super::meter::MuseVoiceMeter;
use super::tap::{MuseVoiceSubscription, Tap};
use super::transcript::{MuseTranscript, fit_tokens};
use crate::error::{RealtimeError, Result};
use crate::telephony::CallFreezeGuard;

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type WsSource = futures::stream::SplitStream<WsStream>;

/// Largest frame read or sent. Muse echoes each utterance's audio in `conversation.item.added`:
/// four minutes of speech is about 15 MB of base64.
const FRAME_LIMIT: usize = 16 * 1024 * 1024;
/// Bound on opening the socket.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
/// Bound on the wait for `session.created`; Muse closes a socket whose handshake takes longer.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// Bound on a send waiting for queue space; a queue full this long means a stalled peer.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
/// Outbound queue depth, in frames.
const OUTBOUND_CAPACITY: usize = 64;
/// Bound on the writer finishing once asked to close.
const CLOSE_GRACE: Duration = Duration::from_secs(5);
/// How long a session asked to close after a refused minute or a freeze has to close before
/// its transport is stopped.
const CLOSE_DEADLINE: Duration =
    if cfg!(test) { Duration::from_millis(400) } else { Duration::from_secs(10) };
/// Most bytes of one audio append: ten seconds of 24 kHz PCM16.
const AUDIO_APPEND_LIMIT: usize = 10 * 24_000 * 2;
/// Most bytes of one tool output.
const TOOL_OUTPUT_LIMIT: usize = 256 * 1024;
/// Delegation IDs a session remembers for routing results.
const DELEGATION_MEMORY: usize = 256;
/// Most characters of a call or delegation ID.
const ID_LIMIT: usize = 512;
/// Retries of a handshake Muse closes with 1011, a server error.
const HANDSHAKE_RETRIES: u32 = 2;
/// The wait before the first retry, doubled for each next.
const RETRY_BACKOFF: Duration =
    if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(1) };

/// Opens Muse Realtime Voice sessions (`wss://api.meta.ai/v1/voice/realtime`) for one API key.
///
/// The key goes only in the handshake frame, never in a URL or header. Muse offers no
/// ephemeral tokens, WebRTC or SIP: a browser or phone reaches a session through a server that
/// holds the key and relays the audio.
///
/// # Example
///
/// ```no_run
/// use adk_realtime::muse::{MuseVoiceConfig, MuseVoiceEvent, MuseVoiceSessions};
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let sessions = MuseVoiceSessions::new(std::env::var("META_API_KEY")?);
/// let session = sessions.connect(MuseVoiceConfig::new("Be brief.")).await?;
/// session.append_audio(&[0; 4_800]).await?;
/// while let Ok(event) = session.next_event().await {
///     match event {
///         MuseVoiceEvent::OutputAudio { delta, .. } => { let _ = delta; } // play in order
///         MuseVoiceEvent::Closed { .. } => break,
///         _ => {}
///     }
/// }
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct MuseVoiceSessions {
    api_key: SecretString,
    url: String,
}

impl std::fmt::Debug for MuseVoiceSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuseVoiceSessions").field("url", &self.url).finish_non_exhaustive()
    }
}

impl MuseVoiceSessions {
    /// A client for `api_key` on [`MUSE_VOICE_URL`].
    pub fn new(api_key: impl Into<String>) -> Self {
        Self { api_key: SecretString::from(api_key.into()), url: MUSE_VOICE_URL.to_string() }
    }

    /// Sets the endpoint, such as a relay's or a test server's.
    #[must_use]
    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();
        self
    }

    /// The endpoint.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Opens a session and waits for `session.created`. A session Muse closes with 1011 while
    /// it starts is retried twice, a second and then two seconds later.
    ///
    /// # Errors
    ///
    /// - [`RealtimeError::ConfigError`] when `config` holds a value Muse refuses, checked
    ///   before connecting.
    /// - [`RealtimeError::AuthError`] when the API key is empty.
    /// - [`RealtimeError::ConnectionError`] when the socket cannot be opened, or closes
    ///   before the session starts.
    /// - [`RealtimeError::ServerError`] when Muse refuses the handshake: code
    ///   `model.muse.realtime_rejected` with Muse's message and the field it names, or
    ///   `model.muse.rate_limited` for close code 1013.
    /// - [`RealtimeError::Timeout`] when the socket takes over 12 s to open or the session
    ///   over 30 s to start.
    pub async fn connect(&self, config: MuseVoiceConfig) -> Result<MuseVoiceSession> {
        self.open(config, None).await
    }

    /// Opens a session metered by `meter` ([`MuseVoiceMeter`]): its first minute is reserved
    /// before connecting, so a cap that refuses it costs nothing.
    ///
    /// # Errors
    ///
    /// As [`connect`](Self::connect), and [`RealtimeError::SpendRefused`] when the meter's
    /// scope refuses the first minute, or caps spend and cannot price the Responses backend's
    /// tokens. Time the session ran before a failure is committed.
    pub async fn connect_with_meter(
        &self,
        config: MuseVoiceConfig,
        meter: MuseVoiceMeter,
    ) -> Result<MuseVoiceSession> {
        let meter = Arc::new(meter);
        let delegated = matches!(config.delegation(), Some(MuseDelegation::Responses(_)));
        meter.reserve_first(delegated).await?;
        self.open(config, Some(meter)).await
    }

    async fn open(
        &self,
        config: MuseVoiceConfig,
        meter: Option<Arc<MuseVoiceMeter>>,
    ) -> Result<MuseVoiceSession> {
        let key = self.api_key.expose_secret();
        let handshake = if key.trim().is_empty() {
            Err(RealtimeError::AuthError("set a Meta API key for Muse Realtime Voice".into()))
        } else {
            config.handshake(key)
        };
        let handshake = match handshake {
            Ok(handshake) => handshake,
            Err(error) => {
                if let Some(meter) = meter {
                    meter.abandon().await;
                }
                return Err(error);
            }
        };
        let mut opened_at = None;
        let mut attempt = 0;
        let started = loop {
            let opened = self.handshake(&handshake, &mut opened_at).await;
            match opened {
                Err(Refusal::ServerError) if attempt < HANDSHAKE_RETRIES => {
                    tracing::warn!(attempt, "muse voice handshake closed with 1011; retrying");
                    tokio::time::sleep(RETRY_BACKOFF * 2u32.pow(attempt)).await;
                    attempt += 1;
                }
                other => break other.map_err(Refusal::into_error),
            }
        };
        let (ws, info) = match started {
            Ok(started) => started,
            Err(error) => {
                if let Some(meter) = meter {
                    match opened_at {
                        // The socket opened, so the time it ran is committed.
                        Some(opened_at) => {
                            meter.start("", opened_at).await;
                            meter.finish().await;
                        }
                        None => meter.abandon().await,
                    }
                }
                return Err(error);
            }
        };
        tracing::debug!(session.id = %info.id, "muse voice session created");
        if let (Some(meter), Some(opened_at)) = (&meter, opened_at) {
            meter.start(&info.id, opened_at).await;
        }
        Ok(MuseVoiceSession::new(ws, info, config, meter))
    }

    /// One attempt: opens the socket, sends the handshake frame and waits for
    /// `session.created`. `opened_at` is set when the first socket opens.
    async fn handshake(
        &self,
        frame: &Value,
        opened_at: &mut Option<Instant>,
    ) -> std::result::Result<(WsStream, MuseSessionInfo), Refusal> {
        adk_core::ensure_crypto_provider();
        let request = self.url.as_str().into_client_request().map_err(|_| {
            Refusal::Other(RealtimeError::config(format!(
                "invalid Muse Realtime Voice URL {}",
                self.url
            )))
        })?;
        let limits = WebSocketConfig::default()
            .max_message_size(Some(FRAME_LIMIT))
            .max_frame_size(Some(FRAME_LIMIT));
        let (mut ws, _) = timeout(
            CONNECT_TIMEOUT,
            connect_async_with_config(request, Some(limits), true),
        )
        .await
        .map_err(|_| {
            Refusal::Other(RealtimeError::Timeout("opening the Muse Realtime Voice socket".into()))
        })?
        .map_err(|error| {
            Refusal::Other(match error {
                tungstenite::Error::Http(response) => RealtimeError::connection(format!(
                    "the Muse Realtime Voice handshake failed with HTTP {}",
                    response.status()
                )),
                _ => RealtimeError::connection(
                    "the Muse Realtime Voice socket did not open; check the network and TLS",
                ),
            })
        })?;
        opened_at.get_or_insert_with(Instant::now);
        let started = async {
            ws.send(Message::Text(frame.to_string().into()))
                .await
                .map_err(|_| Refusal::Other(RealtimeError::SessionClosed))?;
            await_created(&mut ws).await
        };
        match timeout(HANDSHAKE_TIMEOUT, started).await {
            Ok(Ok(info)) => Ok((ws, info)),
            Ok(Err(refusal)) => Err(refusal),
            Err(_) => Err(Refusal::Other(RealtimeError::Timeout(
                "waiting for the Muse Realtime Voice session.created".into(),
            ))),
        }
    }
}

/// Why a handshake failed: a 1011 close is retried, nothing else.
enum Refusal {
    ServerError,
    Other(RealtimeError),
}

impl Refusal {
    fn into_error(self) -> RealtimeError {
        match self {
            Self::ServerError => RealtimeError::server(
                "model.muse.realtime_unavailable",
                "Muse Realtime Voice closed the session with 1011 (server error) three times; retry later",
            ),
            Self::Other(error) => error,
        }
    }
}

/// Reads frames until `session.created`, turning a refusal into an error naming Muse's
/// message and field.
async fn await_created(ws: &mut WsStream) -> std::result::Result<MuseSessionInfo, Refusal> {
    let mut refused: Option<String> = None;
    loop {
        let message = match ws.next().await {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(frame))) => {
                let code = frame.as_ref().map(|frame| u16::from(frame.code));
                let detail = refused.take().unwrap_or_else(|| {
                    frame.map(|frame| frame.reason.to_string()).unwrap_or_default()
                });
                return Err(match code {
                    Some(1011) => Refusal::ServerError,
                    Some(1013) => Refusal::Other(RealtimeError::server(
                        "model.muse.rate_limited".to_string(),
                        format!(
                            "Muse Realtime Voice is rate limited ({detail}); retry after a pause"
                        ),
                    )),
                    Some(1008) => Refusal::Other(RealtimeError::server(
                        "model.muse.realtime_rejected".to_string(),
                        format!(
                            "Muse Realtime Voice refused the session: {detail}; check the key, model and session fields"
                        ),
                    )),
                    _ => Refusal::Other(RealtimeError::connection(format!(
                        "Muse Realtime Voice closed the socket before session.created ({})",
                        code.map_or_else(|| "no close code".to_string(), |code| code.to_string())
                    ))),
                });
            }
            Some(Ok(_)) => continue,
            Some(Err(_)) | None => {
                return Err(Refusal::Other(RealtimeError::connection(
                    "the Muse Realtime Voice socket failed before session.created",
                )));
            }
        };
        match parse(&message).map_err(Refusal::Other)? {
            MuseVoiceEvent::SessionCreated { session } => return Ok(session),
            MuseVoiceEvent::Error { message, param, .. } => {
                let field = param.map(|param| format!(" at {param}")).unwrap_or_default();
                refused = Some(format!("{message}{field}"));
            }
            _ => {}
        }
    }
}

/// Writes queued frames until asked to close, then sends a normal close frame.
async fn writer_loop<S>(
    mut sink: S,
    mut outbound: mpsc::Receiver<Message>,
    mut close: oneshot::Receiver<()>,
    connected: Arc<AtomicBool>,
) where
    S: Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    let mut peer_is_gone = false;
    loop {
        // `biased` so a pending close wins against a backlog still draining.
        let message = tokio::select! {
            biased;
            _ = &mut close => break,
            message = outbound.recv() => match message {
                Some(message) => message,
                None => break,
            },
        };
        if let Err(error) = sink.send(message).await {
            tracing::warn!(error = %error, "muse voice write failed; the connection is gone");
            peer_is_gone = true;
            break;
        }
    }
    if !peer_is_gone {
        let frame = CloseFrame { code: CloseCode::Normal, reason: "".into() };
        let _ = sink.send(Message::Close(Some(frame))).await;
        // Flushes the reply to a close frame the peer sent first.
        let _ = sink.close().await;
    }
    connected.store(false, Ordering::SeqCst);
}

/// The sending half of a session's socket and its state, shared with the tasks that close
/// the session on a refused minute or a freeze.
struct Link {
    outbound: mpsc::Sender<Message>,
    connected: Arc<AtomicBool>,
    ended: AtomicBool,
    closing: AtomicBool,
    close: Mutex<Option<oneshot::Sender<()>>>,
    writer: Mutex<Option<JoinHandle<()>>>,
    abort: AbortHandle,
    meter: OnceLock<Arc<MuseVoiceMeter>>,
}

impl Link {
    async fn enqueue(&self, payload: &Value) -> Result<()> {
        if self.closing.load(Ordering::SeqCst)
            || self.ended.load(Ordering::SeqCst)
            || !self.connected.load(Ordering::SeqCst)
        {
            return Err(RealtimeError::SessionClosed);
        }
        timeout(SEND_TIMEOUT, self.outbound.send(Message::Text(payload.to_string().into())))
            .await
            .map_err(|_| {
                RealtimeError::Timeout("the Muse Realtime Voice outbound queue stalled".into())
            })?
            .map_err(|_| RealtimeError::SessionClosed)
    }

    /// Asks the writer to send a close frame; Muse answers with its own, which ends the
    /// session for the reader.
    async fn request_close(&self) {
        if self.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(signal) = self.close.lock().await.take() {
            let _ = signal.send(());
        }
    }

    /// Stops the writer, waiting at most five seconds.
    async fn shutdown(&self) -> Result<()> {
        self.request_close().await;
        let handle = self.writer.lock().await.take();
        if let Some(mut handle) = handle
            && timeout(CLOSE_GRACE, &mut handle).await.is_err()
        {
            handle.abort();
            return Err(RealtimeError::connection(
                "the Muse Realtime Voice writer did not finish; abandoned",
            ));
        }
        Ok(())
    }

    /// Ends the session without waiting for the peer, committing the meter's last time.
    async fn stop(&self) {
        self.abort.abort();
        self.ended.store(true, Ordering::SeqCst);
        if let Some(meter) = self.meter.get() {
            meter.finish().await;
        }
    }
}

/// What the reader keeps of the conversation.
#[derive(Default)]
struct ReadState {
    /// Whether a reply is in progress.
    responding: bool,
    /// Whether a reply waits for the one in progress to end.
    reply_pending: bool,
    delegations: VecDeque<String>,
    transcript: MuseTranscript,
    /// The violation type of the safety stop the session saw, if any.
    policy_stop: Option<String>,
    close: Option<(Option<u16>, String)>,
}

/// An open Muse Realtime Voice session.
///
/// Read its events with [`next_event`](Self::next_event) from one task; any number of others
/// can [`subscribe`](Self::subscribe) to them, and send through the same session. A reply
/// asked for while one plays ([`reply_when_idle`](Self::reply_when_idle)) starts when that
/// reply ends, as the reader sees `response.done`.
pub struct MuseVoiceSession {
    info: MuseSessionInfo,
    config: MuseVoiceConfig,
    link: Arc<Link>,
    source: Mutex<WsSource>,
    tap: Tap,
    state: std::sync::Mutex<ReadState>,
    refusal_watch: Option<AbortHandle>,
}

impl std::fmt::Debug for MuseVoiceSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuseVoiceSession")
            .field("id", &self.info.id)
            .field("model", &self.info.model)
            .field("open", &self.is_open())
            .finish_non_exhaustive()
    }
}

impl MuseVoiceSession {
    fn new(
        ws: WsStream,
        info: MuseSessionInfo,
        config: MuseVoiceConfig,
        meter: Option<Arc<MuseVoiceMeter>>,
    ) -> Self {
        let (sink, source) = ws.split();
        let connected = Arc::new(AtomicBool::new(true));
        let (outbound, queue) = mpsc::channel(OUTBOUND_CAPACITY);
        let (close, close_signal) = oneshot::channel();
        let writer = tokio::spawn(writer_loop(sink, queue, close_signal, Arc::clone(&connected)));
        let link = Arc::new(Link {
            outbound,
            connected,
            ended: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            close: Mutex::new(Some(close)),
            abort: writer.abort_handle(),
            writer: Mutex::new(Some(writer)),
            meter: OnceLock::new(),
        });
        let refusal_watch = meter.map(|meter| {
            let mut refusals = meter.refusals();
            let _ = link.meter.set(meter);
            let watched = Arc::downgrade(&link);
            let session_id = info.id.clone();
            tokio::spawn(async move {
                if refusals.wait_for(Option::is_some).await.is_err() {
                    return;
                }
                let Some(link) = watched.upgrade() else { return };
                link.request_close().await;
                tokio::time::sleep(CLOSE_DEADLINE).await;
                if !link.ended.load(Ordering::SeqCst) {
                    tracing::error!(session.id = %session_id, "muse voice session did not close after refused spend; stopping it");
                    link.stop().await;
                }
            })
            .abort_handle()
        });
        Self {
            info,
            config,
            link,
            source: Mutex::new(source),
            tap: Tap::default(),
            state: std::sync::Mutex::new(ReadState::default()),
            refusal_watch,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ReadState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session's ID.
    pub fn id(&self) -> &str {
        &self.info.id
    }

    /// What `session.created` reported.
    pub fn info(&self) -> &MuseSessionInfo {
        &self.info
    }

    /// The configuration the session started with.
    pub fn config(&self) -> &MuseVoiceConfig {
        &self.config
    }

    /// Whether the session is still open.
    pub fn is_open(&self) -> bool {
        !self.link.ended.load(Ordering::SeqCst) && self.link.connected.load(Ordering::SeqCst)
    }

    /// Whether the reader saw the session end.
    pub fn has_ended(&self) -> bool {
        self.link.ended.load(Ordering::SeqCst)
    }

    /// The close code and reason, once the session closed.
    pub fn close_reason(&self) -> Option<(Option<u16>, String)> {
        self.state().close.clone()
    }

    /// The violation type of the safety stop the session saw, if any. A policy stop is
    /// final: [`continuation`](Self::continuation) refuses to carry the conversation on.
    pub fn policy_stop(&self) -> Option<String> {
        self.state().policy_stop.clone()
    }

    /// The conversation so far, from the session's finished transcripts.
    pub fn transcript(&self) -> MuseTranscript {
        self.state().transcript.clone()
    }

    /// The meter the session's time is metered with, if any.
    pub fn meter(&self) -> Option<&Arc<MuseVoiceMeter>> {
        self.link.meter.get()
    }

    /// `config` seeded with this session's conversation, to continue it in a new session,
    /// as after Muse's 60-minute limit.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ServerError`] with code `model.policy_stop` once the session saw a
    /// safety stop: the conversation that caused it is not sent again.
    pub fn continuation(&self, config: MuseVoiceConfig) -> Result<MuseVoiceConfig> {
        let state = self.state();
        if let Some(violation) = &state.policy_stop {
            return Err(RealtimeError::server(
                "model.policy_stop".to_string(),
                format!(
                    "Muse stopped this conversation under its safety policy ({violation}); a policy stop is not retried, so start a new conversation"
                ),
            ));
        }
        Ok(config.with_preseeded_history(state.transcript.seed()))
    }

    /// Streams caller audio, PCM16 at 24 kHz, at most ten seconds a call. Muse expects it in
    /// real time and closes a session that receives it much faster.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::AudioFormatError`] for an odd length or a chunk over ten seconds;
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn append_audio(&self, audio: &[u8]) -> Result<()> {
        if !audio.len().is_multiple_of(2) {
            return Err(RealtimeError::audio("PCM16 audio has an even number of bytes"));
        }
        if audio.len() > AUDIO_APPEND_LIMIT {
            return Err(RealtimeError::audio(format!(
                "send at most ten seconds ({AUDIO_APPEND_LIMIT} bytes) of audio a call, in real time"
            )));
        }
        self.send("input_audio_buffer.append", json!({ "audio": STANDARD.encode(audio) })).await
    }

    /// Ends the caller's turn under [`TurnDetection::Manual`].
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] under native VAD, which Muse refuses.
    pub async fn commit_audio(&self) -> Result<()> {
        if self.config.turn_detection() != TurnDetection::Manual {
            return Err(RealtimeError::config(
                "Muse takes audio commits only under TurnDetection::Manual; native VAD ends turns itself",
            ));
        }
        self.send("input_audio_buffer.commit", json!({})).await
    }

    /// Starts a reply now (`response.create`).
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn create_response(&self) -> Result<()> {
        self.send("response.create", json!({})).await
    }

    /// Starts a reply once none is playing: now when the session is idle, else when the reply
    /// in progress ends. A delegated result, a note or typed input is spoken only after a
    /// reply is asked for.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn reply_when_idle(&self) -> Result<()> {
        let now = {
            let mut state = self.state();
            if state.responding {
                state.reply_pending = true;
                false
            } else {
                true
            }
        };
        if now { self.create_response().await } else { Ok(()) }
    }

    /// Cancels the reply in progress (`response.cancel`); Muse ends it with a cancelled
    /// `response.done`.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn cancel_response(&self) -> Result<()> {
        self.state().reply_pending = false;
        self.send("response.cancel", json!({})).await
    }

    /// Adds a developer instruction to the conversation, at most 1,024 estimated tokens. It
    /// is not spoken until a reply is asked for.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] for an empty instruction;
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn instruct(&self, text: &str) -> Result<()> {
        if text.trim().is_empty() {
            return Err(RealtimeError::config("an instruction needs text"));
        }
        let item = json!({
            "type": "instruction",
            "role": "developer",
            "content": [{ "type": "input_text", "text": fit_tokens(text, ITEM_TOKEN_LIMIT, false) }],
        });
        self.send("conversation.item.create", json!({ "item": item })).await
    }

    /// Whether this session created delegation `delegation_id`, among its last 256.
    pub fn knows_delegation(&self, delegation_id: &str) -> bool {
        self.state().delegations.iter().any(|id| id == delegation_id)
    }

    /// Answers a client delegation and has it spoken: a `delegation_output` commentary for a
    /// delegation this session created, else — as for one an earlier session created — a
    /// developer instruction carrying the result, followed by
    /// [`reply_when_idle`](Self::reply_when_idle). The text is cut to 1,024 estimated tokens.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn send_result(&self, delegation_id: &str, text: &str) -> Result<()> {
        let text = fit_tokens(text, ITEM_TOKEN_LIMIT, false);
        if self.knows_delegation(delegation_id) {
            let item = json!({
                "type": "commentary",
                "role": "delegation_output",
                "delegation_id": delegation_id,
                "content": [{ "type": "input_text", "text": text }],
            });
            self.send("conversation.item.create", json!({ "item": item })).await?;
        } else {
            tracing::debug!(session.id = %self.info.id, "muse result for an unknown delegation sent as an instruction");
            self.instruct(&format!("Result of a delegated task: {text}")).await?;
        }
        self.state().transcript.push(super::HistoryItem::new(
            super::HistoryRole::Developer,
            format!("Result of a delegated task: {text}"),
        ));
        self.reply_when_idle().await
    }

    /// Sends a tool's output for the Responses backend's call `call_id`
    /// (`delegation.item.create`), cut to 256 KiB. Once every call of the step is answered,
    /// [`continue_delegation`](Self::continue_delegation) lets the backend go on.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] for an empty or overlong call ID;
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn send_tool_output(&self, call_id: &str, output: &str) -> Result<()> {
        if call_id.trim().is_empty() || call_id.chars().count() > ID_LIMIT {
            return Err(RealtimeError::config(format!("a call ID is 1 to {ID_LIMIT} characters")));
        }
        let mut value = output;
        let cut;
        if output.len() > TOOL_OUTPUT_LIMIT {
            let mut end = TOOL_OUTPUT_LIMIT;
            while !output.is_char_boundary(end) {
                end -= 1;
            }
            cut = format!("{}…", &output[..end]);
            value = &cut;
        }
        let item = json!({
            "type": "function_call_output",
            "call_id": call_id,
            "output": { "type": "text", "value": value },
        });
        self.send("delegation.item.create", json!({ "item": item })).await
    }

    /// Lets the Responses backend continue after its calls are answered
    /// (`delegation.response.create`).
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn continue_delegation(&self) -> Result<()> {
        self.send("delegation.response.create", json!({})).await
    }

    /// Sends a client event of `kind` with `fields`, in Muse's envelope.
    async fn send(&self, kind: &str, fields: Value) -> Result<()> {
        let mut message = json!({ "type": kind });
        if let (Some(message), Value::Object(fields)) = (message.as_object_mut(), fields) {
            message.extend(fields);
        }
        let frame = json!({
            "event_id": format!("evt_{}", uuid::Uuid::new_v4().simple()),
            "type": kind,
            "message": message,
        });
        self.link.enqueue(&frame).await
    }

    /// Every event a reader of this session takes from then on, output audio excepted
    /// ([`MuseVoiceSubscription`]), so a delegation bridge or a logger sees delegations,
    /// tool calls and transcripts while another task drives the session.
    pub fn subscribe(&self) -> MuseVoiceSubscription {
        self.tap.subscribe()
    }

    /// Reads the next event.
    ///
    /// A `delegation.response.done` with usage commits the backend's tokens in an attached
    /// meter; a `response.done` starts a reply asked for while one played; a close commits
    /// the meter's last time.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SessionClosed`] once the session ended;
    /// [`RealtimeError::ConnectionError`] when the socket fails;
    /// [`RealtimeError::MessageError`] for a frame that is not a typed JSON event;
    /// [`RealtimeError::SpendRefused`] in place of every event but
    /// [`MuseVoiceEvent::Closed`] once the meter was refused spend, while the session closes.
    pub async fn next_event(&self) -> Result<MuseVoiceEvent> {
        let event = self.read_event().await;
        if let Ok(MuseVoiceEvent::ResponseDone { .. }) = &event {
            let pending = std::mem::take(&mut self.state().reply_pending);
            if pending && let Err(error) = self.create_response().await {
                tracing::warn!(error = %error, "muse voice reply asked for could not start");
            }
        }
        let Some(meter) = self.link.meter.get() else { return event };
        if let Ok(MuseVoiceEvent::DelegationDone { usage: Some(usage), delegation_id, .. }) = &event
        {
            let model = self.info.delegation_model.as_deref().unwrap_or("muse-responses");
            meter.record_delegation(model, delegation_id.as_deref(), usage).await;
        }
        if self.has_ended() {
            meter.finish().await;
        }
        match (event, meter.refused_error()) {
            (Ok(closed @ MuseVoiceEvent::Closed { .. }), _) => Ok(closed),
            (Ok(_), Some(refused)) => {
                self.link.request_close().await;
                Err(refused)
            }
            (event, _) => event,
        }
    }

    async fn read_event(&self) -> Result<MuseVoiceEvent> {
        if self.has_ended() {
            return Err(RealtimeError::SessionClosed);
        }
        let mut source = self.source.lock().await;
        if self.has_ended() {
            return Err(RealtimeError::SessionClosed);
        }
        loop {
            let event = match source.next().await {
                Some(Ok(Message::Text(text))) => parse(&text)?,
                Some(Ok(Message::Close(frame))) => MuseVoiceEvent::Closed {
                    code: frame.as_ref().map(|frame| u16::from(frame.code)),
                    reason: frame.map(|frame| frame.reason.to_string()).unwrap_or_default(),
                },
                Some(Ok(Message::Binary(_))) => {
                    tracing::warn!("muse voice sent a binary frame; skipped");
                    continue;
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
                Some(Err(_)) | None => {
                    MuseVoiceEvent::Closed { code: None, reason: "the socket dropped".into() }
                }
            };
            self.record(&event);
            if self.tap.has_subscribers()
                && !matches!(event, MuseVoiceEvent::OutputAudio { .. })
                && !self.tap.send(&event)
            {
                tracing::error!(session.id = %self.info.id, "a muse voice subscriber fell too far behind and lost control events; closing the session");
                self.link.request_close().await;
            }
            if matches!(event, MuseVoiceEvent::Closed { .. }) {
                self.tap.close();
                // Answers Muse's close frame and stops the writer.
                self.link.request_close().await;
            }
            return Ok(event);
        }
    }

    /// Keeps what later reads and sends depend on, before subscribers see the event, so no
    /// result outruns its delegation.
    fn record(&self, event: &MuseVoiceEvent) {
        let mut state = self.state();
        match event {
            MuseVoiceEvent::ResponseCreated { .. } => state.responding = true,
            MuseVoiceEvent::ResponseDone { .. } => state.responding = false,
            MuseVoiceEvent::DelegationCreated { delegation_id } => {
                if state.delegations.len() == DELEGATION_MEMORY {
                    state.delegations.pop_front();
                }
                state.delegations.push_back(delegation_id.clone());
            }
            MuseVoiceEvent::InputTranscriptCompleted { .. }
            | MuseVoiceEvent::OutputTranscriptDone { .. } => {
                state.transcript.observe(event);
            }
            MuseVoiceEvent::SafetyViolation { violation_type } => {
                tracing::warn!(session.id = %self.info.id, violation.kind = %violation_type, "muse stopped a turn under its safety policy");
                state.policy_stop = Some(violation_type.clone());
            }
            MuseVoiceEvent::Closed { code, reason } => {
                state.close = Some((*code, reason.clone()));
                state.responding = false;
                self.link.ended.store(true, Ordering::SeqCst);
            }
            _ => {}
        }
    }

    /// Closes the session as soon as any of `controls` is frozen, while the returned guard is
    /// held: asks Muse to close, and stops the session when it has not closed ten seconds
    /// later.
    ///
    /// Pass the controls the run checks — `Runner::governance()`, `RealtimeRunner::governance()`
    /// and any in `RunConfig::governance` — so one freeze refuses the delegated work and ends
    /// the conversation. With no controls the guard never acts.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use adk_core::GovernanceControl;
    /// use adk_realtime::muse::{MuseVoiceConfig, MuseVoiceSessions};
    ///
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// let kill_switch = GovernanceControl::new();
    /// let session = MuseVoiceSessions::new(std::env::var("META_API_KEY")?)
    ///     .connect(MuseVoiceConfig::new("Be brief."))
    ///     .await?;
    /// let _guard = session.close_on_freeze([kill_switch.clone()]);
    /// kill_switch.freeze("incident 4103");
    /// # Ok(()) }
    /// ```
    pub fn close_on_freeze(
        &self,
        controls: impl IntoIterator<Item = GovernanceControl>,
    ) -> CallFreezeGuard {
        let controls: Vec<GovernanceControl> = controls.into_iter().collect();
        let link = Arc::downgrade(&self.link);
        let session_id = self.info.id.clone();
        let task = tokio::spawn(async move {
            if controls.is_empty() {
                return std::future::pending().await;
            }
            let refusals = controls.iter().map(|control| Box::pin(control.refused()));
            let (refusal, _, _) = futures::future::select_all(refusals).await;
            tracing::warn!(session.id = %session_id, error = %refusal.diagnostics(), "governance froze; closing the muse voice session");
            let Some(link) = link.upgrade() else { return };
            link.request_close().await;
            tokio::time::sleep(CLOSE_DEADLINE).await;
            if !link.ended.load(Ordering::SeqCst) {
                tracing::error!(session.id = %session_id, "muse voice session did not close after a freeze; stopping it");
                link.stop().await;
            }
        });
        CallFreezeGuard::new(task)
    }

    /// Asks Muse to close; keep reading until [`MuseVoiceEvent::Closed`], then call
    /// [`close`](Self::close).
    pub async fn request_close(&self) {
        self.link.request_close().await;
    }

    /// Stops the transport, waiting at most five seconds for the writer, and commits an
    /// attached meter's last time.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConnectionError`] when the writer had to be abandoned.
    pub async fn close(&self) -> Result<()> {
        let stopped = self.link.shutdown().await;
        self.link.ended.store(true, Ordering::SeqCst);
        self.tap.close();
        if let Some(meter) = self.link.meter.get() {
            meter.finish().await;
        }
        stopped
    }
}

impl Drop for MuseVoiceSession {
    fn drop(&mut self) {
        self.link.abort.abort();
        self.tap.close();
        if let Some(watch) = &self.refusal_watch {
            watch.abort();
        }
        // A dropped session still commits the time it ran.
        if let Some(meter) = self.link.meter.get().cloned()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move { meter.finish().await });
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::{WebSocketStream, accept_async};

    pub(crate) type Peer = WebSocketStream<TcpStream>;

    /// The next text frame from the client, as JSON.
    pub(crate) async fn receive(peer: &mut Peer) -> Value {
        loop {
            match peer.next().await {
                Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).unwrap(),
                Some(Ok(_)) => {}
                other => panic!("the client sent no frame: {other:?}"),
            }
        }
    }

    /// The next client frame that is not an audio append.
    pub(crate) async fn receive_control(peer: &mut Peer) -> Value {
        loop {
            let frame = receive(peer).await;
            if frame["type"] != "input_audio_buffer.append" {
                return frame;
            }
        }
    }

    pub(crate) async fn reply(peer: &mut Peer, event: Value) {
        peer.send(Message::Text(event.to_string().into())).await.unwrap();
    }

    /// A server event in Muse's envelope.
    pub(crate) fn server(kind: &str, fields: Value) -> Value {
        let mut message = json!({ "type": kind });
        message.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        json!({ "event_id": "evt-1", "type": kind, "message": message })
    }

    pub(crate) async fn created(peer: &mut Peer) {
        let session = json!({ "session": {
            "id": "voyager/model_api/realtime/0001",
            "model": "muse-realtime-voice-1.0",
            "audio": {"output": {"voice": "jade"}},
            "delegation": {"type": "RESPONSES", "responses": {"model": "muse-spark-1.3"}},
        }});
        reply(peer, server("session.created", session)).await;
    }

    pub(crate) async fn mock<F, Fut>(script: F) -> (String, JoinHandle<()>)
    where
        F: FnOnce(Peer) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            script(accept_async(stream).await.unwrap()).await;
        });
        (url, server)
    }

    pub(crate) fn client(url: &str) -> MuseVoiceSessions {
        MuseVoiceSessions::new("test-key").with_url(url)
    }

    #[tokio::test]
    async fn the_key_goes_only_in_the_handshake_and_debug_hides_it() {
        let (url, server) = mock(|mut peer| async move {
            let handshake = receive(&mut peer).await;
            assert_eq!(handshake["authorization"]["access_token"], "test-key");
            assert_eq!(handshake["model"], "muse-realtime-voice-1.0");
            created(&mut peer).await;
            let append = receive(&mut peer).await;
            assert_eq!(append["message"]["type"], "input_audio_buffer.append");
            assert_eq!(append["message"]["audio"], "AAA=");
            assert!(append["event_id"].as_str().unwrap().starts_with("evt_"));
        })
        .await;
        let sessions = client(&url);
        assert!(!format!("{sessions:?}").contains("test-key"));
        let session = sessions.connect(MuseVoiceConfig::new("Be brief.")).await.unwrap();
        assert_eq!(session.id(), "voyager/model_api/realtime/0001");
        assert_eq!(session.info().delegation_model.as_deref(), Some("muse-spark-1.3"));
        session.append_audio(&[0, 0]).await.unwrap();
        assert!(session.append_audio(&[0]).await.is_err());
        assert!(session.append_audio(&vec![0; AUDIO_APPEND_LIMIT + 2]).await.is_err());
        assert!(session.commit_audio().await.is_err());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_refused_handshake_names_the_field_and_is_not_retried() {
        let (url, server) = mock(|mut peer| async move {
            receive(&mut peer).await;
            let error = json!({ "error": {
                "type": "invalid_request_error",
                "param": "session.delegation.responses.tools[0].type",
                "message": "not a supported tool type",
            }});
            reply(&mut peer, server("error", error)).await;
            let frame = CloseFrame { code: CloseCode::Policy, reason: "Bad handshake".into() };
            let _ = peer.close(Some(frame)).await;
        })
        .await;
        let refused = client(&url).connect(MuseVoiceConfig::new("x")).await.unwrap_err();
        assert!(
            matches!(&refused, RealtimeError::ServerError { code, message }
                if code == "model.muse.realtime_rejected"
                    && message.contains("session.delegation.responses.tools[0].type")),
            "{refused:?}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_1011_close_while_starting_is_retried() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut peer = accept_async(stream).await.unwrap();
            receive(&mut peer).await;
            let frame = CloseFrame { code: CloseCode::Error, reason: "internal".into() };
            let _ = peer.close(Some(frame)).await;
            let (stream, _) = listener.accept().await.unwrap();
            let mut peer = accept_async(stream).await.unwrap();
            receive(&mut peer).await;
            created(&mut peer).await;
            let _ = peer.next().await;
        });
        let session = client(&url).connect(MuseVoiceConfig::new("x")).await.unwrap();
        assert!(session.is_open());
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_result_is_spoken_once_the_reply_in_progress_ends() {
        let (url, server) = mock(|mut peer| async move {
            receive(&mut peer).await;
            created(&mut peer).await;
            reply(&mut peer, server("conversation.delegation.created", json!({"delegation_id": "fallback_resp-1__0"}))).await;
            reply(&mut peer, server("response.created", json!({"response": {"id": "resp-1"}}))).await;
            let commentary = receive_control(&mut peer).await;
            assert_eq!(
                commentary["message"]["item"],
                json!({
                    "type": "commentary", "role": "delegation_output",
                    "delegation_id": "fallback_resp-1__0",
                    "content": [{"type": "input_text", "text": "Arrives at 3 pm."}],
                })
            );
            reply(&mut peer, server("response.done", json!({"response": {"id": "resp-1", "status": "completed", "usage": {"total_tokens": 9}}}))).await;
            assert_eq!(receive_control(&mut peer).await["message"]["type"], "response.create");
            let unknown = receive_control(&mut peer).await;
            assert_eq!(unknown["message"]["item"]["type"], "instruction");
            assert_eq!(unknown["message"]["item"]["role"], "developer");
            assert_eq!(receive_control(&mut peer).await["message"]["type"], "response.create");
        })
        .await;
        let session = client(&url).connect(MuseVoiceConfig::new("x")).await.unwrap();
        assert!(matches!(session.next_event().await, Ok(MuseVoiceEvent::DelegationCreated { .. })));
        assert!(matches!(session.next_event().await, Ok(MuseVoiceEvent::ResponseCreated { .. })));
        session.send_result("fallback_resp-1__0", "Arrives at 3 pm.").await.unwrap();
        assert_eq!(
            session.next_event().await.unwrap(),
            MuseVoiceEvent::ResponseDone {
                response_id: Some("resp-1".into()),
                status: Some("completed".into()),
                total_tokens: Some(9),
            }
        );
        // A delegation of an earlier session goes as an instruction, spoken at once.
        session.send_result("fallback_resp-0__0", "Order 7 shipped.").await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_safety_stop_refuses_the_continuation() {
        let (url, server) = mock(|mut peer| async move {
            receive(&mut peer).await;
            created(&mut peer).await;
            reply(&mut peer, server("safety_violation", json!({"violation_type": "PROMPT"}))).await;
            let _ = peer.close(None).await;
        })
        .await;
        let session = client(&url).connect(MuseVoiceConfig::new("x")).await.unwrap();
        assert_eq!(
            session.next_event().await.unwrap(),
            MuseVoiceEvent::SafetyViolation { violation_type: "PROMPT".into() }
        );
        let refused = session.continuation(MuseVoiceConfig::new("x")).unwrap_err();
        assert!(
            matches!(refused, RealtimeError::ServerError { code, .. } if code == "model.policy_stop")
        );
        assert!(matches!(session.next_event().await, Ok(MuseVoiceEvent::Closed { .. })));
        assert!(matches!(session.next_event().await, Err(RealtimeError::SessionClosed)));
        server.await.unwrap();
    }
}
