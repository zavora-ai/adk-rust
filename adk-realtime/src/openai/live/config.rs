//! Startup configuration of a GPT-Live session (`session.start`).

use serde_json::{Map, Value, json};

use super::decisions::{DecisionsBackend, TranscriptTrigger, triggers_wire};
use super::tokens::{INPUT_TOKEN_LIMIT, INSTRUCTIONS_TOKEN_LIMIT, estimate_tokens};
use crate::audio::{AudioEncoding, AudioFormat};
use crate::error::{RealtimeError, Result};

/// The GPT-Live model [`LiveConfig::new`] selects. It matches
/// `adk_model::catalog::OPENAI_LIVE_DEFAULT`.
///
/// OpenAI documents US and EU data residency for `gpt-live-1` and `gpt-live-1.1` only, so a
/// deployment on [`OPENAI_LIVE_US_URL`](super::OPENAI_LIVE_US_URL) or
/// [`OPENAI_LIVE_EU_URL`](super::OPENAI_LIVE_EU_URL) sets `gpt-live-1.1`.
pub const DEFAULT_MODEL: &str = "gpt-live-1.2";

/// The voice [`LiveConfig::new`] selects, as the API does when none is given.
pub const DEFAULT_VOICE: &str = "marin";

/// Most messages in the startup `input` history.
pub const INPUT_MESSAGE_LIMIT: usize = 128;

/// Most characters of a `safety_identifier`.
const SAFETY_IDENTIFIER_LIMIT: usize = 128;

/// The creation-only field of `delegation.responses` that sends the caller's audio.
const INCLUDE_INPUT_AUDIO: &str = "include_input_audio";

/// The audio format of a session's input and output on the primary WebSocket. It is fixed
/// at startup.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LiveAudioFormat {
    /// Mono PCM16 little-endian at 24 kHz, the API's default.
    #[default]
    Pcm24k,
    /// Mono PCM16 little-endian at 16 kHz.
    Pcm16k,
    /// G.711 μ-law at 8 kHz, one byte per sample.
    Pcmu,
    /// G.711 A-law at 8 kHz, one byte per sample.
    Pcma,
}

impl LiveAudioFormat {
    /// Samples per second.
    pub fn sample_rate(self) -> u32 {
        match self {
            Self::Pcm24k => 24_000,
            Self::Pcm16k => 16_000,
            Self::Pcmu | Self::Pcma => 8_000,
        }
    }

    /// Bytes per sample.
    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::Pcm24k | Self::Pcm16k => 2,
            Self::Pcmu | Self::Pcma => 1,
        }
    }

    /// The format as the crate's [`AudioFormat`].
    pub fn audio_format(self) -> AudioFormat {
        let encoding = match self {
            Self::Pcm24k | Self::Pcm16k => AudioEncoding::Pcm16,
            Self::Pcmu => AudioEncoding::G711Ulaw,
            Self::Pcma => AudioEncoding::G711Alaw,
        };
        AudioFormat {
            sample_rate: self.sample_rate(),
            channels: 1,
            bits_per_sample: (self.bytes_per_sample() * 8) as u8,
            encoding,
        }
    }

    /// The Live format matching `format`, if Live has one.
    pub fn from_audio_format(format: &AudioFormat) -> Option<Self> {
        match (format.encoding, format.sample_rate, format.channels) {
            (AudioEncoding::Pcm16, 24_000, 1) => Some(Self::Pcm24k),
            (AudioEncoding::Pcm16, 16_000, 1) => Some(Self::Pcm16k),
            (AudioEncoding::G711Ulaw, 8_000, 1) => Some(Self::Pcmu),
            (AudioEncoding::G711Alaw, 8_000, 1) => Some(Self::Pcma),
            _ => None,
        }
    }

    /// The format a `{type, rate}` wire object names.
    pub(crate) fn from_wire(format: &Value) -> Option<Self> {
        match (format["type"].as_str()?, format["rate"].as_u64()) {
            ("audio/pcm", Some(24_000) | None) => Some(Self::Pcm24k),
            ("audio/pcm", Some(16_000)) => Some(Self::Pcm16k),
            ("audio/pcmu", _) => Some(Self::Pcmu),
            ("audio/pcma", _) => Some(Self::Pcma),
            _ => None,
        }
    }

    pub(crate) fn to_wire(self) -> Value {
        match self {
            Self::Pcm24k | Self::Pcm16k => {
                json!({ "type": "audio/pcm", "rate": self.sample_rate() })
            }
            Self::Pcmu => json!({ "type": "audio/pcmu", "rate": 8_000 }),
            Self::Pcma => json!({ "type": "audio/pcma", "rate": 8_000 }),
        }
    }
}

/// The output voice: one of the built-in names, or a custom voice made with OpenAI's voices
/// API. The API takes names outside its published enum, so a name is not checked here.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::Voice;
///
/// assert_eq!(Voice::from("cedar"), Voice::Named("cedar".to_string()));
/// let custom = Voice::Custom { id: "voice_abc123".to_string() };
/// assert_ne!(custom, Voice::from("voice_abc123"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Voice {
    /// A built-in voice, such as `marin` or `cedar`.
    Named(String),
    /// A custom voice, by ID (1–128 characters).
    Custom {
        /// The voice's ID.
        id: String,
    },
}

impl From<&str> for Voice {
    fn from(name: &str) -> Self {
        Self::Named(name.to_string())
    }
}

impl From<String> for Voice {
    fn from(name: String) -> Self {
        Self::Named(name)
    }
}

impl Voice {
    fn to_wire(&self) -> Result<Value> {
        match self {
            Self::Named(name) if !name.trim().is_empty() => Ok(json!(name)),
            Self::Named(_) => Err(RealtimeError::config("set a GPT-Live voice, such as marin")),
            Self::Custom { id } if (1..=128).contains(&id.chars().count()) => {
                Ok(json!({ "id": id }))
            }
            Self::Custom { .. } => {
                Err(RealtimeError::config("a custom voice ID is 1 to 128 characters"))
            }
        }
    }
}

/// How readily Live starts to reply when the caller pauses (`session.speech_eagerness`).
///
/// Fixed when the session starts: no update changes it, and a fork inherits it. OpenAI
/// recommends [`Low`](Self::Low) when Live answers during the caller's pauses. Snapshots
/// older than `gpt-live-1.2` omit it, so the value a session reports is an `Option`.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::{LiveConfig, SpeechEagerness};
///
/// let config = LiveConfig::new("Let the caller finish.").with_speech_eagerness(SpeechEagerness::Low);
/// assert_eq!(config.speech_eagerness(), Some(SpeechEagerness::Low));
/// assert_eq!(SpeechEagerness::default().as_str(), "medium");
/// ```
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum SpeechEagerness {
    /// Waits longer before replying.
    Low,
    /// The API's default.
    #[default]
    Medium,
    /// Replies at the shortest pause.
    High,
}

impl SpeechEagerness {
    /// The value's wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// The value a wire name names, or `None` for one this version does not know.
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// Who wrote a message of the startup history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LiveRole {
    /// Application guidance, such as a greeting cue.
    Developer,
    /// What the caller said earlier.
    User,
    /// What the assistant said earlier.
    Assistant,
}

/// One text message of the startup history (`session.input`). Live keeps no history between
/// sessions, so a new session continues an old conversation by replaying its turns here.
///
/// # Example
///
/// ```
/// use adk_core::Content;
/// use adk_realtime::openai::live::{LiveMessage, LiveRole};
///
/// let said = LiveMessage::from_content(&Content::new("model").with_text("Your order is on its way."));
/// assert_eq!(said, Some(LiveMessage::new(LiveRole::Assistant, "Your order is on its way.")));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LiveMessage {
    /// Who wrote it.
    pub role: LiveRole,
    /// The text.
    pub text: String,
}

impl LiveMessage {
    /// A message from `role`.
    pub fn new(role: LiveRole, text: impl Into<String>) -> Self {
        Self { role, text: text.into() }
    }

    /// The text of `content` as a message: role `user` is the caller, `model` or `assistant`
    /// the assistant, and `system` or `developer` application guidance. `None` for another
    /// role or for content without text.
    pub fn from_content(content: &adk_core::Content) -> Option<Self> {
        let role = match content.role.as_str() {
            "user" => LiveRole::User,
            "model" | "assistant" => LiveRole::Assistant,
            "system" | "developer" => LiveRole::Developer,
            _ => return None,
        };
        let text: Vec<&str> = content.parts.iter().filter_map(adk_core::Part::text).collect();
        let text = text.join("");
        (!text.trim().is_empty()).then(|| Self::new(role, text))
    }

    fn to_wire(&self) -> Value {
        let (role, part) = match self.role {
            LiveRole::Developer => ("developer", "input_text"),
            LiveRole::User => ("user", "input_text"),
            LiveRole::Assistant => ("assistant", "output_text"),
        };
        json!({ "type": "message", "role": role, "content": [{ "type": part, "text": self.text }] })
    }
}

/// The backend a session delegates to under Responses delegation: a Responses model with its
/// own instructions and tools. Live runs hosted tools itself; client-actioned tool calls come
/// back to the application inside `response.event`.
///
/// Hosted tools run inside Live, outside `authorize_tool_call`. A hosted `mcp` tool acts on a
/// remote server, so it must ask before each call: one without `require_approval` is sent
/// with `"always"`, and one that sets anything else is refused unless
/// [`allow_ungoverned_hosted_tools`](Self::allow_ungoverned_hosted_tools) is set. Each call
/// then comes back as an `mcp_approval_request` that
/// [`LiveResponsesDriver`](super::LiveResponsesDriver) approves only when the governed path
/// authorizes it. `local_shell` and `programmatic_tool_calling` are refused, since their
/// items have no answer the driver can give.
///
/// # Example
///
/// ```
/// use adk_realtime::openai::live::{LiveConfig, LiveDelegationMode, ResponsesBackend};
/// use serde_json::json;
///
/// let backend = ResponsesBackend::new("gpt-6-luna")
///     .with_instructions("Look up orders. Answer in one sentence.")
///     .with_tools(vec![json!({"type": "function", "name": "find_order",
///         "parameters": {"type": "object", "properties": {"id": {"type": "string"}}}})])
///     .with_parallel_tool_calls(false);
/// let config = LiveConfig::new("You track orders.")
///     .with_delegation(LiveDelegationMode::Responses(backend));
/// # let _ = config;
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsesBackend {
    model: String,
    settings: Map<String, Value>,
    ack_delay_ms: Option<u16>,
    ungoverned_hosted_tools: bool,
}

impl ResponsesBackend {
    /// A backend on Responses model `model`.
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            settings: Map::new(),
            ack_delay_ms: None,
            ungoverned_hosted_tools: false,
        }
    }

    /// Lets hosted `mcp` tools set `require_approval` to `never` or a per-tool list, so some
    /// of their calls run inside Live without an approval request and outside the governed
    /// path. Without it, such a tool is refused before sending.
    #[must_use]
    pub fn allow_ungoverned_hosted_tools(mut self) -> Self {
        self.ungoverned_hosted_tools = true;
        self
    }

    /// Sets the backend's instructions.
    #[must_use]
    pub fn with_instructions(self, instructions: impl Into<String>) -> Self {
        self.with_setting("instructions", Value::String(instructions.into()))
    }

    /// Sets the backend's tools, as Responses tool definitions.
    #[must_use]
    pub fn with_tools(self, tools: Vec<Value>) -> Self {
        self.with_setting("tools", Value::Array(tools))
    }

    /// Sets `tool_choice`, such as `"auto"` or `{"type": "function", "name": "find_order"}`.
    #[must_use]
    pub fn with_tool_choice(self, choice: Value) -> Self {
        self.with_setting("tool_choice", choice)
    }

    /// Sets whether the backend may call several tools at once.
    #[must_use]
    pub fn with_parallel_tool_calls(self, parallel: bool) -> Self {
        self.with_setting("parallel_tool_calls", Value::Bool(parallel))
    }

    /// Caps the backend's output tokens; the API takes 16 or more.
    #[must_use]
    pub fn with_max_output_tokens(self, tokens: u32) -> Self {
        self.with_setting("max_output_tokens", json!(tokens))
    }

    /// Sets the backend's reasoning effort, such as `low` or `high`.
    #[must_use]
    pub fn with_reasoning_effort(self, effort: impl Into<String>) -> Self {
        self.with_setting("reasoning", json!({ "effort": effort.into() }))
    }

    /// Sets the backend's service tier, such as `priority`.
    #[must_use]
    pub fn with_service_tier(self, tier: impl Into<String>) -> Self {
        self.with_setting("service_tier", Value::String(tier.into()))
    }

    /// Sets any other field of `delegation.responses`.
    #[must_use]
    pub fn with_setting(mut self, key: impl Into<String>, value: Value) -> Self {
        self.settings.insert(key.into(), value);
        self
    }

    /// Sets how long Live waits before an automatic acknowledgement, 0–800 ms.
    #[must_use]
    pub fn with_ack_delay_ms(mut self, delay: u16) -> Self {
        self.ack_delay_ms = Some(delay);
        self
    }

    /// Sets whether each delegated request carries up to 15 s of the caller's latest turn
    /// (`include_input_audio`) besides the transcript. The backend model must take audio
    /// input, such as `gpt-6.3-astra`, and the project needs access to Live audio delegation.
    ///
    /// Set at session creation only: [`LiveSession::update_delegation`](super::LiveSession::update_delegation)
    /// and [`ForkOptions`](super::ForkOptions) refuse a backend that sets it, even to `false`,
    /// since Live rejects the change and a fork inherits the source's value.
    #[must_use]
    pub fn include_input_audio(self, include: bool) -> Self {
        self.with_setting(INCLUDE_INPUT_AUDIO, Value::Bool(include))
    }

    /// Whether the backend sets `include_input_audio`, and to what.
    pub fn includes_input_audio(&self) -> Option<bool> {
        self.settings.get(INCLUDE_INPUT_AUDIO).and_then(Value::as_bool)
    }

    /// The backend model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Refuses `include_input_audio` in a change to a running or stored session.
    pub(crate) fn check_unchanged_input_audio(&self, change: &str) -> Result<()> {
        if self.settings.contains_key(INCLUDE_INPUT_AUDIO) {
            return Err(RealtimeError::config(format!(
                "include_input_audio is fixed when a session is created; {change} refuses it, even false"
            )));
        }
        Ok(())
    }

    /// Makes a hosted MCP tool ask before each call, and refuses tools whose items the driver
    /// cannot answer.
    fn govern_hosted_tool(&self, tool: &mut Value) -> Result<()> {
        match tool.get("type").and_then(Value::as_str) {
            Some("mcp") => match tool.get("require_approval") {
                None | Some(Value::Null) => {
                    tool["require_approval"] = json!("always");
                    Ok(())
                }
                Some(Value::String(always)) if always == "always" => Ok(()),
                Some(_) if self.ungoverned_hosted_tools => Ok(()),
                Some(_) => {
                    let label = tool.get("server_label").and_then(Value::as_str).unwrap_or("");
                    Err(RealtimeError::config(format!(
                        "the hosted MCP tool '{label}' does not ask before every call, so some calls \
                         would run inside GPT-Live outside the governed path; set require_approval \
                         to \"always\", or call allow_ungoverned_hosted_tools()"
                    )))
                }
            },
            Some(kind @ ("local_shell" | "programmatic_tool_calling")) => {
                Err(RealtimeError::config(format!(
                    "the Responses backend tool {kind} is not supported: its items have no answer \
                     the delegation driver can give; use a shell tool with a local environment \
                     or function tools"
                )))
            }
            _ => Ok(()),
        }
    }

    fn to_wire(&self) -> Result<Value> {
        if self.model.trim().is_empty() {
            return Err(RealtimeError::config(
                "set the Responses backend model, such as gpt-6-luna",
            ));
        }
        if let Some(tokens) = self.settings.get("max_output_tokens").and_then(Value::as_u64)
            && tokens < 16
        {
            return Err(RealtimeError::config(format!(
                "max_output_tokens is {tokens}; the Responses backend takes 16 or more"
            )));
        }
        let mut responses = self.settings.clone();
        if let Some(Value::Array(tools)) = responses.get_mut("tools") {
            for tool in tools.iter_mut() {
                self.govern_hosted_tool(tool)?;
            }
        }
        responses.insert("model".to_string(), Value::String(self.model.clone()));
        let mut delegation = json!({ "type": "responses", "responses": responses });
        if let Some(delay) = self.ack_delay_ms {
            delegation["acknowledgement_delay_ms"] = json!(ack_delay(delay)?);
        }
        Ok(delegation)
    }
}

/// Who runs the tasks Live delegates. The mode is fixed for the session; its settings can
/// change with [`LiveSession::update_delegation`](super::LiveSession::update_delegation).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum LiveDelegationMode {
    /// The application runs each task and answers with context appends.
    Client {
        /// How long Live waits before an automatic spoken acknowledgement, 0–800 ms. `None`
        /// takes the API's default, 0 for client delegation.
        ack_delay_ms: Option<u16>,
    },
    /// A Responses model runs each task; its answer feeds back to Live automatically.
    Responses(ResponsesBackend),
    /// OpenAI Decisions answers fixed questions for each delegation; the answers arrive as
    /// [`LiveEvent::Decision`](super::LiveEvent::Decision) with the delegation ID.
    Decisions(DecisionsBackend),
}

impl LiveDelegationMode {
    /// Client delegation with the API's acknowledgement delay.
    pub fn client() -> Self {
        Self::Client { ack_delay_ms: None }
    }

    /// The mode's wire name.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Client { .. } => "client",
            Self::Responses(_) => "responses",
            Self::Decisions(_) => "decisions",
        }
    }

    pub(crate) fn to_wire(&self) -> Result<Value> {
        match self {
            Self::Client { ack_delay_ms } => {
                let mut delegation = json!({ "type": "client" });
                if let Some(delay) = ack_delay_ms {
                    delegation["acknowledgement_delay_ms"] = json!(ack_delay(*delay)?);
                }
                Ok(delegation)
            }
            Self::Responses(backend) => backend.to_wire(),
            Self::Decisions(backend) => backend.to_wire(),
        }
    }
}

pub(crate) fn ack_delay(delay: u16) -> Result<u16> {
    if delay > 800 {
        return Err(RealtimeError::config(format!(
            "acknowledgement_delay_ms is {delay}; GPT-Live accepts 0 to 800"
        )));
    }
    Ok(delay)
}

/// Configuration of a GPT-Live session, sent once as `session.start`.
///
/// Instructions and startup history are trusted application input; keep untrusted text out
/// of them. Every field except the delegation settings is fixed for the life of the session.
///
/// # Example
///
/// ```
/// use adk_core::EndUser;
/// use adk_realtime::openai::live::{
///     LiveAudioFormat, LiveConfig, LiveDelegationMode, LiveMessage, LiveRole, Voice,
/// };
///
/// let config = LiveConfig::new("You take orders for a bakery. Delegate stock checks.")
///     .with_voice(Voice::Custom { id: "voice_bakery".to_string() })
///     .with_audio_format(LiveAudioFormat::Pcmu)
///     .with_input(vec![
///         LiveMessage::new(LiveRole::User, "Do you have rye bread?"),
///         LiveMessage::new(LiveRole::Assistant, "Let me check the shelf."),
///     ])
///     .with_end_user(&EndUser::hashed(b"salt", "caller-42"))
///     .with_store(true)
///     .with_delegation(LiveDelegationMode::Client { ack_delay_ms: Some(300) });
/// assert_eq!(config.model(), "gpt-live-1.2");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct LiveConfig {
    model: String,
    instructions: String,
    voice: Voice,
    audio_format: LiveAudioFormat,
    input: Vec<LiveMessage>,
    delegation: LiveDelegationMode,
    triggers: Vec<TranscriptTrigger>,
    safety_identifier: Option<String>,
    store: Option<bool>,
    speech_eagerness: Option<SpeechEagerness>,
}

impl LiveConfig {
    /// A session on [`DEFAULT_MODEL`] with the [`DEFAULT_VOICE`], 24 kHz PCM16, client
    /// delegation and `instructions`.
    pub fn new(instructions: impl Into<String>) -> Self {
        Self {
            model: DEFAULT_MODEL.to_string(),
            instructions: instructions.into(),
            voice: Voice::from(DEFAULT_VOICE),
            audio_format: LiveAudioFormat::default(),
            input: Vec::new(),
            delegation: LiveDelegationMode::client(),
            triggers: Vec::new(),
            safety_identifier: None,
            store: None,
            speech_eagerness: None,
        }
    }

    /// Selects the model, such as `gpt-live-1.1` for a data-residency deployment.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Replaces the instructions (at most 16,384 estimated tokens).
    #[must_use]
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = instructions.into();
        self
    }

    /// Selects the output voice: a name, or [`Voice::Custom`].
    #[must_use]
    pub fn with_voice(mut self, voice: impl Into<Voice>) -> Self {
        self.voice = voice.into();
        self
    }

    /// Selects the audio format of input and output.
    #[must_use]
    pub fn with_audio_format(mut self, format: LiveAudioFormat) -> Self {
        self.audio_format = format;
        self
    }

    /// Adds an opening developer message, such as a greeting cue.
    #[must_use]
    pub fn with_initial_context(mut self, text: impl Into<String>) -> Self {
        self.input.push(LiveMessage::new(LiveRole::Developer, text));
        self
    }

    /// Sets the startup history: at most 128 messages and 8,192 estimated tokens.
    #[must_use]
    pub fn with_input(mut self, messages: Vec<LiveMessage>) -> Self {
        self.input = messages;
        self
    }

    /// Sets the delegation mode.
    #[must_use]
    pub fn with_delegation(mut self, delegation: LiveDelegationMode) -> Self {
        self.delegation = delegation;
        self
    }

    /// Sets the Decisions triggers on the transcripts: at most two, one per
    /// [`TranscriptSource`](super::TranscriptSource). Change them later with
    /// [`LiveSession::set_triggers`](super::LiveSession::set_triggers).
    #[must_use]
    pub fn with_triggers(mut self, triggers: Vec<TranscriptTrigger>) -> Self {
        self.triggers = triggers;
        self
    }

    /// Sets the stable end-user identifier OpenAI uses for abuse monitoring (at most 128
    /// characters). Pass an opaque value, never an email address or name.
    #[must_use]
    pub fn with_safety_identifier(mut self, id: impl Into<String>) -> Self {
        self.safety_identifier = Some(id.into());
        self
    }

    /// Sets the safety identifier from the request's [`EndUser`](adk_core::EndUser), already
    /// opaque.
    #[must_use]
    pub fn with_end_user(self, user: &adk_core::EndUser) -> Self {
        self.with_safety_identifier(user.id.clone())
    }

    /// Sets whether OpenAI stores the session for forking and recording download. Needs
    /// session storage enabled for the project; zero data retention forces `false`.
    #[must_use]
    pub fn with_store(mut self, store: bool) -> Self {
        self.store = Some(store);
        self
    }

    /// Sets how readily Live replies when the caller pauses. Fixed for the session; unset,
    /// the API uses [`SpeechEagerness::Medium`].
    #[must_use]
    pub fn with_speech_eagerness(mut self, eagerness: SpeechEagerness) -> Self {
        self.speech_eagerness = Some(eagerness);
        self
    }

    /// The speech eagerness the session starts with, when set.
    pub fn speech_eagerness(&self) -> Option<SpeechEagerness> {
        self.speech_eagerness
    }

    /// The model the session runs on.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The session's delegation mode.
    pub fn delegation(&self) -> &LiveDelegationMode {
        &self.delegation
    }

    /// The session's transcript triggers.
    pub fn triggers(&self) -> &[TranscriptTrigger] {
        &self.triggers
    }

    /// The session's audio format.
    pub fn audio_format(&self) -> LiveAudioFormat {
        self.audio_format
    }

    /// The `session.start` event, validated.
    pub(crate) fn start_event(&self) -> Result<Value> {
        Ok(json!({ "type": "session.start", "session": self.session_body()? }))
    }

    /// The session object `session.start`, WebRTC creation and SIP accept carry, validated.
    pub(crate) fn session_body(&self) -> Result<Value> {
        if self.model.trim().is_empty() {
            return Err(RealtimeError::config("set a GPT-Live model, such as gpt-live-1.2"));
        }
        let instruction_tokens = estimate_tokens(&self.instructions);
        if instruction_tokens > INSTRUCTIONS_TOKEN_LIMIT {
            return Err(RealtimeError::config(format!(
                "the instructions are an estimated {instruction_tokens} tokens; GPT-Live takes at most {INSTRUCTIONS_TOKEN_LIMIT}"
            )));
        }
        let mut session = json!({
            "model": self.model,
            "instructions": self.instructions,
            "delegation": self.delegation.to_wire()?,
            "audio": {
                "format": self.audio_format.to_wire(),
                "output": { "voice": self.voice.to_wire()? },
            },
        });
        if !self.input.is_empty() {
            session["input"] = input_wire(&self.input)?;
        }
        if !self.triggers.is_empty() {
            session["triggers"] = triggers_wire(&self.triggers)?;
        }
        if let Some(id) = &self.safety_identifier {
            if id.trim().is_empty() || id.chars().count() > SAFETY_IDENTIFIER_LIMIT {
                return Err(RealtimeError::config("a safety_identifier is 1 to 128 characters"));
            }
            session["safety_identifier"] = json!(id);
        }
        if let Some(store) = self.store {
            session["store"] = json!(store);
        }
        if let Some(eagerness) = self.speech_eagerness {
            session["speech_eagerness"] = json!(eagerness.as_str());
        }
        Ok(session)
    }
}

/// The startup history on the wire, refused when it passes either limit.
pub(crate) fn input_wire(messages: &[LiveMessage]) -> Result<Value> {
    if messages.len() > INPUT_MESSAGE_LIMIT {
        return Err(RealtimeError::config(format!(
            "the startup history has {} messages; GPT-Live takes at most {INPUT_MESSAGE_LIMIT}",
            messages.len()
        )));
    }
    if let Some(empty) = messages.iter().position(|m| m.text.trim().is_empty()) {
        return Err(RealtimeError::config(format!("startup message {empty} has no text")));
    }
    let tokens: usize = messages.iter().map(|m| estimate_tokens(&m.text) + 4).sum();
    if tokens > INPUT_TOKEN_LIMIT {
        return Err(RealtimeError::config(format!(
            "the startup history is an estimated {tokens} tokens; GPT-Live takes at most {INPUT_TOKEN_LIMIT}, so drop the oldest turns"
        )));
    }
    Ok(Value::Array(messages.iter().map(LiveMessage::to_wire).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_event_wire_shape() {
        let start = LiveConfig::new("Be brief.")
            .with_voice("cedar")
            .with_initial_context("Greet the caller.")
            .with_delegation(LiveDelegationMode::Client { ack_delay_ms: Some(250) })
            .start_event()
            .unwrap();
        assert_eq!(
            start,
            json!({"type": "session.start", "session": {
                "model": "gpt-live-1.2",
                "instructions": "Be brief.",
                "delegation": {"type": "client", "acknowledgement_delay_ms": 250},
                "audio": {"format": {"type": "audio/pcm", "rate": 24000}, "output": {"voice": "cedar"}},
                "input": [{"type": "message", "role": "developer",
                    "content": [{"type": "input_text", "text": "Greet the caller."}]}]
            }})
        );
    }

    #[test]
    fn complete_configuration_wire_shape() {
        let backend = ResponsesBackend::new("gpt-6-luna")
            .with_instructions("Find orders.")
            .with_tool_choice(json!("auto"))
            .with_max_output_tokens(256)
            .with_reasoning_effort("low")
            .with_ack_delay_ms(400);
        let start = LiveConfig::new("Track orders.")
            .with_model("gpt-live-1.1")
            .with_voice(Voice::Custom { id: "voice_1".to_string() })
            .with_audio_format(LiveAudioFormat::Pcma)
            .with_input(vec![
                LiveMessage::new(LiveRole::Developer, "Greet briefly."),
                LiveMessage::new(LiveRole::User, "Where is order 7?"),
                LiveMessage::new(LiveRole::Assistant, "It shipped today."),
            ])
            .with_safety_identifier("user_hash_1")
            .with_store(true)
            .with_delegation(LiveDelegationMode::Responses(backend))
            .start_event()
            .unwrap();
        assert_eq!(
            start["session"],
            json!({
                "model": "gpt-live-1.1",
                "instructions": "Track orders.",
                "delegation": {"type": "responses", "acknowledgement_delay_ms": 400, "responses": {
                    "model": "gpt-6-luna", "instructions": "Find orders.", "tool_choice": "auto",
                    "max_output_tokens": 256, "reasoning": {"effort": "low"}}},
                "audio": {"format": {"type": "audio/pcma", "rate": 8000}, "output": {"voice": {"id": "voice_1"}}},
                "input": [
                    {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "Greet briefly."}]},
                    {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Where is order 7?"}]},
                    {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "It shipped today."}]}
                ],
                "safety_identifier": "user_hash_1",
                "store": true
            })
        );
        assert_eq!(
            LiveConfig::new("x").with_audio_format(LiveAudioFormat::Pcm16k).start_event().unwrap()
                ["session"]["audio"]["format"],
            json!({"type": "audio/pcm", "rate": 16000})
        );
    }

    #[test]
    fn speech_eagerness_and_caller_audio_start_the_session() {
        let backend = ResponsesBackend::new("gpt-6.3-astra").include_input_audio(true);
        assert_eq!(backend.includes_input_audio(), Some(true));
        let start = LiveConfig::new("Let the caller finish.")
            .with_speech_eagerness(SpeechEagerness::Low)
            .with_delegation(LiveDelegationMode::Responses(backend))
            .start_event()
            .unwrap();
        assert_eq!(
            start,
            json!({"type": "session.start", "session": {
                "model": "gpt-live-1.2",
                "instructions": "Let the caller finish.",
                "delegation": {"type": "responses", "responses": {
                    "model": "gpt-6.3-astra", "include_input_audio": true}},
                "audio": {"format": {"type": "audio/pcm", "rate": 24000}, "output": {"voice": "marin"}},
                "speech_eagerness": "low"
            }})
        );
        // Unset, the field is left to the API's default.
        assert!(
            LiveConfig::new("x").start_event().unwrap()["session"]
                .get("speech_eagerness")
                .is_none()
        );
        for (eagerness, wire) in [
            (SpeechEagerness::Low, "low"),
            (SpeechEagerness::Medium, "medium"),
            (SpeechEagerness::High, "high"),
        ] {
            assert_eq!(serde_json::to_value(eagerness).unwrap(), json!(wire));
            assert_eq!(SpeechEagerness::from_wire(wire), Some(eagerness));
        }
        assert_eq!(SpeechEagerness::from_wire("eager"), None);
        assert!(
            ResponsesBackend::new("gpt-6-luna")
                .include_input_audio(false)
                .check_unchanged_input_audio("an update")
                .is_err()
        );
        assert!(
            ResponsesBackend::new("gpt-6-luna").check_unchanged_input_audio("an update").is_ok()
        );
    }

    #[test]
    fn invalid_startup_fields_are_refused_before_sending() {
        let refused = |config: LiveConfig| config.start_event().is_err();
        assert!(refused(LiveConfig::new("x").with_voice(" ")));
        assert!(refused(LiveConfig::new("x").with_voice(Voice::Custom { id: "v".repeat(129) })));
        assert!(refused(LiveConfig::new("x").with_model("")));
        assert!(refused(
            LiveConfig::new("x")
                .with_delegation(LiveDelegationMode::Client { ack_delay_ms: Some(801) })
        ));
        assert!(refused(LiveConfig::new("x").with_delegation(LiveDelegationMode::Responses(
            ResponsesBackend::new("gpt-6-luna").with_max_output_tokens(8)
        ))));
        assert!(refused(LiveConfig::new("x").with_safety_identifier("u".repeat(129))));
        assert!(refused(LiveConfig::new("word ".repeat(16_385))));
        let many = vec![LiveMessage::new(LiveRole::User, "hi"); 129];
        assert!(refused(LiveConfig::new("x").with_input(many)));
        let long = vec![LiveMessage::new(LiveRole::User, "word ".repeat(1_000)); 9];
        assert!(refused(LiveConfig::new("x").with_input(long)));
        assert!(!refused(LiveConfig::new("x").with_input(vec![
            LiveMessage::new(
                LiveRole::User,
                "hi"
            );
            128
        ])));
    }

    #[test]
    fn hosted_mcp_tools_ask_before_every_call() {
        let wire = |backend: ResponsesBackend| {
            LiveDelegationMode::Responses(backend)
                .to_wire()
                .map(|wire| wire["responses"]["tools"].clone())
        };
        let mcp = |approval: Option<Value>| {
            let mut tool =
                json!({"type": "mcp", "server_label": "crm", "server_url": "https://crm.example"});
            if let Some(approval) = approval {
                tool["require_approval"] = approval;
            }
            tool
        };
        let backend = |tools: Vec<Value>| ResponsesBackend::new("gpt-6-luna").with_tools(tools);
        assert_eq!(wire(backend(vec![mcp(None)])).unwrap()[0]["require_approval"], "always");
        assert_eq!(
            wire(backend(vec![mcp(Some(json!("always")))])).unwrap()[0]["require_approval"],
            "always"
        );
        for ungoverned in [json!("never"), json!({"never": {"tool_names": ["lookup"]}})] {
            let refused = wire(backend(vec![mcp(Some(ungoverned.clone()))])).unwrap_err();
            assert!(refused.to_string().contains("outside the governed path"), "{refused}");
            let allowed =
                backend(vec![mcp(Some(ungoverned.clone()))]).allow_ungoverned_hosted_tools();
            assert_eq!(wire(allowed).unwrap()[0]["require_approval"], ungoverned);
        }
        for unanswerable in ["local_shell", "programmatic_tool_calling"] {
            assert!(wire(backend(vec![json!({"type": unanswerable})])).is_err());
        }
        assert!(wire(backend(vec![json!({"type": "web_search"})])).is_ok());
    }

    #[test]
    fn content_history_maps_to_roles() {
        use adk_core::Content;
        assert_eq!(
            LiveMessage::from_content(&Content::new("user").with_text("Hi ").with_text("there")),
            Some(LiveMessage::new(LiveRole::User, "Hi there"))
        );
        assert_eq!(LiveMessage::from_content(&Content::new("tool").with_text("x")), None);
        assert_eq!(LiveMessage::from_content(&Content::new("user")), None);
    }

    #[test]
    fn formats_match_the_crate_audio_formats() {
        for format in [
            LiveAudioFormat::Pcm24k,
            LiveAudioFormat::Pcm16k,
            LiveAudioFormat::Pcmu,
            LiveAudioFormat::Pcma,
        ] {
            assert_eq!(LiveAudioFormat::from_audio_format(&format.audio_format()), Some(format));
        }
        assert_eq!(LiveAudioFormat::Pcmu.bytes_per_sample(), 1);
    }
}
