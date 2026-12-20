//! Server events of a GPT-Live session.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::decisions::{DecisionEventWire, DecisionSets, read_decision_event};
use crate::error::{RealtimeError, Result};
use crate::telephony::{CallProgress, DtmfTones};

/// How the model should use an application update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LiveContext {
    /// A verified result for the model to say aloud, in its own words
    /// (`session.commentary.append`).
    Commentary,
    /// Silent context such as progress or a missing detail (`session.thinking.append`).
    Thinking,
    /// Trusted guidance on behaviour (`session.instructions.append`). It survives compaction
    /// and reaches later backend delegations.
    Instructions,
}

impl LiveContext {
    pub(crate) fn append_type(self) -> &'static str {
        match self {
            Self::Commentary => "session.commentary.append",
            Self::Thinking => "session.thinking.append",
            Self::Instructions => "session.instructions.append",
        }
    }
}

/// Why a session closed, from `session.closed`.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::CloseReason;
///
/// assert_eq!(CloseReason::from_wire("remote_hangup"), Some(CloseReason::RemoteHangup));
/// assert_eq!(CloseReason::Requested.as_str(), "close_requested");
/// assert_eq!(CloseReason::from_wire("a_future_reason"), None);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CloseReason {
    /// The client sent `session.close`, or the call was hung up from this side.
    Requested,
    /// The session reached its two-hour limit.
    Expired,
    /// Moderation ended the session.
    Content,
    /// The remote party hung up.
    RemoteHangup,
    /// The provider lost the session's transport.
    ConnectionLost,
}

impl CloseReason {
    /// The reason's wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "close_requested",
            Self::Expired => "expired",
            Self::Content => "content",
            Self::RemoteHangup => "remote_hangup",
            Self::ConnectionLost => "connection_lost",
        }
    }

    /// The reason a wire value names, or `None` for one this version does not know.
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "close_requested" => Some(Self::Requested),
            "expired" => Some(Self::Expired),
            "content" => Some(Self::Content),
            "remote_hangup" => Some(Self::RemoteHangup),
            "connection_lost" => Some(Self::ConnectionLost),
            _ => None,
        }
    }
}

/// Cumulative session time from `session.usage.updated` or `session.closed`.
///
/// Every report is a running total, so a later report replaces an earlier one; never add
/// them. Only the usage on `session.closed` is final.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct LiveUsage {
    /// Connected seconds.
    #[serde(default, deserialize_with = "whole_seconds")]
    pub seconds: u64,
    /// Seconds billed at the active rate, when reported.
    #[serde(default, deserialize_with = "optional_seconds")]
    pub active_seconds: Option<u64>,
    /// Seconds billed at the standby rate, when reported.
    #[serde(default, deserialize_with = "optional_seconds")]
    pub paused_seconds: Option<u64>,
}

impl LiveUsage {
    /// Usage of `seconds` connected seconds, with no active or standby split.
    pub fn new(seconds: u64) -> Self {
        Self { seconds, active_seconds: None, paused_seconds: None }
    }

    /// Sets the active and standby split.
    #[must_use]
    pub fn with_split(mut self, active_seconds: u64, paused_seconds: u64) -> Self {
        self.active_seconds = Some(active_seconds);
        self.paused_seconds = Some(paused_seconds);
        self
    }

    /// The billed time: paused seconds as standby, the rest as active. A report without
    /// the split counts every second as active, the dearer rate.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_realtime::metering::DurationUsage;
    /// use adk_realtime::openai::live::LiveUsage;
    ///
    /// assert_eq!(LiveUsage::new(90).with_split(60, 30).duration(), DurationUsage::new(60_000, 30_000));
    /// assert_eq!(LiveUsage::new(90).duration(), DurationUsage::new(90_000, 0));
    /// ```
    pub fn duration(&self) -> crate::metering::DurationUsage {
        let standby = self.paused_seconds.unwrap_or(0);
        let active = self.active_seconds.unwrap_or_else(|| self.seconds.saturating_sub(standby));
        crate::metering::DurationUsage::new(
            active.saturating_mul(1_000),
            standby.saturating_mul(1_000),
        )
    }
}

// The reference types usage as integers; a fractional report is rounded rather than dropped.
fn whole_seconds<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<u64, D::Error> {
    Ok(optional_seconds(deserializer)?.unwrap_or(0))
}

fn optional_seconds<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error> {
    Ok(Option::<Value>::deserialize(deserializer)?.and_then(|value| match value {
        Value::Number(number) => number.as_u64().or_else(|| {
            number.as_f64().filter(|n| n.is_finite() && *n >= 0.0).map(|n| n.round() as u64)
        }),
        _ => None,
    }))
}

/// A task Live handed over, from `session.delegation.created`. The task text is not in the
/// event: build it from the transcripts and the application's own records.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct LiveDelegation {
    /// The delegation's ID; appends about this task carry it.
    pub id: String,
    /// Who runs the task: `client`, `responses` or `decisions`.
    pub target: String,
    /// The backend response, under Responses delegation.
    #[serde(default)]
    pub response_id: Option<String>,
    /// How many camera frames follow for a client delegation, when Live sends any.
    #[serde(default)]
    pub video_frame_count: Option<u32>,
}

impl LiveDelegation {
    /// A client delegation with `id`.
    pub fn client(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            target: "client".to_string(),
            response_id: None,
            video_frame_count: None,
        }
    }
}

/// What `session.started`, `session.updated` and `session.closed` report about the session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct LiveSessionInfo {
    /// The session's ID, `live_` followed by up to 128 characters.
    #[serde(default)]
    pub id: String,
    /// The model serving the session.
    #[serde(default)]
    pub model: Option<String>,
    /// When the session expires, in Unix seconds.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// Whether the session is stored for forking and recording download.
    #[serde(default)]
    pub store: Option<bool>,
    /// The audio format the session echoed, which a fork inherits unless overridden.
    #[serde(default, rename = "audio", deserialize_with = "echoed_format")]
    pub audio_format: Option<super::LiveAudioFormat>,
    /// The delegation type the session echoed: `client` or `responses`.
    #[serde(default, rename = "delegation", deserialize_with = "echoed_delegation")]
    pub delegation_type: Option<String>,
    /// The speech eagerness the session echoed; `None` from a snapshot older than
    /// `gpt-live-1.2`, which omits it, or for a value this version does not know.
    #[serde(default, deserialize_with = "echoed_eagerness")]
    pub speech_eagerness: Option<super::SpeechEagerness>,
}

fn echoed_eagerness<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<super::SpeechEagerness>, D::Error> {
    let eagerness = Option::<Value>::deserialize(deserializer)?;
    Ok(eagerness.as_ref().and_then(Value::as_str).and_then(super::SpeechEagerness::from_wire))
}

fn echoed_format<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<super::LiveAudioFormat>, D::Error> {
    let audio = Option::<Value>::deserialize(deserializer)?;
    Ok(audio.and_then(|audio| super::LiveAudioFormat::from_wire(&audio["format"])))
}

fn echoed_delegation<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    let delegation = Option::<Value>::deserialize(deserializer)?;
    Ok(delegation.and_then(|d| d["type"].as_str().map(|kind| sanitize(kind, 32))))
}

/// One server event of a GPT-Live session.
///
/// An event this version does not model arrives as [`LiveEvent::Other`] with its type name
/// only; no provider payload is kept. Transcript and acknowledgement times are milliseconds on
/// the session timeline.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum LiveEvent {
    /// The session is ready (`session.started`). [`LiveSessions::connect`](super::LiveSessions::connect)
    /// consumes this event, so a reader sees it only on a replay.
    Started {
        /// The session the provider started.
        session: LiveSessionInfo,
    },
    /// Output audio in the session's format (`session.output_audio.delta`), silence included.
    OutputAudio {
        /// Decoded audio bytes.
        delta: Bytes,
    },
    /// Words the model spoke, with approximate timing (`session.output_transcript.delta`).
    /// There is no done event and no turn boundary.
    OutputTranscript {
        /// The provider's event ID.
        event_id: Option<String>,
        /// Text fragment, original spacing kept.
        delta: String,
        /// Start, inclusive.
        start_ms: u64,
        /// End, exclusive.
        end_ms: u64,
    },
    /// Words the caller spoke, with approximate timing (`session.input_transcript.delta`).
    InputTranscript {
        /// The provider's event ID.
        event_id: Option<String>,
        /// Text fragment, original spacing kept.
        delta: String,
        /// Start, inclusive.
        start_ms: u64,
        /// End, exclusive.
        end_ms: u64,
    },
    /// A context append reached the model (`session.{commentary,thinking,instructions}.appended`).
    /// The times are an estimated injection position, not playback.
    Appended {
        /// Which append.
        kind: LiveContext,
        /// The append's event ID.
        client_event_id: Option<String>,
        /// Estimated start of the injection.
        start_ms: Option<u64>,
        /// Estimated end of the injection.
        end_ms: Option<u64>,
    },
    /// Live handed a task to the application (`session.delegation.created`).
    DelegationCreated {
        /// The task.
        delegation: LiveDelegation,
        /// When Live decided to delegate.
        offset_ms: Option<u64>,
    },
    /// Interim session time (`session.usage.updated`).
    UsageUpdated {
        /// Running totals.
        usage: LiveUsage,
        /// Share of the context window in use, `0.0` to `1.0`. Live compacts above 0.9.
        context_window_usage_ratio: Option<f64>,
    },
    /// The session ended (`session.closed`). Its usage is the final, billed total.
    Closed {
        /// Why it ended, or `None` for a reason this version does not know.
        reason: Option<CloseReason>,
        /// Final usage, when the event carried it.
        usage: Option<LiveUsage>,
        /// The session's final configuration snapshot.
        session: Option<LiveSessionInfo>,
    },
    /// A command failed (`error`). The provider's message is not kept, since it can echo
    /// conversation content.
    Error {
        /// The provider's code, such as `immutable_field_update`.
        code: String,
        /// The provider's error type.
        kind: String,
        /// The field the error concerns.
        param: Option<String>,
        /// The event ID of the command that failed.
        client_event_id: Option<String>,
        /// Whether the session cannot continue. The API marks no error fatal: an error after
        /// `session.started`, such as a moderation cut or `responses_validation_failed`,
        /// leaves the session open, and the session ends only with [`LiveEvent::Closed`] or
        /// a closed socket. An error before `session.started` is fatal and is returned by
        /// `connect` as an `Err`.
        fatal: bool,
    },
    /// A delegation-settings update took effect (`session.updated`).
    Updated {
        /// The session after the update.
        session: LiveSessionInfo,
        /// The update's event ID.
        client_event_id: Option<String>,
    },
    /// Input is muted: Live hears silence until unmuted, and keeps talking
    /// (`session.input_audio.muted`). A muted session is still billed as active.
    InputMuted {
        /// The mute's event ID.
        client_event_id: Option<String>,
    },
    /// Input is live again (`session.input_audio.unmuted`).
    InputUnmuted {
        /// The unmute's event ID.
        client_event_id: Option<String>,
    },
    /// A fixture clip started playing and input is muted while it plays
    /// (`session.output_audio.fixture.playing`).
    FixturePlaying {
        /// The fixture's event ID.
        client_event_id: Option<String>,
    },
    /// A fixture clip finished playing (`session.output_audio.fixture.played`). Not sent when
    /// the clip was cancelled or failed.
    FixturePlayed {
        /// The fixture's event ID.
        client_event_id: Option<String>,
    },
    /// An informational notice (`info`), such as `data_channel_permissions`.
    Info {
        /// The notice's code.
        code: String,
    },
    /// An event this version does not model.
    Other {
        /// The event's type, at most 128 characters.
        event_type: String,
    },
    /// The session went to standby (`session.paused`): inference stops, standby is billed, and
    /// the connection and any sideband stay open. Only the caller's speech wakes it.
    Paused,
    /// Inference is ready again (`session.resumed`), including the first wake of a session
    /// created with a wake policy. History is restored; the first reply can be slower.
    Resumed,
    /// Audio a sideband reflects (`session.input_audio.append` and
    /// `session.output_audio.delta` on `/attach`): mono 24 kHz PCM16 whatever the session's
    /// format. It proves neither that the model heard the input nor that the caller heard the
    /// output.
    ReflectedAudio {
        /// Whose audio it is.
        direction: AudioDirection,
        /// Decoded audio bytes. Input is reflected as received, before muting.
        audio: Bytes,
        /// Start of output audio on the session timeline; `None` for input.
        start_ms: Option<u64>,
        /// End of output audio on the session timeline; `None` for input.
        end_ms: Option<u64>,
    },
    /// The answers of a Decisions delegation, a transcript trigger or an on-demand decision
    /// (`decision.event`), read against the session's questions. A decision whose questions
    /// the session does not know, such as on a fork or a sideband given no configuration,
    /// reads as [`Other`](Self::Other).
    Decision(Box<super::LiveDecision>),
    /// A step of a SIP call's progress (`transport.ringing`, `transport.answered`,
    /// `transport.failed`, `transport.dtmf.received`, `transport.dtmf.sent`), read on the
    /// call's sideband.
    CallProgress(CallProgress),
    /// One chunk of a camera frame for a client delegation
    /// (`session.delegation.video.delta`). [`FrameAssembler`](super::FrameAssembler) puts
    /// the frames back together; Live may send none.
    VideoChunk {
        /// The delegation the frame belongs to.
        delegation_id: String,
        /// The frame's position among the delegation's frames.
        frame_index: u32,
        /// When the frame was taken, on the session timeline.
        offset_ms: Option<u64>,
        /// `image/jpeg` or `image/png`.
        mime_type: String,
        /// The chunk's position in the frame.
        chunk_index: u32,
        /// How many chunks the frame has.
        chunk_count: u32,
        /// The decoded chunk.
        data: Bytes,
    },
    /// One event of the Responses backend's stream under Responses delegation
    /// (`response.event`), such as `response.output_item.done` or `response.done`.
    /// [`LiveResponsesDriver`](super::LiveResponsesDriver) runs the items the backend leaves to
    /// the client. Lifecycle snapshots omit the request's input, tools and output.
    ResponseEvent {
        /// The delegation the backend works on.
        delegation_id: Option<String>,
        /// The nested Responses stream event, as sent; it carries the backend's output.
        event: Value,
    },
    /// An event of a type this version reads whose fields are not where it expects them,
    /// kept whole so the application can still act on it. DTMF arrives so when no tone field
    /// this version knows carries the keys, since OpenAI does not document the field.
    Unread {
        /// The event's type, at most 128 characters.
        event_type: String,
        /// The event as sent.
        event: Value,
    },
}

/// Whose audio a [`LiveEvent::ReflectedAudio`] carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AudioDirection {
    /// The caller's audio.
    Input,
    /// Live's audio.
    Output,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(rename = "type", borrow)]
    kind: std::borrow::Cow<'a, str>,
    #[serde(default, borrow)]
    event_id: Option<std::borrow::Cow<'a, str>>,
}

#[derive(Deserialize)]
struct TransportFailedWire {
    #[serde(default)]
    error: Option<CodeWire>,
}

#[derive(Deserialize)]
struct CodeWire {
    #[serde(default)]
    code: Option<String>,
}

/// Fields a DTMF event may carry its keys in, in order: `event` names the keys of
/// `transport.dtmf.send`; OpenAI documents no field for the received and sent events.
const DTMF_FIELDS: [&str; 6] = ["event", "digits", "digit", "tones", "dtmf", "key"];

#[derive(Deserialize)]
struct VideoWire {
    delegation_id: String,
    frame_index: u32,
    #[serde(default)]
    offset_ms: Option<u64>,
    mime_type: String,
    chunk_index: u32,
    chunk_count: u32,
    delta: String,
}

#[derive(Deserialize)]
struct ResponseEventWire {
    event: Value,
    #[serde(default)]
    delegation_id: Option<String>,
}

#[derive(Deserialize)]
struct ReflectedWire {
    #[serde(default)]
    audio: Option<String>,
    #[serde(default)]
    delta: Option<String>,
    #[serde(default)]
    start_ms: Option<u64>,
    #[serde(default)]
    end_ms: Option<u64>,
}

#[derive(Deserialize)]
struct AudioWire {
    delta: String,
}

#[derive(Deserialize)]
struct TranscriptWire {
    #[serde(default)]
    event_id: Option<String>,
    delta: String,
    #[serde(default)]
    start_ms: u64,
    #[serde(default)]
    end_ms: u64,
}

#[derive(Deserialize)]
struct AppendedWire {
    #[serde(default)]
    client_event_id: Option<String>,
    #[serde(default)]
    start_ms: Option<u64>,
    #[serde(default)]
    end_ms: Option<u64>,
}

#[derive(Deserialize)]
struct DelegationWire {
    delegation: LiveDelegation,
    #[serde(default)]
    offset_ms: Option<u64>,
}

#[derive(Deserialize)]
struct ContextWindowWire {
    #[serde(default)]
    usage_ratio: Option<f64>,
}

#[derive(Deserialize)]
struct UsageWire {
    #[serde(default)]
    usage: LiveUsage,
    #[serde(default)]
    context_window: Option<ContextWindowWire>,
}

#[derive(Deserialize)]
struct ClosedWire {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    usage: Option<LiveUsage>,
    #[serde(default)]
    session: Option<LiveSessionInfo>,
}

#[derive(Deserialize)]
struct SessionWire {
    #[serde(default)]
    session: LiveSessionInfo,
    #[serde(default)]
    client_event_id: Option<String>,
}

#[derive(Deserialize)]
struct AckWire {
    #[serde(default)]
    client_event_id: Option<String>,
}

#[derive(Default, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    code: Option<String>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    param: Option<String>,
    #[serde(default)]
    client_event_id: Option<String>,
}

#[derive(Deserialize)]
struct ErrorWire {
    #[serde(default)]
    error: ErrorBody,
    #[serde(default)]
    client_event_id: Option<String>,
}

#[derive(Deserialize)]
struct InfoWire {
    #[serde(default)]
    code: Option<String>,
}

/// Keeps an identifier-like provider string printable and bounded.
pub(crate) fn sanitize(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '[' | ']'))
        .take(max)
        .collect()
}

pub(crate) fn decode_audio(data: &str) -> Result<Bytes> {
    STANDARD
        .decode(data)
        .map(Bytes::from)
        .map_err(|_| RealtimeError::protocol("GPT-Live audio was not valid base64"))
}

/// What decides how a frame reads.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ParseContext<'a> {
    /// Whether `session.started` has arrived, which decides whether an error is fatal.
    pub(crate) started: bool,
    /// Whether the frame came over a sideband, whose audio is reflected.
    pub(crate) sideband: bool,
    /// The questions `decision.event`s answer.
    pub(crate) decisions: Option<&'a DecisionSets>,
}

/// One parsed server frame.
#[derive(Debug)]
pub(crate) struct Frame {
    pub(crate) event: LiveEvent,
    /// The frame's `event_id`, which a sideband replay keeps.
    pub(crate) event_id: Option<String>,
}

/// Parses one server frame. `started` says whether `session.started` has arrived, which
/// decides whether an error is fatal.
pub(crate) fn parse(text: &str, started: bool) -> Result<LiveEvent> {
    parse_frame(text, ParseContext { started, ..ParseContext::default() }).map(|frame| frame.event)
}

/// Parses one server frame with its event ID.
pub(crate) fn parse_frame(text: &str, context: ParseContext<'_>) -> Result<Frame> {
    let envelope: Envelope<'_> = serde_json::from_str(text)
        .map_err(|_| RealtimeError::protocol("GPT-Live frame was not a typed JSON event"))?;
    let event_id = envelope.event_id.as_deref().map(|id| sanitize(id, 512));
    let started = context.started;
    let kind = envelope.kind.as_ref();
    let drifted = || {
        // A frame of a modelled type that no longer matches its schema is skipped, like an
        // unknown one, rather than ending the reader; its payload is never logged.
        tracing::warn!(event.type = %sanitize(kind, 128), "gpt-live event did not match its schema; skipped");
        LiveEvent::Other { event_type: sanitize(kind, 128) }
    };
    macro_rules! wire {
        ($ty:ty) => {
            match serde_json::from_str::<$ty>(text) {
                Ok(wire) => wire,
                Err(_) => return Ok(Frame { event: drifted(), event_id }),
            }
        };
    }
    let event = match kind {
        "session.started" => {
            let wire = wire!(SessionWire);
            LiveEvent::Started { session: wire.session }
        }
        kind @ ("session.output_audio.delta" | "session.input_audio.append")
            if context.sideband =>
        {
            let wire = wire!(ReflectedWire);
            let (direction, data) = if kind == "session.input_audio.append" {
                (AudioDirection::Input, wire.audio)
            } else {
                (AudioDirection::Output, wire.delta)
            };
            match data.as_deref().map(decode_audio) {
                Some(Ok(audio)) => LiveEvent::ReflectedAudio {
                    direction,
                    audio,
                    start_ms: wire.start_ms,
                    end_ms: wire.end_ms,
                },
                _ => drifted(),
            }
        }
        "session.output_audio.delta" => {
            let wire = wire!(AudioWire);
            match decode_audio(&wire.delta) {
                Ok(delta) => LiveEvent::OutputAudio { delta },
                Err(_) => drifted(),
            }
        }
        "session.delegation.video.delta" => {
            let wire = wire!(VideoWire);
            let image = matches!(wire.mime_type.as_str(), "image/jpeg" | "image/png");
            match decode_audio(&wire.delta) {
                Ok(data) if image => LiveEvent::VideoChunk {
                    // Kept as sent, so it matches the delegation's own ID.
                    delegation_id: wire.delegation_id,
                    frame_index: wire.frame_index,
                    offset_ms: wire.offset_ms,
                    mime_type: wire.mime_type,
                    chunk_index: wire.chunk_index,
                    chunk_count: wire.chunk_count,
                    data,
                },
                _ => drifted(),
            }
        }
        "response.event" => {
            let wire = wire!(ResponseEventWire);
            if wire.event.get("type").and_then(Value::as_str).is_some() {
                LiveEvent::ResponseEvent { delegation_id: wire.delegation_id, event: wire.event }
            } else {
                drifted()
            }
        }
        "decision.event" => {
            let wire = wire!(DecisionEventWire);
            match read_decision_event(wire, context.decisions) {
                Some(decision) => LiveEvent::Decision(Box::new(decision)),
                None => {
                    tracing::debug!(
                        "gpt-live decision.event not completed or for unknown questions; skipped"
                    );
                    LiveEvent::Other { event_type: "decision.event".to_string() }
                }
            }
        }
        "transport.ringing" => LiveEvent::CallProgress(CallProgress::Ringing),
        "transport.answered" => LiveEvent::CallProgress(CallProgress::Answered),
        "transport.failed" => {
            let wire = wire!(TransportFailedWire);
            let code = wire.error.and_then(|error| error.code).map(|code| sanitize(&code, 128));
            LiveEvent::CallProgress(CallProgress::Failed { code })
        }
        kind @ ("transport.dtmf.received" | "transport.dtmf.sent") => {
            let raw: Value = serde_json::from_str(text).unwrap_or_default();
            let tones = DTMF_FIELDS
                .iter()
                .find_map(|field| raw.get(field).and_then(Value::as_str))
                .and_then(|keys| DtmfTones::parse(keys).ok());
            match tones {
                Some(tones) if kind == "transport.dtmf.received" => {
                    LiveEvent::CallProgress(CallProgress::DtmfReceived { tones })
                }
                Some(tones) => LiveEvent::CallProgress(CallProgress::DtmfSent { tones }),
                None => {
                    // The field names show where the keys moved; the keys may be a PIN.
                    let fields: Vec<String> = raw
                        .as_object()
                        .map(|fields| fields.keys().take(16).map(|key| sanitize(key, 64)).collect())
                        .unwrap_or_default();
                    tracing::warn!(event.type = kind, event.fields = ?fields, "gpt-live dtmf event carried no tones this version reads; surfaced as LiveEvent::Unread");
                    LiveEvent::Unread { event_type: kind.to_string(), event: raw }
                }
            }
        }
        "session.paused" => LiveEvent::Paused,
        "session.resumed" => LiveEvent::Resumed,
        kind @ ("session.output_transcript.delta" | "session.input_transcript.delta") => {
            let wire = wire!(TranscriptWire);
            let TranscriptWire { event_id, delta, start_ms, end_ms } = wire;
            if kind == "session.output_transcript.delta" {
                LiveEvent::OutputTranscript { event_id, delta, start_ms, end_ms }
            } else {
                LiveEvent::InputTranscript { event_id, delta, start_ms, end_ms }
            }
        }
        kind @ ("session.commentary.appended"
        | "session.thinking.appended"
        | "session.instructions.appended") => {
            let wire = wire!(AppendedWire);
            let kind = match kind {
                "session.commentary.appended" => LiveContext::Commentary,
                "session.thinking.appended" => LiveContext::Thinking,
                _ => LiveContext::Instructions,
            };
            LiveEvent::Appended {
                kind,
                client_event_id: wire.client_event_id,
                start_ms: wire.start_ms,
                end_ms: wire.end_ms,
            }
        }
        "session.delegation.created" => {
            let wire = wire!(DelegationWire);
            LiveEvent::DelegationCreated { delegation: wire.delegation, offset_ms: wire.offset_ms }
        }
        "session.usage.updated" => {
            let wire = wire!(UsageWire);
            LiveEvent::UsageUpdated {
                usage: wire.usage,
                context_window_usage_ratio: wire.context_window.and_then(|c| c.usage_ratio),
            }
        }
        "session.closed" => {
            // A close the client cannot read is still a close.
            let wire = serde_json::from_str::<ClosedWire>(text).unwrap_or(ClosedWire {
                reason: None,
                usage: None,
                session: None,
            });
            LiveEvent::Closed {
                reason: wire.reason.as_deref().and_then(CloseReason::from_wire),
                usage: wire.usage,
                session: wire.session,
            }
        }
        "error" => {
            let wire = wire!(ErrorWire);
            LiveEvent::Error {
                code: wire
                    .error
                    .code
                    .as_deref()
                    .map_or_else(|| "live_error".to_string(), |c| sanitize(c, 80)),
                kind: wire.error.kind.as_deref().map(|k| sanitize(k, 80)).unwrap_or_default(),
                param: wire.error.param.as_deref().map(|p| sanitize(p, 128)),
                client_event_id: wire.error.client_event_id.or(wire.client_event_id),
                fatal: !started,
            }
        }
        "session.updated" => {
            let wire = wire!(SessionWire);
            LiveEvent::Updated { session: wire.session, client_event_id: wire.client_event_id }
        }
        kind @ ("session.input_audio.muted"
        | "session.input_audio.unmuted"
        | "session.output_audio.fixture.playing"
        | "session.output_audio.fixture.played") => {
            let client_event_id = wire!(AckWire).client_event_id;
            match kind {
                "session.input_audio.muted" => LiveEvent::InputMuted { client_event_id },
                "session.input_audio.unmuted" => LiveEvent::InputUnmuted { client_event_id },
                "session.output_audio.fixture.playing" => {
                    LiveEvent::FixturePlaying { client_event_id }
                }
                _ => LiveEvent::FixturePlayed { client_event_id },
            }
        }
        "info" => {
            let wire = wire!(InfoWire);
            LiveEvent::Info {
                code: wire.code.as_deref().map(|c| sanitize(c, 80)).unwrap_or_default(),
            }
        }
        other => LiveEvent::Other { event_type: sanitize(other, 128) },
    };
    Ok(Frame { event, event_id })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(value: Value) -> LiveEvent {
        parse(&value.to_string(), true).unwrap()
    }

    #[test]
    fn errors_are_events_without_the_provider_message() {
        let frame = json!({"type": "error", "event_id": "event_9", "error": {
            "code": "responses_validation_failed", "type": "invalid_request_error",
            "message": "the caller said 4111 1111 1111 1111", "param": "delegation.responses.tools[0]",
            "client_event_id": "evt_update_1"
        }});
        let parsed = event(frame.clone());
        assert_eq!(
            parsed,
            LiveEvent::Error {
                code: "responses_validation_failed".to_string(),
                kind: "invalid_request_error".to_string(),
                param: Some("delegation.responses.tools[0]".to_string()),
                client_event_id: Some("evt_update_1".to_string()),
                fatal: false,
            }
        );
        assert!(!format!("{parsed:?}").contains("4111"));
        assert!(matches!(
            parse(&frame.to_string(), false),
            Ok(LiveEvent::Error { fatal: true, .. })
        ));
    }

    #[test]
    fn closed_carries_the_reason_usage_and_snapshot() {
        let closed = event(json!({"type": "session.closed", "event_id": "e", "reason": "expired",
            "usage": {"seconds": 7200, "active_seconds": 7000, "paused_seconds": 200},
            "session": {"id": "live_1", "model": "gpt-live-1.2", "expires_at": 1788307200, "status": "active"}}));
        let LiveEvent::Closed { reason, usage, session } = closed else { panic!("{closed:?}") };
        assert_eq!(reason, Some(CloseReason::Expired));
        assert_eq!(usage, Some(LiveUsage::new(7200).with_split(7000, 200)));
        assert_eq!(session.map(|s| s.id), Some("live_1".to_string()));
        assert_eq!(
            event(json!({"type": "session.closed", "reason": "something_new", "usage": "bad"})),
            LiveEvent::Closed { reason: None, usage: None, session: None }
        );
    }

    #[test]
    fn speech_eagerness_is_read_back_when_echoed() {
        let started =
            |session: Value| match event(json!({"type": "session.started", "session": session})) {
                LiveEvent::Started { session } => session.speech_eagerness,
                other => panic!("{other:?}"),
            };
        assert_eq!(
            started(json!({"id": "live_1", "speech_eagerness": "low"})),
            Some(super::super::SpeechEagerness::Low)
        );
        // An older snapshot omits it; an unknown value does not drop the snapshot.
        assert_eq!(started(json!({"id": "live_1"})), None);
        assert_eq!(started(json!({"id": "live_1", "speech_eagerness": "eager"})), None);
    }

    #[test]
    fn usage_is_whole_seconds_and_context_pressure() {
        assert_eq!(
            event(json!({"type": "session.usage.updated", "usage": {"seconds": 1.6},
                "context_window": {"usage_ratio": 0.42}})),
            LiveEvent::UsageUpdated {
                usage: LiveUsage::new(2),
                context_window_usage_ratio: Some(0.42)
            }
        );
    }

    #[test]
    fn delegations_appends_and_unknown_events() {
        assert_eq!(
            event(json!({"type": "session.delegation.created", "offset_ms": 1200,
                "delegation": {"id": "del_1", "type": "delegation", "target": "client", "video_frame_count": 2}})),
            LiveEvent::DelegationCreated {
                delegation: LiveDelegation {
                    video_frame_count: Some(2),
                    ..LiveDelegation::client("del_1")
                },
                offset_ms: Some(1200),
            }
        );
        assert_eq!(
            event(
                json!({"type": "session.thinking.appended", "client_event_id": "c1", "start_ms": 5, "end_ms": 9})
            ),
            LiveEvent::Appended {
                kind: LiveContext::Thinking,
                client_event_id: Some("c1".to_string()),
                start_ms: Some(5),
                end_ms: Some(9),
            }
        );
        assert_eq!(
            event(
                json!({"type": "session.input_audio.muted", "event_id": "e", "client_event_id": "m1"})
            ),
            LiveEvent::InputMuted { client_event_id: Some("m1".to_string()) }
        );
        assert_eq!(
            event(json!({"type": "session.output_audio.fixture.played", "event_id": "e"})),
            LiveEvent::FixturePlayed { client_event_id: None }
        );
        assert!(matches!(
            event(json!({"type": "session.updated", "client_event_id": "u1", "session": {"id": "live_1"}})),
            LiveEvent::Updated { client_event_id: Some(id), .. } if id == "u1"
        ));
        assert_eq!(
            event(json!({"type": "future.event", "secret": "abc"})),
            LiveEvent::Other { event_type: "future.event".to_string() }
        );
        assert_eq!(
            event(json!({"type": "session.output_audio.delta", "delta": "not base64!"})),
            LiveEvent::Other { event_type: "session.output_audio.delta".to_string() }
        );
        assert!(parse("[]", true).is_err());
    }

    #[test]
    fn video_chunks_are_decoded() {
        assert_eq!(
            event(json!({"type": "session.delegation.video.delta", "event_id": "e",
                "delegation_id": "del_1", "frame_index": 0, "offset_ms": 900, "mime_type": "image/jpeg",
                "chunk_index": 1, "chunk_count": 2, "delta": "AAE="})),
            LiveEvent::VideoChunk {
                delegation_id: "del_1".to_string(),
                frame_index: 0,
                offset_ms: Some(900),
                mime_type: "image/jpeg".to_string(),
                chunk_index: 1,
                chunk_count: 2,
                data: Bytes::from_static(&[0, 1]),
            }
        );
        assert_eq!(
            event(json!({"type": "session.delegation.video.delta", "delegation_id": "del_1",
                "frame_index": 0, "mime_type": "text/html", "chunk_index": 0, "chunk_count": 1, "delta": "AAE="})),
            LiveEvent::Other { event_type: "session.delegation.video.delta".to_string() }
        );
    }

    #[test]
    fn backend_events_keep_the_nested_event() {
        let nested = json!({"type": "response.output_item.done", "output_index": 0,
            "item": {"type": "function_call", "call_id": "call_1", "name": "find_order", "arguments": "{}"}});
        assert_eq!(
            event(
                json!({"type": "response.event", "event_id": "e", "delegation_id": "del_1", "event": nested})
            ),
            LiveEvent::ResponseEvent { delegation_id: Some("del_1".to_string()), event: nested }
        );
        assert_eq!(
            event(json!({"type": "response.event", "event": {"no": "type"}})),
            LiveEvent::Other { event_type: "response.event".to_string() }
        );
    }

    #[test]
    fn standby_and_reflected_audio() {
        assert_eq!(event(json!({"type": "session.paused", "event_id": "e"})), LiveEvent::Paused);
        assert_eq!(event(json!({"type": "session.resumed"})), LiveEvent::Resumed);
        let sideband = ParseContext { started: true, sideband: true, decisions: None };
        let frame = |value: Value| parse_frame(&value.to_string(), sideband).unwrap();
        let input = frame(json!({"type": "session.input_audio.append", "audio": "AAE="}));
        assert_eq!(
            (input.event, input.event_id),
            (
                LiveEvent::ReflectedAudio {
                    direction: AudioDirection::Input,
                    audio: Bytes::from_static(&[0, 1]),
                    start_ms: None,
                    end_ms: None
                },
                None
            )
        );
        assert_eq!(
            frame(json!({"type": "session.output_audio.delta", "delta": "AAE=", "start_ms": 40, "end_ms": 60})).event,
            LiveEvent::ReflectedAudio {
                direction: AudioDirection::Output,
                audio: Bytes::from_static(&[0, 1]),
                start_ms: Some(40),
                end_ms: Some(60)
            }
        );
        let replayed = frame(json!({"type": "session.input_transcript.delta", "event_id": "evt_7",
            "delta": "hi", "start_ms": 0, "end_ms": 1}));
        assert_eq!(replayed.event_id.as_deref(), Some("evt_7"));
        // Off the sideband, output audio is the session's own.
        assert!(matches!(
            event(json!({"type": "session.output_audio.delta", "delta": "AAE=", "start_ms": 1})),
            LiveEvent::OutputAudio { .. }
        ));
    }

    /// DTMF keys are read from the fields Live may carry them in; an event with none of them
    /// reaches the application whole as `LiveEvent::Unread` instead of being dropped.
    #[test]
    fn dtmf_keys_are_read_from_known_fields_or_surfaced_whole() {
        assert_eq!(
            event(json!({"type": "transport.dtmf.received", "digits": "5#"})),
            LiveEvent::CallProgress(CallProgress::DtmfReceived {
                tones: DtmfTones::parse("5#").unwrap()
            })
        );
        let moved = json!({"type": "transport.dtmf.sent", "keys": ["5"]});
        assert_eq!(
            event(moved.clone()),
            LiveEvent::Unread { event_type: "transport.dtmf.sent".to_string(), event: moved }
        );
    }
}
