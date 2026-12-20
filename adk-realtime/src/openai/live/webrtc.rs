//! Browser sessions: a server-created WebRTC session and the browser's data-channel policy.

use serde_json::{Value, json};

use super::config::{LiveAudioFormat, LiveConfig};
use super::events::LiveSessionInfo;
use super::rest::created_session;
use super::session::LiveSessions;
use crate::error::{RealtimeError, Result};

/// The label of the data channel that carries a WebRTC session's events. The browser sends no
/// `session.start` on it, and waits for `session.started` before sending a command.
pub const DATA_CHANNEL_LABEL: &str = "oai-events";

/// Most entries in one allow-list of a [`DataChannelPolicy`].
const ALLOW_LIST_LIMIT: usize = 256;
/// The largest SDP offer forwarded.
const OFFER_LIMIT: usize = 256 * 1024;
/// The model that takes video, as an H.264 track negotiated in the first offer.
const VIDEO_MODEL: &str = "gpt-live-1.2";

const MUTE: &str = "session.input_audio.mute";
const UNMUTE: &str = "session.input_audio.unmute";
const CLOSE: &str = "session.close";

/// What the browser may send and receive on a WebRTC session's data channel
/// (`session.client.data_channel`). It is fixed when the session is created.
///
/// GPT-Live has no ephemeral browser credentials: the server creates the session, and this
/// policy is what keeps the page from changing it. The default,
/// [`browser_controls`](Self::browser_controls), lets the browser send only mute, unmute and
/// close, so a page cannot append instructions, answer delegations or decide what Live says.
/// Live answers a blocked event with an [`Info`](super::LiveEvent::Info) notice whose code is
/// `data_channel_permissions`.
///
/// | The page under the default | What it means |
/// |----------------------------|---------------|
/// | Receives every server event | Transcripts, usage, delegations, `decision.event` answers and, under Responses delegation, `response.event`s with the backend's tool arguments and outputs; narrow it with [`allow_server_event`](Self::allow_server_event) |
/// | Can send `session.input_audio.unmute` | A page can undo a mute the server applied, such as a hold; a server that owns muting watches for [`InputUnmuted`](super::LiveEvent::InputUnmuted) and mutes again |
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::DataChannelPolicy;
///
/// // A page that shows captions and nothing else.
/// let policy = DataChannelPolicy::default()
///     .allow_server_event("session.input_transcript.delta")
///     .allow_server_event("session.output_transcript.delta");
/// assert_eq!(policy, DataChannelPolicy::browser_controls()
///     .allow_server_event("session.input_transcript.delta")
///     .allow_server_event("session.output_transcript.delta"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataChannelPolicy {
    /// `None` allows every client event.
    client_events: Option<Vec<String>>,
    /// `None` allows every server event.
    server_events: Option<Vec<Value>>,
}

impl Default for DataChannelPolicy {
    fn default() -> Self {
        Self::browser_controls()
    }
}

impl DataChannelPolicy {
    /// The browser sends only `session.input_audio.mute`, `session.input_audio.unmute` and
    /// `session.close`, and receives every server event.
    pub fn browser_controls() -> Self {
        Self {
            client_events: Some(vec![MUTE.to_string(), UNMUTE.to_string(), CLOSE.to_string()]),
            server_events: None,
        }
    }

    /// Every client and server event, as the API allows when no policy is set. Only for a
    /// browser as trusted as the server.
    pub fn allow_all() -> Self {
        Self { client_events: None, server_events: None }
    }

    /// Lets the browser send `event_type` too, such as `session.commentary.append` for a page
    /// that answers delegations itself. On [`allow_all`](Self::allow_all), which already
    /// allows every client event, it changes nothing.
    #[must_use]
    pub fn allow_client_event(mut self, event_type: impl Into<String>) -> Self {
        if let Some(events) = &mut self.client_events {
            events.push(event_type.into());
        }
        self
    }

    /// Lets the browser receive `event_type`. The browser receives every server event until
    /// the first server event is allowed, and from then on only those allowed.
    #[must_use]
    pub fn allow_server_event(mut self, event_type: impl Into<String>) -> Self {
        self.server_events.get_or_insert_with(Vec::new).push(json!({ "type": event_type.into() }));
        self
    }

    /// Lets the browser receive `response.event`s that wrap the Responses event
    /// `response_event`, such as `response.output_text.delta`. Starts the server allow-list as
    /// [`allow_server_event`](Self::allow_server_event) does.
    #[must_use]
    pub fn allow_response_event(mut self, response_event: impl Into<String>) -> Self {
        self.server_events
            .get_or_insert_with(Vec::new)
            .push(json!({ "type": "response.event", "response_event": response_event.into() }));
        self
    }

    pub(crate) fn to_wire(&self) -> Result<Value> {
        let client = match &self.client_events {
            None => json!("all"),
            Some(events) => {
                check_list("client", events.len())?;
                if events.iter().any(|event| event.trim().is_empty()) {
                    return Err(RealtimeError::config("an allowed client event needs a type"));
                }
                json!(events)
            }
        };
        let server = match &self.server_events {
            None => json!("all"),
            Some(events) => {
                check_list("server", events.len())?;
                if events
                    .iter()
                    .any(|event| event["type"].as_str().is_none_or(|t| t.trim().is_empty()))
                {
                    return Err(RealtimeError::config("an allowed server event needs a type"));
                }
                json!(events)
            }
        };
        Ok(json!({ "allowed_client_events": client, "allowed_server_events": server }))
    }
}

fn check_list(side: &str, len: usize) -> Result<()> {
    if len > ALLOW_LIST_LIMIT {
        return Err(RealtimeError::config(format!(
            "the {side} allow-list has {len} events; GPT-Live takes at most {ALLOW_LIST_LIMIT}"
        )));
    }
    Ok(())
}

/// A browser's SDP offer, forwarded unchanged, and the options of the session it creates.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::{DataChannelPolicy, WebRtcOffer};
///
/// let offer = WebRtcOffer::new("v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\n")
///     .with_data_channel(DataChannelPolicy::default().allow_client_event("session.thinking.append"))
///     .with_dcid(0);
/// assert!(offer.sdp().starts_with("v=0"));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct WebRtcOffer {
    sdp: String,
    dcid: Option<u16>,
    data_channel: DataChannelPolicy,
    idle_timeout_s: Option<u8>,
    wake_threshold: Option<f64>,
}

impl WebRtcOffer {
    /// The browser's offer `sdp`, with the default [`DataChannelPolicy`].
    pub fn new(sdp: impl Into<String>) -> Self {
        Self {
            sdp: sdp.into(),
            dcid: None,
            data_channel: DataChannelPolicy::default(),
            idle_timeout_s: None,
            wake_threshold: None,
        }
    }

    /// Puts the session on standby after `seconds` (5–60) without activity
    /// (`idle_timeout_s`). Standby is billed at the standby rate, $0.02 a minute, and ends
    /// with [`LiveEvent::Resumed`](super::LiveEvent::Resumed) when the caller speaks; keep the
    /// microphone track live. For longer gaps, close the session and create another.
    #[must_use]
    pub fn with_idle_timeout(mut self, seconds: u8) -> Self {
        self.idle_timeout_s = Some(seconds);
        self
    }

    /// Makes the session wait for speech before it starts inference, at the start and after
    /// each standby (`wake_policy`). `vad_threshold` (0.0–1.0, the API's default 0.5) is how
    /// sure the voice detector must be. Only microphone speech wakes a session, never video,
    /// and the first video frame after a wake can be the last one received on standby.
    #[must_use]
    pub fn with_wake_on_speech(mut self, vad_threshold: f64) -> Self {
        self.wake_threshold = Some(vad_threshold);
        self
    }

    /// Sets the ID of the data channel the browser pre-negotiated, for a connection that skips
    /// the channel's own handshake (`transport.dcid`).
    #[must_use]
    pub fn with_dcid(mut self, id: u16) -> Self {
        self.dcid = Some(id);
        self
    }

    /// Sets what the browser may send and receive on the data channel.
    #[must_use]
    pub fn with_data_channel(mut self, policy: DataChannelPolicy) -> Self {
        self.data_channel = policy;
        self
    }

    /// The offer.
    pub fn sdp(&self) -> &str {
        &self.sdp
    }

    /// Whether the offer carries video Live can take: an enabled `m=video` section that
    /// offers H.264. Video cannot be added to a session later, so a `gpt-live-1.2` session
    /// that should see the caller's camera or screen needs it in the first offer.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_realtime::openai::live::WebRtcOffer;
    ///
    /// let offer = WebRtcOffer::new(
    ///     "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=rtpmap:111 opus/48000/2\r\n\
    ///      m=video 9 UDP/TLS/RTP/SAVPF 102\r\na=sendonly\r\na=rtpmap:102 H264/90000\r\n",
    /// );
    /// assert!(offer.carries_h264_video());
    /// ```
    pub fn carries_h264_video(&self) -> bool {
        let mut section: Option<(bool, Vec<&str>)> = None;
        for line in self.sdp.lines().map(str::trim_end) {
            if let Some(media) = line.strip_prefix("m=") {
                let mut fields = media.split_ascii_whitespace();
                let video = fields.next() == Some("video");
                // Port 0 marks a section that is offered disabled.
                let enabled = fields.next().is_some_and(|port| port != "0");
                let formats = fields.skip(1).collect();
                section = Some((video && enabled, formats));
            } else if let Some((true, formats)) = &section
                && let Some(map) = line.strip_prefix("a=rtpmap:")
                && let Some((format, codec)) = map.split_once(' ')
                && formats.contains(&format)
                && codec.split('/').next().is_some_and(|name| name.eq_ignore_ascii_case("H264"))
            {
                return true;
            }
        }
        false
    }

    /// The body of `POST /v1/live/sessions`.
    pub(crate) fn request_body(&self, config: &LiveConfig) -> Result<Value> {
        if !self.sdp.starts_with("v=0") || self.sdp.len() > OFFER_LIMIT {
            return Err(RealtimeError::config(
                "a WebRTC offer is an SDP document starting with v=0, at most 256 KiB",
            ));
        }
        if config.model() == VIDEO_MODEL && !self.carries_h264_video() {
            tracing::warn!(
                model = VIDEO_MODEL,
                "the webrtc offer has no h264 video section; the session cannot take video later"
            );
        }
        if config.audio_format() != LiveAudioFormat::default() {
            return Err(RealtimeError::config(
                "WebRTC carries audio as media tracks, so a GPT-Live WebRTC session takes no audio format; leave it at the default",
            ));
        }
        let mut session = config.session_body()?;
        if let Some(audio) = session["audio"].as_object_mut() {
            audio.remove("format");
        }
        session["client"] = json!({ "data_channel": self.data_channel.to_wire()? });
        if let Some(seconds) = self.idle_timeout_s {
            if !(5..=60).contains(&seconds) {
                return Err(RealtimeError::config(format!(
                    "idle_timeout_s is {seconds}; GPT-Live takes 5 to 60 seconds"
                )));
            }
            session["idle_timeout_s"] = json!(seconds);
        }
        if let Some(threshold) = self.wake_threshold {
            if !(0.0..=1.0).contains(&threshold) {
                return Err(RealtimeError::config(format!(
                    "the wake policy's vad_threshold is {threshold}; GPT-Live takes 0.0 to 1.0"
                )));
            }
            session["wake_policy"] = json!({ "type": "speech", "vad_threshold": threshold });
        }
        let mut transport = json!({ "type": "webrtc", "sdp": self.sdp });
        if let Some(id) = self.dcid {
            transport["dcid"] = json!(id);
        }
        Ok(json!({ "session": session, "transport": transport }))
    }
}

/// The session a [`WebRtcOffer`] created, and the SDP answer for the browser.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebRtcAnswer {
    /// The session Live created; its ID is what a sideband attaches to.
    pub session: LiveSessionInfo,
    /// The SDP answer, for the browser's `setRemoteDescription`.
    pub sdp: String,
}

impl LiveSessions {
    /// Creates a WebRTC session for a browser (`POST /v1/live/sessions`) and returns the SDP
    /// answer the browser applies.
    ///
    /// The server holds the API key and the session configuration; the browser sends only its
    /// offer, which is forwarded unchanged, so ADK negotiates no codec. Audio travels as media
    /// tracks and events on the [`DATA_CHANNEL_LABEL`] data channel, limited by the offer's
    /// [`DataChannelPolicy`]. A failed request means no session started; it is not retried.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use adk_realtime::openai::live::{LiveConfig, LiveSessions, WebRtcOffer};
    ///
    /// # async fn run(offer_from_browser: String) -> Result<(), Box<dyn std::error::Error>> {
    /// let sessions = LiveSessions::new(std::env::var("OPENAI_API_KEY")?);
    /// let answer = sessions
    ///     .create_webrtc(WebRtcOffer::new(offer_from_browser), &LiveConfig::new("Be brief."))
    ///     .await?;
    /// // Send answer.sdp to the browser; keep answer.session.id to attach a sideband.
    /// # let _ = answer;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// - [`RealtimeError::ConfigError`] for an offer that is not SDP, a non-default audio
    ///   format, an allow-list over 256 events, or a configuration `session.start` refuses,
    ///   checked before sending.
    /// - [`RealtimeError::AuthError`] for a missing or refused API key.
    /// - [`RealtimeError::ServerError`] when Live refuses, with the provider's code or the HTTP
    ///   status (`502` when the transport failed, `504` when initialization timed out).
    /// - [`RealtimeError::Timeout`] after 30 seconds; [`RealtimeError::MessageError`] for an
    ///   answer without SDP.
    pub async fn create_webrtc(
        &self,
        offer: WebRtcOffer,
        config: &LiveConfig,
    ) -> Result<WebRtcAnswer> {
        let body = offer.request_body(config)?;
        let created = self.post_json("", Some(&body), "creating a WebRTC session").await?;
        let Some(sdp) = created.pointer("/transport/sdp").and_then(Value::as_str) else {
            return Err(RealtimeError::protocol("the GPT-Live WebRTC answer has no SDP"));
        };
        let Some(session) = created_session(&created) else {
            return Err(RealtimeError::protocol("the GPT-Live WebRTC answer names no session"));
        };
        tracing::debug!(session.id = %session.id, "gpt-live webrtc session created");
        Ok(WebRtcAnswer { session, sdp: sdp.to_string() })
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::openai::live::session::tests::client;

    const OFFER: &str =
        "v=0\r\no=- 46117 2 IN IP4 127.0.0.1\r\ns=-\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";

    fn sessions(server: &MockServer) -> LiveSessions {
        client(&format!("{}/v1/live/sessions", server.uri().replacen("http", "ws", 1)))
    }

    #[test]
    fn the_default_policy_lets_the_browser_mute_unmute_and_close_only() {
        assert_eq!(
            DataChannelPolicy::default().to_wire().unwrap(),
            json!({
                "allowed_client_events": ["session.input_audio.mute", "session.input_audio.unmute", "session.close"],
                "allowed_server_events": "all"
            })
        );
        assert_eq!(
            DataChannelPolicy::allow_all().allow_client_event("ignored").to_wire().unwrap(),
            json!({"allowed_client_events": "all", "allowed_server_events": "all"})
        );
        assert_eq!(
            DataChannelPolicy::default()
                .allow_server_event("session.output_transcript.delta")
                .allow_response_event("response.output_text.delta")
                .to_wire()
                .unwrap()["allowed_server_events"],
            json!([
                {"type": "session.output_transcript.delta"},
                {"type": "response.event", "response_event": "response.output_text.delta"}
            ])
        );
        let mut long = DataChannelPolicy::default();
        for index in 0..254 {
            long = long.allow_client_event(format!("event.{index}"));
        }
        assert!(long.to_wire().is_err());
        assert!(DataChannelPolicy::default().allow_client_event(" ").to_wire().is_err());
    }

    #[tokio::test]
    async fn a_browser_offer_creates_a_session_and_returns_its_answer() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/live/sessions"))
            .and(header("authorization", "Bearer sk-local"))
            .and(body_json(json!({
                "session": {
                    "model": "gpt-live-1.2",
                    "instructions": "Be brief.",
                    "delegation": {"type": "client"},
                    "audio": {"output": {"voice": "marin"}},
                    "client": {"data_channel": {
                        "allowed_client_events": ["session.input_audio.mute", "session.input_audio.unmute", "session.close"],
                        "allowed_server_events": "all"
                    }}
                },
                "transport": {"type": "webrtc", "sdp": OFFER, "dcid": 0}
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "session": {"id": "live_web1", "model": "gpt-live-1.2", "status": "active",
                    "delegation": {"type": "client"}},
                "transport": {"type": "webrtc", "sdp": "v=0\r\nanswer\r\n"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let answer = sessions(&server)
            .create_webrtc(WebRtcOffer::new(OFFER).with_dcid(0), &LiveConfig::new("Be brief."))
            .await
            .unwrap();
        assert_eq!(
            (answer.session.id.as_str(), answer.sdp.as_str()),
            ("live_web1", "v=0\r\nanswer\r\n")
        );
        assert_eq!(answer.session.delegation_type.as_deref(), Some("client"));
    }

    #[tokio::test]
    async fn refusals_keep_the_status_and_drop_the_provider_message() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(502))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": {
                "code": "invalid_offer", "message": "the caller's secret"}})))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(401)).mount(&server).await;
        let live = sessions(&server);
        let config = LiveConfig::new("hi");
        let failed = live.create_webrtc(WebRtcOffer::new(OFFER), &config).await;
        assert!(
            matches!(&failed, Err(RealtimeError::ServerError { code, message }) if code == "502" && message.contains("transport failed")),
            "{failed:?}"
        );
        let refused = live.create_webrtc(WebRtcOffer::new(OFFER), &config).await;
        assert!(
            matches!(&refused, Err(RealtimeError::ServerError { code, message }) if code == "invalid_offer" && !message.contains("secret")),
            "{refused:?}"
        );
        let unauthorized = live.create_webrtc(WebRtcOffer::new(OFFER), &config).await;
        assert!(matches!(unauthorized, Err(RealtimeError::AuthError(_))));
    }

    #[test]
    fn standby_settings_go_on_the_session() {
        let body = WebRtcOffer::new(OFFER)
            .with_idle_timeout(20)
            .with_wake_on_speech(0.6)
            .request_body(&LiveConfig::new("hi"))
            .unwrap();
        assert_eq!(
            (&body["session"]["idle_timeout_s"], &body["session"]["wake_policy"]),
            (&json!(20), &json!({"type": "speech", "vad_threshold": 0.6}))
        );
        let refused = |offer: WebRtcOffer| offer.request_body(&LiveConfig::new("hi")).is_err();
        assert!(refused(WebRtcOffer::new(OFFER).with_idle_timeout(4)));
        assert!(refused(WebRtcOffer::new(OFFER).with_idle_timeout(61)));
        assert!(refused(WebRtcOffer::new(OFFER).with_wake_on_speech(1.5)));
        assert!(refused(WebRtcOffer::new(OFFER).with_wake_on_speech(f64::NAN)));
    }

    /// A browser offer with a send-only H.264 camera track, as Chrome writes it.
    const VIDEO_OFFER: &str = "v=0\r\no=- 46117 2 IN IP4 127.0.0.1\r\ns=-\r\n\
        a=group:BUNDLE 0 1 2\r\n\
        m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=sendrecv\r\na=rtpmap:111 opus/48000/2\r\n\
        m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:1\r\n\
        m=video 9 UDP/TLS/RTP/SAVPF 96 97 102 103\r\na=mid:2\r\na=sendonly\r\n\
        a=rtpmap:96 VP8/90000\r\na=rtpmap:97 rtx/90000\r\na=fmtp:97 apt=96\r\n\
        a=rtpmap:102 H264/90000\r\n\
        a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
        a=rtpmap:103 rtx/90000\r\na=fmtp:103 apt=102\r\n";

    #[test]
    fn an_offer_without_h264_video_on_gpt_live_1_2_warns() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Logs(Arc<Mutex<Vec<u8>>>);
        impl Write for Logs {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let video = WebRtcOffer::new(VIDEO_OFFER);
        assert!(video.carries_h264_video());
        assert!(!WebRtcOffer::new(OFFER).carries_h264_video());
        // VP8 only, or H.264 in a section offered disabled, is no video Live takes.
        assert!(!WebRtcOffer::new(VIDEO_OFFER.replace("H264", "VP9")).carries_h264_video());
        assert!(
            !WebRtcOffer::new(VIDEO_OFFER.replace("m=video 9", "m=video 0")).carries_h264_video()
        );
        // H.264 named in another section does not count.
        let misplaced = "v=0\r\nm=audio 9 RTP/SAVPF 102\r\na=rtpmap:102 H264/90000\r\n";
        assert!(!WebRtcOffer::new(misplaced).carries_h264_video());

        let logs = Logs::default();
        let writer = logs.clone();
        let dispatch = tracing::Dispatch::new(
            tracing_subscriber::fmt().with_writer(move || writer.clone()).with_ansi(false).finish(),
        );
        let warned = |offer: &WebRtcOffer, model: &str| {
            logs.0.lock().unwrap().clear();
            tracing::dispatcher::with_default(&dispatch, || {
                offer.request_body(&LiveConfig::new("hi").with_model(model)).unwrap();
            });
            String::from_utf8(logs.0.lock().unwrap().clone()).unwrap().contains("no h264 video")
        };
        assert!(warned(&WebRtcOffer::new(OFFER), "gpt-live-1.2"));
        assert!(!warned(&video, "gpt-live-1.2"));
        assert!(!warned(&WebRtcOffer::new(OFFER), "gpt-live-1.1"));
        // The offer is forwarded unchanged.
        let body = video.request_body(&LiveConfig::new("hi")).unwrap();
        assert_eq!(body["transport"]["sdp"], VIDEO_OFFER);
    }

    #[tokio::test]
    async fn offers_and_formats_webrtc_cannot_take_are_refused_before_sending() {
        let live = LiveSessions::new("sk-local").with_base_url("ws://127.0.0.1:9/v1/live/sessions");
        let config = LiveConfig::new("hi");
        assert!(matches!(
            live.create_webrtc(WebRtcOffer::new("not sdp"), &config).await,
            Err(RealtimeError::ConfigError(_))
        ));
        let pcmu = config.clone().with_audio_format(LiveAudioFormat::Pcmu);
        assert!(matches!(
            live.create_webrtc(WebRtcOffer::new(OFFER), &pcmu).await,
            Err(RealtimeError::ConfigError(_))
        ));
    }

    /// An answer whose reply names no session is refused, rather than returned with an empty
    /// session ID a sideband cannot attach to.
    #[tokio::test]
    async fn an_answer_without_a_session_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "transport": {"type": "webrtc", "sdp": "v=0\r\n"}})))
            .mount(&server)
            .await;
        let answer =
            sessions(&server).create_webrtc(WebRtcOffer::new(OFFER), &LiveConfig::new("hi")).await;
        assert!(matches!(answer, Err(RealtimeError::MessageError(_))), "{answer:?}");
    }
}
