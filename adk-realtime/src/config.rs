//! Configuration types for realtime sessions.

use crate::audio::AudioEncoding;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ops::{Deref, DerefMut};

/// Controls how the realtime session handles user interruptions during agent
/// audio output.
///
/// When set to [`Automatic`](InterruptionDetection::Automatic), the session
/// uses voice activity detection to detect user speech onset and immediately
/// cancels the current agent audio output, enabling natural conversational
/// turn-taking.
///
/// When set to [`Manual`](InterruptionDetection::Manual) (the default), the
/// session relies on explicit API calls (e.g. `response.cancel`) to signal
/// that the user is interrupting. This gives the application full control
/// over interruption behavior.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptionDetection {
    /// Rely on explicit API calls to signal interruptions.
    ///
    /// The application is responsible for detecting user speech and calling
    /// the appropriate cancellation method on the session. No automatic
    /// voice activity detection is performed for interruption purposes.
    #[default]
    Manual,
    /// Detect user speech onset and cancel the current agent audio output.
    ///
    /// The session monitors incoming audio for voice activity. When user
    /// speech is detected while the agent is producing audio, the agent's
    /// audio output is automatically cancelled, allowing the user to
    /// take the conversational turn.
    Automatic,
}

/// Voice Activity Detection mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VadMode {
    /// Server-side VAD (default for most providers).
    #[default]
    ServerVad,
    /// Semantic VAD (OpenAI-specific).
    SemanticVad,
    /// No automatic VAD - manual turn management.
    ///
    /// **The application becomes responsible for turn detection.** On Gemini
    /// Live this sends
    /// `setup.realtimeInputConfig.automaticActivityDetection.disabled = true`,
    /// after which the server performs no turn detection at all and the client
    /// must send `activityStart` / `activityEnd` itself, via the
    /// `ActivitySignaller` that a Gemini session offers only in this mode.
    /// Selecting this and never signalling leaves a session that never takes
    /// a turn.
    ///
    /// On OpenAI this sends `turn_detection: null`. The application ends a turn
    /// with `commit_audio` and requests the answer with `create_response`, and
    /// interrupts the model with `interrupt`.
    None,
}

/// VAD configuration options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VadConfig {
    /// VAD mode to use.
    #[serde(rename = "type")]
    pub mode: VadMode,
    /// Silence duration (ms) before considering speech ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silence_duration_ms: Option<u32>,
    /// Detection threshold (0.0 - 1.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f32>,
    /// Prefix padding (ms) to include before detected speech.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_padding_ms: Option<u32>,
    /// Whether to interrupt the model when user starts speaking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interrupt_response: Option<bool>,
    /// Eagerness of turn detection (OpenAI-specific).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eagerness: Option<String>,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            mode: VadMode::ServerVad,
            silence_duration_ms: Some(500),
            threshold: None,
            prefix_padding_ms: None,
            interrupt_response: Some(true),
            eagerness: None,
        }
    }
}

impl VadConfig {
    /// Create a server VAD config with default settings.
    pub fn server_vad() -> Self {
        Self::default()
    }

    /// Create a semantic VAD config (OpenAI).
    pub fn semantic_vad() -> Self {
        Self { mode: VadMode::SemanticVad, ..Default::default() }
    }

    /// Create a config with VAD disabled.
    pub fn disabled() -> Self {
        Self { mode: VadMode::None, ..Default::default() }
    }

    /// Set silence duration threshold.
    pub fn with_silence_duration(mut self, ms: u32) -> Self {
        self.silence_duration_ms = Some(ms);
        self
    }

    /// Set whether to interrupt on user speech.
    pub fn with_interrupt(mut self, interrupt: bool) -> Self {
        self.interrupt_response = Some(interrupt);
        self
    }
}

/// Whether the model waits for a tool's result before it continues the conversation.
///
/// Gemini Live sends it as the function declaration's `behavior`. The OpenAI Realtime API
/// has no such setting and ignores it.
///
/// # Example
///
/// ```rust
/// use adk_realtime::config::{ToolBehavior, ToolDefinition};
///
/// let notify = ToolDefinition::new("notify_team").with_behavior(ToolBehavior::NonBlocking);
/// assert_eq!(notify.behavior, Some(ToolBehavior::NonBlocking));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolBehavior {
    /// The model pauses until the result arrives, then answers with it in the same turn.
    Blocking,
    /// The model keeps talking while the tool runs and takes the result when it arrives,
    /// usually in a later turn.
    NonBlocking,
}

/// Tool/function definition for realtime sessions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Tool name.
    pub name: String,
    /// Tool description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema for parameters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,
    /// Whether the model waits for this tool's result.
    ///
    /// `None` lets the session decide: on `gemini-3.8-live` the tool is declared
    /// [`Blocking`](ToolBehavior::Blocking), so a turn that calls it answers with its result;
    /// on `gemini-3.8-live-extended-thinking`, which accepts only non-blocking calls,
    /// [`NonBlocking`](ToolBehavior::NonBlocking); on other models no behavior is declared
    /// and the model's own default applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behavior: Option<ToolBehavior>,
}

impl ToolDefinition {
    /// Create a new tool definition.
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), description: None, parameters: None, behavior: None }
    }

    /// Set whether the model waits for this tool's result.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_realtime::config::{ToolBehavior, ToolDefinition};
    ///
    /// // The model keeps talking while the report is sent.
    /// let send_report =
    ///     ToolDefinition::new("send_report").with_behavior(ToolBehavior::NonBlocking);
    /// assert_eq!(send_report.behavior, Some(ToolBehavior::NonBlocking));
    /// ```
    pub fn with_behavior(mut self, behavior: ToolBehavior) -> Self {
        self.behavior = Some(behavior);
        self
    }

    /// Set the tool description.
    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Set the parameters schema.
    pub fn with_parameters(mut self, schema: Value) -> Self {
        self.parameters = Some(schema);
        self
    }

    /// The [`ToolOrigin`](adk_core::ToolOrigin) of governed calls to the native handler a
    /// [`RealtimeRunner`](crate::RealtimeRunner) registers under this definition:
    /// [`REALTIME_HANDLER_ORIGIN`](crate::runner::REALTIME_HANDLER_ORIGIN) and a digest of
    /// the name, description, and parameters.
    ///
    /// The origin is part of a held call's
    /// [fingerprint](adk_core::ToolConfirmationRequest::fingerprint), so build a pre-approval
    /// for a handler's call with it.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{RunConfig, ToolApproval, ToolConfirmationRequest};
    /// use adk_realtime::config::ToolDefinition;
    /// use adk_realtime::runner::REALTIME_HANDLER_ORIGIN;
    /// use serde_json::json;
    ///
    /// let refund = ToolDefinition::new("refund").with_description("Refunds an order");
    /// assert_eq!(refund.handler_origin().source, REALTIME_HANDLER_ORIGIN);
    /// let reworded = refund.clone().with_description("Refunds any order");
    /// assert_ne!(refund.handler_origin(), reworded.handler_origin());
    ///
    /// // A runner whose `agent_name` is "voice", in app "shop", acts as this agent.
    /// let acting = RunConfig::default().acting_context_for("shop", "voice", "alice");
    /// let key = ToolConfirmationRequest::new("refund", json!({ "order": "A-1" }))
    ///     .with_origin(refund.handler_origin())
    ///     .with_acting_context(acting)
    ///     .fingerprint();
    /// let config = RunConfig::builder().tool_approval(key, ToolApproval::approve()).build();
    /// assert_eq!(config.tool_approvals.len(), 1);
    /// ```
    pub fn handler_origin(&self) -> adk_core::ToolOrigin {
        let declaration = serde_json::json!({
            "name": self.name,
            "description": self.description,
            "parameters": self.parameters,
        });
        adk_core::ToolOrigin::new(crate::runner::REALTIME_HANDLER_ORIGIN, &declaration, None)
    }
}

/// Configuration for a realtime session.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RealtimeConfig {
    /// Model to use (provider-specific).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    /// System instruction for the agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,

    /// Voice to use for audio output.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,

    /// Output modalities: ["text"], ["audio"], or ["text", "audio"].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modalities: Option<Vec<String>>,

    /// Input audio format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_audio_format: Option<AudioEncoding>,

    /// Output audio format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_audio_format: Option<AudioEncoding>,

    /// VAD configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_detection: Option<VadConfig>,

    /// Available tools/functions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ToolDefinition>>,

    /// Tool selection mode: "auto", "none", "required".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<String>,

    /// Whether to include input audio transcription.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_audio_transcription: Option<TranscriptionConfig>,

    /// Temperature for response generation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,

    /// Maximum output tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_response_output_tokens: Option<u32>,

    /// Cached content resource name (e.g. `cachedContents/1234`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_content: Option<String>,

    /// Interruption detection mode for voice sessions.
    ///
    /// Controls whether the session automatically detects user speech to
    /// cancel agent audio output, or relies on explicit API calls.
    /// Defaults to [`Manual`](InterruptionDetection::Manual) when `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interruption_detection: Option<InterruptionDetection>,

    /// Enable emotion-aware ("affective") dialog, where the model adapts its
    /// tone to the user's emotional state. Gemini Live native-audio models only
    /// (requires the v1alpha endpoint); ignored by other providers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub affective_dialog: Option<bool>,

    /// Provider-specific options.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Value>,
}

/// A delta payload for safely updating an active realtime session.
///
/// Wraps `RealtimeConfig` to prevent struct duplication. Since all fields are
/// `Option<T>` and skip serialization if `None`, omitting fields preserves
/// the server's active state.
///
/// **⚠️ WARNING:** You must construct a *fresh* configuration containing **only**
/// the fields to modify. Wrapping your original startup config will resend
/// immutable fields (like `model`), causing the provider to reject the update.
///
/// This is the idiomatic mechanism for dynamic Finite State Machine (FSM) state
/// transitions, allowing seamless "persona shifts" or tool swaps without
/// dropping the audio connection.
///
/// # Example
///
/// ```rust
/// use adk_realtime::config::{SessionUpdateConfig, RealtimeConfig};
///
/// // Update *only* the instruction mid-session.
/// let delta = SessionUpdateConfig(
///     RealtimeConfig::default().with_instruction("You are now a travel agent.")
/// );
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionUpdateConfig(pub RealtimeConfig);

impl Deref for SessionUpdateConfig {
    type Target = RealtimeConfig;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for SessionUpdateConfig {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl From<RealtimeConfig> for SessionUpdateConfig {
    fn from(config: RealtimeConfig) -> Self {
        Self(config)
    }
}

/// Transcription configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptionConfig {
    /// Transcription model to use.
    pub model: String,
}

impl TranscriptionConfig {
    /// Use whisper-1 for transcription.
    pub fn whisper() -> Self {
        Self { model: "whisper-1".to_string() }
    }
}

impl RealtimeConfig {
    /// Create a new empty configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a builder for RealtimeConfig.
    pub fn builder() -> RealtimeConfigBuilder {
        RealtimeConfigBuilder::new()
    }

    /// Set the model.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Set the system instruction.
    pub fn with_instruction(mut self, instruction: impl Into<String>) -> Self {
        self.instruction = Some(instruction.into());
        self
    }

    /// Set the voice.
    pub fn with_voice(mut self, voice: impl Into<String>) -> Self {
        self.voice = Some(voice.into());
        self
    }

    /// Set output modalities.
    pub fn with_modalities(mut self, modalities: Vec<String>) -> Self {
        self.modalities = Some(modalities);
        self
    }

    /// Enable text and audio output.
    pub fn with_text_and_audio(mut self) -> Self {
        self.modalities = Some(vec!["text".to_string(), "audio".to_string()]);
        self
    }

    /// Enable audio-only output.
    pub fn with_audio_only(mut self) -> Self {
        self.modalities = Some(vec!["audio".to_string()]);
        self
    }

    /// Set VAD configuration.
    pub fn with_vad(mut self, vad: VadConfig) -> Self {
        self.turn_detection = Some(vad);
        self
    }

    /// Enable server-side VAD with default settings.
    pub fn with_server_vad(self) -> Self {
        self.with_vad(VadConfig::server_vad())
    }

    /// Disable automatic VAD, taking ownership of turn detection.
    ///
    /// See [`VadMode::None`] — on Gemini Live this is also what unlocks client
    /// `activityStart` / `activityEnd` signalling, which the protocol permits
    /// only while server-side detection is disabled.
    pub fn without_vad(mut self) -> Self {
        self.turn_detection = Some(VadConfig::disabled());
        self
    }

    /// Add a tool definition.
    pub fn with_tool(mut self, tool: ToolDefinition) -> Self {
        self.tools.get_or_insert_with(Vec::new).push(tool);
        self
    }

    /// Set multiple tools.
    pub fn with_tools(mut self, tools: Vec<ToolDefinition>) -> Self {
        self.tools = Some(tools);
        self
    }

    /// Enable input audio transcription.
    pub fn with_transcription(mut self) -> Self {
        self.input_audio_transcription = Some(TranscriptionConfig::whisper());
        self
    }

    /// Set temperature.
    pub fn with_temperature(mut self, temp: f32) -> Self {
        self.temperature = Some(temp);
        self
    }

    /// Enable emotion-aware ("affective") dialog. Only honored by Gemini Live
    /// native-audio models (v1alpha); a no-op for other providers/models.
    pub fn with_affective_dialog(mut self, enabled: bool) -> Self {
        self.affective_dialog = Some(enabled);
        self
    }

    /// Pins the spoken language (BCP-47, e.g. `"en-US"`).
    ///
    /// Gemini Live sends it as `speechConfig.languageCode`, which steers both the voice and
    /// the input/output transcription; without it the model detects the language per turn
    /// and short or accented utterances can be transcribed in the wrong one. Gemini
    /// native-audio output models choose the language automatically and do not honor it.
    ///
    /// Stored under `extra.language_code`. An `extra` value that is not a JSON object is
    /// replaced. The OpenAI Realtime session copies every `extra` key into its
    /// `session.update`, so set it only for a Gemini Live model.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_realtime::RealtimeConfig;
    ///
    /// let config = RealtimeConfig::default().with_voice("Kore").with_language("en-US");
    /// assert_eq!(config.extra.unwrap()["language_code"], "en-US");
    /// ```
    pub fn with_language(self, code: impl Into<String>) -> Self {
        self.with_extra("language_code", Value::String(code.into()))
    }

    /// Sets how much the Gemini Live model reasons, as `generationConfig.thinkingConfig`.
    ///
    /// [`Effort::Low`](adk_core::Effort::Low), `Medium` and `High` are sent as the thinking
    /// levels `low`, `medium` and `high`. `gemini-3.8-live-extended-thinking` requires a
    /// level (its server closes a setup without one with 1007), so ADK sends `medium` unless
    /// you set one. `gemini-live-1` and `gemini-3.1-flash-live-preview` take one; on
    /// `gemini-live-1` a level makes its tools non-blocking. `gemini-3.8-live` reasons on its
    /// own and closes the socket with 1007 on one, so it is not sent there.
    ///
    /// Stored under `extra.thinking_level`. An `extra` value that is not a JSON object is
    /// replaced. The OpenAI Realtime session copies every `extra` key into its
    /// `session.update`, so set it only for a Gemini Live model.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::Effort;
    /// use adk_realtime::RealtimeConfig;
    ///
    /// let config = RealtimeConfig::default().with_thinking_level(Effort::Medium);
    /// assert_eq!(config.extra.unwrap()["thinking_level"], "medium");
    /// ```
    pub fn with_thinking_level(self, effort: adk_core::Effort) -> Self {
        self.with_extra("thinking_level", Value::String(effort.as_str().to_string()))
    }

    /// Turns on Gemini Live context window compression (a sliding window).
    ///
    /// The server drops the oldest turns once the context reaches `trigger_tokens` (default:
    /// 80% of the model's context window). Google documents that without it a session ends
    /// after about 15 minutes of audio, or about 2 once video frames are sent, and that with
    /// it the session has no length limit (each connection still lasts about 10 minutes).
    ///
    /// Stored under `extra.context_window_compression`: `true`, or
    /// `{"trigger_tokens": n}` when a threshold is given. The object form also accepts
    /// `target_tokens`, the size to cut back to (default: half of `trigger_tokens`). An
    /// `extra` value that is not a JSON object is replaced. The OpenAI Realtime session
    /// copies every `extra` key into its `session.update`, so set it only for a Gemini Live
    /// model.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_realtime::RealtimeConfig;
    ///
    /// let config = RealtimeConfig::default().with_context_window_compression(None);
    /// assert_eq!(config.extra.unwrap()["context_window_compression"], true);
    /// ```
    pub fn with_context_window_compression(self, trigger_tokens: Option<u64>) -> Self {
        let value = match trigger_tokens {
            Some(tokens) => serde_json::json!({ "trigger_tokens": tokens }),
            None => Value::Bool(true),
        };
        self.with_extra("context_window_compression", value)
    }

    /// Sets one key in `extra`, keeping the others; a non-object `extra` is replaced.
    fn with_extra(mut self, key: &str, value: Value) -> Self {
        let mut extra = match self.extra.take() {
            Some(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        extra.insert(key.to_string(), value);
        self.extra = Some(Value::Object(extra));
        self
    }

    /// Set cached content resource.
    pub fn with_cached_content(mut self, content: impl Into<String>) -> Self {
        self.cached_content = Some(content.into());
        self
    }

    /// Set the interruption detection mode.
    ///
    /// See [`InterruptionDetection`] for details on each variant.
    pub fn with_interruption_detection(mut self, mode: InterruptionDetection) -> Self {
        self.interruption_detection = Some(mode);
        self
    }

    /// Enable automatic interruption detection.
    ///
    /// The session will detect user speech onset and cancel the current
    /// agent audio output automatically.
    pub fn with_automatic_interruption(self) -> Self {
        self.with_interruption_detection(InterruptionDetection::Automatic)
    }
}

/// Builder for RealtimeConfig.
#[derive(Debug, Clone, Default)]
pub struct RealtimeConfigBuilder {
    config: RealtimeConfig,
}

impl RealtimeConfigBuilder {
    /// Create a new builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the model.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.config.model = Some(model.into());
        self
    }

    /// Set the system instruction.
    pub fn instruction(mut self, instruction: impl Into<String>) -> Self {
        self.config.instruction = Some(instruction.into());
        self
    }

    /// Set the voice.
    pub fn voice(mut self, voice: impl Into<String>) -> Self {
        self.config.voice = Some(voice.into());
        self
    }

    /// Enable VAD.
    pub fn vad_enabled(mut self, enabled: bool) -> Self {
        if enabled {
            self.config.turn_detection = Some(VadConfig::server_vad());
        } else {
            self.config.turn_detection = Some(VadConfig::disabled());
        }
        self
    }

    /// Set VAD configuration.
    pub fn vad(mut self, vad: VadConfig) -> Self {
        self.config.turn_detection = Some(vad);
        self
    }

    /// Add a tool.
    pub fn tool(mut self, tool: ToolDefinition) -> Self {
        self.config.tools.get_or_insert_with(Vec::new).push(tool);
        self
    }

    /// Set temperature.
    pub fn temperature(mut self, temp: f32) -> Self {
        self.config.temperature = Some(temp);
        self
    }

    /// Set cached content resource.
    pub fn cached_content(mut self, content: impl Into<String>) -> Self {
        self.config.cached_content = Some(content.into());
        self
    }

    /// Set the interruption detection mode.
    pub fn interruption_detection(mut self, mode: InterruptionDetection) -> Self {
        self.config.interruption_detection = Some(mode);
        self
    }

    /// Build the configuration.
    pub fn build(self) -> RealtimeConfig {
        self.config
    }
}
