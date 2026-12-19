//! The GPT-Live client and session over the primary WebSocket.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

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

use super::config::LiveConfig;
use super::events::{CloseReason, LiveContext, LiveEvent, LiveSessionInfo, LiveUsage, parse};
use super::tokens::{APPEND_TOKEN_LIMIT, estimate_tokens};
use super::{OPENAI_LIVE_URL, SAMPLE_RATE};
use crate::error::{RealtimeError, Result};
use crate::openai::session::{
    CLOSE_GRACE, OUTBOUND_CAPACITY, WsSource, shutdown_writer, writer_loop,
};

/// Largest frame accepted in either direction. A 30 s fixture is 1.92 MB of base64.
const FRAME_LIMIT: usize = 4_000_000;
/// Bound on the WebSocket handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
/// Bound on the wait for `session.started` after `session.start`.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(12);
/// Bound on a send waiting for queue space; a queue full this long means a stalled peer.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
/// Most characters of an `event_id` or a `delegation_id`.
const ID_LIMIT: usize = 512;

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
        self.open(&self.base_url, start).await
    }

    fn is_residency_host(&self) -> bool {
        let host = self.base_url.split("://").nth(1).unwrap_or_default();
        host.starts_with("us.api.") || host.starts_with("eu.api.")
    }

    pub(crate) async fn open(&self, url: &str, start: Value) -> Result<LiveSession> {
        let key = self.api_key.expose_secret();
        if key.trim().is_empty() {
            return Err(RealtimeError::AuthError("set an OpenAI API key for GPT-Live".into()));
        }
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
        let (sink, mut source) = ws.split();
        let connected = Arc::new(AtomicBool::new(true));
        let (outbound, queue) = mpsc::channel(OUTBOUND_CAPACITY);
        let (close, close_signal) = oneshot::channel();
        let writer = tokio::spawn(writer_loop(sink, queue, close_signal, Arc::clone(&connected)));
        let abort = writer.abort_handle();
        let started = async {
            outbound
                .send(Message::Text(start.to_string().into()))
                .await
                .map_err(|_| RealtimeError::SessionClosed)?;
            await_started(&mut source).await
        };
        let info = match timeout(STARTUP_TIMEOUT, started).await {
            Ok(Ok(info)) => info,
            Ok(Err(error)) => {
                abort.abort();
                return Err(error);
            }
            Err(_) => {
                abort.abort();
                return Err(RealtimeError::Timeout("waiting for session.started".into()));
            }
        };
        tracing::debug!(session.id = %info.id, "gpt-live session started");
        Ok(LiveSession {
            info,
            outbound,
            connected,
            close: Mutex::new(Some(close)),
            writer: Mutex::new(Some(writer)),
            abort,
            source: Mutex::new(source),
            closing: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            ending: std::sync::Mutex::new(Ending::default()),
        })
    }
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

/// How a session ended, once it has.
#[derive(Debug, Default)]
struct Ending {
    reason: Option<CloseReason>,
    usage: Option<LiveUsage>,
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
    outbound: mpsc::Sender<Message>,
    connected: Arc<AtomicBool>,
    close: Mutex<Option<oneshot::Sender<()>>>,
    writer: Mutex<Option<JoinHandle<()>>>,
    abort: AbortHandle,
    source: Mutex<WsSource>,
    closing: AtomicBool,
    ended: AtomicBool,
    ending: std::sync::Mutex<Ending>,
}

impl std::fmt::Debug for LiveSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSession")
            .field("id", &self.info.id)
            .field("model", &self.info.model)
            .field("ended", &self.ended.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl LiveSession {
    /// The session's ID.
    pub fn id(&self) -> &str {
        &self.info.id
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

    /// Whether the session can still take commands.
    pub fn is_open(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
            && !self.closing.load(Ordering::SeqCst)
            && !self.ended.load(Ordering::SeqCst)
    }

    /// Queues one block of 24 kHz mono PCM16 input, up to one second. Pace input in real time.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::AudioFormatError`] for an empty, odd-length or over-long block;
    /// [`RealtimeError::SessionClosed`] once the session is closing.
    pub async fn append_audio(&self, pcm: &[u8]) -> Result<()> {
        if pcm.is_empty() || !pcm.len().is_multiple_of(2) || pcm.len() > SAMPLE_RATE * 2 {
            return Err(RealtimeError::audio(
                "send 1 to 24,000 whole PCM16 samples per GPT-Live audio block",
            ));
        }
        use base64::Engine as _;
        let audio = base64::engine::general_purpose::STANDARD.encode(pcm);
        self.send(json!({ "type": "session.input_audio.append", "audio": audio })).await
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
        if let Some(id) = delegation_id
            && (id.trim().is_empty() || id.len() > ID_LIMIT)
        {
            return Err(RealtimeError::config("a delegation ID is 1 to 512 characters"));
        }
        let event_id = format!("evt_{}", uuid::Uuid::new_v4().simple());
        self.send(json!({
            "type": kind.append_type(),
            "event_id": event_id,
            "content": content,
            "delegation_id": delegation_id,
        }))
        .await?;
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
    /// [`RealtimeError::MessageError`] for a frame that is not a typed JSON event.
    pub async fn next_event(&self) -> Result<LiveEvent> {
        if self.ended.load(Ordering::SeqCst) {
            return Err(RealtimeError::SessionClosed);
        }
        let mut source = self.source.lock().await;
        loop {
            match source.next().await {
                Some(Ok(Message::Text(text))) => {
                    let event = parse(&text, true)?;
                    if let LiveEvent::Closed { reason, usage, .. } = &event {
                        self.end(*reason, *usage);
                    }
                    return Ok(event);
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                Some(Ok(Message::Binary(_))) => {
                    tracing::warn!("gpt-live sent a binary frame; skipped");
                }
                Some(Ok(Message::Close(_))) | None => {
                    self.end(Some(CloseReason::ConnectionLost), None);
                    return Err(RealtimeError::SessionClosed);
                }
                Some(Err(_)) => {
                    self.end(Some(CloseReason::ConnectionLost), None);
                    return Err(RealtimeError::connection("GPT-Live socket read failed"));
                }
            }
        }
    }

    fn end(&self, reason: Option<CloseReason>, usage: Option<LiveUsage>) {
        if self.ended.swap(true, Ordering::SeqCst) {
            return;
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
        if self.ended.load(Ordering::SeqCst) || self.closing.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.enqueue(Message::Text(json!({ "type": "session.close" }).to_string().into())).await
    }

    /// Stops the transport, waiting at most five seconds for the writer.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConnectionError`] when the writer had to be abandoned.
    pub async fn close(&self) -> Result<()> {
        shutdown_writer(&self.close, &self.writer, CLOSE_GRACE).await
    }

    pub(crate) async fn send(&self, payload: Value) -> Result<()> {
        if self.closing.load(Ordering::SeqCst) {
            return Err(RealtimeError::SessionClosed);
        }
        self.enqueue(Message::Text(payload.to_string().into())).await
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
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.abort.abort();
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

    #[test]
    fn the_base_url_selects_residency_hosts() {
        let eu =
            LiveSessions::new("k").with_base_url(format!("{}/", super::super::OPENAI_LIVE_EU_URL));
        assert_eq!(eu.base_url(), "wss://eu.api.openai.com/v1/live/sessions");
        assert!(eu.is_residency_host());
        assert!(!LiveSessions::new("k").is_residency_host());
        assert!(!format!("{eu:?}").contains("\"k\""));
    }
}
