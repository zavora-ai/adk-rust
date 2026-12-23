//! RealtimeAgent - an Agent implementation for real-time voice interactions.
//!
//! This module provides `RealtimeAgent`, which implements the `adk_core::Agent` trait
//! and provides the same callback/tool/instruction features as `LlmAgent`, but uses
//! real-time bidirectional audio streaming instead of text-based LLM calls.
//!
//! # Architecture
//!
//! ```text
//!                     ┌─────────────────────────────────────────┐
//!                     │              Agent Trait                │
//!                     │  (name, description, run, sub_agents)   │
//!                     └────────────────┬────────────────────────┘
//!                                      │
//!              ┌───────────────────────┼───────────────────────┐
//!              │                       │                       │
//!     ┌────────▼────────┐    ┌─────────▼─────────┐   ┌─────────▼─────────┐
//!     │    LlmAgent     │    │  RealtimeAgent    │   │  SequentialAgent  │
//!     │  (text-based)   │    │  (voice-based)    │   │   (workflow)      │
//!     └─────────────────┘    └───────────────────┘   └───────────────────┘
//! ```
//!
//! # Shared Features with LlmAgent
//!
//! - **Tools**: Function tools that can be called during conversation
//! - **Callbacks**: before_agent, after_agent, before_tool, after_tool
//! - **Instructions**: Static or dynamic instruction providers
//! - **Sub-agents**: Agent handoff/transfer support
//! - **Context**: Full access to InvocationContext (session, memory, artifacts)
//!
//! # Example
//!
//! ```rust,ignore
//! use adk_realtime::RealtimeAgent;
//! use adk_realtime::openai::OpenAIRealtimeModel;
//!
//! let model = OpenAIRealtimeModel::new(api_key, "gpt-realtime-2.1");
//!
//! let agent = RealtimeAgent::builder("voice_assistant")
//!     .model(Box::new(model))
//!     .instruction("You are a helpful voice assistant.")
//!     .voice("alloy")
//!     .tool(Arc::new(weather_tool))
//!     .before_agent_callback(|ctx| async move {
//!         println!("Starting voice session for user: {}", ctx.user_id());
//!         Ok(None)
//!     })
//!     .build()?;
//!
//! // Run through standard ADK runner
//! let runner = Runner::new(agent);
//! runner.run(session, user_content).await?;
//! ```

use crate::admission::{Admission, Place};
use crate::config::{RealtimeConfig, ToolDefinition, VadConfig, VadMode};
use crate::events::{ServerEvent, ToolResponse};
use crate::follow_up::{FollowUp, refuses_a_second_response};
use crate::metering::{RealtimePricing, RealtimeUsage, ResponseMeter};
use crate::runner::{drain_limit, transport_lost};
use adk_core::{
    AdkError, AfterAgentCallback, AfterToolCallback, Agent, AgentInteractionMode,
    BeforeAgentCallback, BeforeToolCallback, CallbackContext, Content, Event, EventActions,
    EventStream, GlobalInstructionProvider, InstructionProvider, InvocationContext, MemoryEntry,
    Part, ReadonlyContext, Result, RunConfig, Tool, ToolCallbackContext, ToolContext,
    ToolResultStatus, Toolset,
};
use async_stream::stream;
use async_trait::async_trait;
use futures::StreamExt;

use std::sync::{Arc, Mutex};

const MAX_BUFFERED_PLAYBACK_AUDIO_BYTES: usize = 16 * 1024 * 1024;

/// Shared realtime model type (thread-safe for async usage).
pub type BoxedRealtimeModel = Arc<dyn crate::model::RealtimeModel>;

/// A real-time voice agent that implements the ADK Agent trait.
///
/// `RealtimeAgent` provides bidirectional audio streaming while maintaining
/// compatibility with the standard ADK agent ecosystem. It supports the same
/// callbacks, tools, and instruction patterns as `LlmAgent`.
///
/// # Tools
///
/// A tool runs beside the event stream, so audio and transcripts keep arriving while it runs.
/// Each call takes the same governed steps in the same order as on `LlmAgent`, each result is
/// recorded and sent under its call ID, and one response is requested once every result is in.
///
/// Calls overlap only where every tool allows it ([`adk_core::tool_may_overlap`]), up to
/// [`max_concurrent_tools`](RealtimeAgentBuilder::max_concurrent_tools); any other call runs
/// alone, in the order the model made it. A call of a tool that names a
/// [resource lane](Tool::resource_lane) waits for the lane first. A tool that panics is
/// answered with an error, and the session goes on.
///
/// A tool that is running when the run ends finishes within
/// [`tool_timeout`](RealtimeAgentBuilder::tool_timeout) and is recorded; its result is not
/// sent. That holds however the run ends: the provider closed the session or reported an
/// error, a guardrail blocked the reply, the budget or the spend ledger refused, another tool
/// escalated, or the model transferred. An error is yielded after those records. When the run
/// fails, a call that has not started is recorded as not run.
pub struct RealtimeAgent {
    name: String,
    description: String,
    model: BoxedRealtimeModel,

    // Instructions (same as LlmAgent)
    instruction: Option<String>,
    instruction_provider: Option<Arc<InstructionProvider>>,
    global_instruction: Option<String>,
    global_instruction_provider: Option<Arc<GlobalInstructionProvider>>,

    // Voice-specific settings
    voice: Option<String>,
    vad_config: Option<VadConfig>,
    modalities: Option<Vec<String>>,
    transcription: bool,

    // Tools (same as LlmAgent)
    tools: Vec<Arc<dyn Tool>>,
    toolsets: Vec<Arc<dyn Toolset>>,
    sub_agents: Vec<Arc<dyn Agent>>,

    // Callbacks (same as LlmAgent)
    before_callbacks: Arc<Vec<BeforeAgentCallback>>,
    after_callbacks: Arc<Vec<AfterAgentCallback>>,
    before_tool_callbacks: Arc<Vec<BeforeToolCallback>>,
    after_tool_callbacks: Arc<Vec<AfterToolCallback>>,
    tool_results: ToolResultPolicy,
    max_concurrent_tools: usize,

    // Realtime-specific callbacks
    on_audio: Option<AudioCallback>,
    on_transcript: Option<TranscriptCallback>,
    on_speech_started: Option<SpeechCallback>,
    on_speech_stopped: Option<SpeechCallback>,

    /// Output guardrails on the model's text and transcripts.
    #[cfg(feature = "guardrails")]
    output_guardrails: Option<Arc<adk_guardrail::GuardrailSet>>,
    /// Prices each response's usage for the spend ledger.
    pricing: Option<RealtimePricing>,

    // Video avatar configuration
    #[cfg(feature = "video-avatar")]
    avatar_config: Option<crate::avatar::AvatarConfig>,

    // Video avatar provider instance
    #[cfg(feature = "video-avatar")]
    avatar_provider: Option<std::sync::Arc<dyn crate::avatar::AvatarProvider>>,
}

/// Callback for audio output events (receives raw PCM bytes).
pub type AudioCallback = Arc<
    dyn Fn(&[u8], &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Callback for transcript events.
pub type TranscriptCallback = Arc<
    dyn Fn(&str, &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Callback for speech detection events.
pub type SpeechCallback = Arc<
    dyn Fn(u64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync,
>;

impl std::fmt::Debug for RealtimeAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealtimeAgent")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("model", &self.model.model_id())
            .field("voice", &self.voice)
            .field("tools_count", &self.tools.len())
            .field("toolsets_count", &self.toolsets.len())
            .field("sub_agents_count", &self.sub_agents.len())
            .finish()
    }
}

/// Builder for RealtimeAgent.
pub struct RealtimeAgentBuilder {
    name: String,
    description: Option<String>,
    model: Option<BoxedRealtimeModel>,
    instruction: Option<String>,
    instruction_provider: Option<Arc<InstructionProvider>>,
    global_instruction: Option<String>,
    global_instruction_provider: Option<Arc<GlobalInstructionProvider>>,
    voice: Option<String>,
    vad_config: Option<VadConfig>,
    modalities: Option<Vec<String>>,
    transcription: bool,
    tools: Vec<Arc<dyn Tool>>,
    toolsets: Vec<Arc<dyn Toolset>>,
    sub_agents: Vec<Arc<dyn Agent>>,
    before_callbacks: Vec<BeforeAgentCallback>,
    after_callbacks: Vec<AfterAgentCallback>,
    before_tool_callbacks: Vec<BeforeToolCallback>,
    after_tool_callbacks: Vec<AfterToolCallback>,
    tool_timeout: std::time::Duration,
    max_concurrent_tools: usize,
    tool_result_screen: Option<Arc<dyn adk_core::ToolResultScreen>>,
    expose_tool_error_messages: bool,
    tool_confirmation_policy: adk_core::ToolConfirmationPolicy,
    #[cfg(feature = "guardrails")]
    output_guardrails: Option<adk_guardrail::GuardrailSet>,
    pricing: Option<RealtimePricing>,
    on_audio: Option<AudioCallback>,
    on_transcript: Option<TranscriptCallback>,
    on_speech_started: Option<SpeechCallback>,
    on_speech_stopped: Option<SpeechCallback>,

    #[cfg(feature = "video-avatar")]
    avatar_config: Option<crate::avatar::AvatarConfig>,

    #[cfg(feature = "video-avatar")]
    avatar_provider: Option<std::sync::Arc<dyn crate::avatar::AvatarProvider>>,
}

impl RealtimeAgentBuilder {
    /// Create a new builder with the given agent name.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: None,
            model: None,
            instruction: None,
            instruction_provider: None,
            global_instruction: None,
            global_instruction_provider: None,
            voice: None,
            vad_config: None,
            modalities: None,
            transcription: false,
            tools: Vec::new(),
            toolsets: Vec::new(),
            sub_agents: Vec::new(),
            before_callbacks: Vec::new(),
            after_callbacks: Vec::new(),
            before_tool_callbacks: Vec::new(),
            after_tool_callbacks: Vec::new(),
            tool_timeout: crate::runner::DEFAULT_REALTIME_TOOL_TIMEOUT,
            max_concurrent_tools: crate::runner::RunnerConfig::default().max_concurrent_tools,
            tool_result_screen: None,
            expose_tool_error_messages: false,
            tool_confirmation_policy: adk_core::ToolConfirmationPolicy::Never,
            #[cfg(feature = "guardrails")]
            output_guardrails: None,
            pricing: None,
            on_audio: None,
            on_transcript: None,
            on_speech_started: None,
            on_speech_stopped: None,
            #[cfg(feature = "video-avatar")]
            avatar_config: None,
            #[cfg(feature = "video-avatar")]
            avatar_provider: None,
        }
    }

    /// Set the agent description.
    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Set the realtime model.
    pub fn model(mut self, model: BoxedRealtimeModel) -> Self {
        self.model = Some(model);
        self
    }

    /// Set a static instruction.
    pub fn instruction(mut self, instruction: impl Into<String>) -> Self {
        self.instruction = Some(instruction.into());
        self
    }

    /// Set a dynamic instruction provider.
    pub fn instruction_provider(mut self, provider: InstructionProvider) -> Self {
        self.instruction_provider = Some(Arc::new(provider));
        self
    }

    /// Set a static global instruction.
    pub fn global_instruction(mut self, instruction: impl Into<String>) -> Self {
        self.global_instruction = Some(instruction.into());
        self
    }

    /// Set a dynamic global instruction provider.
    pub fn global_instruction_provider(mut self, provider: GlobalInstructionProvider) -> Self {
        self.global_instruction_provider = Some(Arc::new(provider));
        self
    }

    /// Set the voice for audio output.
    pub fn voice(mut self, voice: impl Into<String>) -> Self {
        self.voice = Some(voice.into());
        self
    }

    /// Set voice activity detection configuration.
    pub fn vad(mut self, config: VadConfig) -> Self {
        self.vad_config = Some(config);
        self
    }

    /// Enable server-side VAD with default settings.
    pub fn server_vad(mut self) -> Self {
        self.vad_config = Some(VadConfig {
            mode: VadMode::ServerVad,
            threshold: Some(0.5),
            prefix_padding_ms: Some(300),
            silence_duration_ms: Some(500),
            interrupt_response: Some(true),
            eagerness: None,
        });
        self
    }

    /// Set output modalities, such as `["audio"]` or `["text"]`.
    ///
    /// Unset, the provider's default applies: audio, with a transcript, on the OpenAI Realtime
    /// API and on Gemini Live. A provider refuses a combination it does not support — Gemini
    /// Live accepts one response modality per session, and `gemini-3.1-flash-live-preview`
    /// only `audio` — and the run then ends with the provider's reason as its error.
    pub fn modalities(mut self, modalities: Vec<String>) -> Self {
        self.modalities = Some(modalities);
        self
    }

    /// Transcribe the user's speech, as [`RealtimeConfig::with_transcription`] does, so each
    /// spoken turn is saved to the session as a user event. On Gemini Live this also
    /// transcribes the model's speech, so its spoken replies are saved as text.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_realtime::RealtimeAgent;
    /// use adk_realtime::model::BoxedModel;
    ///
    /// fn voice_agent(model: BoxedModel) -> adk_core::Result<RealtimeAgent> {
    ///     RealtimeAgent::builder("voice").model(model).transcription().build()
    /// }
    /// ```
    pub fn transcription(mut self) -> Self {
        self.transcription = true;
        self
    }

    /// Add a tool.
    pub fn tool(mut self, tool: Arc<dyn Tool>) -> Self {
        self.tools.push(tool);
        self
    }

    /// Register a dynamic toolset for per-invocation tool resolution.
    ///
    /// Toolsets are resolved at the start of each `run()` call using the
    /// invocation's `ReadonlyContext`. This enables context-dependent tools
    /// like per-user browser sessions from a pool.
    pub fn toolset(mut self, toolset: Arc<dyn Toolset>) -> Self {
        self.toolsets.push(toolset);
        self
    }

    /// Add a sub-agent for handoffs.
    pub fn sub_agent(mut self, agent: Arc<dyn Agent>) -> Self {
        self.sub_agents.push(agent);
        self
    }

    /// Add a before-agent callback.
    pub fn before_agent_callback(mut self, callback: BeforeAgentCallback) -> Self {
        self.before_callbacks.push(callback);
        self
    }

    /// Add an after-agent callback.
    pub fn after_agent_callback(mut self, callback: AfterAgentCallback) -> Self {
        self.after_callbacks.push(callback);
        self
    }

    /// Sets how long a tool may run before its call is answered with a timeout error.
    /// Defaults to [`DEFAULT_REALTIME_TOOL_TIMEOUT`](crate::runner::DEFAULT_REALTIME_TOOL_TIMEOUT).
    pub fn tool_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.tool_timeout = timeout;
        self
    }

    /// Sets how many tool calls may run at once; the default is 4, as on
    /// [`RunnerConfig`](crate::runner::RunnerConfig). The bound applies to tools that allow
    /// it ([`adk_core::tool_may_overlap`]: read-only, concurrency-safe and in no batch); a call
    /// of any other tool runs alone. Calls wait in the order the model made them, so `1` runs
    /// all of them one after another. Zero is read as one. Audio and transcripts are never
    /// held back by a running tool.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_realtime::RealtimeAgent;
    /// use adk_realtime::model::BoxedModel;
    ///
    /// fn agent(model: BoxedModel) -> adk_core::Result<RealtimeAgent> {
    ///     RealtimeAgent::builder("voice").model(model).max_concurrent_tools(1).build()
    /// }
    /// ```
    pub fn max_concurrent_tools(mut self, max: usize) -> Self {
        self.max_concurrent_tools = max.max(1);
        self
    }

    /// Add a before-tool callback.
    pub fn before_tool_callback(mut self, callback: BeforeToolCallback) -> Self {
        self.before_tool_callbacks.push(callback);
        self
    }

    /// Add an after-tool callback.
    pub fn after_tool_callback(mut self, callback: AfterToolCallback) -> Self {
        self.after_tool_callbacks.push(callback);
        self
    }

    /// Screens every tool result before the model and the session see it.
    ///
    /// The screen runs on the result the agent is about to send, after the after-tool hooks
    /// and callbacks, and before the tool event is yielded or the result is sent to the
    /// provider. A result the screen rewrites is delivered rewritten; a result it withholds, or
    /// that it cannot decide on (`Err`), is replaced by
    /// [`result_blocked_response`](adk_core::result_blocked_response), so the agent fails closed.
    /// `adk-guardrail`'s `ToolGuardrailSet` is a screen, so the same tool-result guardrails
    /// that `LlmAgent` runs apply here.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_guardrail::{PiiRedactor, ResultTextGuardrail, ToolGuardrailSet};
    ///
    /// let agent = RealtimeAgent::builder("voice")
    ///     .model(model)
    ///     .tool(lookup_order)
    ///     .tool_result_screen(Arc::new(
    ///         ToolGuardrailSet::new().with(ResultTextGuardrail::new(PiiRedactor::new())),
    ///     ))
    ///     .build()?;
    /// ```
    pub fn tool_result_screen(mut self, screen: Arc<dyn adk_core::ToolResultScreen>) -> Self {
        self.tool_result_screen = Some(screen);
        self
    }

    /// Sends the full message of a tool or tool-callback error to the model.
    ///
    /// By default a call that fails with an [`AdkError`] is answered with its component,
    /// category, and code only ([`tool_error_response`](adk_core::tool_error_response)), because
    /// the message can quote credentials, internal hosts, or upstream bodies, and the result is
    /// sent to the provider, can be spoken to the user, and is stored in the session. The
    /// message is logged when [`RunConfig::record_payloads`](adk_core::RunConfig) is set.
    /// Timeouts and the agent's own refusals keep their message.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let agent = RealtimeAgent::builder("voice")
    ///     .model(model)
    ///     .tool(lookup_order)
    ///     .expose_tool_error_messages(true)
    ///     .build()?;
    /// ```
    pub fn expose_tool_error_messages(mut self, expose: bool) -> Self {
        self.expose_tool_error_messages = expose;
        self
    }

    /// Sets which tools need a person's approval before they run, as
    /// `LlmAgentBuilder::tool_confirmation_policy` does. A call that needs one is decided by
    /// the run's confirmation handler, approvals, or approval store, and otherwise held in the
    /// session until a later run resumes it with a decision.
    pub fn tool_confirmation_policy(mut self, policy: adk_core::ToolConfirmationPolicy) -> Self {
        self.tool_confirmation_policy = policy;
        self
    }

    /// Requires a person's approval before `tool_name` runs. See
    /// [`tool_confirmation_policy`](Self::tool_confirmation_policy).
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::Tool;
    /// use adk_realtime::RealtimeAgent;
    /// use adk_realtime::model::BoxedModel;
    /// use std::sync::Arc;
    ///
    /// fn agent(model: BoxedModel, refund: Arc<dyn Tool>) -> adk_core::Result<RealtimeAgent> {
    ///     RealtimeAgent::builder("voice")
    ///         .model(model)
    ///         .tool(refund)
    ///         .require_tool_confirmation("refund")
    ///         .build()
    /// }
    /// ```
    pub fn require_tool_confirmation(mut self, tool_name: impl Into<String>) -> Self {
        self.tool_confirmation_policy = self.tool_confirmation_policy.with_tool(tool_name);
        self
    }

    /// Requires a person's approval before every tool call. See
    /// [`tool_confirmation_policy`](Self::tool_confirmation_policy).
    pub fn require_tool_confirmation_for_all(mut self) -> Self {
        self.tool_confirmation_policy = adk_core::ToolConfirmationPolicy::Always;
        self
    }

    /// Screens the model's completed text and transcripts with `guardrails` before the
    /// final event reaches the client or the session, as `LlmAgent` screens final text. A
    /// transform rewrites the text; a block interrupts the response, ends the run with the
    /// guardrail's error, and closes the session.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_guardrail::{GuardrailSet, PiiRedactor};
    ///
    /// let agent = RealtimeAgent::builder("voice")
    ///     .model(model)
    ///     .output_guardrails(GuardrailSet::new().with(PiiRedactor::new()))
    ///     .build()?;
    /// ```
    #[cfg(feature = "guardrails")]
    pub fn output_guardrails(mut self, guardrails: adk_guardrail::GuardrailSet) -> Self {
        self.output_guardrails = Some(guardrails);
        self
    }

    /// Prices each response's reported usage, so the run's spend ledger is charged the
    /// usage's price rather than the run's per-call estimate, and the usage event the agent
    /// yields at each response's end carries a cost.
    pub fn realtime_pricing(mut self, pricing: RealtimePricing) -> Self {
        self.pricing = Some(pricing);
        self
    }

    /// Set callback for audio output events.
    pub fn on_audio(mut self, callback: AudioCallback) -> Self {
        self.on_audio = Some(callback);
        self
    }

    /// Set callback for transcript events.
    pub fn on_transcript(mut self, callback: TranscriptCallback) -> Self {
        self.on_transcript = Some(callback);
        self
    }

    /// Set callback for speech started events.
    pub fn on_speech_started(mut self, callback: SpeechCallback) -> Self {
        self.on_speech_started = Some(callback);
        self
    }

    /// Set callback for speech stopped events.
    pub fn on_speech_stopped(mut self, callback: SpeechCallback) -> Self {
        self.on_speech_stopped = Some(callback);
        self
    }

    /// Set the video avatar configuration for this agent.
    ///
    /// When set, the avatar configuration is included in the session setup
    /// payload sent to the realtime provider. If the provider does not support
    /// video avatars, a warning is logged and the session proceeds audio-only.
    ///
    /// Requires the `video-avatar` feature flag.
    #[cfg(feature = "video-avatar")]
    pub fn avatar(mut self, config: crate::avatar::AvatarConfig) -> Self {
        self.avatar_config = Some(config);
        self
    }

    /// Set the video avatar provider for this agent.
    ///
    /// When both an `AvatarConfig` and an `AvatarProvider` are set, the model's speech goes to
    /// [`AvatarProvider::send_audio`](crate::avatar::AvatarProvider::send_audio) instead of
    /// the event stream, for the provider to lip-sync. A session the provider refuses is
    /// logged, and the agent goes on with audio alone.
    ///
    /// Neither provider in this crate speaks the agent's words. HeyGen has retired the API
    /// `HeyGenProvider` uses, so it opens no session. A D-ID agent answers with its own model
    /// and voice, so `DIDProvider` drops the agent's speech and the user does not hear it.
    /// Implement [`AvatarProvider`](crate::avatar::AvatarProvider) for a service that takes
    /// audio.
    ///
    /// Requires the `video-avatar` feature flag.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use std::sync::Arc;
    ///
    /// // Your implementation of `AvatarProvider`.
    /// let provider = Arc::new(MyAvatarProvider::new());
    /// let agent = RealtimeAgentBuilder::new("assistant")
    ///     .avatar(avatar_config)
    ///     .avatar_provider(provider)
    ///     .build()?;
    /// ```
    #[cfg(feature = "video-avatar")]
    pub fn avatar_provider(
        mut self,
        provider: std::sync::Arc<dyn crate::avatar::AvatarProvider>,
    ) -> Self {
        self.avatar_provider = Some(provider);
        self
    }

    /// Build the RealtimeAgent.
    ///
    /// # Errors
    ///
    /// Returns an error when no model was set, or when two tools added with
    /// [`tool`](Self::tool) share a name (code `agent.duplicate_tool_name`).
    pub fn build(self) -> Result<RealtimeAgent> {
        let model =
            self.model.ok_or_else(|| AdkError::agent("RealtimeModel is required".to_string()))?;
        adk_core::ensure_unique_tool_names(&self.name, &self.tools)?;

        Ok(RealtimeAgent {
            name: self.name,
            description: self.description.unwrap_or_default(),
            model,
            instruction: self.instruction,
            instruction_provider: self.instruction_provider,
            global_instruction: self.global_instruction,
            global_instruction_provider: self.global_instruction_provider,
            voice: self.voice,
            vad_config: self.vad_config,
            modalities: self.modalities,
            transcription: self.transcription,
            tools: self.tools,
            toolsets: self.toolsets,
            sub_agents: self.sub_agents,
            before_callbacks: Arc::new(self.before_callbacks),
            after_callbacks: Arc::new(self.after_callbacks),
            before_tool_callbacks: Arc::new(self.before_tool_callbacks),
            after_tool_callbacks: Arc::new(self.after_tool_callbacks),
            tool_results: ToolResultPolicy {
                timeout: self.tool_timeout,
                screen: self.tool_result_screen,
                expose_error_messages: self.expose_tool_error_messages,
                confirmation: self.tool_confirmation_policy,
                agent_tools: Arc::default(),
            },
            max_concurrent_tools: self.max_concurrent_tools,
            #[cfg(feature = "guardrails")]
            output_guardrails: self.output_guardrails.map(Arc::new),
            pricing: self.pricing,
            on_audio: self.on_audio,
            on_transcript: self.on_transcript,
            on_speech_started: self.on_speech_started,
            on_speech_stopped: self.on_speech_stopped,
            #[cfg(feature = "video-avatar")]
            avatar_config: self.avatar_config,
            #[cfg(feature = "video-avatar")]
            avatar_provider: self.avatar_provider,
        })
    }
}

impl RealtimeAgent {
    /// Create a new builder.
    pub fn builder(name: impl Into<String>) -> RealtimeAgentBuilder {
        RealtimeAgentBuilder::new(name)
    }

    /// Get the static instruction, if set.
    pub fn instruction(&self) -> Option<&String> {
        self.instruction.as_ref()
    }

    /// Get the voice setting, if set.
    pub fn voice(&self) -> Option<&String> {
        self.voice.as_ref()
    }

    /// Get the VAD configuration, if set.
    pub fn vad_config(&self) -> Option<&VadConfig> {
        self.vad_config.as_ref()
    }

    /// Get the list of tools.
    pub fn tools(&self) -> &[Arc<dyn Tool>] {
        &self.tools
    }

    /// Get the avatar configuration, if set.
    ///
    /// Requires the `video-avatar` feature flag.
    #[cfg(feature = "video-avatar")]
    pub fn avatar_config(&self) -> Option<&crate::avatar::AvatarConfig> {
        self.avatar_config.as_ref()
    }

    /// Get the avatar provider, if set.
    ///
    /// Requires the `video-avatar` feature flag.
    #[cfg(feature = "video-avatar")]
    pub fn avatar_provider(&self) -> Option<&std::sync::Arc<dyn crate::avatar::AvatarProvider>> {
        self.avatar_provider.as_ref()
    }

    /// Build the realtime configuration from agent settings.
    async fn build_config(
        &self,
        ctx: &Arc<dyn InvocationContext>,
        resolved_tools: &[Arc<dyn Tool>],
    ) -> Result<RealtimeConfig> {
        let mut config = RealtimeConfig::default();

        // Build instruction from providers or static value
        if let Some(provider) = &self.global_instruction_provider {
            let global_inst = provider(ctx.clone() as Arc<dyn ReadonlyContext>).await?;
            if !global_inst.is_empty() {
                config.instruction = Some(global_inst);
            }
        } else if let Some(ref template) = self.global_instruction {
            let processed = adk_core::inject_session_state(ctx.as_ref(), template).await?;
            config.instruction = Some(processed);
        }

        // Add agent-specific instruction
        if let Some(provider) = &self.instruction_provider {
            let inst = provider(ctx.clone() as Arc<dyn ReadonlyContext>).await?;
            if !inst.is_empty() {
                if let Some(existing) = &mut config.instruction {
                    existing.push_str("\n\n");
                    existing.push_str(&inst);
                } else {
                    config.instruction = Some(inst);
                }
            }
        } else if let Some(ref template) = self.instruction {
            let processed = adk_core::inject_session_state(ctx.as_ref(), template).await?;
            if let Some(existing) = &mut config.instruction {
                existing.push_str("\n\n");
                existing.push_str(&processed);
            } else {
                config.instruction = Some(processed);
            }
        }

        // Voice settings
        config.voice = self.voice.clone();
        config.turn_detection = self.vad_config.clone();
        config.modalities = self.modalities.clone();
        if self.transcription {
            config = config.with_transcription();
        }

        // Convert ADK tools to realtime tool definitions
        let tool_defs: Vec<ToolDefinition> = resolved_tools
            .iter()
            .map(|t| ToolDefinition {
                name: t.name().to_string(),
                description: Some(t.enhanced_description().to_string()),
                parameters: t.parameters_schema(),
                behavior: None,
            })
            .collect();

        if !tool_defs.is_empty() {
            config.tools = Some(tool_defs);
        }

        // Add transfer_to_agent tool if sub-agents exist
        if !self.sub_agents.is_empty() {
            let mut tools = config.tools.unwrap_or_default();
            tools.push(ToolDefinition {
                name: "transfer_to_agent".to_string(),
                description: Some("Transfer execution to another agent.".to_string()),
                parameters: Some(serde_json::json!({
                    "type": "object",
                    "properties": {
                        "agent_name": {
                            "type": "string",
                            "description": "The name of the agent to transfer to."
                        }
                    },
                    "required": ["agent_name"]
                })),
                behavior: None,
            });
            config.tools = Some(tools);
        }

        // Include avatar configuration in session setup if present.
        // Currently no realtime provider supports video avatars natively,
        // so we log a warning and proceed audio-only. The config is still
        // placed in `extra` so future provider implementations can read it.
        #[cfg(feature = "video-avatar")]
        if let Some(ref avatar) = self.avatar_config {
            tracing::warn!(
                agent = %self.name,
                source_url = %avatar.source_url,
                "video avatar configured but the current realtime provider does not support video avatars; proceeding audio-only"
            );
            let avatar_json = serde_json::to_value(avatar).unwrap_or_else(|e| {
                tracing::warn!("failed to serialize avatar config: {e}");
                serde_json::Value::Null
            });
            let extra = config.extra.get_or_insert_with(|| serde_json::json!({}));
            if let Some(obj) = extra.as_object_mut() {
                obj.insert("avatarConfig".to_string(), avatar_json);
            }
        }

        Ok(config)
    }
}

#[async_trait]
impl Agent for RealtimeAgent {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &self.sub_agents
    }

    fn interaction_mode(&self) -> AgentInteractionMode {
        AgentInteractionMode::Realtime
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        let agent_name = self.name.clone();
        let invocation_id = ctx.invocation_id().to_string();
        let model = self.model.clone();
        let _sub_agents = self.sub_agents.clone();

        // Clone callback refs
        let before_callbacks = self.before_callbacks.clone();
        let after_callbacks = self.after_callbacks.clone();
        let before_tool_callbacks = self.before_tool_callbacks.clone();
        let after_tool_callbacks = self.after_tool_callbacks.clone();
        let tool_results = self.tool_results.clone();
        let admission = Admission::new(self.max_concurrent_tools);
        #[cfg(feature = "guardrails")]
        let output_guardrails = self.output_guardrails.clone();
        let pricing = self.pricing;
        let tools = self.tools.clone();
        let toolsets = self.toolsets.clone();

        // Clone realtime callbacks
        let on_audio = self.on_audio.clone();
        let on_transcript = self.on_transcript.clone();
        let on_speech_started = self.on_speech_started.clone();
        let on_speech_stopped = self.on_speech_stopped.clone();

        // Clone avatar provider for the stream closure
        #[cfg(feature = "video-avatar")]
        let avatar_provider = self.avatar_provider.clone();
        #[cfg(feature = "video-avatar")]
        let avatar_config_for_session = self.avatar_config.clone();

        // ===== RESOLVE TOOLSETS =====
        let mut resolved_tools: Vec<Arc<dyn Tool>> = tools.clone();
        let static_tool_names: std::collections::HashSet<String> =
            tools.iter().map(|t| t.name().to_string()).collect();
        let mut toolset_source: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        for toolset in &toolsets {
            let toolset_tools = toolset.tools(ctx.clone() as Arc<dyn ReadonlyContext>).await?;
            for tool in &toolset_tools {
                let name = tool.name().to_string();
                if static_tool_names.contains(&name) {
                    return Err(AdkError::agent(format!(
                        "Duplicate tool name '{}': conflict between static tool and toolset '{}'",
                        name,
                        toolset.name()
                    )));
                }
                if let Some(other_toolset_name) = toolset_source.get(&name) {
                    return Err(AdkError::agent(format!(
                        "Duplicate tool name '{}': conflict between toolset '{}' and toolset '{}'",
                        name,
                        other_toolset_name,
                        toolset.name()
                    )));
                }
                toolset_source.insert(name, toolset.name().to_string());
                resolved_tools.push(tool.clone());
            }
        }

        let tool_results = ToolResultPolicy {
            agent_tools: resolved_tools.iter().map(|tool| tool.name().to_string()).collect(),
            ..tool_results
        };

        // Build config with resolved tools
        let config = self.build_config(&ctx, &resolved_tools).await?;

        // Every response is metered in the run's spend ledger, as a model call is.
        let meter = ResponseMeter::for_run(
            ctx.run_config(),
            ctx.app_name(),
            &agent_name,
            model.model_id(),
            pricing,
        );
        // A model metered by duration, such as GPT-Live, meters its session inside this scope.
        let connect_scope =
            adk_core::ModelCallScope::for_run(ctx.run_config(), ctx.app_name(), &agent_name);

        let s = stream! {
            // ===== BEFORE AGENT CALLBACKS =====
            // Runner plugins reach this agent through the run config, ahead of its own callbacks.
            for hook in &ctx.run_config().invocation_hooks {
                match hook.before_agent(ctx.clone() as Arc<dyn CallbackContext>).await {
                    Ok(Some(content)) => {
                        let mut early_event = Event::new(&invocation_id);
                        early_event.author = agent_name.clone();
                        early_event.llm_response.content = Some(content);
                        yield Ok(early_event);
                        return;
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                }
            }
            for callback in before_callbacks.as_ref() {
                match callback(ctx.clone() as Arc<dyn CallbackContext>).await {
                    Ok(Some(content)) => {
                        let mut early_event = Event::new(&invocation_id);
                        early_event.author = agent_name.clone();
                        early_event.llm_response.content = Some(content);
                        yield Ok(early_event);
                        return;
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                }
            }

            // ===== CONNECT TO REALTIME SESSION =====
            let session = match connect_scope.within(model.connect(config)).await {
                Ok(s) => Arc::new(s),
                Err(e) => {
                    yield Err(AdkError::model(format!("Failed to connect: {}", e)));
                    return;
                }
            };
            // A runner stops reading at the run's first error and drops this stream, so the
            // session is closed then too, not only where the run closes it.
            let mut closer = CloseOnDrop(Some(session.clone()));

            // Yield session started event
            let mut start_event = Event::new(&invocation_id);
            start_event.author = agent_name.clone();
            start_event.llm_response.content = Some(Content {
                role: "system".to_string(),
                parts: vec![Part::Text {
                    text: format!("Realtime session started: {}", session.session_id()),
                }],
            });
            yield Ok(start_event);

            // ===== START AVATAR SESSION (if configured) =====
            #[cfg(feature = "video-avatar")]
            let avatar_session_id: Option<String> = {
                if let (Some(provider), Some(config)) = (&avatar_provider, &avatar_config_for_session) {
                    match provider.start_session(config).await {
                        Ok(session_info) => {
                            tracing::info!(
                                provider = %session_info.provider,
                                session_id = %session_info.session_id,
                                "avatar session started"
                            );
                            // Emit avatar session info as an event for the client
                            let mut avatar_event = Event::new(&invocation_id);
                            avatar_event.author = agent_name.clone();
                            avatar_event.llm_response.content = Some(Content {
                                role: "system".to_string(),
                                parts: vec![Part::Text {
                                    text: serde_json::to_string(&session_info).unwrap_or_default(),
                                }],
                            });
                            yield Ok(avatar_event);
                            Some(session_info.session_id)
                        }
                        Err(e) => {
                            // Graceful degradation: log warning, continue audio-only
                            tracing::warn!(
                                error = %e,
                                "avatar session creation failed, falling back to audio-only"
                            );
                            None
                        }
                    }
                } else {
                    None
                }
            };
            #[cfg(not(feature = "video-avatar"))]
            let _avatar_session_id: Option<String> = None;

            // Spawn keep-alive task for avatar session
            #[cfg(feature = "video-avatar")]
            let _avatar_keep_alive_handle: Option<tokio::task::JoinHandle<()>> = {
                if let (Some(provider), Some(sess_id)) = (&avatar_provider, &avatar_session_id) {
                    Some(crate::avatar::spawn_keep_alive(
                        provider.clone(),
                        sess_id.clone(),
                        std::time::Duration::from_secs(30),
                    ))
                } else {
                    None
                }
            };

            // ===== RESUME HELD CALLS =====
            // A call held in an earlier run resumes once it has a decision, as `LlmAgent`
            // resumes its held calls at the start of a run. The provider session is new,
            // so the result is carried to the model as text rather than as the output of a
            // call this session never issued.
            {
                let held_calls = ctx.session().held_tool_calls(&agent_name, ctx.branch());
                if !held_calls.is_empty() {
                    let gate = adk_core::ToolGate::for_context(ctx.as_ref());
                    for held in held_calls {
                        let Some(function_call_id) = held.request.function_call_id.clone() else {
                            continue;
                        };
                        match adk_core::confirmation_decision_available(&gate, &held.request).await {
                            Ok(true) => {}
                            Ok(false) => continue,
                            Err(error) => {
                                yield Err(error);
                                closer.close().await;
                                return;
                            }
                        }
                        let Some(tool) = resolved_tools.iter().find(|t| t.name() == held.name).cloned() else {
                            continue;
                        };
                        // A resumed call counts against the run's budget as a new one does.
                        if let Some(tracker) = ctx.run_config().budget_tracker.as_ref()
                            && let Err(exceeded) = tracker.begin_tool_calls(1)
                        {
                            yield Err(exceeded.into());
                            closer.close().await;
                            return;
                        }
                        let outcome = match dispatch_tool(
                            &ctx,
                            &tool,
                            &function_call_id,
                            &held.args.to_string(),
                            &DispatchHooks {
                                before_tool_callbacks: before_tool_callbacks.as_ref(),
                                after_tool_callbacks: after_tool_callbacks.as_ref(),
                                policy: &tool_results,
                            },
                            Some(held.request.clone()),
                        )
                        .await
                        {
                            Ok(outcome) => outcome,
                            Err(error) => {
                                yield Err(error);
                                closer.close().await;
                                return;
                            }
                        };
                        if outcome.held.is_some() {
                            // The decision was not live after all: the call stays held.
                            continue;
                        }
                        let mut tool_event = Event::new(&invocation_id);
                        tool_event.author = agent_name.clone();
                        tool_event.actions = outcome.actions.clone();
                        tool_event.llm_response.content = Some(Content {
                            role: "function".to_string(),
                            parts: vec![outcome.part(&held.name, &function_call_id)],
                        });
                        yield Ok(tool_event);
                        let rendered = outcome.result.to_string();
                        let rendered = if rendered.chars().count() > 2_000 {
                            format!("{}…", rendered.chars().take(2_000).collect::<String>())
                        } else {
                            rendered
                        };
                        if let Err(e) = session
                            .send_text(&format!(
                                "The call to {} you made earlier was decided and has now run. Its result: {rendered}",
                                held.name
                            ))
                            .await
                        {
                            yield Err(AdkError::model(format!("Failed to send resumed result: {e}")));
                            closer.close().await;
                            return;
                        }
                    }
                }
            }

            // ===== SEND INITIAL USER CONTENT =====
            // If user provided text input, send it to start the conversation
            let user_content = ctx.user_content();
            let mut asked = false;
            for text in user_content.parts.iter().filter_map(Part::text) {
                if let Err(e) = session.send_text(text).await {
                    closer.close().await;
                    yield Err(AdkError::model(format!("Failed to send text: {}", e)));
                    return;
                }
                asked = true;
            }
            // One request for the whole message: a provider refuses a second while the first
            // response is active, and a model that decides when to answer (GPT-Live) refuses
            // any.
            if asked
                && !model.answers_on_its_own()
                && let Err(e) = session.create_response().await
            {
                closer.close().await;
                yield Err(AdkError::model(format!("Failed to create response: {}", e)));
                return;
            }

            // ===== PROCESS REALTIME EVENTS =====
            let mut audio_buffers = std::collections::HashMap::<String, Vec<u8>>::new();
            let mut pending_text = std::collections::HashMap::<String, String>::new();
            let mut pending_transcript = std::collections::HashMap::<String, String>::new();
            let mut oversized_audio = std::collections::HashSet::<String>::new();
            // The user's input transcripts streamed so far, by item, not yet saved.
            let mut user_transcripts = Vec::<(String, String)>::new();
            // The item a reply streamed without one (Gemini Live) is saved under, so each
            // reply's final event has its own id.
            let mut reply_item: Option<String> = None;
            // Why the provider closed the session, when its close code reports a failure.
            let mut failed_close: Option<crate::session::DisconnectReason> = None;
            // Tool calls run on this set rather than inline, so reading the next provider event
            // never waits for one.
            let hooks = DispatchHooks {
                before_tool_callbacks: before_tool_callbacks.as_ref(),
                after_tool_callbacks: after_tool_callbacks.as_ref(),
                policy: &tool_results,
            };
            let mut running_tools = futures::stream::FuturesUnordered::new();
            // The calls on that set, by ID and name.
            let mut unfinished: Vec<(String, String)> = Vec::new();
            // Calls given up while the run waited for them.
            let mut given_up = std::collections::VecDeque::<FinishedCall>::new();
            let mut follow_up = FollowUp::new(!model.answers_on_its_own());
            // Set once the provider is not read any more; the tools already running still finish.
            let mut ending: Option<RunEnd> = None;
            // An error the provider reported on a session that goes on. A runner drops this
            // stream at its first error, so the running tools are recorded before it.
            let mut reported: Option<AdkError> = None;
            'events: loop {
                // A run that fails starts nothing more, whichever way it reports the failure.
                if reported.is_some()
                    || failed_close.is_some()
                    || matches!(ending, Some(RunEnd::Failed(_) | RunEnd::Session(Some(_))))
                {
                    admission.turn_away_waiting();
                }
                if ending.is_none()
                    && reported.is_none()
                    && follow_up.take_request()
                    && !model.answers_on_its_own()
                    && let Err(e) = session.create_response().await
                    && !transport_lost(&e)
                {
                    closer.close().await;
                    ending = Some(RunEnd::Failed(AdkError::model(format!(
                        "Failed to create response: {e}"
                    ))));
                }

                let next = if let Some(call) = given_up.pop_front() {
                    Next::Tool(Box::new(call))
                } else if ending.is_some() || reported.is_some() {
                    let limit = drain_limit(tool_results.timeout);
                    match tokio::time::timeout(limit, running_tools.next()).await {
                        Ok(Some(finished)) => Next::Tool(Box::new(finished)),
                        Ok(None) => match reported.take() {
                            Some(error) => {
                                yield Err(error);
                                continue;
                            }
                            None => break,
                        },
                        // A tool ends within its timeout. What is left waits for something
                        // without one, such as an approver or a callback.
                        Err(_) => {
                            running_tools.clear();
                            given_up.extend(unfinished.iter().cloned().map(FinishedCall::given_up));
                            continue;
                        }
                    }
                } else if running_tools.is_empty() {
                    Next::Provider(Box::new(session.next_event().await))
                } else {
                    tokio::select! {
                        biased;
                        Some(finished) = running_tools.next() => Next::Tool(Box::new(finished)),
                        event = session.next_event() => Next::Provider(Box::new(event)),
                    }
                };

                let event = match next {
                    Next::Provider(event) => *event,
                    Next::Tool(finished) => {
                        let FinishedCall { call_id, name, outcome } = *finished;
                        follow_up.tool_finished();
                        if let Some(index) = unfinished.iter().position(|(id, _)| *id == call_id) {
                            unfinished.remove(index);
                        }
                        let mut outcome = match outcome {
                            Ok(outcome) => outcome,
                            Err(error) => {
                                // The kill switch or the approval service ended the run.
                                closer.close().await;
                                if !matches!(ending, Some(RunEnd::Failed(_))) {
                                    ending = Some(RunEnd::Failed(error));
                                }
                                continue;
                            }
                        };
                        if let Some(request) = outcome.held.take() {
                            // Surfaced for an approver; the session continues and the model is
                            // told the call was not run.
                            let mut held_event = Event::new(&invocation_id);
                            held_event.author = agent_name.clone();
                            held_event.actions.tool_confirmation = Some(request);
                            yield Ok(held_event);
                        }
                        let part = outcome.part(&name, &call_id);
                        let ToolDispatch { result, actions, .. } = outcome;
                        let stops = actions.escalate || actions.skip_summarization;

                        let mut tool_event = Event::new(&invocation_id);
                        tool_event.author = agent_name.clone();
                        tool_event.actions = actions;
                        tool_event.llm_response.content = Some(Content {
                            role: "function".to_string(),
                            parts: vec![part],
                        });
                        yield Ok(tool_event);

                        if stops {
                            closer.close().await;
                            admission.turn_away_waiting();
                            ending.get_or_insert(RunEnd::Stopped);
                            continue;
                        }
                        // A session that only fell silent takes the result and is read again.
                        if matches!(ending, Some(RunEnd::Session(None))) && session.is_connected() {
                            ending = None;
                        }
                        if ending.is_some() {
                            tracing::debug!(
                                call.id = %call_id,
                                "the session ended before the tool finished; its result is not sent"
                            );
                            continue;
                        }
                        let response = ToolResponse { call_id: call_id.clone(), output: result };
                        follow_up.sending_result(&call_id);
                        let sent = session.send_tool_output(response).await;
                        follow_up.result_sent(&call_id, sent.is_ok());
                        match sent {
                            Ok(()) => {}
                            // The event stream reports how the session ended.
                            Err(e) if transport_lost(&e) => tracing::warn!(
                                error.kind = e.kind(),
                                "a tool result could not be delivered"
                            ),
                            Err(e) => {
                                closer.close().await;
                                ending = Some(RunEnd::Failed(AdkError::model(format!(
                                    "Failed to send tool response: {e}"
                                ))));
                            }
                        }
                        continue;
                    }
                };

                match event {
                    Some(Ok(server_event)) => {
                        follow_up.observe(&server_event);
                        // Every request on this session is the run's own.
                        let refused = refuses_a_second_response(&server_event);
                        // A transcript streamed without an item id (Gemini Live) is never
                        // completed by the provider: it ends where the model's turn starts or
                        // ends, so it is saved ahead of the model's reply to it.
                        if matches!(
                            server_event,
                            ServerEvent::ResponseCreated { .. }
                                | ServerEvent::AudioDelta { .. }
                                | ServerEvent::TextDelta { .. }
                                | ServerEvent::TranscriptDelta { .. }
                                | ServerEvent::FunctionCallDone { .. }
                                | ServerEvent::ResponseDone { .. }
                        ) && let Some(index) =
                            user_transcripts.iter().position(|(item_id, _)| item_id.is_empty())
                        {
                            let (_, text) = user_transcripts.remove(index);
                            if !text.trim().is_empty() {
                                yield Ok(user_turn(&invocation_id, text));
                            }
                        }
                        match server_event {
                            ServerEvent::InputTranscriptDelta { item_id, delta, .. } => {
                                match user_transcripts.iter_mut().find(|(id, _)| *id == item_id) {
                                    Some((_, text)) => text.push_str(&delta),
                                    None => user_transcripts.push((item_id, delta)),
                                }
                            }

                            ServerEvent::InputTranscriptCompleted { item_id, transcript, .. } => {
                                let streamed = user_transcripts
                                    .iter()
                                    .position(|(id, _)| *id == item_id)
                                    .map(|index| user_transcripts.remove(index).1);
                                let text = if transcript.trim().is_empty() {
                                    streamed.unwrap_or_default()
                                } else {
                                    transcript
                                };
                                if !text.trim().is_empty() {
                                    yield Ok(user_turn(&invocation_id, text));
                                }
                            }

                            ServerEvent::AudioDelta { delta, item_id, .. } => {
                                // Route audio through avatar provider if active
                                #[cfg(feature = "video-avatar")]
                                if let (Some(provider), Some(sess_id)) = (&avatar_provider, &avatar_session_id) {
                                    if let Err(e) = provider.send_audio(sess_id, &delta).await {
                                        tracing::warn!(error = %e, "avatar send_audio failed");
                                    }
                                    // Don't yield raw audio to client — avatar provides video+audio
                                    // Still call the on_audio callback for monitoring
                                    if let Some(ref cb) = on_audio {
                                        cb(&delta, &item_id).await;
                                    }
                                    continue;
                                }

                                // No avatar provider — send raw audio to client
                                if let Some(ref cb) = on_audio {
                                    cb(&delta, &item_id).await;
                                }

                                if !oversized_audio.contains(&item_id) {
                                    let buffer = audio_buffers.entry(item_id.clone()).or_default();
                                    if buffer.len().saturating_add(delta.len())
                                        <= MAX_BUFFERED_PLAYBACK_AUDIO_BYTES
                                    {
                                        buffer.extend_from_slice(&delta);
                                    } else {
                                        audio_buffers.remove(&item_id);
                                        oversized_audio.insert(item_id.clone());
                                        tracing::warn!(
                                            item.id = item_id,
                                            limit.bytes = MAX_BUFFERED_PLAYBACK_AUDIO_BYTES,
                                            "realtime playback buffer exceeded its limit; raw audio events continue"
                                        );
                                    }
                                }

                                // Yield audio event (delta is already raw bytes). Partial:
                                // the session stores the whole reply, once.
                                let mut audio_event = Event::new(&invocation_id);
                                audio_event.author = agent_name.clone();
                                audio_event.llm_response.partial = true;
                                audio_event.provider_metadata.insert(
                                    "adk.realtime.audio_stream".to_string(),
                                    "pcm16-24000-mono".to_string(),
                                );
                                audio_event.llm_response.content = Some(Content {
                                    role: "model".to_string(),
                                    parts: vec![Part::InlineData {
                                        mime_type: "audio/pcm".to_string(),
                                        data: delta,
                                        uri: None,
                                        annotations: None,
                                    }],
                                });
                                yield Ok(audio_event);
                            }

                            ServerEvent::AudioDone { item_id, .. } => {
                                let oversized = oversized_audio.remove(&item_id);
                                if !oversized
                                    && let Some(pcm) = audio_buffers.remove(&item_id)
                                    && !pcm.is_empty()
                                {
                                    yield Ok(spoken_reply(&invocation_id, &agent_name, &pcm));
                                }
                            }

                            ServerEvent::TextDelta { delta, item_id, .. } => {
                                let item_id = reply_item_id(item_id, &mut reply_item);
                                pending_text.entry(item_id.clone()).or_default().push_str(&delta);
                                let mut text_event = Event::with_id(
                                    format!("{invocation_id}:realtime-text:{item_id}"),
                                    &invocation_id,
                                );
                                text_event.author = agent_name.clone();
                                text_event.llm_response.partial = true;
                                text_event.llm_response.content = Some(Content {
                                    role: "model".to_string(),
                                    parts: vec![Part::Text { text: delta.clone() }],
                                });
                                yield Ok(text_event);
                            }

                            ServerEvent::ResponseCreated { .. } => {
                                if let Some(meter) = &meter
                                    && let Err(e) = meter.begin_response().await
                                {
                                    closer.close().await;
                                    ending = Some(RunEnd::Failed(AdkError::model(e.to_string())));
                                }
                            }

                            ServerEvent::TextDone { text, item_id, .. } => {
                                let item_id = reply_item_id(item_id, &mut reply_item);
                                pending_text.remove(&item_id);
                                let text = match screen_output(
                                    #[cfg(feature = "guardrails")]
                                    output_guardrails.as_deref(),
                                    text,
                                )
                                .await
                                {
                                    Ok(text) => text,
                                    Err(error) => {
                                        let _ = session.interrupt().await;
                                        closer.close().await;
                                        ending = Some(RunEnd::Failed(error));
                                        continue;
                                    }
                                };
                                let mut text_event = Event::with_id(
                                    format!("{invocation_id}:realtime-text:{item_id}"),
                                    &invocation_id,
                                );
                                text_event.author = agent_name.clone();
                                text_event.llm_response.content = Some(Content {
                                    role: "model".to_string(),
                                    parts: vec![Part::Text { text }],
                                });
                                yield Ok(text_event);
                            }

                            ServerEvent::TranscriptDelta { delta, item_id, .. } => {
                                if let Some(ref cb) = on_transcript {
                                    cb(&delta, &item_id).await;
                                }
                                let item_id = reply_item_id(item_id, &mut reply_item);
                                pending_transcript.entry(item_id.clone()).or_default().push_str(&delta);
                                let mut transcript_event = Event::with_id(
                                    format!("{invocation_id}:realtime-transcript:{item_id}"),
                                    &invocation_id,
                                );
                                transcript_event.author = agent_name.clone();
                                transcript_event.llm_response.partial = true;
                                transcript_event.provider_metadata.insert(
                                    "adk.realtime.transcript".to_string(),
                                    "output".to_string(),
                                );
                                transcript_event.llm_response.content = Some(Content {
                                    role: "model".to_string(),
                                    parts: vec![Part::Text { text: delta }],
                                });
                                yield Ok(transcript_event);
                            }

                            ServerEvent::TranscriptDone { transcript, item_id, .. } => {
                                let item_id = reply_item_id(item_id, &mut reply_item);
                                pending_transcript.remove(&item_id);
                                let transcript = match screen_output(
                                    #[cfg(feature = "guardrails")]
                                    output_guardrails.as_deref(),
                                    transcript,
                                )
                                .await
                                {
                                    Ok(transcript) => transcript,
                                    Err(error) => {
                                        let _ = session.interrupt().await;
                                        closer.close().await;
                                        ending = Some(RunEnd::Failed(error));
                                        continue;
                                    }
                                };
                                let mut transcript_event = Event::with_id(
                                    format!("{invocation_id}:realtime-transcript:{item_id}"),
                                    &invocation_id,
                                );
                                transcript_event.author = agent_name.clone();
                                transcript_event.provider_metadata.insert(
                                    "adk.realtime.transcript".to_string(),
                                    "output".to_string(),
                                );
                                transcript_event.llm_response.content = Some(Content {
                                    role: "model".to_string(),
                                    parts: vec![Part::Text { text: transcript }],
                                });
                                yield Ok(transcript_event);
                            }

                            ServerEvent::SpeechStarted { audio_start_ms, .. } => {
                                if let Some(ref cb) = on_speech_started {
                                    cb(audio_start_ms).await;
                                }
                            }

                            ServerEvent::SpeechStopped { audio_end_ms, .. } => {
                                if let Some(ref cb) = on_speech_stopped {
                                    cb(audio_end_ms).await;
                                }
                            }

                            ServerEvent::FunctionCallDone {
                                call_id,
                                name,
                                arguments,
                                ..
                            } => {
                                // Handle transfer_to_agent
                                if name == "transfer_to_agent" {
                                    let target = crate::runner::parse_tool_arguments(&arguments)
                                        .ok()
                                        .and_then(|args| {
                                            args.get("agent_name")
                                                .and_then(|v| v.as_str())
                                                .map(str::to_string)
                                        })
                                        .filter(|target| !target.is_empty());
                                    if let Some(target) = target {
                                        let mut transfer_event = Event::new(&invocation_id);
                                        transfer_event.author = agent_name.clone();
                                        transfer_event.actions.transfer_to_agent = Some(target);
                                        yield Ok(transfer_event);

                                        closer.close().await;
                                        ending = Some(RunEnd::Stopped);
                                        continue;
                                    }
                                    // A transfer with no readable target is answered, not followed.
                                    let response = ToolResponse {
                                        call_id: call_id.clone(),
                                        output: serde_json::json!({
                                            "error": "transfer_to_agent needs an `agent_name` argument"
                                        }),
                                    };
                                    follow_up.sending_result(&call_id);
                                    let sent = session.send_tool_output(response).await;
                                    follow_up.result_sent(&call_id, sent.is_ok());
                                    match sent {
                                        Ok(()) => {}
                                        Err(e) if transport_lost(&e) => tracing::warn!(
                                            error.kind = e.kind(),
                                            "a tool result could not be delivered"
                                        ),
                                        Err(e) => {
                                            closer.close().await;
                                            ending = Some(RunEnd::Failed(AdkError::model(format!(
                                                "Failed to send tool response: {e}"
                                            ))));
                                        }
                                    }
                                    continue;
                                }

                                // ===== RUN BUDGET: TOOL CALLS =====
                                // A call the run's budget cannot fit is answered as not run, and
                                // the run ends with the budget error, as `LlmAgent` ends it.
                                if let Some(tracker) = ctx.run_config().budget_tracker.as_ref()
                                    && let Err(exceeded) = tracker.begin_tool_calls(1)
                                {
                                    let outcome = ToolDispatch::answer(
                                        serde_json::json!({ "error": format!("not run: {exceeded}") }),
                                        ToolResultStatus::NotRun,
                                        Some(AdkError::from(exceeded.clone())),
                                    );
                                    let mut budget_event = Event::new(&invocation_id);
                                    budget_event.author = agent_name.clone();
                                    budget_event.llm_response.content = Some(Content {
                                        role: "function".to_string(),
                                        parts: vec![outcome.part(&name, &call_id)],
                                    });
                                    yield Ok(budget_event);
                                    closer.close().await;
                                    ending = Some(RunEnd::Failed(exceeded.into()));
                                    continue;
                                }

                                // Execute tool through the governed path.
                                follow_up.tool_started();
                                let tool = resolved_tools.iter().find(|t| t.name() == name);
                                // A call no tool takes is only answered, beside any other.
                                let overlaps =
                                    tool.is_none_or(|tool| adk_core::tool_may_overlap(tool.as_ref()));
                                unfinished.push((call_id.clone(), name.clone()));
                                running_tools.push(run_call(
                                    &ctx,
                                    tool,
                                    admission.enter(&call_id, overlaps),
                                    &hooks,
                                    call_id,
                                    name,
                                    arguments,
                                ));
                            }

                            ServerEvent::ResponseDone { response, .. } => {
                                // A provider that sends no `TextDone`/`TranscriptDone`
                                // (Gemini Live) closes its turn here: its text is final now,
                                // so the final events are yielded, screened, from the deltas.
                                for (kind, finals) in [("text", &mut pending_text), ("transcript", &mut pending_transcript)] {
                                    for (item_id, text) in finals.drain() {
                                        let text = match screen_output(
                                            #[cfg(feature = "guardrails")]
                                            output_guardrails.as_deref(),
                                            text,
                                        )
                                        .await
                                        {
                                            Ok(text) => text,
                                            Err(error) => {
                                                let _ = session.interrupt().await;
                                                closer.close().await;
                                                ending = Some(RunEnd::Failed(error));
                                                continue 'events;
                                            }
                                        };
                                        let mut final_event = Event::with_id(
                                            format!("{invocation_id}:realtime-{kind}:{item_id}"),
                                            &invocation_id,
                                        );
                                        final_event.author = agent_name.clone();
                                        if kind == "transcript" {
                                            final_event.provider_metadata.insert(
                                                "adk.realtime.transcript".to_string(),
                                                "output".to_string(),
                                            );
                                        }
                                        final_event.llm_response.content = Some(Content {
                                            role: "model".to_string(),
                                            parts: vec![Part::Text { text }],
                                        });
                                        yield Ok(final_event);
                                    }
                                }
                                reply_item = None;
                                // Gemini Live sends no `AudioDone` either.
                                oversized_audio.clear();
                                for (_, pcm) in audio_buffers.drain().filter(|(_, pcm)| !pcm.is_empty()) {
                                    yield Ok(spoken_reply(&invocation_id, &agent_name, &pcm));
                                }

                                // The response's usage, metered in the run's spend ledger and
                                // reported on an event so cost per run is visible.
                                let usage = match &meter {
                                    Some(meter) => match meter.end_response(&response).await {
                                        Ok(usage) => usage,
                                        Err(e) => {
                                            closer.close().await;
                                            ending = Some(RunEnd::Failed(AdkError::model(e.to_string())));
                                            continue;
                                        }
                                    },
                                    None => RealtimeUsage::from_response(&response).map(|usage| {
                                        usage.to_usage_metadata(pricing.map(|pricing| pricing.cost_usd(&usage)))
                                    }),
                                };
                                if let Some(usage) = usage {
                                    let mut usage_event = Event::new(&invocation_id);
                                    usage_event.author = agent_name.clone();
                                    usage_event.llm_response.usage_metadata = Some(usage);
                                    usage_event.llm_response.turn_complete = true;
                                    yield Ok(usage_event);
                                }
                            }

                            // Asked for again once the active response is over.
                            ServerEvent::Error { .. } if refused => {
                                tracing::debug!("a response is active; the request is repeated after it");
                            }

                            // Yielded once the running tools are recorded.
                            ServerEvent::Error { error, .. } => {
                                reported = Some(AdkError::model(format!(
                                    "Realtime error: {} - {}",
                                    error.code.unwrap_or_default(),
                                    error.message
                                )));
                            }

                            _ => {
                                // Ignore other events
                            }
                        }
                    }
                    Some(Err(e)) => {
                        ending = Some(RunEnd::Session(Some(AdkError::model(format!(
                            "Session error: {e}"
                        )))));
                    }
                    None => {
                        // A provider that refuses the setup (Gemini Live: 1007 on a response
                        // modality the model does not support) or fails the session closes the
                        // socket with a code that says so; a normal close ends the run quietly.
                        failed_close = session
                            .disconnect_reason()
                            .filter(|reason| reason.code.is_some_and(|code| !matches!(code, 1000 | 1001)));
                        ending = Some(RunEnd::Session(None));
                    }
                }
            }
            match ending {
                Some(RunEnd::Failed(error)) => {
                    yield Err(error);
                    return;
                }
                Some(RunEnd::Stopped) => return,
                Some(RunEnd::Session(Some(error))) => yield Err(error),
                Some(RunEnd::Session(None)) | None => {}
            }
            // The session failed or ended; either way it is closed before the run finishes.
            closer.close().await;

            // What the user said last is kept even when the session ended before the model
            // answered it.
            for (_, text) in user_transcripts.drain(..) {
                if !text.trim().is_empty() {
                    yield Ok(user_turn(&invocation_id, text));
                }
            }

            // 1002, 1003, 1007, 1009 and 1010 report something the client sent that the
            // provider refused, such as a setup the model does not support.
            if let Some(reason) = failed_close {
                let refused = reason.code.is_some_and(|code| matches!(code, 1002 | 1003 | 1007 | 1009 | 1010));
                let (category, guidance) = if refused {
                    (
                        adk_core::ErrorCategory::InvalidInput,
                        "the provider refused the session's setup or a message on it; check the \
                         model name, modalities, voice and tool schemas against what the model supports",
                    )
                } else {
                    (adk_core::ErrorCategory::Unavailable, "the provider ended the session")
                };
                yield Err(AdkError::new(
                    adk_core::ErrorComponent::Model,
                    category,
                    "model.realtime.session_closed",
                    format!("realtime session closed by the provider ({reason}): {guidance}"),
                ));
            }

            // ===== STOP AVATAR SESSION (cleanup) =====
            #[cfg(feature = "video-avatar")]
            {
                // Abort keep-alive task
                if let Some(handle) = _avatar_keep_alive_handle {
                    handle.abort();
                }
                // Stop the avatar session
                if let (Some(provider), Some(sess_id)) = (&avatar_provider, &avatar_session_id)
                    && let Err(e) = provider.stop_session(sess_id).await
                {
                    tracing::warn!(error = %e, "avatar session cleanup failed");
                }
            }

            // ===== AFTER AGENT CALLBACKS =====
            let mut after_handled = false;
            for hook in &ctx.run_config().invocation_hooks {
                match hook.after_agent(ctx.clone() as Arc<dyn CallbackContext>).await {
                    Ok(Some(content)) => {
                        let mut after_event = Event::new(&invocation_id);
                        after_event.author = agent_name.clone();
                        after_event.llm_response.content = Some(content);
                        yield Ok(after_event);
                        after_handled = true;
                        break;
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                }
            }
            for callback in after_callbacks.iter().filter(|_| !after_handled) {
                match callback(ctx.clone() as Arc<dyn CallbackContext>).await {
                    Ok(Some(content)) => {
                        let mut after_event = Event::new(&invocation_id);
                        after_event.author = agent_name.clone();
                        after_event.llm_response.content = Some(content);
                        yield Ok(after_event);
                        break;
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                }
            }
        };

        Ok(Box::pin(s))
    }
}

/// Closes a run's realtime session once: where the run closes it, or when the run's stream is
/// dropped first, as a runner drops it after the run's first error.
struct CloseOnDrop(Option<Arc<crate::session::BoxedSession>>);

impl CloseOnDrop {
    /// Closes the session now, unless it already was.
    async fn close(&mut self) {
        if let Some(session) = self.0.take() {
            let _ = session.close().await;
        }
    }
}

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        if let Some(session) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let _ = session.close().await;
            });
        }
    }
}

/// The item a reply's text is saved under: the provider's item, or for a reply streamed
/// without one (Gemini Live) an id minted on its first delta and kept until its response ends.
fn reply_item_id(item_id: String, reply_item: &mut Option<String>) -> String {
    if !item_id.is_empty() {
        return item_id;
    }
    reply_item.get_or_insert_with(|| format!("reply-{}", uuid::Uuid::new_v4())).clone()
}

/// The user's spoken turn, saved as the runner saves a user message: authored `user`, in the
/// run's invocation, marked as an input transcript.
fn user_turn(invocation_id: &str, text: String) -> Event {
    let mut event = Event::new(invocation_id);
    event.author = "user".to_string();
    event.provider_metadata.insert("adk.realtime.transcript".to_string(), "input".to_string());
    event.llm_response.content = Some(Content::new("user").with_text(text));
    event
}

/// The event that stores a whole spoken reply, as a playable WAV.
fn spoken_reply(invocation_id: &str, agent_name: &str, pcm: &[u8]) -> Event {
    let mut event = Event::new(invocation_id);
    event.author = agent_name.to_string();
    event
        .provider_metadata
        .insert("adk.realtime.audio_playback".to_string(), "wav-24000-mono".to_string());
    event.llm_response.content = Some(Content {
        role: "model".to_string(),
        parts: vec![Part::InlineData {
            mime_type: "audio/wav".to_string(),
            data: pcm16_mono_wav(pcm, 24_000),
            uri: None,
            annotations: None,
        }],
    });
    event
}

fn pcm16_mono_wav(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = u32::try_from(pcm.len()).unwrap_or(u32::MAX);
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36_u32.saturating_add(data_len)).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&sample_rate.saturating_mul(2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

/// Which calls the agent asks a person about, and how it bounds, redacts, and screens tool
/// results.
#[derive(Clone)]
struct ToolResultPolicy {
    /// How long one tool call may run.
    timeout: std::time::Duration,
    /// Screens every result before the model and the session see it.
    screen: Option<Arc<dyn adk_core::ToolResultScreen>>,
    /// Whether tool and callback error messages reach the model.
    expose_error_messages: bool,
    /// The tools that need a person's approval before they run.
    confirmation: adk_core::ToolConfirmationPolicy,
    /// The names of the tools the run resolved, which bound what a tool may start for the agent.
    agent_tools: Arc<[String]>,
}

/// Screens the model's completed `text` with the output guardrails, as `LlmAgent` screens
/// final text: a transform rewrites it, a block fails the run with the guardrail's error.
#[cfg(feature = "guardrails")]
async fn screen_output(
    guardrails: Option<&adk_guardrail::GuardrailSet>,
    text: String,
) -> Result<String> {
    use adk_guardrail::{GuardrailExecutor, GuardrailPhase};

    let Some(guardrails) = guardrails else {
        return Ok(text);
    };
    if guardrails.is_empty() || text.trim().is_empty() {
        return Ok(text);
    }
    let content = Content::new("model").with_text(&text);
    let screening = GuardrailExecutor::enforce(guardrails, &content, GuardrailPhase::Output, false)
        .await
        .map_err(AdkError::from)?;
    Ok(screening.content.parts.iter().filter_map(|part| part.text()).collect())
}

#[cfg(not(feature = "guardrails"))]
async fn screen_output(text: String) -> Result<String> {
    Ok(text)
}

/// What the run handles next.
enum Next {
    /// The provider's next event; `None` once the session ended.
    Provider(Box<Option<crate::error::Result<ServerEvent>>>),
    /// A tool call that finished.
    Tool(Box<FinishedCall>),
}

/// Why the run stopped reading the provider.
enum RunEnd {
    /// The session ended, or failed with an error; the run finishes after it.
    Session(Option<AdkError>),
    /// A transfer or an escalation ended the run.
    Stopped,
    /// The run failed.
    Failed(AdkError),
}

/// A dispatched call and what it produced.
struct FinishedCall {
    call_id: String,
    name: String,
    outcome: Result<ToolDispatch>,
}

impl FinishedCall {
    /// A call the run no longer waits for, which may have taken effect.
    fn given_up((call_id, name): (String, String)) -> Self {
        let message = format!("the run ended before the call to '{name}' finished");
        let outcome = ToolDispatch::answer(
            adk_core::interrupted_call_response(&message),
            ToolResultStatus::OutcomeUnknown,
            None,
        );
        Self { call_id, name, outcome: Ok(outcome) }
    }
}

/// Runs one call beside the event loop, once its `place` in line lets it. A call to a name no
/// tool has is answered as not found, and one the run ended before is answered as not run.
async fn run_call(
    ctx: &Arc<dyn InvocationContext>,
    tool: Option<&Arc<dyn Tool>>,
    place: Place,
    hooks: &DispatchHooks<'_>,
    call_id: String,
    name: String,
    arguments: String,
) -> FinishedCall {
    let outcome = match tool {
        Some(tool) if place.admitted().await => {
            dispatch_tool(ctx, tool, &call_id, &arguments, hooks, None).await
        }
        Some(_) => Ok(ToolDispatch::answer(
            serde_json::json!({
                "error": format!("Tool '{name}' was not run: the run ended before its turn")
            }),
            ToolResultStatus::NotRun,
            None,
        )),
        None => Ok(ToolDispatch::answer(
            serde_json::json!({ "error": format!("Tool {name} not found") }),
            ToolResultStatus::NotRun,
            None,
        )),
    };
    FinishedCall { call_id, name, outcome }
}

/// The callbacks and result policy one dispatch runs under.
#[derive(Clone, Copy)]
struct DispatchHooks<'a> {
    before_tool_callbacks: &'a [BeforeToolCallback],
    after_tool_callbacks: &'a [AfterToolCallback],
    policy: &'a ToolResultPolicy,
}

/// What one realtime tool call produced.
struct ToolDispatch {
    /// The result sent back to the provider.
    result: serde_json::Value,
    /// The actions the tool set, carried on the tool event.
    actions: EventActions,
    /// The request for a call held for a confirmation decision.
    held: Option<adk_core::ToolConfirmationRequest>,
    /// The status of an answer the agent wrote in place of the tool's result.
    status: Option<ToolResultStatus>,
    /// The error behind `status`, when there is one.
    cause: Option<AdkError>,
}

impl ToolDispatch {
    /// An answer the agent writes, before anything ran.
    fn answer(
        result: serde_json::Value,
        status: ToolResultStatus,
        cause: Option<AdkError>,
    ) -> Self {
        Self { result, actions: EventActions::default(), held: None, status: Some(status), cause }
    }

    /// The function response the session records for call `call_id` to `name`.
    fn part(&self, name: &str, call_id: &str) -> Part {
        let mut part = Part::FunctionResponse {
            function_response: adk_core::FunctionResponseData::new(name, self.result.clone()),
            id: Some(call_id.to_string()),
            annotations: None,
        };
        if let Some(status) = self.status {
            part.set_tool_result_status(status, self.cause.as_ref());
        }
        part
    }
}

/// Runs one realtime tool call: its arguments are parsed strictly, the run's invocation
/// hooks and the agent's before-tool callbacks run, the governed path
/// ([`adk_core::authorize_tool_call`]) authorizes the call, the tool runs under the policy's
/// timeout, the after-tool hooks and callbacks run, and the policy's screen sees the result.
///
/// The callback contract matches the standard agent loop: a before-callback returning
/// `Ok(Some(content))` substitutes a result and the tool does **not** run, `Ok(None)`
/// allows it, and an error refuses it and skips the after callbacks. Malformed arguments
/// are answered with an error instead of running the tool with `{}`. A tool or callback error
/// reaches the model as its component, category, and code unless the policy exposes messages,
/// and an after-tool failure withholds the result.
///
/// # Errors
///
/// Returns an error, which ends the session, when the kill switch is frozen or the
/// confirmation handler or approval store fails.
async fn dispatch_tool(
    ctx: &Arc<dyn InvocationContext>,
    tool: &Arc<dyn Tool>,
    call_id: &str,
    arguments: &str,
    hooks: &DispatchHooks<'_>,
    resumes: Option<adk_core::ToolConfirmationRequest>,
) -> Result<ToolDispatch> {
    let DispatchHooks { before_tool_callbacks, after_tool_callbacks, policy } = *hooks;
    let name = tool.name().to_string();
    let args = match crate::runner::parse_tool_arguments(arguments) {
        Ok(args) => args,
        Err(reason) => {
            return Ok(ToolDispatch::answer(
                serde_json::json!({ "error": format!("Tool '{name}' was not run: {reason}") }),
                ToolResultStatus::NotRun,
                None,
            ));
        }
    };
    let screened_args = policy.screen.as_ref().map(|_| args.clone());
    let tool_ctx: Arc<dyn ToolContext> =
        Arc::new(RealtimeToolContext::new(ctx.clone(), call_id.to_string(), policy));
    let cb_ctx: Arc<dyn CallbackContext> =
        Arc::new(ToolCallbackContext::new(ctx.clone(), name.clone(), args.clone()));
    let hooks = &ctx.run_config().invocation_hooks;
    let record_payloads = ctx.run_config().record_payloads;
    // A message can quote credentials or internal hosts, so it is shown to the model only when
    // the agent exposes error messages, and logged only when payloads are recorded.
    let failure = |error: &AdkError| {
        if policy.expose_error_messages { error.to_string() } else { error.redacted() }
    };
    let log_failure = |error: &AdkError, stage: &str| {
        if record_payloads {
            tracing::warn!(
                tool.name = %name,
                error = %error.diagnostics(),
                error.message = %error.message,
                stage,
                "realtime tool call failed"
            );
        } else {
            tracing::warn!(
                tool.name = %name,
                error = %error.diagnostics(),
                stage,
                "realtime tool call failed"
            );
        }
    };
    let not_run = |error: &AdkError| {
        serde_json::json!({
            "error": format!(
                "tool '{name}' was not run: a before-tool callback failed with {}",
                failure(error)
            )
        })
    };

    let mut short_circuit: Option<serde_json::Value> = None;
    let mut run_after_tool_callbacks = true;
    let mut status = None;
    let mut cause = None;
    for hook in hooks {
        let called = hook.before_tool(cb_ctx.clone());
        match adk_core::guard_callback("before-tool callback", called).await {
            Ok(Some(content)) => {
                short_circuit = Some(content_to_tool_result(&content));
                break;
            }
            Ok(None) => continue,
            Err(e) => {
                log_failure(&e, "before_tool");
                short_circuit = Some(not_run(&e));
                run_after_tool_callbacks = false;
                status = Some(ToolResultStatus::NotRun);
                cause = Some(e);
                break;
            }
        }
    }
    if short_circuit.is_none() {
        for callback in before_tool_callbacks {
            let called = callback(cb_ctx.clone());
            match adk_core::guard_callback("before-tool callback", called).await {
                Ok(Some(content)) => {
                    short_circuit = Some(content_to_tool_result(&content));
                    break;
                }
                Ok(None) => continue,
                Err(e) => {
                    log_failure(&e, "before_tool");
                    short_circuit = Some(not_run(&e));
                    run_after_tool_callbacks = false;
                    status = Some(ToolResultStatus::NotRun);
                    cause = Some(e);
                    break;
                }
            }
        }
    }

    let mut held = None;
    let mut confirmation = None;
    let mut executed = false;
    // Set when a non-idempotent call timed out or panicked, so its effect is unknown.
    let mut outcome_unknown = false;
    let mut result = match short_circuit {
        Some(result) => result,
        None => {
            let gate = adk_core::ToolGate::for_context(ctx.as_ref());
            let requires_confirmation = ctx.requires_tool_confirmation(&name)
                || policy.confirmation.requires_confirmation(&name)
                || tool.requires_confirmation(&args);
            // A resumed call keeps the approval window fixed when it was held, which its held
            // response records.
            let held_window = resumes.as_ref().and_then(|_| {
                adk_core::held_call_window(
                    &ctx.session()
                        .conversation_history_scoped(Some(ctx.agent_name()), ctx.branch()),
                    call_id,
                )
            });
            let mut call = adk_core::GovernedCall::for_tool(tool.as_ref(), call_id, args)
                .requiring_confirmation(requires_confirmation);
            // A resumed call runs under a later invocation, so it is ledgered under its held
            // call's identity, as `LlmAgent` ledgers it.
            let ledger_key = match &resumes {
                Some(held) => adk_core::held_call_ledger_key(
                    ctx.app_name(),
                    ctx.user_id(),
                    ctx.session_id(),
                    call_id,
                    &held.fingerprint(),
                ),
                None => tool_ctx.idempotency_key(),
            };
            if let Some(held) = resumes {
                call = call.resuming(held);
            }
            let facts =
                adk_core::CallFacts::of(tool.as_ref(), &call.args).with_held_window(held_window);
            let (authorization, pending) = crate::runner::held_answer(
                adk_core::authorize_tool_call_outcome(&gate, call, facts).await?,
            );
            match authorization {
                adk_core::ToolAuthorization::Execute { args, confirmation: decision } => {
                    confirmation = decision;
                    let effect = tool.effect();
                    let lane = crate::dispatch::take_lane(
                        tool.as_ref(),
                        ctx.resource_lanes(),
                        ctx.run_config(),
                        ctx.app_name(),
                    )
                    .await?;
                    // A non-idempotent call executes at most once per idempotency key: a
                    // record that exists answers it, and a ledger that cannot be read or
                    // written fails it closed.
                    match adk_core::begin_ledgered_call(
                        ctx.run_config(),
                        ctx.as_ref(),
                        effect,
                        ledger_key,
                        &name,
                        &args,
                    )
                    .await?
                    {
                        Err(recorded) => {
                            run_after_tool_callbacks = false;
                            status = Some(recorded.status);
                            cause = recorded.cause;
                            recorded.response
                        }
                        Ok(ledgered) => {
                            // The kill switch again, after the ledger write, which can take
                            // long enough for a freeze to arrive. The begun record is completed
                            // as not run, and the freeze ends the session as it does at
                            // authorization.
                            if let Err(refusal) = ctx.run_config().check_governance() {
                                let text = adk_core::not_run_text(&refusal);
                                if let Some(ledgered) = ledgered {
                                    ledgered.complete(&name, None, &text).await;
                                }
                                return Err(refusal);
                            }
                            executed = true;
                            let timeout = policy.timeout;
                            let execution = adk_core::ModelCallScope::within_tool(
                                tool_ctx.as_ref(),
                                tool.execute(tool_ctx.clone(), args.clone()),
                            );
                            let ran =
                                crate::dispatch::execute(&name, timeout, lane.as_ref(), execution);
                            match ran.await {
                                Ok(Ok(value)) => {
                                    if let Some(ledgered) = ledgered {
                                        ledgered.complete(&name, Some(&value), "").await;
                                    }
                                    value
                                }
                                Ok(Err(e)) => {
                                    log_failure(&e, "execute");
                                    let response = adk_core::tool_error_response(
                                        &name,
                                        &e,
                                        policy.expose_error_messages,
                                    );
                                    if let Some(ledgered) = ledgered {
                                        ledgered.complete(&name, None, &response.to_string()).await;
                                    }
                                    status = Some(ToolResultStatus::of_tool_error(&e));
                                    cause = Some(e);
                                    response
                                }
                                Err(unanswered) => {
                                    let message = unanswered.message.clone();
                                    // The call ended mid-flight, as in `LlmAgent`; its begun
                                    // record stays open, so a replay reports it as
                                    // unknown instead of running it again.
                                    outcome_unknown = effect == adk_core::ToolEffect::NonIdempotent;
                                    status = Some(if outcome_unknown {
                                        ToolResultStatus::OutcomeUnknown
                                    } else {
                                        ToolResultStatus::Failed
                                    });
                                    cause = Some(unanswered);
                                    if outcome_unknown {
                                        adk_core::record_outcome_unknown(
                                            ctx.run_config(),
                                            ctx.as_ref(),
                                            &name,
                                            &args,
                                            "interrupted",
                                        )
                                        .await?;
                                        adk_core::interrupted_call_response(&message)
                                    } else {
                                        if let Some(ledgered) = ledgered {
                                            ledgered.complete(&name, None, &message).await;
                                        }
                                        serde_json::json!({ "error": message })
                                    }
                                }
                            }
                        }
                    }
                }
                adk_core::ToolAuthorization::Refuse { reason, confirmation: decision } => {
                    confirmation = decision;
                    run_after_tool_callbacks = false;
                    status = Some(ToolResultStatus::Refused);
                    serde_json::json!({ "error": reason })
                }
                // Answered as pending, not as an error, so the hold outlives this answer
                // (`held_tool_calls`) and a later run reads the window it was held under.
                adk_core::ToolAuthorization::Pending { request, reason } => {
                    held = Some(request);
                    run_after_tool_callbacks = false;
                    status = Some(ToolResultStatus::Held);
                    pending.unwrap_or_else(|| adk_core::confirmation_pending_response(reason))
                }
            }
        }
    };

    // An agent tool whose delegate held a call of its own holds this call with it: the
    // run surfaces the delegate's request, and this call resumes once that request has a
    // decision (spec 3.1 §10 F4), as `LlmAgent` does.
    if executed && held.is_none() {
        let mut actions = tool_ctx.actions();
        if let Some(mut request) = actions.tool_confirmation.take() {
            if outcome_unknown {
                // A call that may have taken effect is not held to run again on a decision,
                // and no decision on its request may authorize an identical call.
                tool_ctx.set_actions(actions);
                adk_core::withdraw_held_call(
                    &adk_core::ToolGate::for_context(ctx.as_ref()),
                    &request,
                )
                .await?;
            } else {
                actions.skip_summarization = false;
                actions.escalate = false;
                tool_ctx.set_actions(actions);
                // The request describes the delegate's call; its ID is this call's, so the
                // hold resumes as the agent-tool call (`held_tool_calls`).
                request.function_call_id = Some(call_id.to_string());
                held = Some(request);
                run_after_tool_callbacks = false;
                status = Some(ToolResultStatus::Held);
                cause = None;
                if !adk_core::is_confirmation_pending(&result) {
                    result = adk_core::confirmation_pending_response(format!(
                        "Tool '{name}' is waiting for a confirmation"
                    ));
                }
            }
        }
    }

    if run_after_tool_callbacks {
        let mut failed: Option<AdkError> = None;
        let mut replaced = false;
        for hook in hooks {
            let called = hook.after_tool(cb_ctx.clone());
            match adk_core::guard_callback("after-tool callback", called).await {
                Ok(Some(modified)) => {
                    result = content_to_tool_result(&modified);
                    replaced = true;
                    break;
                }
                Ok(None) => continue,
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        if failed.is_none() && !replaced {
            for callback in after_tool_callbacks {
                let called = callback(cb_ctx.clone());
                match adk_core::guard_callback("after-tool callback", called).await {
                    Ok(Some(modified)) => {
                        result = content_to_tool_result(&modified);
                        replaced = true;
                        break;
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
        }
        // An after-tool stage is where results are redacted, so the result it did not finish
        // with is withheld; the model is told the tool ran so it does not repeat the effect.
        // A replacement is the answer the model reads; only an unknown outcome outlives it.
        if replaced && !outcome_unknown {
            status = None;
            cause = None;
        }
        if let Some(error) = failed {
            log_failure(&error, "after_tool");
            result = if executed {
                adk_core::result_withheld_response(&name, &error, policy.expose_error_messages)
            } else {
                serde_json::json!({
                    "error": format!(
                        "tool '{name}' was not run, and its after-tool pipeline failed with {}",
                        failure(&error)
                    )
                })
            };
            if !outcome_unknown {
                status = Some(if executed {
                    ToolResultStatus::Withheld
                } else {
                    ToolResultStatus::NotRun
                });
                cause = Some(error);
            }
        }
    }

    if held.is_none()
        && let (Some(screen), Some(args)) = (policy.screen.as_ref(), screened_args.as_ref())
    {
        let withheld;
        (result, withheld) =
            crate::runner::screen_result(screen.as_ref(), &name, args, result).await;
        if withheld {
            let screened = ToolResultStatus::when_withheld(status, executed);
            if status != Some(screened) {
                status = Some(screened);
                cause = None;
            }
        }
    }

    let mut actions = tool_ctx.actions();
    if actions.tool_confirmation_decision.is_none() {
        actions.tool_confirmation_decision = confirmation;
    }
    Ok(ToolDispatch { result, actions, held, status, cause })
}

/// Turns a callback's substitute `Content` into the result sent back to the provider.
///
/// A callback returns `Content` because that is what the standard agent loop puts on the
/// event stream. The realtime transport wants a JSON tool result, so a function response is
/// unwrapped to its payload and anything else is carried as its text.
fn content_to_tool_result(content: &Content) -> serde_json::Value {
    for part in &content.parts {
        if let Part::FunctionResponse { function_response, .. } = part {
            return function_response.response.clone();
        }
    }

    let text: String = content.parts.iter().filter_map(|part| part.text()).collect();
    serde_json::json!({ "result": text })
}

struct RealtimeToolContext {
    parent_ctx: Arc<dyn InvocationContext>,
    function_call_id: String,
    actions: Mutex<EventActions>,
    agent_tools: Arc<[String]>,
}

impl RealtimeToolContext {
    fn new(
        parent_ctx: Arc<dyn InvocationContext>,
        function_call_id: String,
        policy: &ToolResultPolicy,
    ) -> Self {
        Self {
            parent_ctx,
            function_call_id,
            actions: Mutex::new(EventActions::default()),
            agent_tools: policy.agent_tools.clone(),
        }
    }
}

#[async_trait]
impl ReadonlyContext for RealtimeToolContext {
    fn invocation_id(&self) -> &str {
        self.parent_ctx.invocation_id()
    }

    fn agent_name(&self) -> &str {
        self.parent_ctx.agent_name()
    }

    fn user_id(&self) -> &str {
        self.parent_ctx.user_id()
    }

    fn app_name(&self) -> &str {
        self.parent_ctx.app_name()
    }

    fn session_id(&self) -> &str {
        self.parent_ctx.session_id()
    }

    fn branch(&self) -> &str {
        self.parent_ctx.branch()
    }

    fn user_content(&self) -> &Content {
        self.parent_ctx.user_content()
    }

    fn acting_context(&self) -> adk_core::ActingContext {
        self.parent_ctx.acting_context()
    }

    fn is_authenticated(&self) -> bool {
        self.parent_ctx.is_authenticated()
    }

    fn acting_agent_name(&self) -> &str {
        self.parent_ctx.acting_agent_name()
    }

    fn state(&self) -> Option<&dyn adk_core::State> {
        self.parent_ctx.state()
    }
}

#[async_trait]
impl CallbackContext for RealtimeToolContext {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        self.parent_ctx.artifacts()
    }

    /// Shared state from the parent context, so realtime tools coordinate with the rest of
    /// the run rather than seeing `None`.
    fn shared_state(&self) -> Option<Arc<adk_core::SharedState>> {
        self.parent_ctx.shared_state()
    }

    fn tool_outcome(&self) -> Option<adk_core::ToolOutcome> {
        self.parent_ctx.tool_outcome()
    }

    fn tool_name(&self) -> Option<&str> {
        self.parent_ctx.tool_name()
    }

    fn tool_input(&self) -> Option<&serde_json::Value> {
        self.parent_ctx.tool_input()
    }
}

#[async_trait]
impl ToolContext for RealtimeToolContext {
    fn function_call_id(&self) -> &str {
        &self.function_call_id
    }

    fn agent_tool_names(&self) -> Option<Vec<String>> {
        Some(self.agent_tools.to_vec())
    }

    fn actions(&self) -> EventActions {
        self.actions.lock().unwrap().clone()
    }

    fn set_actions(&self, actions: EventActions) {
        *self.actions.lock().unwrap() = actions;
    }

    async fn search_memory(&self, query: &str) -> Result<Vec<MemoryEntry>> {
        if let Some(memory) = self.parent_ctx.memory() {
            memory.search(query).await
        } else {
            Ok(vec![])
        }
    }

    /// The caller's scopes, from the parent context.
    ///
    /// Without this the trait default returned an empty list, so a scope-checking tool saw an
    /// unauthenticated caller in realtime and behaved differently than in the standard loop.
    fn user_scopes(&self) -> Vec<String> {
        self.parent_ctx.user_scopes()
    }

    /// Secrets resolved through the parent context.
    ///
    /// The trait default returns `None`, which a tool cannot distinguish from a secret that is
    /// genuinely absent.
    async fn get_secret(&self, name: &str) -> Result<Option<String>> {
        self.parent_ctx.get_secret(name).await
    }

    async fn get_secret_for_purpose(&self, name: &str, purpose: &str) -> Result<Option<String>> {
        let request = adk_core::SecretRequest::new(name)
            .with_identity(
                self.parent_ctx.app_name(),
                self.parent_ctx.user_id(),
                self.parent_ctx.session_id(),
            )
            .with_invocation_id(self.parent_ctx.invocation_id())
            .with_purpose(purpose);
        self.parent_ctx.get_secret_for(&request).await
    }

    /// The run's configuration, so a tool reads its egress policy and budget as it does in
    /// the standard loop.
    fn run_config(&self) -> Option<&RunConfig> {
        Some(self.parent_ctx.run_config())
    }

    fn memory(&self) -> Option<Arc<dyn adk_core::Memory>> {
        self.parent_ctx.memory()
    }

    fn session(&self) -> Option<&dyn adk_core::Session> {
        Some(self.parent_ctx.session())
    }

    fn resource_lanes(&self) -> Arc<dyn adk_core::ResourceLanes> {
        self.parent_ctx.resource_lanes()
    }

    fn is_cancelled(&self) -> bool {
        self.parent_ctx.is_cancelled()
    }

    fn request_metadata(&self) -> std::collections::HashMap<String, serde_json::Value> {
        self.parent_ctx.request_metadata()
    }

    fn delegation_depth(&self) -> u32 {
        self.parent_ctx.delegation_depth()
    }

    fn max_delegation_depth(&self) -> Option<u32> {
        self.parent_ctx.max_delegation_depth()
    }

    fn orchestration_root_invocation_id(&self) -> &str {
        self.parent_ctx.orchestration_root_invocation_id()
    }

    fn orchestration_edge_id(&self) -> Option<&str> {
        self.parent_ctx.orchestration_edge_id()
    }
}

#[cfg(test)]
mod tool_safety_tests {
    //! A before-tool callback must be able to stop a tool, and a realtime tool must see the
    //! same capabilities it sees in the standard loop.
    //!
    //! The dispatch loop built `(error_result, EventActions::default())` as a discarded
    //! expression statement and then fell through to `tool.execute`, so a denying callback
    //! reported a decision that had no effect. After-callback results were dropped with
    //! `let _ =`. `RealtimeToolContext` implemented only the required methods, inheriting
    //! `user_scopes() -> vec![]`, `get_secret() -> None`, and `shared_state() -> None`, so a
    //! scope- or secret-checking tool behaved differently in realtime than under a Runner.

    use super::*;
    use adk_core::{RunConfig, SharedState, State};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn completed_pcm_audio_is_wrapped_as_a_playable_wav() {
        let pcm = [0_u8, 1, 2, 3];
        let wav = pcm16_mono_wav(&pcm, 24_000);

        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 24_000);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), pcm.len() as u32);
        assert_eq!(&wav[44..], pcm);
    }

    /// Counts how many times it is executed.
    struct CountingTool {
        executions: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for CountingTool {
        fn name(&self) -> &str {
            "counting"
        }
        fn description(&self) -> &str {
            "counts executions"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn ToolContext>,
            _args: serde_json::Value,
        ) -> Result<serde_json::Value> {
            self.executions.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::json!({ "ran": true }))
        }
    }

    /// Runs the tool through the callback gate with the supplied callbacks.
    async fn dispatch(
        before: Vec<BeforeToolCallback>,
        after: Vec<AfterToolCallback>,
        executions: Arc<AtomicUsize>,
    ) -> serde_json::Value {
        let tool: Arc<dyn Tool> = Arc::new(CountingTool { executions });
        dispatch_with(RunConfig::default(), &tool, "{}", before, after).await.unwrap().result
    }

    /// Runs `tool` through the governed realtime dispatch under `config`.
    async fn dispatch_with(
        config: RunConfig,
        tool: &Arc<dyn Tool>,
        arguments: &str,
        before: Vec<BeforeToolCallback>,
        after: Vec<AfterToolCallback>,
    ) -> Result<ToolDispatch> {
        let policy = ToolResultPolicy {
            timeout: std::time::Duration::from_millis(50),
            screen: None,
            expose_error_messages: false,
            confirmation: adk_core::ToolConfirmationPolicy::Never,
            agent_tools: Arc::default(),
        };
        dispatch_with_policy(config, tool, arguments, before, after, &policy).await
    }

    /// Runs `tool` through the governed realtime dispatch under `config` and `policy`.
    async fn dispatch_with_policy(
        config: RunConfig,
        tool: &Arc<dyn Tool>,
        arguments: &str,
        before: Vec<BeforeToolCallback>,
        after: Vec<AfterToolCallback>,
        policy: &ToolResultPolicy,
    ) -> Result<ToolDispatch> {
        let ctx = Arc::new(CapableParent {
            content: Content::new("user"),
            config,
            session: TestSession::default(),
            shared: Arc::new(SharedState::new()),
        }) as Arc<dyn InvocationContext>;
        let hooks =
            DispatchHooks { before_tool_callbacks: &before, after_tool_callbacks: &after, policy };
        dispatch_tool(&ctx, tool, "call-1", arguments, &hooks, None).await
    }

    fn counting(executions: &Arc<AtomicUsize>) -> Arc<dyn Tool> {
        Arc::new(CountingTool { executions: Arc::clone(executions) })
    }

    /// A tool whose delegate held a call: it surfaces the delegate's request through the
    /// context's actions, as `AgentTool` does when its agent holds a call.
    struct DelegatingTool;

    #[async_trait]
    impl Tool for DelegatingTool {
        fn name(&self) -> &str {
            "reviewer"
        }
        fn description(&self) -> &str {
            "delegates"
        }
        async fn execute(
            &self,
            ctx: Arc<dyn ToolContext>,
            _args: serde_json::Value,
        ) -> Result<serde_json::Value> {
            let request =
                adk_core::ToolConfirmationRequest::new("write_file", serde_json::json!({ "p": 1 }))
                    .with_function_call_id("inner-1");
            ctx.set_actions(EventActions {
                tool_confirmation: Some(request),
                ..Default::default()
            });
            Ok(adk_core::confirmation_pending_response("the reviewer is waiting"))
        }
    }

    /// ROADMAP "realtime runners ignore an `AgentTool` delegate's hold": on `main` the
    /// agent-tool call was treated as finished and the delegate's request was dropped.
    #[tokio::test]
    async fn a_delegates_hold_holds_the_agent_tool_call() {
        let tool: Arc<dyn Tool> = Arc::new(DelegatingTool);
        let config = RunConfig::builder()
            .tool_policy(Arc::new(adk_core::DeclarativePolicy::builder().allow("reviewer").build()))
            .build();
        let outcome = dispatch_with(config, &tool, "{}", vec![], vec![]).await.unwrap();
        let held = outcome.held.expect("the delegate's request holds this call");
        assert_eq!(held.tool_name, "write_file", "the request is the delegate's");
        assert_eq!(held.function_call_id.as_deref(), Some("call-1"), "under this call's ID");
        assert!(adk_core::is_confirmation_pending(&outcome.result), "{}", outcome.result);
        assert!(outcome.actions.tool_confirmation.is_none(), "the request is carried as the hold");
        assert!(!outcome.actions.escalate && !outcome.actions.skip_summarization);
    }

    /// A held call resumes under its decision: the request it resumes is the decision's key.
    #[tokio::test]
    async fn a_resumed_call_runs_under_its_recorded_decision() {
        let executions = Arc::new(AtomicUsize::new(0));
        let tool = counting(&executions);
        let policy = adk_core::DeclarativePolicy::builder()
            .require_approval("counting", "needs a person")
            .build();
        let held = {
            let config = RunConfig::builder().tool_policy(Arc::new(policy.clone())).build();
            let outcome = dispatch_with(config, &tool, "{}", vec![], vec![]).await.unwrap();
            assert_eq!(executions.load(Ordering::SeqCst), 0);
            outcome.held.expect("held without a decision")
        };
        let config = RunConfig::builder()
            .tool_policy(Arc::new(policy))
            .tool_approval(held.fingerprint(), adk_core::ToolApproval::approve())
            .build();
        let ctx = Arc::new(CapableParent {
            content: Content::new("user"),
            config,
            session: TestSession::default(),
            shared: Arc::new(SharedState::new()),
        }) as Arc<dyn InvocationContext>;
        let policy = ToolResultPolicy {
            timeout: std::time::Duration::from_millis(50),
            screen: None,
            expose_error_messages: false,
            confirmation: adk_core::ToolConfirmationPolicy::Never,
            agent_tools: Arc::default(),
        };
        let hooks = DispatchHooks {
            before_tool_callbacks: &[],
            after_tool_callbacks: &[],
            policy: &policy,
        };
        let outcome = dispatch_tool(&ctx, &tool, "call-1", "{}", &hooks, Some(held)).await.unwrap();
        assert!(outcome.held.is_none(), "the decision resumed the call");
        assert_eq!(outcome.result, serde_json::json!({ "ran": true }));
        assert_eq!(executions.load(Ordering::SeqCst), 1);
    }

    /// The request a held call carries names the acting agent, so its fingerprint does too
    /// (#1210).
    #[tokio::test]
    async fn a_held_call_names_the_acting_agent() {
        let executions = Arc::new(AtomicUsize::new(0));
        let tool = counting(&executions);
        let config = RunConfig::builder()
            .tool_policy(Arc::new(
                adk_core::DeclarativePolicy::builder()
                    .require_approval("counting", "needs a person")
                    .build(),
            ))
            .build();
        let outcome = dispatch_with(config, &tool, "{}", vec![], vec![]).await.unwrap();
        let held = outcome.held.expect("held without a decision");
        assert_eq!(
            held.acting.as_ref().map(|acting| acting.agent.id.as_str()),
            Some("urn:adk:agent:app/agent")
        );
        assert_eq!(
            adk_core::ToolConfirmationRequest::fingerprint_agent(&held.fingerprint()),
            Some("urn:adk:agent:app/agent")
        );
        assert_eq!(held.origin, Some(adk_core::ToolOrigin::of(tool.as_ref())));
    }

    /// Holds every call for approval within a window that closes at `0`, an RFC 3339 instant.
    #[derive(Debug)]
    struct ClosesAt(&'static str);

    #[async_trait]
    impl adk_core::ToolPolicy for ClosesAt {
        async fn evaluate(
            &self,
            _request: &adk_core::ToolPolicyRequest,
        ) -> adk_core::PolicyDecision {
            adk_core::PolicyDecision::deny("evaluate_verdict was not used")
        }

        async fn evaluate_verdict(
            &self,
            _request: &adk_core::ToolPolicyRequest,
            _call: &adk_core::PolicyCall<'_>,
        ) -> adk_core::PolicyVerdict {
            adk_core::PolicyVerdict::require_approval("needs a person")
                .expires_at(self.0.parse().unwrap())
        }
    }

    /// E-CORE-2: a held call is answered as pending, not as an error, so the hold outlives the
    /// answer, and the answer records the window the call was held under.
    #[tokio::test]
    async fn a_held_call_is_answered_as_pending_with_its_window() {
        let executions = Arc::new(AtomicUsize::new(0));
        let tool = counting(&executions);
        let closes = "2099-01-01T00:00:00Z";
        let config = RunConfig::builder().tool_policy(Arc::new(ClosesAt(closes))).build();
        let outcome = dispatch_with(config, &tool, "{}", vec![], vec![]).await.unwrap();
        assert!(outcome.held.is_some(), "held without a decision");
        assert!(adk_core::is_confirmation_pending(&outcome.result), "{}", outcome.result);
        let history = [Content {
            role: "function".to_string(),
            parts: vec![outcome.part("counting", "call-1")],
        }];
        assert_eq!(adk_core::held_call_window(&history, "call-1"), Some(closes.parse().unwrap()));
        assert_eq!(executions.load(Ordering::SeqCst), 0);
    }

    /// E-CORE-2: a resumed call keeps the window recorded when it was held, so an approval
    /// after it closed is refused even though the policy now returns a later one.
    #[tokio::test]
    async fn a_resumed_call_keeps_the_window_fixed_when_it_was_held() {
        let executions = Arc::new(AtomicUsize::new(0));
        let tool = counting(&executions);
        let policy = Arc::new(ClosesAt("2099-01-01T00:00:00Z"));
        let held = {
            let config = RunConfig::builder().tool_policy(policy.clone()).build();
            let outcome = dispatch_with(config, &tool, "{}", vec![], vec![]).await.unwrap();
            outcome.held.expect("held without a decision")
        };
        let recorded = adk_core::confirmation_pending_response_until(
            "Tool 'counting' requires confirmation",
            Some("2020-01-01T00:00:00Z".parse().unwrap()),
        );
        let ctx = Arc::new(CapableParent {
            content: Content::new("user"),
            config: RunConfig::builder()
                .tool_policy(policy)
                .tool_approval(held.fingerprint(), adk_core::ToolApproval::approve())
                .build(),
            session: TestSession {
                history: vec![Content {
                    role: "function".to_string(),
                    parts: vec![Part::FunctionResponse {
                        function_response: adk_core::FunctionResponseData::new(
                            "counting", recorded,
                        ),
                        id: Some("call-1".to_string()),
                        annotations: None,
                    }],
                }],
            },
            shared: Arc::new(SharedState::new()),
        }) as Arc<dyn InvocationContext>;
        let policy = ToolResultPolicy {
            timeout: std::time::Duration::from_millis(50),
            screen: None,
            expose_error_messages: false,
            confirmation: adk_core::ToolConfirmationPolicy::Never,
            agent_tools: Arc::default(),
        };
        let hooks = DispatchHooks {
            before_tool_callbacks: &[],
            after_tool_callbacks: &[],
            policy: &policy,
        };
        let outcome = dispatch_tool(&ctx, &tool, "call-1", "{}", &hooks, Some(held)).await.unwrap();
        assert_eq!(outcome.status, Some(ToolResultStatus::Refused), "{}", outcome.result);
        assert!(
            outcome.result["error"]
                .as_str()
                .is_some_and(|error| error.contains("approval window closed")),
            "{}",
            outcome.result
        );
        assert_eq!(
            executions.load(Ordering::SeqCst),
            0,
            "the approved call must not run after its window"
        );
    }

    /// ROADMAP "No content guardrails on the model's own text or transcript events".
    #[cfg(feature = "guardrails")]
    #[tokio::test]
    async fn final_text_is_screened_by_the_output_guardrails() {
        use adk_guardrail::{GuardrailSet, PiiRedactor};
        let set = GuardrailSet::new().with(PiiRedactor::new());
        let text = screen_output(Some(&set), "Mail ana@example.com".to_string()).await.unwrap();
        assert_eq!(text, "Mail [EMAIL REDACTED]");
        let unchanged = screen_output(None, "Mail ana@example.com".to_string()).await.unwrap();
        assert_eq!(unchanged, "Mail ana@example.com");
    }

    #[tokio::test]
    async fn malformed_arguments_are_refused_instead_of_running_with_an_empty_object() {
        let executions = Arc::new(AtomicUsize::new(0));
        let outcome = dispatch_with(
            RunConfig::default(),
            &counting(&executions),
            r#"{"amount": "#,
            vec![],
            vec![],
        )
        .await
        .unwrap();

        assert_eq!(executions.load(Ordering::SeqCst), 0);
        let error = outcome.result["error"].as_str().unwrap_or_default();
        assert!(error.contains("not valid JSON"), "{error}");
    }

    #[tokio::test]
    async fn the_run_policy_governs_realtime_tool_calls() {
        let executions = Arc::new(AtomicUsize::new(0));
        let deny_all = RunConfig::builder()
            .tool_policy(Arc::new(adk_core::DeclarativePolicy::builder().build()))
            .build();
        let outcome =
            dispatch_with(deny_all, &counting(&executions), "{}", vec![], vec![]).await.unwrap();
        assert_eq!(executions.load(Ordering::SeqCst), 0);
        assert!(outcome.result["error"].as_str().unwrap_or_default().contains("denied by policy"));

        let approval = RunConfig::builder()
            .tool_policy(Arc::new(
                adk_core::DeclarativePolicy::builder()
                    .require_approval("*", "voice actions")
                    .build(),
            ))
            .build();
        let held =
            dispatch_with(approval, &counting(&executions), "{}", vec![], vec![]).await.unwrap();
        assert_eq!(executions.load(Ordering::SeqCst), 0);
        assert_eq!(held.held.map(|request| request.tool_name), Some("counting".to_string()));
    }

    /// The agent's own confirmation policy holds a call no run-level rule holds, as
    /// `LlmAgent`'s `require_tool_confirmation` does.
    #[tokio::test]
    async fn the_agents_confirmation_policy_holds_the_call() {
        let executions = Arc::new(AtomicUsize::new(0));
        let policy = ToolResultPolicy {
            timeout: std::time::Duration::from_millis(50),
            screen: None,
            expose_error_messages: false,
            confirmation: adk_core::ToolConfirmationPolicy::Never.with_tool("counting"),
            agent_tools: Arc::default(),
        };

        let held = dispatch_with_policy(
            RunConfig::default(),
            &counting(&executions),
            "{}",
            vec![],
            vec![],
            &policy,
        )
        .await
        .unwrap();

        assert_eq!(executions.load(Ordering::SeqCst), 0);
        assert_eq!(held.held.map(|request| request.tool_name), Some("counting".to_string()));
        assert_eq!(
            held.result,
            adk_core::confirmation_pending_response("Tool 'counting' requires confirmation")
        );
    }

    #[tokio::test]
    async fn a_frozen_run_refuses_the_tool_and_ends() {
        let executions = Arc::new(AtomicUsize::new(0));
        let control = adk_core::GovernanceControl::new();
        control.freeze("drill");
        let config = RunConfig::builder().governance(control).build();

        let error = dispatch_with(config, &counting(&executions), "{}", vec![], vec![])
            .await
            .err()
            .expect("a frozen run must end");

        assert_eq!(error.code, "governance.frozen");
        assert_eq!(executions.load(Ordering::SeqCst), 0);
    }

    /// Sleeps well past the dispatch timeout.
    struct SlowTool;

    #[async_trait]
    impl Tool for SlowTool {
        fn name(&self) -> &str {
            "slow"
        }
        fn description(&self) -> &str {
            "never finishes in time"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn ToolContext>,
            _args: serde_json::Value,
        ) -> Result<serde_json::Value> {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            Ok(serde_json::json!({ "late": true }))
        }
    }

    /// A tool that declares no effect is treated as non-idempotent, so a timeout may have
    /// taken effect and is answered as an unknown outcome, as `LlmAgent` answers it.
    #[tokio::test]
    async fn a_tool_that_outlives_its_timeout_is_answered_as_an_unknown_outcome() {
        let tool: Arc<dyn Tool> = Arc::new(SlowTool);
        let outcome =
            dispatch_with(RunConfig::default(), &tool, "{}", vec![], vec![]).await.unwrap();
        assert!(adk_core::is_outcome_unknown(&outcome.result), "{}", outcome.result);
        assert!(outcome.result["detail"].as_str().unwrap_or_default().contains("timed out"));
    }

    /// A runner plugin that refuses every tool.
    #[derive(Debug)]
    struct RefuseTools;

    #[async_trait]
    impl adk_core::InvocationHooks for RefuseTools {
        async fn before_tool(&self, _ctx: Arc<dyn CallbackContext>) -> Result<Option<Content>> {
            Ok(Some(Content::new("function").with_text("tools are paused")))
        }
    }

    #[tokio::test]
    async fn runner_plugin_tool_hooks_reach_realtime_calls() {
        let executions = Arc::new(AtomicUsize::new(0));
        let config = RunConfig::builder().invocation_hook(Arc::new(RefuseTools)).build();
        let outcome =
            dispatch_with(config, &counting(&executions), "{}", vec![], vec![]).await.unwrap();
        assert_eq!(executions.load(Ordering::SeqCst), 0);
        assert_eq!(outcome.result, serde_json::json!({ "result": "tools are paused" }));
    }

    #[tokio::test]
    async fn a_before_callback_error_prevents_execution() {
        let executions = Arc::new(AtomicUsize::new(0));
        let before: Vec<BeforeToolCallback> =
            vec![Box::new(|_ctx| Box::pin(async { Err(AdkError::tool("denied by policy")) }))];

        let result = dispatch(before, vec![], Arc::clone(&executions)).await;

        assert_eq!(executions.load(Ordering::SeqCst), 0, "a refused tool must not run: {result}");
        // A callback that fails is reported by its code, as the standard agent loop does; a
        // callback that refuses on purpose returns its reason as content instead.
        assert_eq!(
            result,
            serde_json::json!({
                "error": "tool 'counting' was not run: a before-tool callback failed with \
                          tool.internal (tool.legacy)"
            })
        );
    }

    #[tokio::test]
    async fn a_before_callback_substitution_prevents_execution() {
        let executions = Arc::new(AtomicUsize::new(0));
        let before: Vec<BeforeToolCallback> = vec![Box::new(|_ctx| {
            Box::pin(async {
                Ok(Some(Content {
                    role: "function".to_string(),
                    parts: vec![Part::FunctionResponse {
                        function_response: adk_core::FunctionResponseData::new(
                            "counting",
                            serde_json::json!({ "cached": true }),
                        ),
                        id: None,
                        annotations: None,
                    }],
                }))
            })
        })];

        let result = dispatch(before, vec![], Arc::clone(&executions)).await;

        assert_eq!(
            executions.load(Ordering::SeqCst),
            0,
            "a substituted result must not run the tool"
        );
        assert_eq!(result, serde_json::json!({ "cached": true }));
    }

    #[tokio::test]
    async fn a_permitting_callback_lets_the_tool_run() {
        let executions = Arc::new(AtomicUsize::new(0));
        let before: Vec<BeforeToolCallback> = vec![Box::new(|_ctx| Box::pin(async { Ok(None) }))];

        let result = dispatch(before, vec![], Arc::clone(&executions)).await;

        assert_eq!(executions.load(Ordering::SeqCst), 1);
        assert_eq!(result, serde_json::json!({ "ran": true }));
    }

    #[tokio::test]
    async fn an_after_callback_error_withholds_the_result() {
        let executions = Arc::new(AtomicUsize::new(0));
        let after: Vec<AfterToolCallback> =
            vec![Box::new(|_ctx| Box::pin(async { Err(AdkError::tool("post-check failed")) }))];

        let result = dispatch(vec![], after, Arc::clone(&executions)).await;

        assert_eq!(executions.load(Ordering::SeqCst), 1, "the tool ran, as it should have");
        assert_eq!(result["status"], adk_core::RESULT_WITHHELD_STATUS, "{result}");
        let error = result["error"].as_str().unwrap_or_default();
        assert!(error.contains("tool.internal (tool.legacy)"), "{result}");
        assert!(!error.contains("post-check failed"), "the message stays local: {result}");
        assert!(!result.to_string().contains("ran\":true"), "the result is withheld: {result}");
    }

    /// Fails with a message that quotes a credential.
    struct LeakyTool;

    #[async_trait]
    impl Tool for LeakyTool {
        fn name(&self) -> &str {
            "orders"
        }
        fn description(&self) -> &str {
            "fails with a credential in its message"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn ToolContext>,
            _args: serde_json::Value,
        ) -> Result<serde_json::Value> {
            Err(AdkError::new(
                adk_core::ErrorComponent::Tool,
                adk_core::ErrorCategory::Unavailable,
                "tool.orders.unavailable",
                "connect postgres://admin:hunter2@db.internal/prod failed",
            ))
        }
    }

    #[tokio::test]
    async fn tool_errors_reach_the_model_redacted_unless_exposed() {
        let tool: Arc<dyn Tool> = Arc::new(LeakyTool);
        let mut policy = ToolResultPolicy {
            timeout: std::time::Duration::from_millis(50),
            screen: None,
            expose_error_messages: false,
            confirmation: adk_core::ToolConfirmationPolicy::Never,
            agent_tools: Arc::default(),
        };
        let hidden =
            dispatch_with_policy(RunConfig::default(), &tool, "{}", vec![], vec![], &policy)
                .await
                .unwrap()
                .result;
        assert_eq!(
            hidden,
            serde_json::json!({
                "error": "tool 'orders' failed: tool.unavailable (tool.orders.unavailable)"
            })
        );

        policy.expose_error_messages = true;
        let shown =
            dispatch_with_policy(RunConfig::default(), &tool, "{}", vec![], vec![], &policy)
                .await
                .unwrap()
                .result;
        assert!(shown["error"].as_str().unwrap_or_default().contains("hunter2"), "{shown}");
    }

    /// Replaces every result with a fixed value, or fails when `fail` is set.
    struct FixedScreen {
        fail: bool,
    }

    #[async_trait]
    impl adk_core::ToolResultScreen for FixedScreen {
        async fn screen_result(
            &self,
            tool_name: &str,
            _args: &serde_json::Value,
            result: &serde_json::Value,
        ) -> std::result::Result<serde_json::Value, String> {
            if self.fail {
                return Err("the screening service is unavailable".to_string());
            }
            Ok(serde_json::json!({ "screened": tool_name, "had": result.clone() }))
        }
    }

    #[tokio::test]
    async fn the_result_screen_sees_and_rewrites_every_result() {
        let executions = Arc::new(AtomicUsize::new(0));
        let policy = ToolResultPolicy {
            timeout: std::time::Duration::from_millis(50),
            screen: Some(Arc::new(FixedScreen { fail: false })),
            expose_error_messages: false,
            confirmation: adk_core::ToolConfirmationPolicy::Never,
            agent_tools: Arc::default(),
        };
        let result = dispatch_with_policy(
            RunConfig::default(),
            &counting(&executions),
            "{}",
            vec![],
            vec![],
            &policy,
        )
        .await
        .unwrap()
        .result;
        assert_eq!(result, serde_json::json!({ "screened": "counting", "had": { "ran": true } }));
    }

    #[tokio::test]
    async fn a_failing_screen_withholds_the_result() {
        let executions = Arc::new(AtomicUsize::new(0));
        let policy = ToolResultPolicy {
            timeout: std::time::Duration::from_millis(50),
            screen: Some(Arc::new(FixedScreen { fail: true })),
            expose_error_messages: false,
            confirmation: adk_core::ToolConfirmationPolicy::Never,
            agent_tools: Arc::default(),
        };
        let result = dispatch_with_policy(
            RunConfig::default(),
            &counting(&executions),
            "{}",
            vec![],
            vec![],
            &policy,
        )
        .await
        .unwrap()
        .result;
        assert_eq!(executions.load(Ordering::SeqCst), 1);
        assert_eq!(result["status"], adk_core::RESULT_WITHHELD_STATUS, "{result}");
        assert!(!result.to_string().contains("\"ran\""), "{result}");
    }

    #[tokio::test]
    async fn after_callbacks_are_skipped_when_a_before_callback_refuses() {
        let executions = Arc::new(AtomicUsize::new(0));
        let after_ran = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&after_ran);

        let before: Vec<BeforeToolCallback> =
            vec![Box::new(|_ctx| Box::pin(async { Err(AdkError::tool("refused")) }))];
        let after: Vec<AfterToolCallback> = vec![Box::new(move |_ctx| {
            let counter = Arc::clone(&counter);
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            })
        })];

        let result = dispatch(before, after, Arc::clone(&executions)).await;

        assert_eq!(executions.load(Ordering::SeqCst), 0);
        assert_eq!(after_ran.load(Ordering::SeqCst), 0, "matching the standard loop's ordering");
        let error = result["error"].as_str().unwrap_or_default();
        assert!(error.contains("was not run") && error.contains("tool.legacy"), "{result}");
        assert!(!error.contains("refused"), "the callback's message stays local: {result}");
    }

    // ── Context capabilities ──────────────────────────────────────────

    struct TestState;
    impl State for TestState {
        fn get(&self, _key: &str) -> Option<serde_json::Value> {
            None
        }
        fn set(&mut self, _key: String, _value: serde_json::Value) {}
        fn all(&self) -> HashMap<String, serde_json::Value> {
            HashMap::new()
        }
    }

    #[derive(Default)]
    struct TestSession {
        history: Vec<Content>,
    }
    impl adk_core::Session for TestSession {
        fn id(&self) -> &str {
            "session"
        }
        fn app_name(&self) -> &str {
            "app"
        }
        fn user_id(&self) -> &str {
            "user"
        }
        fn state(&self) -> &dyn State {
            &TestState
        }
        fn conversation_history(&self) -> Vec<Content> {
            self.history.clone()
        }
    }

    /// A parent context carrying the capabilities a tool should still see in realtime.
    struct CapableParent {
        content: Content,
        config: RunConfig,
        session: TestSession,
        shared: Arc<SharedState>,
    }

    #[async_trait]
    impl ReadonlyContext for CapableParent {
        fn invocation_id(&self) -> &str {
            "inv"
        }
        fn agent_name(&self) -> &str {
            "agent"
        }
        fn user_id(&self) -> &str {
            "user"
        }
        fn app_name(&self) -> &str {
            "app"
        }
        fn session_id(&self) -> &str {
            "session"
        }
        fn branch(&self) -> &str {
            ""
        }
        fn user_content(&self) -> &Content {
            &self.content
        }
        fn is_authenticated(&self) -> bool {
            true
        }
    }

    #[async_trait]
    impl CallbackContext for CapableParent {
        fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
            None
        }

        fn shared_state(&self) -> Option<Arc<SharedState>> {
            Some(Arc::clone(&self.shared))
        }
    }

    #[async_trait]
    impl InvocationContext for CapableParent {
        fn agent(&self) -> Arc<dyn Agent> {
            unreachable!("not used by these tests")
        }
        fn memory(&self) -> Option<Arc<dyn adk_core::Memory>> {
            None
        }
        fn session(&self) -> &dyn adk_core::Session {
            &self.session
        }
        fn run_config(&self) -> &RunConfig {
            &self.config
        }
        fn end_invocation(&self) {}
        fn ended(&self) -> bool {
            false
        }
        fn user_scopes(&self) -> Vec<String> {
            vec!["repo:write".to_string()]
        }
        async fn get_secret(&self, name: &str) -> Result<Option<String>> {
            Ok(Some(format!("secret-for-{name}")))
        }
    }

    #[tokio::test]
    async fn the_realtime_tool_context_preserves_parent_capabilities() {
        let parent = Arc::new(CapableParent {
            content: Content::new("user"),
            config: RunConfig::default(),
            session: TestSession::default(),
            shared: Arc::new(SharedState::new()),
        }) as Arc<dyn InvocationContext>;

        let policy = ToolResultPolicy {
            timeout: std::time::Duration::from_millis(50),
            screen: None,
            expose_error_messages: false,
            confirmation: adk_core::ToolConfirmationPolicy::Never,
            agent_tools: Arc::default(),
        };

        let ctx = RealtimeToolContext::new(parent, "call-1".to_string(), &policy);

        assert_eq!(
            ctx.user_scopes(),
            vec!["repo:write".to_string()],
            "an empty scope list makes an authenticated caller look anonymous"
        );
        assert_eq!(ctx.get_secret("api_key").await.unwrap().as_deref(), Some("secret-for-api_key"));
        assert!(ctx.shared_state().is_some(), "shared state must reach realtime tools");
        assert!(ctx.is_authenticated(), "an authenticated caller must not look anonymous");
        assert_eq!(ctx.app_name(), "app", "identity still delegates");
    }

    /// The status of every answer the realtime agent writes: whole function response parts.
    mod tool_status {
        use super::*;
        use adk_core::{ApprovalStore as _, ToolEffect};

        /// The part the session records for `call-1`, with `annotations`.
        fn part(
            name: &str,
            response: serde_json::Value,
            annotations: Option<serde_json::Value>,
        ) -> Part {
            Part::FunctionResponse {
                function_response: adk_core::FunctionResponseData::new(name, response),
                id: Some("call-1".to_string()),
                annotations,
            }
        }

        fn status(status: &str) -> Option<serde_json::Value> {
            Some(serde_json::json!({ adk_core::TOOL_RESULT_STATUS_KEY: status }))
        }

        fn caused(status: &str, code: &str, category: &str) -> Option<serde_json::Value> {
            Some(serde_json::json!({
                adk_core::TOOL_RESULT_STATUS_KEY: status,
                adk_core::TOOL_RESULT_ERROR_CODE_KEY: code,
                adk_core::TOOL_RESULT_ERROR_CATEGORY_KEY: category,
            }))
        }

        /// Sleeps past the dispatch timeout with `effect`; when `store` is set it first asks
        /// for a confirmation as an agent tool's delegate does.
        struct Hangs {
            effect: ToolEffect,
            store: Option<Arc<adk_core::InMemoryApprovalStore>>,
        }

        fn delegated() -> adk_core::ToolConfirmationRequest {
            adk_core::ToolConfirmationRequest::new("write_file", serde_json::json!({ "p": 1 }))
                .with_function_call_id("inner-1")
        }

        fn scope() -> adk_core::ApprovalScope {
            adk_core::ApprovalScope::new("app", "user", "session")
        }

        #[async_trait]
        impl Tool for Hangs {
            fn name(&self) -> &str {
                "slow"
            }
            fn description(&self) -> &str {
                "never finishes in time"
            }
            fn effect(&self) -> ToolEffect {
                self.effect
            }
            async fn execute(
                &self,
                ctx: Arc<dyn ToolContext>,
                _args: serde_json::Value,
            ) -> Result<serde_json::Value> {
                if let Some(store) = &self.store {
                    store.record_pending(&scope(), &delegated()).await?;
                    ctx.set_actions(EventActions {
                        tool_confirmation: Some(delegated()),
                        ..Default::default()
                    });
                }
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                Ok(serde_json::json!({ "late": true }))
            }
        }

        /// #1006 labelled every realtime timeout `failed`, though a non-idempotent call that
        /// timed out may have taken effect.
        #[tokio::test(start_paused = true)]
        async fn a_timeout_is_an_unknown_outcome_only_for_a_non_idempotent_tool() {
            let message = "Tool 'slow' timed out after 50ms";
            for (effect, expected, response) in [
                (
                    ToolEffect::NonIdempotent,
                    "outcome_unknown",
                    adk_core::interrupted_call_response(message),
                ),
                (ToolEffect::Idempotent, "failed", serde_json::json!({ "error": message })),
            ] {
                let tool: Arc<dyn Tool> = Arc::new(Hangs { effect, store: None });
                let outcome =
                    dispatch_with(RunConfig::default(), &tool, "{}", vec![], vec![]).await.unwrap();
                assert_eq!(
                    outcome.part("slow", "call-1"),
                    part("slow", response, caused(expected, "tool.timeout", "timeout")),
                    "{effect:?}"
                );
            }
        }

        /// #1006 left a superseded request pending, so a later approval could authorize an
        /// identical call.
        #[tokio::test(start_paused = true)]
        async fn an_unknown_outcome_supersedes_a_delegates_request_and_withdraws_it() {
            let store = Arc::new(adk_core::InMemoryApprovalStore::new());
            let tool: Arc<dyn Tool> =
                Arc::new(Hangs { effect: ToolEffect::NonIdempotent, store: Some(store.clone()) });
            let config = RunConfig::builder().approval_store(store.clone()).build();

            let outcome = dispatch_with(config, &tool, "{}", vec![], vec![]).await.unwrap();

            assert!(outcome.held.is_none(), "the call is not held");
            assert!(outcome.actions.tool_confirmation.is_none());
            assert_eq!(
                outcome.part("slow", "call-1"),
                part(
                    "slow",
                    adk_core::interrupted_call_response("Tool 'slow' timed out after 50ms"),
                    caused("outcome_unknown", "tool.timeout", "timeout"),
                )
            );
            assert!(store.pending(&scope()).await.unwrap().is_empty(), "the request is withdrawn");
        }

        #[tokio::test]
        async fn refusals_holds_and_skipped_calls_carry_their_status() {
            let executions = Arc::new(AtomicUsize::new(0));
            let tool = counting(&executions);

            let deny = RunConfig::builder()
                .tool_policy(Arc::new(
                    adk_core::DeclarativePolicy::builder().deny("counting", "closed").build(),
                ))
                .build();
            let outcome = dispatch_with(deny, &tool, "{}", vec![], vec![]).await.unwrap();
            assert_eq!(
                outcome.part("counting", "call-1"),
                part(
                    "counting",
                    serde_json::json!({ "error": "Tool 'counting' denied by policy: closed" }),
                    status("refused"),
                )
            );

            let approval = RunConfig::builder()
                .tool_policy(Arc::new(
                    adk_core::DeclarativePolicy::builder()
                        .require_approval("counting", "voice actions")
                        .build(),
                ))
                .build();
            let outcome = dispatch_with(approval, &tool, "{}", vec![], vec![]).await.unwrap();
            assert_eq!(
                outcome.part("counting", "call-1"),
                part(
                    "counting",
                    adk_core::confirmation_pending_response(
                        "Tool 'counting' requires confirmation: voice actions"
                    ),
                    status("held"),
                )
            );

            let outcome =
                dispatch_with(RunConfig::default(), &tool, "[1]", vec![], vec![]).await.unwrap();
            assert_eq!(
                outcome.part("counting", "call-1"),
                part("counting", outcome.result.clone(), status("not_run"))
            );

            let before: Vec<BeforeToolCallback> = vec![Box::new(|_ctx| {
                Box::pin(async {
                    Err(AdkError::new(
                        adk_core::ErrorComponent::Agent,
                        adk_core::ErrorCategory::Unavailable,
                        "audit.down",
                        "audit sink down",
                    ))
                })
            })];
            let outcome =
                dispatch_with(RunConfig::default(), &tool, "{}", before, vec![]).await.unwrap();
            assert_eq!(
                outcome.part("counting", "call-1"),
                part(
                    "counting",
                    serde_json::json!({
                        "error": "tool 'counting' was not run: a before-tool callback failed \
                                  with agent.unavailable (audit.down)"
                    }),
                    caused("not_run", "audit.down", "unavailable"),
                )
            );
            assert_eq!(executions.load(Ordering::SeqCst), 0);

            let outcome =
                dispatch_with(RunConfig::default(), &tool, "{}", vec![], vec![]).await.unwrap();
            assert_eq!(
                outcome.part("counting", "call-1"),
                part("counting", serde_json::json!({ "ran": true }), None),
                "a tool's own result carries no status"
            );
        }

        /// Withholds every result.
        struct WithholdAll;

        #[async_trait]
        impl adk_core::ToolResultScreen for WithholdAll {
            async fn screen_result(
                &self,
                _tool: &str,
                _args: &serde_json::Value,
                _result: &serde_json::Value,
            ) -> std::result::Result<serde_json::Value, String> {
                Err("screening is down".to_string())
            }
        }

        #[tokio::test]
        async fn a_withheld_result_is_withheld_only_when_the_call_ran() {
            let executions = Arc::new(AtomicUsize::new(0));
            let tool = counting(&executions);
            let policy = ToolResultPolicy {
                timeout: std::time::Duration::from_millis(50),
                screen: Some(Arc::new(WithholdAll)),
                expose_error_messages: false,
                confirmation: adk_core::ToolConfirmationPolicy::Never,
                agent_tools: Arc::default(),
            };
            let blocked = adk_core::result_blocked_response("counting", "screening is down");

            let outcome =
                dispatch_with_policy(RunConfig::default(), &tool, "{}", vec![], vec![], &policy)
                    .await
                    .unwrap();
            assert_eq!(
                outcome.part("counting", "call-1"),
                part("counting", blocked.clone(), status("withheld"))
            );

            let deny = RunConfig::builder()
                .tool_policy(Arc::new(adk_core::DeclarativePolicy::builder().build()))
                .build();
            let outcome =
                dispatch_with_policy(deny, &tool, "{}", vec![], vec![], &policy).await.unwrap();
            assert_eq!(
                outcome.part("counting", "call-1"),
                part("counting", blocked, status("refused"))
            );
        }
    }
}
