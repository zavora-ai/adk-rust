//! The socket of one live interaction, implementing [`RealtimeSession`].

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use bytes::BytesMut;
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, Stream, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};

use super::meter::InteractionMeter;
use super::protocol::{Ending, Outcome, Protocol, ResultDisposition, Status};
use super::request::{TurnDetection, create_request, session_value};
use super::usage::InteractionUsage;
use super::wire::{
    ClientFrame, CreateResponse, ErrorEnvelope, InputContent, Parsed, ServerFrame, parse_frame,
};
use super::{API_KEY_HEADER, GeminiInteractionsModel};
use crate::audio::AudioChunk;
use crate::config::RealtimeConfig;
use crate::error::{RealtimeError, Result};
use crate::events::{ClientEvent, ServerEvent, ToolResponse};
use crate::session::{ContextMutationOutcome, DisconnectReason, RealtimeSession};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The largest frame the socket reads or writes.
const FRAME_LIMIT: usize = 4_000_000;
/// Opening the socket.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
/// From the connect frame to `interaction.connected`.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(12);
/// Queueing one frame for the writer.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Writing one frame to the socket.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Waiting for the service to close the socket after `interaction.complete`.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Frames the writer queues.
const WRITER_CAPACITY: usize = 256;
/// Events read from the socket and not yet returned.
const EVENT_QUEUE_LIMIT: usize = 1_024;
/// 20 ms of 16 kHz mono PCM16, the frame the service took in the live check.
const AUDIO_FRAME_BYTES: usize = 640;

/// A live interaction on the Gemini Live Interactions API, from
/// [`GeminiInteractionsModel::connect_session`] or [`connect`](crate::RealtimeModel::connect).
///
/// The interaction is created with `POST /v1beta/interactions` and attached to with
/// `interaction.connect`. Its ID is the session ID. The session meters itself when it is
/// connected in a metered [`ModelCallScope`](adk_core::ModelCallScope): see
/// [`GeminiInteractionsModel`].
///
/// | Server frame | [`ServerEvent`] |
/// |--------------|-----------------|
/// | `interaction.connected` | [`SessionCreated`](ServerEvent::SessionCreated) |
/// | `output.audio.append`, `output.audio.stop` | [`AudioDelta`](ServerEvent::AudioDelta), [`AudioDone`](ServerEvent::AudioDone) (24 kHz PCM16) |
/// | `output.transcript.*` from the model | [`TranscriptDelta`](ServerEvent::TranscriptDelta), [`TranscriptDone`](ServerEvent::TranscriptDone) |
/// | `output.transcript.*` from the user | [`InputTranscriptDelta`](ServerEvent::InputTranscriptDelta), [`InputTranscriptCompleted`](ServerEvent::InputTranscriptCompleted) |
/// | `function_call` | [`FunctionCallDone`](ServerEvent::FunctionCallDone), arguments as a JSON string |
/// | `output.interrupted` | [`SpeechStarted`](ServerEvent::SpeechStarted), as Gemini Live reports `interrupted` |
/// | status `idle`, `interaction.completed`, `interaction.cancelled` (or `canceled`) | [`ResponseDone`](ServerEvent::ResponseDone) with the response's usage as `usageMetadata` |
/// | `interaction.requires_reconnection` | [`SessionUpdated`](ServerEvent::SessionUpdated) with `requiresReconnection: true` |
/// | `error` | [`Error`](ServerEvent::Error) |
/// | `step.*` and unknown frames | nothing |
///
/// A tool result for a call already answered, or for a call the service stopped waiting for,
/// is dropped and never sent: the service would take it as a new turn and bill it.
pub struct GeminiInteractionsSession {
    interaction_id: String,
    model: String,
    detection: TurnDetection,
    connected: Arc<AtomicBool>,
    outbound: mpsc::Sender<Message>,
    writer: parking_lot::Mutex<Option<JoinHandle<()>>>,
    reader: Mutex<SplitStream<Socket>>,
    queue: parking_lot::Mutex<VecDeque<ServerEvent>>,
    protocol: parking_lot::Mutex<Protocol>,
    meter: Option<InteractionMeter>,
    audio: parking_lot::Mutex<BytesMut>,
    disconnect: parking_lot::Mutex<Option<DisconnectReason>>,
    /// Set once the stream has ended and the meter has settled.
    ended: AtomicBool,
    /// The refusal returned once before the stream ends.
    refusal_reported: AtomicBool,
}

impl std::fmt::Debug for GeminiInteractionsSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiInteractionsSession")
            .field("interaction_id", &self.interaction_id)
            .field("model", &self.model)
            .field("connected", &self.is_connected())
            .finish_non_exhaustive()
    }
}

fn http_error(status: reqwest::StatusCode, body: &[u8]) -> RealtimeError {
    let error = serde_json::from_slice::<ErrorEnvelope>(body)
        .ok()
        .and_then(|e| e.error)
        .unwrap_or_default();
    let message = error.message.unwrap_or_else(|| format!("HTTP {status}"));
    tracing::warn!(
        http.status = status.as_u16(),
        error.code = error.code.as_deref().unwrap_or("none"),
        "gemini interactions create failed"
    );
    match status.as_u16() {
        401 | 403 => RealtimeError::AuthError(format!(
            "Gemini Live Interactions refused the API key ({status}): {message}"
        )),
        _ => RealtimeError::ServerError {
            code: error.code.unwrap_or_else(|| status.as_u16().to_string()),
            message,
        },
    }
}

/// Creates the interaction and returns its ID.
async fn create(model: &GeminiInteractionsModel, config: &RealtimeConfig) -> Result<String> {
    let body = create_request(&model.model_id, config)?;
    let mut key = HeaderValue::from_str(model.api_key())
        .map_err(|_| RealtimeError::AuthError("the API key is not a valid header value".into()))?;
    key.set_sensitive(true);
    let response = model
        .http
        .post(format!("{}/interactions", model.rest_base))
        .header(API_KEY_HEADER, key)
        .json(&body)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                RealtimeError::Timeout("creating the Gemini Live interaction".into())
            } else {
                RealtimeError::connection(
                    "creating the Gemini Live interaction failed; check the network",
                )
            }
        })?;
    let status = response.status();
    let bytes = response.bytes().await.map_err(|error| {
        if error.is_timeout() {
            RealtimeError::Timeout("reading the Gemini Live interaction".into())
        } else {
            RealtimeError::connection("reading the Gemini Live interaction failed")
        }
    })?;
    if !status.is_success() {
        return Err(http_error(status, &bytes));
    }
    serde_json::from_slice::<CreateResponse>(&bytes)
        .ok()
        .and_then(|created| created.id)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            RealtimeError::provider("Gemini Live Interactions created an interaction without an ID")
        })
}

/// Opens the live socket and attaches it to `interaction_id`.
async fn attach(model: &GeminiInteractionsModel, interaction_id: &str) -> Result<Socket> {
    let mut request = model.live_url.as_str().into_client_request().map_err(|_| {
        RealtimeError::config(format!("invalid Gemini Live Interactions URL {}", model.live_url))
    })?;
    let mut key = HeaderValue::from_str(model.api_key())
        .map_err(|_| RealtimeError::AuthError("the API key is not a valid header value".into()))?;
    key.set_sensitive(true);
    request.headers_mut().insert(API_KEY_HEADER, key);
    let limits = WebSocketConfig::default()
        .max_message_size(Some(FRAME_LIMIT))
        .max_frame_size(Some(FRAME_LIMIT));
    let (mut socket, _) =
        timeout(CONNECT_TIMEOUT, connect_async_with_config(request, Some(limits), true))
            .await
            .map_err(|_| {
                RealtimeError::Timeout("opening the Gemini Live Interactions socket".into())
            })?
            .map_err(|error| match error {
                tungstenite::Error::Http(response) => RealtimeError::connection(format!(
                    "Gemini Live Interactions handshake failed with HTTP {}",
                    response.status()
                )),
                _ => RealtimeError::connection(
                    "Gemini Live Interactions handshake failed; check the network and TLS",
                ),
            })?;
    let connect = serde_json::to_string(&ClientFrame::Connect { id: interaction_id })?;
    timeout(WRITE_TIMEOUT, socket.send(Message::Text(connect.into())))
        .await
        .map_err(|_| RealtimeError::Timeout("sending interaction.connect".into()))?
        .map_err(|_| RealtimeError::connection("sending interaction.connect failed"))?;
    Ok(socket)
}

/// Reads until `interaction.connected`.
async fn await_connected(socket: &mut Socket) -> Result<()> {
    let wait = async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => match parse_frame(&text) {
                    Parsed::Frame(ServerFrame::Connected {}) => return Ok(()),
                    Parsed::Frame(ServerFrame::Error { error }) => {
                        let error = error.unwrap_or_default();
                        return Err(RealtimeError::ServerError {
                            code: error.code.unwrap_or_else(|| "error".into()),
                            message: error.message.unwrap_or_default(),
                        });
                    }
                    other => {
                        tracing::debug!(frame = ?kind_of(&other), "gemini interactions frame before connected; ignored")
                    }
                },
                Some(Ok(Message::Close(frame))) => {
                    let reason = frame
                        .map(|f| format!("{}:{}", u16::from(f.code), f.reason.as_str()))
                        .unwrap_or_default();
                    return Err(RealtimeError::connection(format!(
                        "Gemini Live Interactions closed the socket before connecting ({reason})"
                    )));
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => {
                    return Err(RealtimeError::connection(
                        "Gemini Live Interactions socket ended before connecting",
                    ));
                }
            }
        }
    };
    timeout(STARTUP_TIMEOUT, wait)
        .await
        .map_err(|_| RealtimeError::Timeout("waiting for interaction.connected".into()))?
}

fn kind_of(parsed: &Parsed) -> &str {
    match parsed {
        Parsed::Frame(_) => "frame",
        Parsed::Malformed { event_type } => event_type,
        Parsed::Ignored => "ignored",
    }
}

async fn write_loop(
    mut sink: SplitSink<Socket, Message>,
    mut outbound: mpsc::Receiver<Message>,
    connected: Arc<AtomicBool>,
) {
    while let Some(message) = outbound.recv().await {
        let close = matches!(message, Message::Close(_));
        match timeout(WRITE_TIMEOUT, sink.send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "gemini interactions write failed");
                break;
            }
            Err(_) => {
                tracing::warn!("gemini interactions write timed out");
                break;
            }
        }
        if close {
            break;
        }
    }
    connected.store(false, Ordering::SeqCst);
}

impl GeminiInteractionsSession {
    /// Creates an interaction for `config` and attaches a socket to it.
    pub(crate) async fn connect(
        model: &GeminiInteractionsModel,
        config: RealtimeConfig,
    ) -> Result<Self> {
        adk_core::ensure_crypto_provider();
        // Checked before anything is sent.
        create_request(&model.model_id, &config)?;
        let scope = model.scope.clone().or_else(adk_core::ModelCallScope::current);
        let meter = match scope {
            Some(scope) if !scope.is_unmetered() => {
                Some(InteractionMeter::start(scope, &model.model_id, model.pricing).await?)
            }
            Some(_) => {
                tracing::debug!("gemini interactions session connected in an unmetered scope");
                None
            }
            None => {
                tracing::warn!(
                    "gemini interactions session connected outside a model-call scope; its tokens are not metered"
                );
                None
            }
        };
        let attached = async {
            let interaction_id = create(model, &config).await?;
            if let Some(meter) = &meter {
                meter.set_interaction(&interaction_id).await;
            }
            let mut socket = attach(model, &interaction_id).await?;
            await_connected(&mut socket).await?;
            Ok::<_, RealtimeError>((interaction_id, socket))
        };
        let (interaction_id, socket) = match attached.await {
            Ok(attached) => attached,
            Err(error) => {
                if let Some(meter) = &meter {
                    meter.finish(None, false).await;
                }
                return Err(error);
            }
        };
        tracing::info!(interaction.id = %interaction_id, "gemini interactions session connected");
        let (sink, source) = socket.split();
        let connected = Arc::new(AtomicBool::new(true));
        let (outbound, receiver) = mpsc::channel(WRITER_CAPACITY);
        let writer = tokio::spawn(write_loop(sink, receiver, Arc::clone(&connected)));
        let model_id = model.model_id.clone();
        let mut queue = VecDeque::new();
        queue.push_back(ServerEvent::SessionCreated {
            event_id: "evt_0".to_string(),
            session: session_value(&interaction_id, &model_id),
        });
        Ok(Self {
            protocol: parking_lot::Mutex::new(Protocol::new(
                &interaction_id,
                &model_id,
                meter.is_some(),
            )),
            interaction_id,
            model: model_id,
            detection: TurnDetection::from_config(&config),
            connected,
            outbound,
            writer: parking_lot::Mutex::new(Some(writer)),
            reader: Mutex::new(source),
            queue: parking_lot::Mutex::new(queue),
            meter,
            audio: parking_lot::Mutex::new(BytesMut::new()),
            disconnect: parking_lot::Mutex::new(None),
            ended: AtomicBool::new(false),
            refusal_reported: AtomicBool::new(false),
        })
    }

    /// The interaction's ID, which a socket attaches to with `interaction.connect`.
    pub fn interaction_id(&self) -> &str {
        &self.interaction_id
    }

    /// The interaction's running token totals reported so far.
    pub fn usage(&self) -> InteractionUsage {
        self.protocol.lock().usage_total()
    }

    /// Whether the service asked for a reconnection (`interaction.requires_reconnection`),
    /// with the time it gave, if any. The session also reports it as a
    /// [`ServerEvent::SessionUpdated`] whose session has `requiresReconnection: true`.
    pub fn reconnection_requested(&self) -> Option<Option<String>> {
        self.protocol.lock().reconnection().map(|left| left.map(str::to_string))
    }

    /// Replaces the system instruction mid-session (`interaction.update`).
    ///
    /// The service applies an update while the interaction is idle or awaiting a tool result.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] while the model is answering;
    /// [`RealtimeError::NotConnected`] after the socket ended.
    pub async fn update_instruction(&self, instruction: &str) -> Result<()> {
        if !self.protocol.lock().accepts_update() {
            return Err(RealtimeError::config(
                "Gemini Live Interactions applies interaction.update only while idle or awaiting a tool result; retry after the response",
            ));
        }
        self.send_frame(&ClientFrame::Update { system_instruction: instruction }).await
    }

    async fn send_frame(&self, frame: &ClientFrame<'_>) -> Result<()> {
        if !self.is_connected() {
            return Err(RealtimeError::NotConnected);
        }
        let text = serde_json::to_string(frame)?;
        self.enqueue(Message::Text(text.into())).await
    }

    async fn enqueue(&self, message: Message) -> Result<()> {
        match timeout(SEND_TIMEOUT, self.outbound.send(message)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(RealtimeError::SessionClosed),
            Err(_) => {
                Err(RealtimeError::Timeout("queueing a Gemini Live Interactions frame".into()))
            }
        }
    }

    async fn send_pcm(&self, data: &[u8]) -> Result<()> {
        let frames: Vec<_> = {
            let mut buffer = self.audio.lock();
            buffer.extend_from_slice(data);
            let whole = buffer.len() - buffer.len() % AUDIO_FRAME_BYTES;
            let ready = buffer.split_to(whole);
            ready
                .chunks(AUDIO_FRAME_BYTES)
                .map(|chunk| base64::engine::general_purpose::STANDARD.encode(chunk))
                .collect()
        };
        for data in frames {
            self.send_frame(&ClientFrame::AudioAppend { data }).await?;
        }
        Ok(())
    }

    /// Takes what one frame did: queues its events, meters its usage, answers a refused call.
    async fn apply(&self, outcome: Outcome) {
        let Outcome { events, usage, refused_call, ending } = outcome;
        if let Some((call_id, name)) = refused_call {
            let result = serde_json::json!({"error": "too many calls are awaiting results; call again later"});
            let frame = ClientFrame::FunctionResult {
                call_id: &call_id,
                name: &name,
                is_error: true,
                result: &result,
            };
            if let Err(error) = self.send_frame(&frame).await {
                tracing::warn!(error = %error, "gemini interactions could not refuse a call");
            }
        }
        {
            let mut queue = self.queue.lock();
            for event in events {
                if queue.len() >= EVENT_QUEUE_LIMIT {
                    tracing::warn!(
                        "gemini interactions event queue full; dropping the oldest event"
                    );
                    queue.pop_front();
                }
                queue.push_back(event);
            }
        }
        if let (Some(meter), Some(total)) = (&self.meter, usage)
            && meter.observe(total).await.is_err()
        {
            // The meter keeps its hold for what the service reports next.
            let _ = self.send_frame(&ClientFrame::Cancel {}).await;
        }
        if let Some(ending) = ending {
            tracing::info!(interaction.id = %self.interaction_id, ending = ?ending, "gemini interactions ended");
            if ending == Ending::Failed {
                self.connected.store(false, Ordering::SeqCst);
            }
        }
    }

    /// Settles the session once the socket has ended.
    async fn end_stream(&self, reason: Option<DisconnectReason>) {
        self.connected.store(false, Ordering::SeqCst);
        if let Some(reason) = reason {
            *self.disconnect.lock() = Some(reason);
        }
        if self.ended.swap(true, Ordering::SeqCst) {
            return;
        }
        let (unreported, total) = {
            let protocol = self.protocol.lock();
            (protocol.has_unreported_activity(), protocol.usage_total())
        };
        if let Some(meter) = &self.meter {
            meter.finish(Some(total).filter(|_| !unreported), unreported).await;
        }
        let _ = self.outbound.try_send(Message::Close(None));
    }

    /// Reads frames until one yields an event or the socket ends.
    async fn read_event(&self, reader: &mut SplitStream<Socket>) -> Option<Result<ServerEvent>> {
        loop {
            if let Some(event) = self.queue.lock().pop_front() {
                return Some(Ok(event));
            }
            if let Some(meter) = &self.meter
                && let Some(error) = meter.refusal().await
                && !self.refusal_reported.swap(true, Ordering::SeqCst)
            {
                return Some(Err(error));
            }
            if self.ended.load(Ordering::SeqCst) {
                return None;
            }
            match reader.next().await {
                Some(Ok(Message::Text(text))) => match parse_frame(&text) {
                    Parsed::Frame(frame) => {
                        let outcome = self.protocol.lock().on_frame(frame);
                        self.apply(outcome).await;
                    }
                    Parsed::Malformed { event_type } => {
                        tracing::warn!(event_type = %event_type, "gemini interactions frame did not match its type; ignored");
                    }
                    Parsed::Ignored => tracing::debug!(
                        bytes = text.len(),
                        "gemini interactions frame without an event type; ignored"
                    ),
                },
                Some(Ok(Message::Close(frame))) => {
                    let reason = frame.map(|f| DisconnectReason {
                        code: Some(u16::from(f.code)),
                        reason: f.reason.as_str().to_string(),
                    });
                    self.end_stream(Some(
                        reason.unwrap_or(DisconnectReason { code: None, reason: String::new() }),
                    ))
                    .await;
                }
                Some(Ok(
                    Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_),
                )) => {}
                Some(Err(error)) => {
                    tracing::warn!(error = %error, "gemini interactions socket failed");
                    self.end_stream(Some(DisconnectReason {
                        code: None,
                        reason: "socket error".into(),
                    }))
                    .await;
                }
                None => self.end_stream(None).await,
            }
        }
    }
}

#[async_trait]
impl RealtimeSession for GeminiInteractionsSession {
    fn session_id(&self) -> &str {
        &self.interaction_id
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn disconnect_reason(&self) -> Option<DisconnectReason> {
        self.disconnect.lock().clone()
    }

    async fn send_audio(&self, audio: &AudioChunk) -> Result<()> {
        if audio.format.sample_rate != 16_000 || audio.format.channels != 1 {
            return Err(RealtimeError::audio(format!(
                "Gemini Live Interactions takes 16 kHz mono PCM16 input, not {} Hz with {} channels; resample before sending",
                audio.format.sample_rate, audio.format.channels
            )));
        }
        self.send_pcm(&audio.data).await
    }

    async fn send_audio_base64(&self, audio_base64: &str) -> Result<()> {
        let data = base64::engine::general_purpose::STANDARD
            .decode(audio_base64)
            .map_err(|_| RealtimeError::audio("audio is not valid base64"))?;
        self.send_pcm(&data).await
    }

    async fn send_text(&self, text: &str) -> Result<()> {
        self.send_frame(&ClientFrame::Input { content: vec![InputContent::Text { text }] }).await
    }

    async fn send_video_frame(&self, mime_type: &str, data_base64: &str) -> Result<()> {
        self.send_frame(&ClientFrame::VideoAppend { mime_type, data: data_base64 }).await
    }

    async fn send_tool_response(&self, response: ToolResponse) -> Result<()> {
        let call_id = response.call_id.as_str();
        let disposition = self.protocol.lock().claim_result(call_id);
        match disposition {
            ResultDisposition::Send { name } => {
                // `RealtimeAgent` reports a failed tool as `{"error": ...}`.
                let is_error = response
                    .output
                    .as_object()
                    .is_some_and(|object| object.len() == 1 && object.contains_key("error"));
                let frame = ClientFrame::FunctionResult {
                    call_id,
                    name: &name,
                    is_error,
                    result: &response.output,
                };
                match self.send_frame(&frame).await {
                    Ok(()) => {
                        self.protocol.lock().result_sent(call_id);
                        Ok(())
                    }
                    Err(error) => {
                        self.protocol.lock().result_failed(call_id);
                        Err(error)
                    }
                }
            }
            ResultDisposition::Stale => {
                tracing::debug!(call.id = %call_id, "gemini interactions dropped a result for a settled call");
                Ok(())
            }
            ResultDisposition::Unknown => Err(RealtimeError::ToolError(format!(
                "no Gemini Live Interactions call has the ID {call_id}; answer the call_id of a FunctionCallDone event"
            ))),
        }
    }

    async fn commit_audio(&self) -> Result<()> {
        let tail = std::mem::take(&mut *self.audio.lock());
        if !tail.is_empty() {
            let data = base64::engine::general_purpose::STANDARD.encode(&tail);
            self.send_frame(&ClientFrame::AudioAppend { data }).await?;
        }
        match self.detection {
            TurnDetection::Manual => self.send_frame(&ClientFrame::ActivityEnd {}).await,
            TurnDetection::Automatic => Ok(()),
        }
    }

    async fn clear_audio(&self) -> Result<()> {
        self.audio.lock().clear();
        Ok(())
    }

    async fn create_response(&self) -> Result<()> {
        // The service answers on its own once a turn or every tool result is in.
        Ok(())
    }

    async fn interrupt(&self) -> Result<()> {
        self.audio.lock().clear();
        match self.detection {
            // With manual detection only the client can take the turn.
            TurnDetection::Manual => self.send_frame(&ClientFrame::ActivityStart {}).await,
            // The service's own detection cuts the model off when the user speaks;
            // `interaction.cancel` would end the interaction.
            TurnDetection::Automatic => Ok(()),
        }
    }

    async fn send_event(&self, event: ClientEvent) -> Result<()> {
        match event {
            ClientEvent::AudioDelta { audio, .. } => self.send_pcm(&audio).await,
            ClientEvent::InputAudioBufferCommit => self.commit_audio().await,
            ClientEvent::InputAudioBufferClear => self.clear_audio().await,
            ClientEvent::ResponseCreate { .. } => self.create_response().await,
            ClientEvent::ResponseCancel => self.interrupt().await,
            ClientEvent::Message { role, parts } => {
                let text: Vec<&str> = parts
                    .iter()
                    .filter_map(|part| match part {
                        adk_core::types::Part::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                if text.is_empty() {
                    return Err(RealtimeError::config(
                        "Gemini Live Interactions takes text parts in a message",
                    ));
                }
                tracing::debug!(role = %role, "gemini interactions sends a message as input text");
                let joined = text.join("\n");
                self.send_text(&joined).await
            }
            ClientEvent::UpdateSession { instructions, tools } => {
                if tools.is_some() {
                    return Err(RealtimeError::config(
                        "Gemini Live Interactions fixes tools when the interaction is created; connect a new session to change them",
                    ));
                }
                match instructions {
                    Some(instruction) => self.update_instruction(&instruction).await,
                    None => Ok(()),
                }
            }
            ClientEvent::ConversationItemTruncate { .. } | ClientEvent::OutputAudioBufferClear => {
                Err(RealtimeError::config(
                    "Gemini Live Interactions has no conversation.item.truncate or output_audio_buffer.clear; stop your own playback instead",
                ))
            }
            ClientEvent::SessionUpdate { .. } | ClientEvent::ConversationItemCreate { .. } => {
                Err(RealtimeError::config(
                    "Gemini Live Interactions has no session.update or conversation.item.create; use update_instruction or send_text",
                ))
            }
        }
    }

    async fn next_event(&self) -> Option<Result<ServerEvent>> {
        let mut reader = self.reader.lock().await;
        self.read_event(&mut reader).await
    }

    fn events(&self) -> Pin<Box<dyn Stream<Item = Result<ServerEvent>> + Send + '_>> {
        Box::pin(futures::stream::unfold(self, |session| async move {
            session.next_event().await.map(|event| (event, session))
        }))
    }

    async fn close(&self) -> Result<()> {
        if self.ended.load(Ordering::SeqCst) {
            return Ok(());
        }
        // `interaction.complete` asks the service for the final usage before it closes.
        if self.is_connected() && self.protocol.lock().status() != Status::Ended {
            let _ = self.send_frame(&ClientFrame::Complete {}).await;
        }
        let Ok(mut reader) = self.reader.try_lock() else {
            // Another task is reading; it sees the completion and settles the session.
            return Ok(());
        };
        let drained =
            timeout(CLOSE_TIMEOUT, async { while self.read_event(&mut reader).await.is_some() {} })
                .await;
        if drained.is_err() {
            tracing::warn!(interaction.id = %self.interaction_id, "gemini interactions did not close in time; closing the socket");
            self.end_stream(Some(DisconnectReason {
                code: None,
                reason: "closed by the client".into(),
            }))
            .await;
        }
        Ok(())
    }

    async fn mutate_context(&self, config: RealtimeConfig) -> Result<ContextMutationOutcome> {
        let accepts = self.protocol.lock().accepts_update();
        let Some(instruction) =
            config.instruction.as_deref().filter(|_| accepts && self.is_connected())
        else {
            return Ok(ContextMutationOutcome::RequiresResumption(Box::new(config)));
        };
        if config.tools.is_some() {
            tracing::debug!(
                "gemini interactions keeps the tools it was created with; only the instruction is updated"
            );
        }
        self.send_frame(&ClientFrame::Update { system_instruction: instruction }).await?;
        Ok(ContextMutationOutcome::Applied)
    }
}

impl Drop for GeminiInteractionsSession {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.lock().take() {
            writer.abort();
        }
        if !self.ended.load(Ordering::SeqCst)
            && let Some(meter) = self.meter.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let unreported = self.protocol.lock().has_unreported_activity();
            runtime.spawn(async move { meter.finish(None, unreported).await });
        }
    }
}
