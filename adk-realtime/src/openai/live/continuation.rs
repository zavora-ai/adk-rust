//! Stored sessions: forks, recordings, and reconnecting after a session ends.

use std::time::Duration;

use bytes::{Bytes, BytesMut};
use serde_json::{Value, json};

use super::config::{
    INPUT_MESSAGE_LIMIT, LiveAudioFormat, LiveConfig, LiveDelegationMode, LiveMessage, LiveRole,
    ResponsesBackend,
};
use super::decisions::DecisionSets;
use super::events::{LiveEvent, LiveSessionInfo};
use super::session::{LiveSession, LiveSessions, Shape};
use super::tokens::{INPUT_TOKEN_LIMIT, estimate_tokens};
use crate::error::{RealtimeError, Result};

/// The whole recording download, connection included, is abandoned after this long.
const RECORDING_TIMEOUT: Duration = Duration::from_secs(300);
const RECORDING_CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
/// The largest recording kept in memory: about three hours of stereo 24 kHz PCM16.
const RECORDING_LIMIT: usize = 1 << 30;

/// What a fork changes from its source. A fork inherits the source's model, voice,
/// instructions and context, and only these settings can be overridden. Its speech
/// eagerness and whether its Responses backend hears the caller's audio are inherited too,
/// and Live refuses any override of them: [`LiveSessions::fork`] refuses a backend that sets
/// [`include_input_audio`](ResponsesBackend::include_input_audio), even to `false`, before
/// connecting.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::{ForkOptions, LiveAudioFormat};
///
/// let options = ForkOptions::new().with_store(true).with_audio_format(LiveAudioFormat::Pcmu);
/// # let _ = options;
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ForkOptions {
    /// Whether OpenAI stores the fork. `false` leaves the source's recording in place.
    pub store: Option<bool>,
    /// The fork's audio format, in and out.
    pub audio_format: Option<LiveAudioFormat>,
    /// New Responses backend settings. Only a source that already uses Responses delegation
    /// takes them; the delegation type cannot change.
    pub responses: Option<ResponsesBackend>,
}

impl ForkOptions {
    /// A fork that changes nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets whether OpenAI stores the fork.
    #[must_use]
    pub fn with_store(mut self, store: bool) -> Self {
        self.store = Some(store);
        self
    }

    /// Sets the fork's audio format.
    #[must_use]
    pub fn with_audio_format(mut self, format: LiveAudioFormat) -> Self {
        self.audio_format = Some(format);
        self
    }

    /// Replaces the Responses backend settings of a source that delegates to Responses.
    #[must_use]
    pub fn with_responses(mut self, backend: ResponsesBackend) -> Self {
        self.responses = Some(backend);
        self
    }

    fn start_event(&self) -> Result<Value> {
        let mut session = json!({});
        if let Some(store) = self.store {
            session["store"] = json!(store);
        }
        if let Some(format) = self.audio_format {
            session["audio"] = json!({ "format": format.to_wire() });
        }
        if let Some(backend) = &self.responses {
            backend.check_unchanged_input_audio("a fork")?;
            session["delegation"] = LiveDelegationMode::Responses(backend.clone()).to_wire()?;
        }
        Ok(json!({ "type": "session.start", "session": session }))
    }
}

/// How to continue a conversation in a new session. GPT-Live has no resume handle: a
/// stored session is forked, and any other is replaced by a new session seeded with the
/// saved history.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum SessionContinuation {
    /// Fork the stored session, which carries its audio and context forward.
    Fork {
        /// The stored session.
        session_id: String,
        /// What the fork changes.
        options: ForkOptions,
    },
    /// Start a new session from this configuration, its startup history holding the saved
    /// transcript ([`TranscriptBuffer::seed`]).
    Seed(LiveConfig),
}

impl SessionContinuation {
    /// The continuation after `previous`: a fork, still stored, when `previous` was stored;
    /// otherwise `config` seeded with `transcript`.
    pub fn after(
        previous: &LiveSessionInfo,
        config: LiveConfig,
        transcript: &TranscriptBuffer,
    ) -> Self {
        if previous.store == Some(true) {
            Self::Fork {
                session_id: previous.id.clone(),
                options: ForkOptions::new().with_store(true),
            }
        } else {
            Self::Seed(config.with_input(transcript.seed()))
        }
    }
}

/// The spoken conversation of a session as text, kept to seed a session that replaces it.
///
/// Feed it every [`LiveEvent`]: input transcripts become user messages and output
/// transcripts assistant messages, consecutive deltas joined into one message.
/// Facts the application must keep, such as a verified delegation result, go in with
/// [`push`](Self::push).
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::{LiveMessage, LiveRole, TranscriptBuffer};
///
/// let mut transcript = TranscriptBuffer::new();
/// transcript.push(LiveMessage::new(LiveRole::User, "Where is order 7?"));
/// transcript.push(LiveMessage::new(LiveRole::Developer, "Order 7 shipped on Monday."));
/// assert_eq!(transcript.seed().len(), 2);
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscriptBuffer {
    messages: Vec<LiveMessage>,
    /// Whether the last message is a transcript still receiving deltas.
    open: bool,
}

impl TranscriptBuffer {
    /// An empty transcript.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the text of a transcript event; other events change nothing. Returns the
    /// transcript message the event completed, when it starts the other side's turn.
    pub fn observe(&mut self, event: &LiveEvent) -> Option<LiveMessage> {
        let (role, delta) = match event {
            LiveEvent::InputTranscript { delta, .. } => (LiveRole::User, delta),
            LiveEvent::OutputTranscript { delta, .. } => (LiveRole::Assistant, delta),
            _ => return None,
        };
        match self.messages.last_mut() {
            Some(last) if self.open && last.role == role => {
                last.text.push_str(delta);
                None
            }
            _ => {
                let completed = self.messages.last().filter(|_| self.open).cloned();
                self.messages.push(LiveMessage::new(role, delta.clone()));
                self.open = true;
                completed
            }
        }
    }

    /// Adds a whole message, such as a verified result, closing the transcript turn.
    pub fn push(&mut self, message: LiveMessage) {
        self.messages.push(message);
        self.open = false;
    }

    /// Every message so far.
    pub fn messages(&self) -> &[LiveMessage] {
        &self.messages
    }

    /// The newest messages that fit a session's startup history: at most 128 messages and
    /// 8,192 estimated tokens, oldest dropped first.
    pub fn seed(&self) -> Vec<LiveMessage> {
        let mut tokens = 0;
        let mut kept: Vec<LiveMessage> = self
            .messages
            .iter()
            .rev()
            .filter(|message| !message.text.trim().is_empty())
            .take(INPUT_MESSAGE_LIMIT)
            .take_while(|message| {
                tokens += estimate_tokens(&message.text) + 4;
                tokens <= INPUT_TOKEN_LIMIT
            })
            .cloned()
            .collect();
        kept.reverse();
        kept
    }
}

/// Session IDs are `live_` and 1 to 128 letters, digits, `_` or `-`.
fn check_session_id(id: &str) -> Result<()> {
    let rest = id.strip_prefix("live_").unwrap_or_default();
    if (1..=128).contains(&rest.len())
        && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Ok(());
    }
    Err(RealtimeError::config(
        "a GPT-Live session ID is live_ followed by 1 to 128 letters, digits, _ or -",
    ))
}

impl LiveSessions {
    /// Starts a new session from stored session `session_id`'s completed recording, on the
    /// fork WebSocket. The fork inherits the source's model, voice, instructions, context,
    /// audio format and delegation type unless `options` overrides them.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] for a malformed session ID or invalid overrides,
    /// checked before connecting; otherwise as [`connect`](Self::connect), including the
    /// API's refusal of a source that was not stored or has not finished.
    pub async fn fork(&self, session_id: &str, options: ForkOptions) -> Result<LiveSession> {
        check_session_id(session_id)?;
        let start = options.start_event()?;
        let shape = Shape {
            format: options.audio_format.unwrap_or_default(),
            delegation: if options.responses.is_some() { "responses" } else { "client" },
        };
        let url = format!("{}/{session_id}/fork", self.base_url());
        self.open(&url, start, shape).await
    }

    /// Opens the session `continuation` describes.
    ///
    /// # Errors
    ///
    /// As [`fork`](Self::fork) or [`connect`](Self::connect).
    pub async fn resume(&self, continuation: SessionContinuation) -> Result<LiveSession> {
        match continuation {
            SessionContinuation::Fork { session_id, options } => {
                self.fork(&session_id, options).await
            }
            SessionContinuation::Seed(config) => self.connect(config).await,
        }
    }

    /// Continues the conversation of a session that ended, such as one whose connection
    /// dropped: a stored session is forked, and when the fork is refused — its recording
    /// can still be finalizing — or the session was not stored, a new session starts from
    /// `config` seeded with `transcript`.
    ///
    /// Results of delegations the earlier session created go to the new session with
    /// [`LiveSession::append_result`], which sends them session-wide.
    ///
    /// # Errors
    ///
    /// As [`connect`](Self::connect); an authentication failure of the fork is returned
    /// without the fallback.
    pub async fn reconnect(
        &self,
        previous: &LiveSessionInfo,
        config: LiveConfig,
        transcript: &TranscriptBuffer,
    ) -> Result<LiveSession> {
        let seeded = config.clone().with_input(transcript.seed());
        let decisions = DecisionSets::from_config(&config);
        let session = match SessionContinuation::after(previous, config, transcript) {
            SessionContinuation::Fork { session_id, options } => {
                match self.fork(&session_id, options).await {
                    Err(error @ RealtimeError::AuthError(_)) => Err(error),
                    Err(error) => {
                        tracing::warn!(
                            session.id = %session_id,
                            error.kind = error.kind(),
                            "gpt-live fork refused; starting a seeded session instead"
                        );
                        self.connect(seeded).await
                    }
                    forked => forked,
                }
            }
            continuation => self.resume(continuation).await,
        }?;
        // A fork does not echo the triggers it inherits, so the configuration names them.
        session.remember_decisions(decisions);
        Ok(session)
    }

    /// Downloads the recording of stored session `session_id`: a stereo WAV, the caller
    /// on the left and Live on the right. Recordings are kept for 30 days, and none exists
    /// for a session that was not stored or under zero data retention.
    ///
    /// # Errors
    ///
    /// - [`RealtimeError::ConfigError`] for a malformed session ID.
    /// - [`RealtimeError::AuthError`] for a missing or refused API key.
    /// - [`RealtimeError::ServerError`] with the HTTP status as its code when no recording
    ///   exists or the API fails.
    /// - [`RealtimeError::Timeout`] after five minutes; [`RealtimeError::ConnectionError`]
    ///   when the request fails or the recording passes 1 GiB.
    pub async fn download_recording(&self, session_id: &str) -> Result<Bytes> {
        check_session_id(session_id)?;
        let key = self.api_key()?;
        let base = self.rest_url();
        adk_core::ensure_crypto_provider();
        let client = reqwest::Client::builder()
            .timeout(RECORDING_TIMEOUT)
            .connect_timeout(RECORDING_CONNECT_TIMEOUT)
            .build()
            .map_err(|_| RealtimeError::connection("could not build the HTTP client"))?;
        let failed = |error: reqwest::Error| {
            if error.is_timeout() {
                RealtimeError::Timeout("downloading the GPT-Live recording".into())
            } else {
                RealtimeError::connection(
                    "the GPT-Live recording download failed; check the network",
                )
            }
        };
        let mut response = client
            .get(format!("{base}/{session_id}/content"))
            .bearer_auth(key)
            .send()
            .await
            .map_err(failed)?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(RealtimeError::AuthError(format!(
                "the recording download was refused with HTTP {status}; check the API key's project"
            )));
        }
        if !status.is_success() {
            let message = if status == reqwest::StatusCode::NOT_FOUND {
                format!(
                    "no recording for {session_id}: it needs store: true, a finished session, no zero data retention, and is kept 30 days"
                )
            } else {
                format!("the recording download failed with HTTP {status}")
            };
            return Err(RealtimeError::ServerError { code: status.as_u16().to_string(), message });
        }
        let mut body = BytesMut::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > RECORDING_LIMIT {
                return Err(RealtimeError::connection("the GPT-Live recording passes 1 GiB"));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body.freeze())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    use super::*;
    use crate::openai::live::LiveContext;
    use crate::openai::live::session::tests::{Peer, client, receive, reply, started};

    type Script = Box<
        dyn FnOnce(Peer, Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
            + Send,
    >;

    fn script<Fut>(body: impl FnOnce(Peer, Value) -> Fut + Send + 'static) -> Script
    where
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        Box::new(move |peer, start| Box::pin(body(peer, start)))
    }

    /// A local server that takes one socket per script, in order, recording each path.
    async fn sockets(
        scripts: Vec<Script>,
    ) -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v1/live/sessions", listener.local_addr().unwrap());
        let paths = Arc::new(Mutex::new(Vec::new()));
        let seen = paths.clone();
        let server = tokio::spawn(async move {
            for script in scripts {
                let (stream, _) = listener.accept().await.unwrap();
                let seen = seen.clone();
                let record = move |request: &Request, response: Response| {
                    seen.lock().unwrap().push(request.uri().path().to_string());
                    Ok(response)
                };
                let mut peer = accept_hdr_async(stream, record).await.unwrap();
                let start = receive(&mut peer).await;
                script(peer, start).await;
            }
        });
        (url, paths, server)
    }

    #[tokio::test]
    async fn reconnect_seeds_the_transcript_and_reroutes_late_results() {
        let first = script(|mut peer, _| async move {
            started(&mut peer).await;
            for (kind, delta) in [
                ("session.input_transcript.delta", "Where is "),
                ("session.input_transcript.delta", "order 7?"),
                ("session.output_transcript.delta", "Let me check."),
            ] {
                reply(&mut peer, json!({"type": kind, "event_id": "t", "delta": delta, "start_ms": 0, "end_ms": 1})).await;
            }
            reply(
                &mut peer,
                json!({"type": "session.delegation.created",
                "delegation": {"id": "del_1", "type": "delegation", "target": "client"}}),
            )
            .await;
            // The connection drops with the delegation still running.
        });
        let second = script(|mut peer, start| async move {
            assert_eq!(
                start["session"]["input"],
                json!([
                    {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Where is order 7?"}]},
                    {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Let me check."}]}
                ])
            );
            started(&mut peer).await;
            let late = receive(&mut peer).await;
            assert_eq!(
                (late["type"].as_str(), late["content"].as_str(), late["delegation_id"].is_null()),
                (Some("session.commentary.append"), Some("Order 7 shipped Monday."), true)
            );
            reply(
                &mut peer,
                json!({"type": "session.delegation.created",
                "delegation": {"id": "del_2", "type": "delegation", "target": "client"}}),
            )
            .await;
            assert_eq!(receive(&mut peer).await["delegation_id"], "del_2");
        });
        let (url, paths, server) = sockets(vec![first, second]).await;
        let sessions = client(&url);
        let config = LiveConfig::new("You track orders.");
        let first = sessions.connect(config.clone()).await.unwrap();
        let mut transcript = TranscriptBuffer::new();
        while let Ok(event) = first.next_event().await {
            transcript.observe(&event);
        }
        assert!(first.knows_delegation("del_1"));
        assert_eq!(first.close_reason(), Some(crate::openai::live::CloseReason::ConnectionLost));

        let second = sessions.reconnect(first.info(), config, &transcript).await.unwrap();
        second.append_result("del_1", "Order 7 shipped Monday.").await.unwrap();
        assert!(matches!(second.next_event().await.unwrap(), LiveEvent::DelegationCreated { .. }));
        second.append_result("del_2", "Done.").await.unwrap();
        server.await.unwrap();
        assert_eq!(*paths.lock().unwrap(), ["/v1/live/sessions", "/v1/live/sessions"]);
    }

    #[tokio::test]
    async fn a_stored_session_forks_and_falls_back_to_a_seed_when_refused() {
        let refused = script(|mut peer, start| async move {
            assert_eq!(start, json!({"type": "session.start", "session": {"store": true}}));
            reply(&mut peer, json!({"type": "error", "error": {"code": "session_not_ready", "type": "invalid_request_error", "message": "x"}})).await;
        });
        let seeded = script(|mut peer, start| async move {
            assert_eq!(start["session"]["input"][0]["content"][0]["text"], "Hello?");
            started(&mut peer).await;
        });
        let (url, paths, server) = sockets(vec![refused, seeded]).await;
        let mut previous =
            LiveSessionInfo { id: "live_abc-1".to_string(), ..LiveSessionInfo::default() };
        previous.store = Some(true);
        let mut transcript = TranscriptBuffer::new();
        transcript.push(LiveMessage::new(LiveRole::User, "Hello?"));
        let live =
            client(&url).reconnect(&previous, LiveConfig::new("hi"), &transcript).await.unwrap();
        assert_eq!(live.id(), "live_test1");
        server.await.unwrap();
        assert_eq!(
            *paths.lock().unwrap(),
            ["/v1/live/sessions/live_abc-1/fork", "/v1/live/sessions"]
        );
    }

    #[tokio::test]
    async fn a_fork_sends_its_overrides_and_takes_the_echoed_format() {
        let fork = script(|mut peer, start| async move {
            assert_eq!(
                start,
                json!({"type": "session.start", "session": {"store": false,
                    "audio": {"format": {"type": "audio/pcmu", "rate": 8000}},
                    "delegation": {"type": "responses", "responses": {"model": "gpt-6-luna"}}}})
            );
            reply(&mut peer, json!({"type": "session.started", "session": {"id": "live_fork1",
                "audio": {"format": {"type": "audio/pcmu", "rate": 8000}}, "delegation": {"type": "responses"}}})).await;
            assert!(receive(&mut peer).await["delegation_id"].is_null());
        });
        let (url, paths, server) = sockets(vec![fork]).await;
        let sessions = client(&url);
        assert!(matches!(
            sessions.fork("live_", ForkOptions::new()).await,
            Err(RealtimeError::ConfigError(_))
        ));
        assert!(sessions.fork("live_a/b", ForkOptions::new()).await.is_err());
        // A fork inherits whether the backend hears the caller; even `false` is refused unsent.
        for include in [true, false] {
            let backend = ResponsesBackend::new("gpt-6.3-astra").include_input_audio(include);
            assert!(matches!(
                sessions.fork("live_src", ForkOptions::new().with_responses(backend)).await,
                Err(RealtimeError::ConfigError(_))
            ));
        }
        let options = ForkOptions::new()
            .with_store(false)
            .with_audio_format(LiveAudioFormat::Pcmu)
            .with_responses(ResponsesBackend::new("gpt-6-luna"));
        let live = sessions.fork("live_src", options).await.unwrap();
        assert_eq!((live.id(), live.audio_format()), ("live_fork1", LiveAudioFormat::Pcmu));
        assert!(live.append_context(LiveContext::Thinking, "x", Some("del_1")).await.is_err());
        live.append_result("del_1", "Done.").await.unwrap();
        server.await.unwrap();
        assert_eq!(*paths.lock().unwrap(), ["/v1/live/sessions/live_src/fork"]);
    }

    #[test]
    fn the_seed_keeps_the_newest_messages_that_fit() {
        let mut transcript = TranscriptBuffer::new();
        for turn in 0..200 {
            transcript.push(LiveMessage::new(LiveRole::User, format!("turn {turn}")));
        }
        let seed = transcript.seed();
        assert_eq!(
            (seed.len(), seed[0].text.as_str(), seed[127].text.as_str()),
            (128, "turn 72", "turn 199")
        );
        let mut long = TranscriptBuffer::new();
        for _ in 0..3 {
            long.push(LiveMessage::new(LiveRole::Assistant, "word ".repeat(3_000)));
        }
        assert_eq!(long.seed().len(), 2);
    }

    #[tokio::test]
    async fn the_recording_downloads_with_the_key_and_reports_a_missing_one() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for answer in ["200 OK", "404 Not Found"] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = vec![0; 4096];
                let read = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..read]).to_string();
                assert!(request.starts_with("GET /v1/live/sessions/live_rec1/content "));
                assert!(request.to_ascii_lowercase().contains("authorization: bearer sk-local"));
                let body = if answer.starts_with("200") { "RIFFwave" } else { "" };
                let reply = format!(
                    "HTTP/1.1 {answer}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let sessions = client(&format!("ws://{addr}/v1/live/sessions"));
        assert_eq!(
            sessions.download_recording("live_rec1").await.unwrap(),
            Bytes::from_static(b"RIFFwave")
        );
        let missing = sessions.download_recording("live_rec1").await;
        assert!(
            matches!(missing, Err(RealtimeError::ServerError { code, message }) if code == "404" && message.contains("store: true"))
        );
        assert!(sessions.download_recording("rec1").await.is_err());
        server.await.unwrap();
    }
}
