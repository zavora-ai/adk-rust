//! OpenAI WebRTC transport implementation.
//!
//! This module provides the WebRTC-based transport for OpenAI's Realtime API,
//! offering lower-latency audio compared to the WebSocket transport.
//!
//! The module includes:
//! - [`OpusCodec`] — Opus encoder/decoder wrapping `audiopus` for PCM16 ↔ Opus conversion.
//! - [`OpenAIWebRTCSession`] — WebRTC session implementing `RealtimeSession` via `str0m`.

use std::convert::TryFrom;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use audiopus::coder::{Decoder, Encoder};
use audiopus::{Application, Channels, MutSignals, SampleRate};
use parking_lot::Mutex as ParkingMutex;
use str0m::change::SdpAnswer;
use str0m::channel::ChannelId;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{Mutex, Notify, mpsc, watch};

use std::sync::atomic::AtomicU64;

use crate::audio::AudioEncoding;
use crate::config::RealtimeConfig;
use crate::error::{RealtimeError, Result};
use crate::events::ServerEvent;

/// Maximum size of an encoded Opus frame in bytes.
///
/// Opus frames are typically much smaller than this, but we allocate a
/// generous buffer to avoid truncation. 4000 bytes is well above the
/// maximum possible Opus frame size for typical audio configurations.
const MAX_OPUS_FRAME_BYTES: usize = 4000;

/// Maximum number of decoded samples per channel per frame.
///
/// At 48 kHz with 120ms frames (the maximum Opus frame duration),
/// this would be 5760 samples. We use 5760 as a safe upper bound.
const MAX_DECODED_SAMPLES_PER_CHANNEL: usize = 5760;

/// Opus audio codec for encoding PCM16 to Opus and decoding Opus to PCM16.
///
/// Wraps `audiopus` encoder and decoder, configured for a specific sample rate
/// and channel count. Used internally by `OpenAIWebRTCSession` to transcode
/// audio between the PCM16 format used by `adk-realtime` and the Opus format
/// required by WebRTC media tracks.
///
/// # Example
///
/// ```rust,ignore
/// use adk_realtime::openai::webrtc::OpusCodec;
///
/// let mut codec = OpusCodec::new(24000, 1)?;
///
/// // Encode PCM16 samples to Opus
/// let pcm: Vec<i16> = vec![0; 480]; // 20ms at 24kHz mono
/// let opus_data = codec.encode(&pcm)?;
///
/// // Decode Opus back to PCM16
/// let decoded = codec.decode(&opus_data)?;
/// ```
pub struct OpusCodec {
    encoder: Encoder,
    decoder: Decoder,
    sample_rate: SampleRate,
    channels: Channels,
}

impl OpusCodec {
    /// Creates a new Opus codec with the given sample rate and channel count.
    ///
    /// The encoder is configured for VoIP application mode, which is optimized
    /// for speech and low-latency communication.
    ///
    /// # Arguments
    ///
    /// * `sample_rate` — Sample rate in Hz. Must be one of: 8000, 12000, 16000, 24000, 48000.
    /// * `channels` — Number of audio channels. Must be 1 (mono) or 2 (stereo).
    ///
    /// # Errors
    ///
    /// Returns `RealtimeError::OpusCodecError` if the sample rate or channel count
    /// is not supported by Opus, or if encoder/decoder creation fails.
    pub fn new(sample_rate: u32, channels: u8) -> Result<Self> {
        let sample_rate = SampleRate::try_from(sample_rate as i32)
            .map_err(|e| RealtimeError::opus(format!("Invalid sample rate {sample_rate}: {e}")))?;

        let channels = match channels {
            1 => Channels::Mono,
            2 => Channels::Stereo,
            other => {
                return Err(RealtimeError::opus(format!(
                    "Invalid channel count {other}: must be 1 (mono) or 2 (stereo)"
                )));
            }
        };

        let encoder = Encoder::new(sample_rate, channels, Application::Voip)
            .map_err(|e| RealtimeError::opus(format!("Failed to create Opus encoder: {e}")))?;

        let decoder = Decoder::new(sample_rate, channels)
            .map_err(|e| RealtimeError::opus(format!("Failed to create Opus decoder: {e}")))?;

        Ok(Self { encoder, decoder, sample_rate, channels })
    }

    /// Encodes PCM16 audio samples to an Opus frame.
    ///
    /// The input must contain a valid number of samples for an Opus frame at the
    /// configured sample rate. For example, at 24 kHz mono, valid frame sizes are
    /// 120, 240, 480, 960, 1920, or 2880 samples (corresponding to 2.5ms, 5ms,
    /// 10ms, 20ms, 40ms, or 60ms frame durations).
    ///
    /// # Arguments
    ///
    /// * `pcm` — PCM16 audio samples. For stereo, samples must be interleaved.
    ///
    /// # Errors
    ///
    /// Returns `RealtimeError::OpusCodecError` if encoding fails (e.g., invalid
    /// frame size or internal Opus error).
    pub fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>> {
        let mut output = vec![0u8; MAX_OPUS_FRAME_BYTES];
        let encoded_len = self
            .encoder
            .encode(pcm, &mut output)
            .map_err(|e| RealtimeError::opus(format!("Opus encode failed: {e}")))?;
        output.truncate(encoded_len);
        Ok(output)
    }

    /// Decodes an Opus frame to PCM16 audio samples.
    ///
    /// The output contains decoded PCM16 samples at the configured sample rate.
    /// For stereo, samples are interleaved.
    ///
    /// # Arguments
    ///
    /// * `opus_data` — Encoded Opus frame data. Must not be empty.
    ///
    /// # Errors
    ///
    /// Returns `RealtimeError::OpusCodecError` if decoding fails (e.g., corrupted
    /// Opus data, empty input, or internal Opus error).
    pub fn decode(&mut self, opus_data: &[u8]) -> Result<Vec<i16>> {
        let channel_count = match self.channels {
            Channels::Mono => 1,
            Channels::Stereo => 2,
            // Channels::Auto shouldn't occur since we only construct Mono/Stereo,
            // but handle it defensively.
            _ => 1,
        };
        let max_samples = MAX_DECODED_SAMPLES_PER_CHANNEL * channel_count;
        let mut output = vec![0i16; max_samples];

        let packet = audiopus::packet::Packet::try_from(opus_data)
            .map_err(|e| RealtimeError::opus(format!("Invalid Opus packet: {e}")))?;

        let mut_signals = MutSignals::try_from(output.as_mut_slice())
            .map_err(|e| RealtimeError::opus(format!("Failed to create output buffer: {e}")))?;

        let decoded_samples = self
            .decoder
            .decode(Some(packet), mut_signals, false)
            .map_err(|e| RealtimeError::opus(format!("Opus decode failed: {e}")))?;

        // decoded_samples is per-channel; total samples = decoded_samples * channels
        let total_samples = decoded_samples * channel_count;
        output.truncate(total_samples);
        Ok(output)
    }

    /// Returns the configured sample rate.
    pub fn sample_rate(&self) -> SampleRate {
        self.sample_rate
    }

    /// Returns the configured channel count.
    pub fn channels(&self) -> Channels {
        self.channels
    }
}

/// How long the ICE connection may stay disconnected before the session ends. A change of
/// network usually recovers within this time.
const DISCONNECT_GRACE: Duration = Duration::from_secs(10);

/// OpenAI Realtime API base URL for REST endpoints.
const OPENAI_API_BASE: &str = "https://api.openai.com/v1";

/// Name of the WebRTC data channel used for JSON event exchange.
const DATA_CHANNEL_LABEL: &str = "oai-events";

/// OpenAI WebRTC session for the Realtime API.
///
/// Uses Sans-IO WebRTC (`str0m`) for media transport and a data channel
/// for JSON event exchange. Audio is sent/received as Opus over WebRTC
/// media tracks, while tool calls, session updates, and text responses
/// flow over the "oai-events" data channel.
///
/// # Connection Flow
///
/// 1. Create `str0m::Rtc` instance with audio track and data channel
/// 2. Generate local SDP offer
/// 3. Request an ephemeral key from OpenAI `/v1/realtime/client_secrets`
/// 4. Exchange the SDP offer with OpenAI `/v1/realtime/calls`
/// 5. Apply SDP answer to complete the WebRTC handshake
///
/// # Example
///
/// ```rust,ignore
/// use adk_realtime::openai::webrtc::OpenAIWebRTCSession;
/// use adk_realtime::config::RealtimeConfig;
///
/// let session = OpenAIWebRTCSession::connect(
///     "sk-...",
///     "gpt-realtime",
///     RealtimeConfig::default(),
/// ).await?;
/// ```
pub struct OpenAIWebRTCSession {
    /// Unique session identifier.
    session_id: String,
    /// Whether the WebRTC connection is active.
    connected: Arc<AtomicBool>,
    /// The str0m WebRTC instance (Sans-IO, requires external I/O driving).
    rtc: Arc<Mutex<Rtc>>,
    /// Media ID for the audio track used to send/receive Opus audio.
    audio_track_id: Mid,
    /// ID of the "oai-events" data channel for JSON event exchange.
    data_channel_id: ChannelId,
    /// Opus encoder for PCM16 → Opus conversion.
    ///
    /// We use a synchronous `parking_lot::Mutex` here instead of an async `tokio::sync::Mutex`
    /// because Opus encoding is a fast, CPU-bound operation. The lock is only held briefly
    /// for `encode()` and is strictly released *before* any `.await` points to prevent
    /// stalling the async executor.
    opus_encoder: Arc<ParkingMutex<OpusCodec>>,
    /// Cached Opus payload type negotiated during SDP exchange.
    opus_pt: Pt,
    /// Clock rate (frequency) for the negotiated audio codec (typically 48 kHz for Opus).
    clock_rate: Frequency,
    /// Running RTP sample offset for audio timestamps.
    rtp_sample_offset: AtomicU64,
    /// Channel receiver for incoming server events (from data channel and audio).
    event_rx: Arc<Mutex<mpsc::UnboundedReceiver<Result<ServerEvent>>>>,
    /// Channel sender for pushing server events from background processing.
    event_tx: mpsc::UnboundedSender<Result<ServerEvent>>,
    /// Closes when the driver ends: the event stream ends with it, though senders remain.
    driver_alive: watch::Receiver<()>,
    /// Buffer for messages sent before the data channel is open.
    /// Once the channel opens, queued messages are flushed in order.
    pending_dc_messages: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Whether the data channel has been opened and is ready for writes.
    dc_open: Arc<AtomicBool>,
    /// Wakes the I/O driver after a write queues output on the `Rtc`.
    wake: Arc<Notify>,
    /// The task that moves datagrams between the UDP socket and the `Rtc`.
    driver: tokio::task::AbortHandle,
}

/// Response from `POST /v1/realtime/client_secrets`: the ephemeral key, its expiry, and the
/// session it was minted for. The key is redacted from `Debug` output.
#[derive(serde::Deserialize)]
struct ClientSecretResponse {
    /// The ephemeral key (`ek_...`) the SDP exchange authenticates with.
    value: String,
}

impl std::fmt::Debug for ClientSecretResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientSecretResponse").field("value", &"[REDACTED]").finish()
    }
}

/// Response body from the SDP exchange endpoint.
#[derive(Debug, serde::Deserialize)]
struct SdpExchangeResponse {
    /// The SDP answer string from OpenAI.
    sdp: String,
    /// The server-assigned session type (e.g., "answer").
    #[serde(rename = "type")]
    _sdp_type: String,
}

impl OpenAIWebRTCSession {
    /// Establish a WebRTC connection to OpenAI's Realtime API.
    ///
    /// This performs the full SDP signaling flow:
    /// 1. Creates a `str0m::Rtc` instance with an audio media track and data channel
    /// 2. Generates a local SDP offer
    /// 3. Obtains an ephemeral token from OpenAI
    /// 4. Exchanges the SDP offer for an SDP answer via OpenAI's endpoint
    /// 5. Applies the SDP answer to complete the handshake
    ///
    /// # Arguments
    ///
    /// * `api_key` — OpenAI API key for authentication.
    /// * `model_id` — Model identifier (e.g., "gpt-realtime").
    /// * `config` — Realtime session configuration.
    ///
    /// # Errors
    ///
    /// Returns `RealtimeError::ConfigError` if `config` asks for G.711 audio: the media tracks
    /// carry Opus, and the session's audio is PCM16.
    /// Returns `RealtimeError::ConnectionError` if SDP signaling fails.
    /// Returns `RealtimeError::AuthError` if the ephemeral token request fails.
    /// Returns `RealtimeError::WebRTCError` if the Rtc instance cannot be configured.
    pub async fn connect(api_key: &str, model_id: &str, config: RealtimeConfig) -> Result<Self> {
        adk_core::ensure_crypto_provider();
        refuse_g711(&config)?;

        // Step 1: Create str0m Rtc instance
        let mut rtc = Rtc::new(Instant::now());

        // The host candidate is the socket the driver reads and writes; it must be in the offer.
        let socket = bind_host_socket().await?;
        let local_addr = socket
            .local_addr()
            .map_err(|e| RealtimeError::webrtc(format!("UDP socket has no local address: {e}")))?;
        let candidate = Candidate::host(local_addr, "udp").map_err(|e| {
            RealtimeError::webrtc(format!("Invalid host candidate {local_addr}: {e}"))
        })?;
        rtc.add_local_candidate(candidate);

        // Step 2: Add audio track (Opus, send+recv) and data channel via SDP API
        let mut changes = rtc.sdp_api();

        // Add audio media line for bidirectional Opus audio
        let audio_track_id = changes.add_media(
            MediaKind::Audio,
            Direction::SendRecv,
            None, // stream_id
            None, // track_id
            None, // ssrc
        );

        // Add the "oai-events" data channel for JSON event exchange
        let data_channel_id = changes.add_channel(DATA_CHANNEL_LABEL.to_string());

        // Step 3: Generate local SDP offer
        let (offer, pending) = changes.apply().ok_or_else(|| {
            RealtimeError::webrtc("Failed to generate SDP offer: no changes to apply")
        })?;

        let offer_sdp = offer.to_sdp_string();

        tracing::debug!(
            audio_mid = %audio_track_id,
            channel_id = ?data_channel_id,
            "Generated local SDP offer for OpenAI WebRTC"
        );

        // Step 4: Obtain ephemeral token from OpenAI
        let http_client = reqwest::Client::new();

        let ephemeral_token =
            Self::request_ephemeral_token(&http_client, api_key, model_id, &config).await?;

        tracing::debug!("Obtained ephemeral token for WebRTC signaling");

        // Step 5: Exchange SDP offer with OpenAI endpoint
        let answer_sdp = Self::exchange_sdp(&http_client, &ephemeral_token, &offer_sdp).await?;

        // Step 6: Parse and apply SDP answer
        let answer = SdpAnswer::from_sdp_string(&answer_sdp)
            .map_err(|e| RealtimeError::webrtc(format!("Failed to parse SDP answer: {e}")))?;

        rtc.sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| RealtimeError::webrtc(format!("Failed to apply SDP answer: {e}")))?;

        tracing::info!(
            audio_mid = %audio_track_id,
            "OpenAI WebRTC SDP handshake complete"
        );

        // Resolve the Opus payload type from the negotiated SDP parameters.
        // The writer for the audio track exposes the negotiated codecs; we
        // pick the first one (Opus is the only audio codec we negotiate).
        let (opus_pt, clock_rate) = {
            let writer = rtc.writer(audio_track_id).ok_or_else(|| {
                RealtimeError::webrtc("Audio track writer not available after SDP answer")
            })?;
            let params = writer.payload_params().next().ok_or_else(|| {
                RealtimeError::webrtc(
                    "No payload type negotiated for audio track — SDP answer may be invalid",
                )
            })?;
            (params.pt(), params.spec().clock_rate)
        };

        Self::start(rtc, socket, local_addr, audio_track_id, data_channel_id, opus_pt, clock_rate)
    }

    /// Spawns the driver of a negotiated `rtc` and returns the session over it.
    fn start(
        rtc: Rtc,
        socket: UdpSocket,
        local_addr: std::net::SocketAddr,
        audio_track_id: Mid,
        data_channel_id: ChannelId,
        opus_pt: Pt,
        clock_rate: Frequency,
    ) -> Result<Self> {
        // Create event channel for delivering server events
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (driver_ended, driver_alive) = watch::channel(());

        let session_id = uuid::Uuid::new_v4().to_string();
        let connected = Arc::new(AtomicBool::new(true));
        let rtc = Arc::new(Mutex::new(rtc));
        let pending_dc_messages = Arc::new(Mutex::new(Vec::new()));
        let dc_open = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(Notify::new());

        let driver = Driver {
            rtc: rtc.clone(),
            socket,
            local_addr,
            data_channel_id,
            pending_dc_messages: pending_dc_messages.clone(),
            dc_open: dc_open.clone(),
            connected: connected.clone(),
            wake: wake.clone(),
            event_tx: event_tx.clone(),
            decoder: ParkingMutex::new(OpusCodec::new(24000, 1)?),
            output_item_id: String::new(),
            disconnected_at: None,
            _ended: driver_ended,
        };
        let driver = tokio::spawn(driver.run()).abort_handle();

        Ok(Self {
            session_id,
            connected,
            rtc,
            audio_track_id,
            data_channel_id,
            // 24 kHz mono, OpenAI's PCM format
            opus_encoder: Arc::new(ParkingMutex::new(OpusCodec::new(24000, 1)?)),
            opus_pt,
            clock_rate,
            rtp_sample_offset: AtomicU64::new(0),
            event_rx: Arc::new(Mutex::new(event_rx)),
            event_tx,
            driver_alive,
            pending_dc_messages,
            dc_open,
            wake,
            driver,
        })
    }

    /// Request an ephemeral key for the WebRTC call.
    ///
    /// `POST /v1/realtime/client_secrets` with the API key returns a short-lived key for a
    /// session configured from `config`: the same session object `session.update` sends.
    async fn request_ephemeral_token(
        client: &reqwest::Client,
        api_key: &str,
        model_id: &str,
        config: &RealtimeConfig,
    ) -> Result<String> {
        let url = format!("{OPENAI_API_BASE}/realtime/client_secrets");
        let mut session = crate::openai::protocol::convert_config_to_openai(config);
        session["model"] = serde_json::json!(model_id);

        let response = client
            .post(&url)
            .header("Authorization", format!("Bearer {api_key}"))
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({ "session": session }))
            .send()
            .await
            .map_err(|e| {
                RealtimeError::AuthError(format!("Failed to request ephemeral token: {e}"))
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(RealtimeError::AuthError(format!(
                "Ephemeral token request failed with status {status}: {body}"
            )));
        }

        let token_response: ClientSecretResponse = response.json().await.map_err(|e| {
            RealtimeError::AuthError(format!("Failed to parse ephemeral token response: {e}"))
        })?;

        Ok(token_response.value)
    }

    /// Exchange the local SDP offer with OpenAI's WebRTC endpoint.
    ///
    /// `POST /v1/realtime/calls` with the SDP offer and the ephemeral key returns the SDP
    /// answer; the model is the one the key's session was created for.
    async fn exchange_sdp(
        client: &reqwest::Client,
        ephemeral_token: &str,
        offer_sdp: &str,
    ) -> Result<String> {
        let url = format!("{OPENAI_API_BASE}/realtime/calls");

        let response = client
            .post(&url)
            .header("Authorization", format!("Bearer {ephemeral_token}"))
            .header("Content-Type", "application/sdp")
            .body(offer_sdp.to_string())
            .send()
            .await
            .map_err(|e| RealtimeError::connection(format!("SDP exchange request failed: {e}")))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(RealtimeError::connection(format!(
                "SDP exchange failed with status {status}: {body}"
            )));
        }

        // The response Content-Type may be application/sdp (raw SDP string)
        // or application/json with an sdp field. Handle both.
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        let body = response.text().await.map_err(|e| {
            RealtimeError::connection(format!("Failed to read SDP answer body: {e}"))
        })?;

        // An SDP document starts with its version line, whatever the declared type.
        if content_type.contains("application/sdp") || body.trim_start().starts_with("v=") {
            Ok(body)
        } else {
            // Try parsing as JSON with an "sdp" field
            let parsed: SdpExchangeResponse = serde_json::from_str(&body).map_err(|e| {
                RealtimeError::connection(format!(
                    "Failed to parse the SDP exchange response ({content_type}, {} bytes) as JSON: {e}",
                    body.len()
                ))
            })?;
            Ok(parsed.sdp)
        }
    }

    /// Returns the audio track Mid for sending/receiving media.
    pub fn audio_track_id(&self) -> Mid {
        self.audio_track_id
    }

    /// Returns the data channel ID for the "oai-events" channel.
    pub fn data_channel_id(&self) -> ChannelId {
        self.data_channel_id
    }

    /// Returns a reference to the Rtc instance.
    pub fn rtc(&self) -> &Arc<Mutex<Rtc>> {
        &self.rtc
    }

    /// Returns a clone of the event sender for pushing events from background tasks.
    pub fn event_sender(&self) -> mpsc::UnboundedSender<Result<ServerEvent>> {
        self.event_tx.clone()
    }
}

impl std::fmt::Debug for OpenAIWebRTCSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAIWebRTCSession")
            .field("session_id", &self.session_id)
            .field("connected", &self.connected.load(Ordering::Relaxed))
            .field("audio_track_id", &self.audio_track_id)
            .field("data_channel_id", &self.data_channel_id)
            .finish()
    }
}

use async_trait::async_trait;
use base64::Engine;
use serde_json::Value;

impl OpenAIWebRTCSession {
    /// Send a JSON-serializable value over the "oai-events" data channel.
    ///
    /// If the data channel is not yet open, the message is queued and will be
    /// flushed in order once the channel opens. This prevents message loss
    /// during the brief window between SDP handshake completion and data
    /// channel establishment.
    async fn send_data_channel_message(&self, value: &Value) -> Result<()> {
        let json_bytes = serde_json::to_vec(value)
            .map_err(|e| RealtimeError::protocol(format!("JSON serialize error: {e}")))?;

        {
            // Checked under the queue's lock, which the flush holds while it opens the channel,
            // so a message is either flushed or written directly, never stranded.
            let mut pending = self.pending_dc_messages.lock().await;
            if !self.dc_open.load(Ordering::Acquire) {
                // Cap at 50 messages to prevent unbounded growth
                if pending.len() >= 50 {
                    return Err(RealtimeError::webrtc(
                        "Data channel message queue full (50 messages). Channel may not be opening.",
                    ));
                }
                pending.push(json_bytes);
                tracing::debug!(
                    "Data channel not open yet, queued message ({} pending)",
                    pending.len()
                );
                return Ok(());
            }
        }

        {
            let mut rtc = self.rtc.lock().await;
            let mut channel = rtc
                .channel(self.data_channel_id)
                .ok_or_else(|| RealtimeError::webrtc("Data channel 'oai-events' not available"))?;
            channel
                .write(true, json_bytes.as_slice())
                .map_err(|e| RealtimeError::webrtc(format!("Data channel write failed: {e}")))?;
        }
        self.wake.notify_one();

        Ok(())
    }

    /// Mark the data channel as open and flush any queued messages.
    ///
    /// Called when the data channel `OnOpen` event is received from str0m.
    /// Drains the pending message queue in FIFO order.
    pub async fn flush_pending_dc_messages(&self) -> Result<()> {
        flush_pending(&self.rtc, &self.pending_dc_messages, &self.dc_open, self.data_channel_id)
            .await?;
        self.wake.notify_one();
        Ok(())
    }

    /// Encode PCM16 samples to Opus and write to the audio media track.
    ///
    /// Takes raw i16 PCM samples, encodes them to Opus via the session's
    /// `OpusCodec`, and writes the resulting Opus frame to the str0m audio
    /// track identified by `audio_track_id`.
    async fn write_audio_to_track(&self, pcm_samples: &[i16]) -> Result<()> {
        // Opus encode
        let opus_data = {
            let mut encoder = self.opus_encoder.lock();
            encoder.encode(pcm_samples)?
        };

        // Advance the running RTP sample offset.
        // Opus for WebRTC uses a 48 kHz clock regardless of the actual sample rate.
        // Each frame's duration in clock ticks equals the number of input samples
        // scaled from the codec sample rate (24 kHz) to the negotiated clock rate.
        let clock_hz = self.clock_rate.get() as u64;
        let samples_at_clock = (pcm_samples.len() as u64) * clock_hz / 24000;
        let rtp_offset = self.rtp_sample_offset.fetch_add(samples_at_clock, Ordering::Relaxed);

        // Write Opus frame to the str0m audio track.
        // str0m is Sans-IO: `writer(mid).write(...)` queues the media for the
        // next `poll_output()` cycle driven by the external I/O loop.
        let mut rtc = self.rtc.lock().await;
        let writer = rtc
            .writer(self.audio_track_id)
            .ok_or_else(|| RealtimeError::webrtc("Audio track writer not available"))?;

        let now = Instant::now();
        let rtp_time = MediaTime::new(rtp_offset, self.clock_rate);
        writer
            .write(self.opus_pt, now, rtp_time, opus_data)
            .map_err(|e| RealtimeError::webrtc(format!("Audio track write failed: {e}")))?;
        drop(rtc);
        self.wake.notify_one();

        Ok(())
    }
}

use crate::openai::protocol::OpenAITransportLink;

#[async_trait]
impl OpenAITransportLink for OpenAIWebRTCSession {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    async fn send_raw(&self, payload: &Value) -> Result<()> {
        self.send_data_channel_message(payload).await
    }

    /// Send raw PCM16 audio over the WebRTC audio track.
    async fn send_audio(&self, audio: &crate::audio::AudioChunk) -> Result<()> {
        if !self.is_connected() {
            return Err(RealtimeError::NotConnected);
        }

        // `to_i16_samples` borrows directly from the chunk when the buffer is
        // aligned, so the encoder sees the samples without an intermediate copy.
        let pcm_samples = audio
            .to_i16_samples()
            .map_err(|e| RealtimeError::opus(format!("Invalid PCM16 audio data: {e}")))?;

        self.write_audio_to_track(pcm_samples.as_ref()).await
    }

    /// Send base64-encoded PCM16 audio over the WebRTC audio track.
    async fn send_audio_base64(&self, audio_base64: &str) -> Result<()> {
        if !self.is_connected() {
            return Err(RealtimeError::NotConnected);
        }

        let raw_bytes = base64::engine::general_purpose::STANDARD
            .decode(audio_base64)
            .map_err(|e| RealtimeError::audio(format!("Invalid base64 audio: {e}")))?;

        if raw_bytes.len() % 2 != 0 {
            return Err(RealtimeError::audio(format!(
                "Invalid PCM16 data length: {} (must be even)",
                raw_bytes.len()
            )));
        }

        let pcm_samples: Vec<i16> =
            raw_bytes.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();

        self.write_audio_to_track(&pcm_samples).await
    }

    async fn receive_raw(&self) -> Option<Result<ServerEvent>> {
        let mut rx = self.event_rx.lock().await;
        let mut driver_alive = self.driver_alive.clone();
        tokio::select! {
            biased;
            event = rx.recv() => event,
            // The session holds a sender too, so the channel itself never closes.
            _ = driver_alive.changed() => rx.try_recv().ok(),
        }
    }

    fn provider_plays_audio(&self) -> bool {
        true
    }

    async fn configure_session(&self, config: RealtimeConfig) -> Result<()> {
        refuse_g711(&config)?;
        let session = crate::openai::protocol::convert_config_to_openai(&config);
        self.send_raw(&serde_json::json!({ "type": "session.update", "session": session })).await
    }

    async fn close(&self) -> Result<()> {
        self.connected.store(false, Ordering::Relaxed);
        self.driver.abort();
        let mut rtc = self.rtc.lock().await;
        rtc.disconnect();
        Ok(())
    }
}

impl Drop for OpenAIWebRTCSession {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

/// Refuses G.711 on a WebRTC session, whose media tracks carry Opus and whose audio this
/// crate takes and returns as PCM16.
fn refuse_g711(config: &RealtimeConfig) -> Result<()> {
    for (direction, encoding) in
        [("input", config.input_audio_format), ("output", config.output_audio_format)]
    {
        match encoding {
            None | Some(AudioEncoding::Pcm16) => {}
            Some(encoding @ (AudioEncoding::G711Ulaw | AudioEncoding::G711Alaw)) => {
                return Err(RealtimeError::config(format!(
                    "the {direction} audio format {encoding} is not available over WebRTC, which \
                     carries Opus: use pcm16, or the WebSocket transport for G.711"
                )));
            }
        }
    }
    Ok(())
}

/// Binds the UDP socket offered as the host candidate.
///
/// Connecting a UDP socket sends nothing; it selects the interface that routes to OpenAI,
/// whose address is the one the remote peer can answer.
async fn bind_host_socket() -> Result<UdpSocket> {
    let route =
        |e: std::io::Error| RealtimeError::webrtc(format!("No route for WebRTC media: {e}"));
    let probe = UdpSocket::bind("0.0.0.0:0").await.map_err(route)?;
    probe.connect("api.openai.com:443").await.map_err(route)?;
    let ip = probe.local_addr().map_err(route)?.ip();
    UdpSocket::bind((ip, 0)).await.map_err(route)
}

/// Writes the messages queued before the data channel opened, then marks it open.
async fn flush_pending(
    rtc: &Mutex<Rtc>,
    pending: &Mutex<Vec<Vec<u8>>>,
    dc_open: &AtomicBool,
    channel_id: ChannelId,
) -> Result<()> {
    let mut pending = pending.lock().await;
    if !pending.is_empty() {
        tracing::debug!(queued = pending.len(), "data channel opened, flushing queued messages");
        let mut rtc = rtc.lock().await;
        let mut channel = rtc.channel(channel_id).ok_or_else(|| {
            RealtimeError::webrtc("Data channel 'oai-events' not available during flush")
        })?;
        for msg in pending.drain(..) {
            channel
                .write(true, msg.as_slice())
                .map_err(|e| RealtimeError::webrtc(format!("Data channel flush failed: {e}")))?;
        }
    }
    dc_open.store(true, Ordering::Release);
    Ok(())
}

/// Drives the Sans-IO `Rtc`: sends what it transmits, feeds it datagrams and timeouts, and
/// turns its events into [`ServerEvent`]s.
struct Driver {
    rtc: Arc<Mutex<Rtc>>,
    socket: UdpSocket,
    local_addr: std::net::SocketAddr,
    data_channel_id: ChannelId,
    pending_dc_messages: Arc<Mutex<Vec<Vec<u8>>>>,
    dc_open: Arc<AtomicBool>,
    connected: Arc<AtomicBool>,
    wake: Arc<Notify>,
    event_tx: mpsc::UnboundedSender<Result<ServerEvent>>,
    /// Behind a lock only so the driver is `Sync`; the driver task is its one user.
    decoder: ParkingMutex<OpusCodec>,
    /// The output item the model is speaking, which the audio frames belong to.
    output_item_id: String,
    /// When the ICE connection was lost, until it recovers.
    disconnected_at: Option<Instant>,
    /// Dropped with the driver, however it ends, which ends the session's event stream.
    _ended: watch::Sender<()>,
}

impl Driver {
    async fn run(mut self) {
        if let Err(error) = self.drive().await {
            tracing::warn!(error = %error, "openai webrtc transport stopped");
            let _ = self.event_tx.send(Err(error));
        }
        self.connected.store(false, Ordering::Relaxed);
    }

    async fn drive(&mut self) -> Result<()> {
        let mut buf = vec![0u8; 2000];
        loop {
            let (deadline, events) = self.poll().await?;
            for event in events {
                if !self.handle(event).await? {
                    return Ok(());
                }
            }

            let now = Instant::now();
            if self.disconnected_at.is_some_and(|lost| now.duration_since(lost) >= DISCONNECT_GRACE)
            {
                return Err(RealtimeError::connection(format!(
                    "WebRTC connection lost for {} seconds",
                    DISCONNECT_GRACE.as_secs()
                )));
            }
            let deadline =
                self.disconnected_at.map_or(deadline, |lost| deadline.min(lost + DISCONNECT_GRACE));
            let wait = deadline.saturating_duration_since(now);
            tokio::select! {
                received = self.socket.recv_from(&mut buf) => {
                    let (len, source) = received.map_err(|e| {
                        RealtimeError::connection(format!("WebRTC socket read failed: {e}"))
                    })?;
                    let Ok(contents) = buf[..len].try_into() else { continue };
                    let input = Input::Receive(
                        Instant::now(),
                        Receive { proto: Protocol::Udp, source, destination: self.local_addr, contents },
                    );
                    let mut rtc = self.rtc.lock().await;
                    if rtc.accepts(&input) {
                        rtc.handle_input(input).map_err(webrtc_error)?;
                    }
                }
                () = tokio::time::sleep(wait) => {
                    self.rtc.lock().await.handle_input(Input::Timeout(Instant::now())).map_err(webrtc_error)?;
                }
                () = self.wake.notified() => {}
            }
        }
    }

    /// Drains the `Rtc`'s output: transmits datagrams and returns the next deadline with the
    /// events to handle once the lock is released.
    async fn poll(&self) -> Result<(Instant, Vec<Event>)> {
        let mut rtc = self.rtc.lock().await;
        let mut events = Vec::new();
        loop {
            match rtc.poll_output().map_err(webrtc_error)? {
                Output::Timeout(deadline) => return Ok((deadline, events)),
                Output::Transmit(transmit) => {
                    // UDP: a datagram the kernel cannot take now is lost, as on the wire.
                    let _ = self.socket.try_send_to(&transmit.contents, transmit.destination);
                }
                Output::Event(event) => events.push(event),
            }
        }
    }

    /// Handles one `Rtc` event; returns `false` once the connection has ended.
    async fn handle(&mut self, event: Event) -> Result<bool> {
        match event {
            Event::ChannelOpen(id, _) if id == self.data_channel_id => {
                flush_pending(&self.rtc, &self.pending_dc_messages, &self.dc_open, id).await?;
            }
            Event::ChannelData(data) if data.id == self.data_channel_id => {
                match serde_json::from_slice::<ServerEvent>(&data.data) {
                    Ok(event) => {
                        if let ServerEvent::OutputItemAdded { item, .. } = &event
                            && let Some(id) = item.get("id").and_then(Value::as_str)
                        {
                            self.output_item_id = id.to_string();
                        }
                        self.send(Ok(event));
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, payload.bytes = data.data.len(), "realtime event failed to parse");
                    }
                }
            }
            Event::MediaData(media) => match self.decoder.lock().decode(&media.data) {
                Ok(pcm) => {
                    let delta = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
                    self.send(Ok(ServerEvent::AudioDelta {
                        event_id: String::new(),
                        response_id: String::new(),
                        item_id: self.output_item_id.clone(),
                        output_index: 0,
                        content_index: 0,
                        delta,
                    }));
                }
                // One undecodable frame is a gap in the audio, not the end of the session.
                Err(error) => tracing::debug!(error = %error, "skipped an undecodable opus frame"),
            },
            // ICE recovers from this state by itself when the network returns.
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                tracing::warn!("openai webrtc connection lost, waiting for it to recover");
                self.disconnected_at.get_or_insert_with(Instant::now);
            }
            Event::IceConnectionStateChange(state)
                if state.is_connected() && self.disconnected_at.is_some() =>
            {
                self.disconnected_at = None;
                tracing::info!("openai webrtc connection recovered");
            }
            Event::ChannelClose(id) if id == self.data_channel_id => return Ok(false),
            _ => {}
        }
        Ok(true)
    }

    fn send(&self, event: Result<ServerEvent>) {
        // The receiver is gone once the session is dropped; the abort follows.
        let _ = self.event_tx.send(event);
    }
}

fn webrtc_error(error: str0m::RtcError) -> RealtimeError {
    RealtimeError::webrtc(format!("WebRTC transport error: {error}"))
}

#[cfg(test)]
mod end_of_stream_tests {
    //! The event stream ends when the connection does. These run a session over an `Rtc` that
    //! never reaches a peer.

    use super::*;
    use crate::openai::protocol::OpenAITransportLink;

    async fn session_and_ids() -> (OpenAIWebRTCSession, ChannelId) {
        let (rtc, audio_track_id, data_channel_id) = negotiating();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let local_addr = socket.local_addr().unwrap();
        let session = OpenAIWebRTCSession::start(
            rtc,
            socket,
            local_addr,
            audio_track_id,
            data_channel_id,
            Pt::new_with_value(111),
            Frequency::FORTY_EIGHT_KHZ,
        )
        .unwrap();
        (session, data_channel_id)
    }

    fn negotiating() -> (Rtc, Mid, ChannelId) {
        adk_core::ensure_crypto_provider();
        let mut rtc = Rtc::new(Instant::now());
        let mut changes = rtc.sdp_api();
        let audio = changes.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        let channel = changes.add_channel(DATA_CHANNEL_LABEL.to_string());
        changes.apply().unwrap();
        (rtc, audio, channel)
    }

    /// A driver with no session around it, and the receiving ends it would serve.
    async fn driver() -> (Driver, ChannelId, mpsc::UnboundedReceiver<Result<ServerEvent>>) {
        let (rtc, _, data_channel_id) = negotiating();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let local_addr = socket.local_addr().unwrap();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let driver = Driver {
            rtc: Arc::new(Mutex::new(rtc)),
            socket,
            local_addr,
            data_channel_id,
            pending_dc_messages: Arc::default(),
            dc_open: Arc::default(),
            connected: Arc::new(AtomicBool::new(true)),
            wake: Arc::default(),
            event_tx,
            decoder: ParkingMutex::new(OpusCodec::new(24000, 1).unwrap()),
            output_item_id: String::new(),
            disconnected_at: None,
            _ended: watch::channel(()).0,
        };
        (driver, data_channel_id, event_rx)
    }

    async fn next(session: &OpenAIWebRTCSession) -> Option<Result<ServerEvent>> {
        tokio::time::timeout(Duration::from_secs(5), session.receive_raw())
            .await
            .expect("the event stream neither delivered nor ended")
    }

    #[tokio::test]
    async fn closing_ends_the_event_stream() {
        let (session, _) = session_and_ids().await;
        let session = Arc::new(session);
        let reading = tokio::spawn({
            let session = Arc::clone(&session);
            async move { next(&session).await.is_none() }
        });
        tokio::task::yield_now().await;

        session.close().await.unwrap();

        assert!(reading.await.unwrap(), "a read under way ends");
        assert!(next(&session).await.is_none(), "and so does every later one");
        assert!(!session.is_connected());
    }

    #[tokio::test]
    async fn events_delivered_before_the_end_are_still_read() {
        let (session, _) = session_and_ids().await;
        session.event_sender().send(Ok(ServerEvent::Unknown)).unwrap();
        session.close().await.unwrap();

        assert!(matches!(next(&session).await, Some(Ok(ServerEvent::Unknown))));
        assert!(next(&session).await.is_none());
    }

    #[tokio::test]
    async fn a_closed_data_channel_ends_the_session() {
        let (mut driver, channel, _events) = driver().await;
        assert!(!driver.handle(Event::ChannelClose(channel)).await.unwrap());
    }

    #[tokio::test]
    async fn a_lost_connection_may_recover() {
        let (mut driver, _, _events) = driver().await;
        let lost = Event::IceConnectionStateChange(IceConnectionState::Disconnected);
        assert!(driver.handle(lost).await.unwrap(), "a drop is not the end yet");
        assert!(driver.disconnected_at.is_some());

        let back = Event::IceConnectionStateChange(IceConnectionState::Connected);
        assert!(driver.handle(back).await.unwrap());
        assert_eq!(driver.disconnected_at, None);
    }

    #[tokio::test]
    async fn a_connection_lost_for_good_ends_the_session_with_an_error() {
        let (mut driver, _, mut events) = driver().await;
        let connected = Arc::clone(&driver.connected);
        driver.disconnected_at = Some(Instant::now() - DISCONNECT_GRACE);

        tokio::time::timeout(Duration::from_secs(5), driver.run()).await.unwrap();

        assert!(matches!(events.recv().await, Some(Err(RealtimeError::ConnectionError(_)))));
        assert!(!connected.load(Ordering::Relaxed));
    }

    #[test]
    fn g711_is_refused() {
        let config = RealtimeConfig {
            output_audio_format: Some(AudioEncoding::G711Ulaw),
            ..Default::default()
        };
        let error = refuse_g711(&config).unwrap_err().to_string();
        assert!(error.contains("output audio format g711_ulaw"), "{error}");
        assert!(refuse_g711(&RealtimeConfig::default()).is_ok());
    }
}
