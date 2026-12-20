//! GPT-Live phone calls over SIP: inbound calls, call control, outbound dialling and DTMF.

use std::sync::Arc;

use adk_core::egress::ToolEgress;
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};

use super::config::{LiveAudioFormat, LiveConfig};
use super::events::{LiveSessionInfo, sanitize};
use super::realtime::OpenAILiveModel;
use super::rest::{check_resource_id, created_session, field_names, session_ids_in};
use super::session::{LiveSession, LiveSessions};
use crate::config::RealtimeConfig;
use crate::error::{RealtimeError, Result};
use crate::telephony::{
    CallAnswerer, CallCapabilities, CallControl, CallTarget, DialRequest, DtmfTones, IncomingCall,
    OutboundDialer, SipHeader,
};

/// The provider name GPT-Live calls carry, as [`IncomingCall::provider`] and
/// [`CallControl::provider`].
pub const LIVE_SIP_PROVIDER: &str = "openai-live";

/// The longest digest password a trunk takes, in bytes.
const PASSWORD_LIMIT: usize = 4096;

/// The webhook announcing an inbound call.
const TRANSPORT_INCOMING: &str = "live.transport.incoming";
/// Its deprecated predecessor, which takes no new subscriptions.
const CALL_INCOMING: &str = "live.call.incoming";

#[derive(Deserialize)]
struct IncomingWire {
    session_id: String,
    #[serde(default)]
    sip_headers: Vec<SipHeader>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    sip_media_security: Option<String>,
}

/// Reads an inbound GPT-Live call from a verified webhook's event type and `data`:
/// `live.transport.incoming`, or the deprecated `live.call.incoming`. Its call ID is the
/// session ID that call control and a [`LiveSideband`](super::LiveSideband) take, and its
/// `sip_media_security` (`rtp` or `srtp`) is an attribute.
///
/// Returns `None` for any other event, such as `realtime.call.incoming`, which OpenAI sends
/// for the same call: the first accept wins, and a later one is refused with
/// `decision_already_made`. Verify the delivery's signature first, as with
/// `OpenAIWebhookVerifier` (`openai-sip`).
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::incoming_live_call;
/// use serde_json::json;
///
/// let call = incoming_live_call(
///     "live.transport.incoming",
///     &json!({"session_id": "live_call1", "type": "sip", "sip_media_security": "srtp",
///         "sip_headers": [{"name": "From", "value": "sip:+14155550123@carrier.example"}]}),
/// )?
/// .expect("an inbound call");
/// assert_eq!((call.call_id.as_str(), call.from()), ("live_call1", Some("sip:+14155550123@carrier.example")));
/// # Ok::<(), adk_realtime::RealtimeError>(())
/// ```
///
/// # Errors
///
/// [`RealtimeError::MessageError`] when the data of a call event does not match its schema or
/// names a malformed session ID.
pub fn incoming_live_call(event_type: &str, data: &Value) -> Result<Option<IncomingCall>> {
    if !matches!(event_type, TRANSPORT_INCOMING | CALL_INCOMING) {
        return Ok(None);
    }
    let wire: IncomingWire = serde_json::from_value(data.clone()).map_err(|_| {
        RealtimeError::protocol("a GPT-Live incoming-call webhook has no session_id")
    })?;
    if wire.kind.as_deref().is_some_and(|kind| kind != "sip") {
        return Ok(None);
    }
    check_resource_id("session ID", &wire.session_id).map_err(|_| {
        RealtimeError::protocol("a GPT-Live incoming call names a malformed session")
    })?;
    if event_type == CALL_INCOMING {
        tracing::warn!("live.call.incoming is deprecated; subscribe to live.transport.incoming");
    }
    tracing::info!(call.provider = LIVE_SIP_PROVIDER, call.id = %wire.session_id, "incoming GPT-Live SIP call");
    let mut call =
        IncomingCall::new(LIVE_SIP_PROVIDER, wire.session_id).with_sip_headers(wire.sip_headers);
    if let Some(security) = wire.sip_media_security {
        call = call.with_attribute("sip_media_security", sanitize(&security, 16));
    }
    Ok(Some(call))
}

/// An audio codec an outbound trunk offers, in order of preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SipCodec {
    /// Opus at 48 kHz, stereo (`opus`).
    Opus,
    /// G.711 μ-law (`PCMU`).
    Pcmu,
    /// G.711 A-law (`PCMA`).
    Pcma,
    /// AMR wideband (`AMR-WB`).
    AmrWb,
}

impl SipCodec {
    fn to_wire(self) -> &'static str {
        match self {
            Self::Opus => "opus",
            Self::Pcmu => "PCMU",
            Self::Pcma => "PCMA",
            Self::AmrWb => "AMR-WB",
        }
    }
}

/// The SIP trunk GPT-Live dials out through: the provider's `sips:` URL, the caller number,
/// and digest credentials.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::{SipCodec, SipTrunk};
///
/// let trunk = SipTrunk::new("sips:trunk.carrier.example", "+14155550100", "agent", "s3cret")
///     .with_codecs(vec![SipCodec::Opus, SipCodec::Pcmu]);
/// # let _ = trunk;
/// ```
#[derive(Clone)]
pub struct SipTrunk {
    provider_url: String,
    caller_number: String,
    username: String,
    password: SecretString,
    codecs: Vec<SipCodec>,
}

impl std::fmt::Debug for SipTrunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SipTrunk")
            .field("provider_url", &self.provider_url)
            .field("caller_number", &self.caller_number)
            .field("username", &self.username)
            .field("password", &"[redacted]")
            .field("codecs", &self.codecs)
            .finish()
    }
}

impl SipTrunk {
    /// A trunk at `provider_url` (`sips:host[:port][;transport=tcp]`, TLS on 5061 by default),
    /// calling from E.164 `caller_number`, with digest `username` and `password`.
    pub fn new(
        provider_url: impl Into<String>,
        caller_number: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            provider_url: provider_url.into(),
            caller_number: caller_number.into(),
            username: username.into(),
            password: SecretString::from(password.into()),
            codecs: Vec::new(),
        }
    }

    /// Sets the codecs offered, most preferred first; Live chooses when unset.
    #[must_use]
    pub fn with_codecs(mut self, codecs: Vec<SipCodec>) -> Self {
        self.codecs = codecs;
        self
    }

    fn to_wire(&self) -> Result<Value> {
        let host = self.provider_url.strip_prefix("sips:").unwrap_or_default();
        if host.is_empty() || self.provider_url.chars().any(char::is_whitespace) {
            return Err(RealtimeError::config(
                "a GPT-Live trunk's provider_url is sips:host[:port][;transport=tcp]; Live dials over TLS only",
            ));
        }
        CallTarget::phone(&self.caller_number)?;
        let password = self.password.expose_secret();
        if self.username.trim().is_empty() || password.is_empty() || password.len() > PASSWORD_LIMIT
        {
            return Err(RealtimeError::config(format!(
                "a GPT-Live trunk needs a digest username and a password of 1 to {PASSWORD_LIMIT} bytes"
            )));
        }
        let mut trunk = json!({
            "auth": { "type": "digest", "username": self.username, "password": password },
            "caller_number": self.caller_number,
            "provider_url": self.provider_url,
        });
        if !self.codecs.is_empty() {
            let mut seen = std::collections::HashSet::new();
            if !self.codecs.iter().all(|codec| seen.insert(*codec)) {
                return Err(RealtimeError::config("a trunk lists a codec twice"));
            }
            let codecs: Vec<&str> = self.codecs.iter().map(|codec| codec.to_wire()).collect();
            trunk["audio_codec_preferences"] = json!(codecs);
        }
        Ok(trunk)
    }
}

/// The session object a SIP call carries: Live's own, without the audio format, which the
/// call's codec decides.
fn call_session(config: &LiveConfig) -> Result<Value> {
    if config.audio_format() != LiveAudioFormat::default() {
        return Err(RealtimeError::config(
            "a GPT-Live SIP call negotiates its codec, so the session takes no audio format; leave it at the default",
        ));
    }
    let mut session = config.session_body()?;
    if let Some(audio) = session["audio"].as_object_mut() {
        audio.remove("format");
    }
    Ok(session)
}

impl LiveSessions {
    /// Answers the ringing inbound call `session_id` with `config`
    /// (`POST /v1/live/sessions/{id}/accept`). Attach a [`LiveSideband`](super::LiveSideband)
    /// to follow and steer the call.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] for a malformed session ID, a non-default audio format,
    /// or a configuration Live refuses, checked before sending;
    /// [`RealtimeError::ServerError`] when Live refuses, such as `decision_already_made` when
    /// the call was already answered or declined; as [`create_webrtc`](Self::create_webrtc)
    /// otherwise.
    pub async fn accept_call(&self, session_id: &str, config: &LiveConfig) -> Result<()> {
        check_resource_id("session ID", session_id)?;
        let mut session = call_session(config)?;
        session["type"] = json!("live");
        self.post_json(
            &format!("/{session_id}/accept"),
            Some(&json!({ "session": session })),
            "accepting a call",
        )
        .await?;
        tracing::info!(call.provider = LIVE_SIP_PROVIDER, call.id = %session_id, "gpt-live call accepted");
        Ok(())
    }

    /// Declines the ringing call `session_id` with SIP status `status_code`, 300–699; Live
    /// chooses the status when it is `None`.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] for a status outside 300–699; as
    /// [`accept_call`](Self::accept_call) otherwise.
    pub async fn reject_call(&self, session_id: &str, status_code: Option<u16>) -> Result<()> {
        check_resource_id("session ID", session_id)?;
        let body = match status_code {
            Some(status) if (300..=699).contains(&status) => Some(json!({ "status_code": status })),
            Some(status) => {
                return Err(RealtimeError::config(format!(
                    "SIP status {status} cannot decline a call; use 300 to 699"
                )));
            }
            None => None,
        };
        self.post_json(&format!("/{session_id}/reject"), body.as_ref(), "declining a call").await?;
        tracing::info!(call.provider = LIVE_SIP_PROVIDER, call.id = %session_id, "gpt-live call declined");
        Ok(())
    }

    /// Transfers the call `session_id` to `target` with a SIP REFER; the agent leaves the call.
    ///
    /// # Errors
    ///
    /// As [`accept_call`](Self::accept_call).
    pub async fn refer_call(&self, session_id: &str, target: &CallTarget) -> Result<()> {
        check_resource_id("session ID", session_id)?;
        let body = json!({ "target_uri": target.as_uri() });
        self.post_json(&format!("/{session_id}/refer"), Some(&body), "transferring a call").await?;
        Ok(())
    }

    /// Hangs up the call `session_id`.
    ///
    /// # Errors
    ///
    /// As [`accept_call`](Self::accept_call).
    pub async fn hang_up_call(&self, session_id: &str) -> Result<()> {
        check_resource_id("session ID", session_id)?;
        self.post_json(&format!("/{session_id}/hangup"), None, "hanging up a call").await?;
        Ok(())
    }

    /// Places an outbound call to the E.164 number of `to` through `trunk`
    /// (`POST /v1/live/sessions` with a SIP transport), returning once the callee's phone
    /// rings. Progress — ringing, answered, failed — arrives on a
    /// [`LiveSideband`](super::LiveSideband) as [`LiveEvent::CallProgress`](super::LiveEvent::CallProgress).
    ///
    /// The request is never retried: after a `502` or `504` the call may still have been
    /// placed, so a retry can ring the callee twice.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`] for a target that is not a `tel:` E.164 number, an
    /// invalid trunk or configuration, checked before sending; as
    /// [`create_webrtc`](Self::create_webrtc) otherwise, and
    /// [`RealtimeError::MessageError`] when Live's reply names no session where expected
    /// (`session.id`, `session`, `id` or `session_id`), after hanging up every session ID found
    /// elsewhere in it, so a placed call is not left ringing.
    pub async fn create_sip(
        &self,
        to: &CallTarget,
        trunk: &SipTrunk,
        config: &LiveConfig,
    ) -> Result<LiveSessionInfo> {
        let Some(destination) = to.phone_number() else {
            return Err(RealtimeError::config(
                "GPT-Live dials E.164 numbers; give the call target as tel:+<number>",
            ));
        };
        let body = json!({
            "session": call_session(config)?,
            "transport": { "type": "sip", "destination": destination, "trunk": trunk.to_wire()? },
        });
        let created = match self.post_json("", Some(&body), "placing a call").await {
            Ok(created) => created,
            Err(error) => {
                if let RealtimeError::ServerError { code, .. } = &error
                    && matches!(code.as_str(), "502" | "504")
                {
                    tracing::warn!(
                        error.code = %code,
                        "gpt-live outbound call failed after reaching the API; it may still ring, so check before dialling again"
                    );
                }
                return Err(error);
            }
        };
        let Some(session) = created_session(&created) else {
            // The call rings anyway, so any session ID the reply carries is hung up.
            let found = session_ids_in(&created);
            tracing::error!(
                reply.fields = ?field_names(&created),
                sessions.found = found.len(),
                "gpt-live placed a call but its reply names no session where expected; hanging up what it carries"
            );
            for session_id in &found {
                if let Err(error) = self.hang_up_call(session_id).await {
                    tracing::error!(call.id = %session_id, error = %error, "the placed call could not be hung up");
                }
            }
            return Err(RealtimeError::protocol(
                "GPT-Live placed the call but its reply names no session; any session ID it carried was hung up",
            ));
        };
        tracing::info!(call.provider = LIVE_SIP_PROVIDER, call.id = %session.id, "gpt-live call ringing");
        Ok(session)
    }
}

/// One GPT-Live SIP call: transfer, hang up, and DTMF through the call's sideband.
///
/// # Example
///
/// ```no_run
/// use std::sync::Arc;
///
/// use adk_realtime::openai::live::{LiveSessions, LiveSideband, LiveSipCall};
/// use adk_realtime::telephony::{CallControl, DtmfTones};
///
/// # async fn run(session_id: String) -> Result<(), Box<dyn std::error::Error>> {
/// let sessions = LiveSessions::new(std::env::var("OPENAI_API_KEY")?);
/// let sideband = Arc::new(LiveSideband::new(sessions.clone(), &session_id).attach().await?);
/// let call = LiveSipCall::new(sessions, &session_id).with_sideband(sideband);
/// call.send_dtmf(&DtmfTones::parse("1#")?).await?;
/// # Ok(()) }
/// ```
#[derive(Debug, Clone)]
pub struct LiveSipCall {
    sessions: LiveSessions,
    session_id: String,
    sideband: Option<Arc<LiveSession>>,
}

impl LiveSipCall {
    /// The call carried by session `session_id`.
    pub fn new(sessions: LiveSessions, session_id: impl Into<String>) -> Self {
        Self { sessions, session_id: session_id.into(), sideband: None }
    }

    /// Sends DTMF over `sideband`, a [`LiveSideband`](super::LiveSideband) attached to this
    /// call that the application keeps reading.
    #[must_use]
    pub fn with_sideband(mut self, sideband: Arc<LiveSession>) -> Self {
        self.sideband = Some(sideband);
        self
    }
}

#[async_trait]
impl CallControl for LiveSipCall {
    fn call_id(&self) -> &str {
        &self.session_id
    }

    fn provider(&self) -> &str {
        LIVE_SIP_PROVIDER
    }

    fn capabilities(&self) -> CallCapabilities {
        CallCapabilities::new(true, self.sideband.is_some())
    }

    fn egress(&self) -> ToolEgress {
        ToolEgress::for_urls([self.sessions.rest_url(), self.sessions.base_url().to_string()])
    }

    async fn transfer(&self, target: &CallTarget) -> Result<()> {
        self.sessions.refer_call(&self.session_id, target).await
    }

    async fn hang_up(&self) -> Result<()> {
        self.sessions.hang_up_call(&self.session_id).await
    }

    async fn send_dtmf(&self, tones: &DtmfTones) -> Result<()> {
        match &self.sideband {
            Some(sideband) => sideband.send_dtmf(tones).await.map(drop),
            None => Err(RealtimeError::provider(
                "GPT-Live sends DTMF over the call's sideband; give the call one with LiveSipCall::with_sideband",
            )),
        }
    }
}

/// GPT-Live answers an inbound call with the configuration [`live_config`](Self::live_config)
/// makes of the agent's [`RealtimeConfig`].
///
/// The call it returns has no sideband, so nothing yet meters it, serves its delegations or
/// ends it on a freeze. Attach a [`LiveSideband`](super::LiveSideband) to the call ID with
/// [`with_config`](super::LiveSideband::with_config) and
/// [`with_meter`](super::LiveSideband::with_meter), keep reading it, serve client delegations
/// with a [`DelegationBridge`](super::DelegationBridge) — the default delegation, so without
/// one Live waits on every delegation — and hold
/// [`hang_up_on_freeze`](crate::telephony::hang_up_on_freeze) for the call. Give the call the
/// sideband with [`LiveSipCall::with_sideband`] for DTMF.
#[async_trait]
impl CallAnswerer for OpenAILiveModel {
    async fn answer(
        &self,
        call: &IncomingCall,
        config: &RealtimeConfig,
    ) -> Result<Arc<dyn CallControl>> {
        let live = self.live_config(config)?;
        self.sessions().accept_call(&call.call_id, &live).await?;
        Ok(Arc::new(LiveSipCall::new(self.sessions().clone(), call.call_id.clone())))
    }

    async fn decline(&self, call: &IncomingCall, status: u16) -> Result<()> {
        self.sessions().reject_call(&call.call_id, Some(status)).await
    }
}

/// Places GPT-Live calls through one trunk, each with one configuration.
///
/// The call it returns has no sideband, so it cannot send DTMF; attach a
/// [`LiveSideband`](super::LiveSideband) to its call ID and build a [`LiveSipCall`] with it for
/// that.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::{LiveConfig, LiveSessions, LiveSipDialer, SipTrunk};
///
/// let dialer = LiveSipDialer::new(
///     LiveSessions::new("sk-..."),
///     SipTrunk::new("sips:trunk.carrier.example", "+14155550100", "agent", "s3cret"),
///     LiveConfig::new("You confirm tomorrow's delivery window."),
/// );
/// # let _ = dialer;
/// ```
#[derive(Debug, Clone)]
pub struct LiveSipDialer {
    sessions: LiveSessions,
    trunk: SipTrunk,
    config: LiveConfig,
}

impl LiveSipDialer {
    /// A dialer placing calls through `trunk` with `config`.
    pub fn new(sessions: LiveSessions, trunk: SipTrunk, config: LiveConfig) -> Self {
        Self { sessions, trunk, config }
    }
}

#[async_trait]
impl OutboundDialer for LiveSipDialer {
    fn provider(&self) -> &str {
        LIVE_SIP_PROVIDER
    }

    fn egress(&self) -> ToolEgress {
        ToolEgress::for_urls([self.sessions.rest_url()])
    }

    async fn dial(&self, request: &DialRequest) -> Result<Arc<dyn CallControl>> {
        let session = self.sessions.create_sip(&request.to, &self.trunk, &self.config).await?;
        Ok(Arc::new(LiveSipCall::new(self.sessions.clone(), session.id)))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures::SinkExt;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::openai::live::session::tests::{client, receive};
    use crate::openai::live::{LiveEvent, LiveSideband};
    use crate::telephony::CallProgress;

    fn sessions(server: &MockServer) -> LiveSessions {
        client(&format!("{}/v1/live/sessions", server.uri().replacen("http", "ws", 1)))
    }

    fn trunk() -> SipTrunk {
        SipTrunk::new("sips:trunk.carrier.example:5061", "+14155550100", "agent", "s3cret")
            .with_codecs(vec![SipCodec::Opus, SipCodec::AmrWb])
    }

    #[test]
    fn inbound_webhooks_become_incoming_calls() {
        let data = json!({"session_id": "live_call1", "type": "sip", "sip_media_security": "srtp",
            "sip_headers": [{"name": "From", "value": "sip:+14155550123@carrier.example"},
                {"name": "To", "value": "sip:+14155550100@sip.api.openai.com"}]});
        let call = incoming_live_call("live.transport.incoming", &data).unwrap().unwrap();
        assert_eq!(
            call,
            IncomingCall::new("openai-live", "live_call1")
                .with_sip_headers(vec![
                    SipHeader {
                        name: "From".into(),
                        value: "sip:+14155550123@carrier.example".into()
                    },
                    SipHeader {
                        name: "To".into(),
                        value: "sip:+14155550100@sip.api.openai.com".into()
                    },
                ])
                .with_attribute("sip_media_security", "srtp")
        );
        assert!(incoming_live_call("live.call.incoming", &data).unwrap().is_some());
        assert!(incoming_live_call("realtime.call.incoming", &data).unwrap().is_none());
        assert!(
            incoming_live_call(
                "live.transport.incoming",
                &json!({"session_id": "live_w", "type": "webrtc"})
            )
            .unwrap()
            .is_none()
        );
        assert!(incoming_live_call("live.transport.incoming", &json!({"type": "sip"})).is_err());
        assert!(
            incoming_live_call(
                "live.transport.incoming",
                &json!({"session_id": "../x", "type": "sip"})
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn answering_declining_and_controlling_an_inbound_call() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/live/sessions/live_call1/accept"))
            .and(body_json(json!({"session": {
                "type": "live",
                "model": "gpt-live-1.2",
                "instructions": "Answer the bakery line.",
                "delegation": {"type": "client"},
                "audio": {"output": {"voice": "cedar"}},
            }})))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/live/sessions/live_call1/refer"))
            .and(body_json(json!({"target_uri": "tel:+14155550199"})))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/live/sessions/live_call1/hangup"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/live/sessions/live_call2/reject"))
            .and(body_json(json!({"status_code": 486})))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/live/sessions/live_call3/accept"))
            .respond_with(ResponseTemplate::new(409).set_body_json(
                json!({"error": {"code": "decision_already_made", "message": "caller-secret-detail"}}),
            ))
            .mount(&server)
            .await;
        let model =
            OpenAILiveModel::new(sessions(&server), LiveConfig::new("Answer the bakery line."));
        let config = RealtimeConfig::default().with_voice("cedar");
        let call = model
            .answer(&IncomingCall::new(LIVE_SIP_PROVIDER, "live_call1"), &config)
            .await
            .unwrap();
        assert_eq!((call.call_id(), call.provider()), ("live_call1", "openai-live"));
        assert_eq!(call.capabilities(), CallCapabilities::new(true, false));
        call.transfer(&CallTarget::phone("+14155550199").unwrap()).await.unwrap();
        call.hang_up().await.unwrap();
        assert!(matches!(
            call.send_dtmf(&DtmfTones::parse("1").unwrap()).await,
            Err(RealtimeError::ProviderError(_))
        ));
        model.decline(&IncomingCall::new(LIVE_SIP_PROVIDER, "live_call2"), 486).await.unwrap();
        assert!(matches!(
            model.decline(&IncomingCall::new(LIVE_SIP_PROVIDER, "live_call2"), 200).await,
            Err(RealtimeError::ConfigError(_))
        ));
        let Err(RealtimeError::ServerError { code, message }) =
            model.answer(&IncomingCall::new(LIVE_SIP_PROVIDER, "live_call3"), &config).await
        else {
            panic!("a second accept is refused");
        };
        assert_eq!(code, "decision_already_made");
        assert!(!message.contains("caller-secret"), "the provider's message is not kept");
        let mulaw = RealtimeConfig {
            output_audio_format: Some(crate::audio::AudioEncoding::G711Ulaw),
            ..RealtimeConfig::default()
        };
        let ringing = IncomingCall::new(LIVE_SIP_PROVIDER, "live_call1");
        assert!(
            matches!(model.answer(&ringing, &mulaw).await, Err(RealtimeError::ConfigError(_))),
            "the call negotiates its codec"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_freeze_hangs_up_a_live_call() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/live/sessions/live_call1/hangup"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let control = adk_core::GovernanceControl::new();
        let call: Arc<dyn CallControl> =
            Arc::new(LiveSipCall::new(sessions(&server), "live_call1"));
        let guard = crate::telephony::hang_up_on_freeze(call, [control.clone()]);
        control.freeze("incident 7");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !guard.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        server.verify().await;
    }

    #[tokio::test]
    async fn an_outbound_call_carries_the_trunk_and_is_never_retried() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/live/sessions"))
            .and(body_json(json!({
                "session": {
                    "model": "gpt-live-1.2",
                    "instructions": "Confirm the delivery.",
                    "delegation": {"type": "client"},
                    "audio": {"output": {"voice": "marin"}},
                },
                "transport": {"type": "sip", "destination": "+14155550123", "trunk": {
                    "auth": {"type": "digest", "username": "agent", "password": "s3cret"},
                    "caller_number": "+14155550100",
                    "provider_url": "sips:trunk.carrier.example:5061",
                    "audio_codec_preferences": ["opus", "AMR-WB"],
                }},
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"session": {"id": "live_out1", "model": "gpt-live-1.2"}}),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dialer = LiveSipDialer::new(
            sessions(&server),
            trunk(),
            LiveConfig::new("Confirm the delivery."),
        );
        let call = dialer
            .dial(&DialRequest::new(CallTarget::phone("+14155550123").unwrap()))
            .await
            .unwrap();
        assert_eq!(call.call_id(), "live_out1");
        server.verify().await;

        let failing = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(502))
            .expect(1)
            .mount(&failing)
            .await;
        let dialer = LiveSipDialer::new(
            sessions(&failing),
            trunk(),
            LiveConfig::new("Confirm the delivery."),
        );
        let Err(RealtimeError::ServerError { code, .. }) =
            dialer.dial(&DialRequest::new(CallTarget::phone("+14155550123").unwrap())).await
        else {
            panic!("a 502 is an error");
        };
        assert_eq!(code, "502");
        let unsent = sessions(&failing);
        let refused = |to: &str, trunk: SipTrunk| {
            let (config, to, live) =
                (LiveConfig::new("x"), CallTarget::parse(to).unwrap(), unsent.clone());
            async move { live.create_sip(&to, &trunk, &config).await.is_err() }
        };
        assert!(refused("sip:desk@pbx.example", trunk()).await);
        assert!(
            refused(
                "tel:+14155550123",
                SipTrunk::new("sip:trunk.example", "+14155550100", "a", "p")
            )
            .await
        );
        assert!(
            refused("tel:+14155550123", SipTrunk::new("sips:trunk.example", "100", "a", "p")).await
        );
        assert!(
            refused(
                "tel:+14155550123",
                SipTrunk::new("sips:trunk.example", "+14155550100", "a", "p".repeat(4097))
            )
            .await
        );
        assert!(
            refused("tel:+14155550123", trunk().with_codecs(vec![SipCodec::Pcmu, SipCodec::Pcmu]))
                .await
        );
        failing.verify().await;
        assert!(!format!("{:?}", trunk()).contains("s3cret"));
    }

    #[tokio::test]
    async fn dtmf_and_call_progress_travel_on_the_sideband() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v1/live/sessions", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut peer = accept_async(stream).await.unwrap();
            for tone in ["1", "2", "#"] {
                let sent = receive(&mut peer).await;
                assert_eq!(
                    (&sent["type"], &sent["event"]),
                    (&json!("transport.dtmf.send"), &json!(tone))
                );
            }
            for event in [
                json!({"type": "transport.ringing", "event_id": "e1"}),
                json!({"type": "transport.answered", "event_id": "e2"}),
                json!({"type": "transport.dtmf.received", "event_id": "e3", "event": "5"}),
                json!({"type": "transport.dtmf.sent", "event_id": "e4", "event": "#"}),
                json!({"type": "transport.failed", "event_id": "e5",
                    "error": {"code": "provider_invite_failed", "type": "call_error"}}),
            ] {
                peer.send(Message::text(event.to_string())).await.unwrap();
            }
            peer.close(None).await.unwrap();
        });
        let sessions = client(&url);
        let sideband =
            Arc::new(LiveSideband::new(sessions.clone(), "live_out1").attach().await.unwrap());
        let call = LiveSipCall::new(sessions, "live_out1").with_sideband(Arc::clone(&sideband));
        assert_eq!(call.capabilities(), CallCapabilities::new(true, true));
        call.send_dtmf(&DtmfTones::parse("12#").unwrap()).await.unwrap();
        let mut progress = Vec::new();
        while let Ok(event) = sideband.next_event().await {
            if let LiveEvent::CallProgress(step) = event {
                progress.push(step);
            }
        }
        assert_eq!(
            progress,
            [
                CallProgress::Ringing,
                CallProgress::Answered,
                CallProgress::DtmfReceived { tones: DtmfTones::parse("5").unwrap() },
                CallProgress::DtmfSent { tones: DtmfTones::parse("#").unwrap() },
                CallProgress::Failed { code: Some("provider_invite_failed".to_string()) },
            ]
        );
        tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
    }

    /// The outbound reply's session is read from `session.id`, a top-level `id` or
    /// `session_id`; a reply naming none where expected hangs up every session ID it carries,
    /// so the placed call is not left ringing.
    #[tokio::test]
    async fn an_outbound_call_without_a_readable_session_is_hung_up() {
        let placed = |body: Value| async move {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/live/sessions"))
                .respond_with(ResponseTemplate::new(201).set_body_json(body))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/v1/live/sessions/live_lost1/hangup"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server)
                .await;
            let to = CallTarget::phone("+14155550123").unwrap();
            let result = sessions(&server).create_sip(&to, &trunk(), &LiveConfig::new("x")).await;
            let hangups = server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|request| request.url.path().ends_with("/hangup"))
                .count();
            (result, hangups)
        };
        let (top_level, hangups) = placed(json!({"id": "live_out2", "status": "ringing"})).await;
        assert_eq!((top_level.unwrap().id, hangups), ("live_out2".to_string(), 0));
        let (named, _) = placed(json!({"session_id": "live_out3"})).await;
        assert_eq!(named.unwrap().id, "live_out3");
        let (lost, hangups) =
            placed(json!({"call": {"session": {"ref": "live_lost1"}}, "session": {"id": ""}}))
                .await;
        assert!(matches!(lost, Err(RealtimeError::MessageError(_))), "{lost:?}");
        assert_eq!(hangups, 1);
    }
}
