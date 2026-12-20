//! The provider hook a supervisor recovers a session through.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;

use crate::config::RealtimeConfig;
use crate::error::{RealtimeError, Result};
use crate::events::ServerEvent;
use crate::model::RealtimeModel;
use crate::session::{BoxedSession, DisconnectReason, RealtimeSession};

/// How one generation of a supervised session ended, for a hook to classify.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum SessionEnd<'a> {
    /// The event stream ended (`next_event` returned `None`). `reason` is the session's
    /// [`disconnect_reason`](RealtimeSession::disconnect_reason), when it recorded one.
    Closed {
        /// Why the provider closed the stream, if it said.
        reason: Option<&'a DisconnectReason>,
    },
    /// The event stream or a recovery attempt returned an error, and the transport is gone.
    Error(&'a RealtimeError),
}

/// What the supervisor does about an ended generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RecoveryDecision {
    /// The transport was lost and the provider session can be resumed: recover it.
    Recover,
    /// The session ended for good — the provider closed it on purpose, the error is terminal,
    /// or the transport cannot resume it: the stream ends as it would without recovery, with
    /// the provider's error unchanged.
    Terminal,
}

/// A request a provider makes through a server event, read by [`RealtimeRecovery::observe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RecoverySignal {
    /// The provider will close the transport soon (Gemini Live `goAway`): the supervisor opens
    /// a new generation once the session is idle — no response in progress and no tool call
    /// awaiting its output.
    RotationRequested {
        /// The time the provider says is left, when it says.
        time_left: Option<Duration>,
    },
}

/// Why the supervisor is opening a replacement session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RecoveryCause {
    /// The transport of the current generation was lost.
    TransportLost,
    /// A planned rotation: the provider asked for one, or the caller did.
    Rotation,
}

impl RecoveryCause {
    /// The cause as a fixed name, for logs and metrics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TransportLost => "transport_lost",
            Self::Rotation => "rotation",
        }
    }
}

/// What a [`RealtimeRecovery::recover`] call is asked to replace.
///
/// A session the supervisor connected from a model ([`RecoverySupervisor::connect`],
/// [`RecoveringModel`]) carries that model and the configuration it was connected with, so a
/// hook can open the replacement with them; an attached session ([`RecoverySupervisor::new`])
/// carries neither.
///
/// [`RecoverySupervisor::connect`]: super::RecoverySupervisor::connect
/// [`RecoverySupervisor::new`]: super::RecoverySupervisor::new
/// [`RecoveringModel`]: super::RecoveringModel
///
/// # Example
///
/// ```rust
/// use adk_realtime::recovery::{RecoveryCause, RecoveryContext};
///
/// let context = RecoveryContext::new(RecoveryCause::TransportLost, 1, 1, "session-1");
/// assert_eq!(context.attempt(), 1);
/// assert!(context.model().is_none());
/// ```
#[derive(Clone, Copy)]
pub struct RecoveryContext<'a> {
    cause: RecoveryCause,
    attempt: u32,
    generation: u64,
    session_id: &'a str,
    model: Option<&'a dyn RealtimeModel>,
    config: Option<&'a RealtimeConfig>,
}

impl std::fmt::Debug for RecoveryContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryContext")
            .field("cause", &self.cause)
            .field("attempt", &self.attempt)
            .field("generation", &self.generation)
            .field("session_id", &self.session_id)
            .field("model", &self.model.map(RealtimeModel::model_id))
            .finish_non_exhaustive()
    }
}

impl<'a> RecoveryContext<'a> {
    /// A context for attempt `attempt` (1-based) at replacing generation `generation`, whose
    /// provider session is `session_id`. Hooks receive one; tests of a hook build one.
    pub fn new(cause: RecoveryCause, attempt: u32, generation: u64, session_id: &'a str) -> Self {
        Self { cause, attempt, generation, session_id, model: None, config: None }
    }

    /// Adds the model and configuration the supervised session was connected with.
    #[must_use]
    pub fn with_model(mut self, model: &'a dyn RealtimeModel, config: &'a RealtimeConfig) -> Self {
        self.model = Some(model);
        self.config = Some(config);
        self
    }

    /// Why a replacement is being opened.
    pub fn cause(&self) -> RecoveryCause {
        self.cause
    }

    /// The attempt number for this loss, from 1.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The generation being replaced.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The provider session ID of the generation being replaced.
    pub fn session_id(&self) -> &'a str {
        self.session_id
    }

    /// The model the supervised session was connected from, if it was.
    pub fn model(&self) -> Option<&'a dyn RealtimeModel> {
        self.model
    }

    /// The configuration the supervised session was connected or last updated with, if it
    /// was connected from a model.
    pub fn config(&self) -> Option<&'a RealtimeConfig> {
        self.config
    }
}

type Detach = Box<dyn FnOnce() -> BoxFuture<'static, Result<()>> + Send>;

/// A session a hook opened, and how to let go of its transport when a newer generation takes
/// over.
///
/// Without [`with_detach`](Self::with_detach) the supervisor retires a replaced generation with
/// [`RealtimeSession::close`]. A transport whose `close` ends the provider session — a GPT-Live
/// sideband sends `session.close` — sets a detach that drops the socket alone.
///
/// # Example
///
/// ```rust
/// use adk_realtime::recovery::Attachment;
/// use adk_realtime::BoxedSession;
///
/// fn attach(session: BoxedSession) -> Attachment {
///     Attachment::new(session).with_detach(|| async { Ok(()) })
/// }
/// ```
pub struct Attachment {
    pub(super) session: Arc<dyn RealtimeSession>,
    pub(super) detach: Option<Detach>,
}

impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attachment")
            .field("session_id", &self.session.session_id())
            .field("detach", &self.detach.is_some())
            .finish()
    }
}

impl Attachment {
    /// Attaches `session`, retired with its own `close`.
    pub fn new(session: BoxedSession) -> Self {
        Self { session: Arc::from(session), detach: None }
    }

    /// Attaches a session the hook keeps a handle to, typically so its detach can reach it.
    pub fn shared(session: Arc<dyn RealtimeSession>) -> Self {
        Self { session, detach: None }
    }

    /// Retires the session with `detach` instead of `close` when a newer generation replaces
    /// it. The supervisor bounds it by [`RecoveryPolicy::close_timeout`](super::RecoveryPolicy::close_timeout).
    #[must_use]
    pub fn with_detach<F, Fut>(mut self, detach: F) -> Self
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.detach = Some(Box::new(move || Box::pin(detach())));
        self
    }

    /// The attached session's provider ID.
    pub fn session_id(&self) -> &str {
        self.session.session_id()
    }
}

impl From<BoxedSession> for Attachment {
    fn from(session: BoxedSession) -> Self {
        Self::new(session)
    }
}

/// How a provider resumes one of its sessions, for a [`RecoverySupervisor`](super::RecoverySupervisor).
///
/// A provider implements it only where its transport can resume a session — a resumption
/// handle, a reattachable sideband, a stored interaction. A provider without one stays
/// manual: reconnecting it would silently start a new conversation.
///
/// | Method | Decides |
/// |--------|---------|
/// | [`classify`](Self::classify) | Whether an ended generation is recovered or ends the stream |
/// | [`observe`](Self::observe) | Requests a provider makes through events, such as a planned rotation |
/// | [`requires_detach_before_attach`](Self::requires_detach_before_attach) | Whether the old transport is let go of before the replacement opens |
/// | [`preserves_in_flight_calls`](Self::preserves_in_flight_calls) | Whether the replacement still expects the outputs of calls the old generation issued |
/// | [`recover`](Self::recover) | Opens the replacement session |
///
/// Some errors end the stream whatever `classify` says, so governance and money survive:
/// [`RealtimeError::SpendRefused`], `AuthError`, `ConfigError`, `ToolError` (a frozen kill
/// switch among them), `OutputBlocked` and `AudioFormatError`.
///
/// # Example
///
/// A hook for a transport that resumes by reconnecting the same model:
///
/// ```rust
/// use adk_realtime::recovery::{
///     Attachment, RealtimeRecovery, RecoveryContext, RecoveryDecision, SessionEnd,
/// };
/// use adk_realtime::{RealtimeError, Result};
///
/// struct Reconnect;
///
/// #[async_trait::async_trait]
/// impl RealtimeRecovery for Reconnect {
///     fn classify(&self, end: &SessionEnd<'_>) -> RecoveryDecision {
///         match end {
///             SessionEnd::Closed { reason } if reason.and_then(|r| r.code) == Some(1000) => {
///                 RecoveryDecision::Terminal
///             }
///             SessionEnd::Error(RealtimeError::ConnectionError(_)) | SessionEnd::Closed { .. } => {
///                 RecoveryDecision::Recover
///             }
///             _ => RecoveryDecision::Terminal,
///         }
///     }
///
///     async fn recover(&self, context: &RecoveryContext<'_>) -> Result<Attachment> {
///         let (Some(model), Some(config)) = (context.model(), context.config()) else {
///             return Err(RealtimeError::config("this hook reconnects a model-backed session"));
///         };
///         Ok(Attachment::new(model.connect(config.clone()).await?))
///     }
/// }
/// ```
#[async_trait]
pub trait RealtimeRecovery: Send + Sync {
    /// Classifies how a generation ended. Called with each end of the event stream and each
    /// failed attempt.
    fn classify(&self, end: &SessionEnd<'_>) -> RecoveryDecision;

    /// Reads each server event before it is delivered, returning a request the provider
    /// makes through it. A hook that tracks resumption state, such as a Gemini Live handle,
    /// records it here. The default reads nothing.
    fn observe(&self, _event: &ServerEvent) -> Option<RecoverySignal> {
        None
    }

    /// Whether the old transport must be let go of before the replacement opens, so two
    /// transports never control the session at once. The default is `true`; a transport that
    /// can open the replacement first (make-before-break) returns `false`.
    fn requires_detach_before_attach(&self) -> bool {
        true
    }

    /// Whether the replacement still expects the outputs of tool calls the old generation
    /// issued. When it does, an in-flight call's output is delivered to the replacement under
    /// its original call ID. When it does not, a loss while a call is in flight is not
    /// recovered, so no call runs twice or loses its output; the default is `false`.
    fn preserves_in_flight_calls(&self) -> bool {
        false
    }

    /// Opens the session that replaces the ended generation.
    ///
    /// # Errors
    ///
    /// The provider's error; the supervisor classifies it and retries within its policy.
    async fn recover(&self, context: &RecoveryContext<'_>) -> Result<Attachment>;
}
