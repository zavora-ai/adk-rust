//! Client delegations as governed `Runner` runs.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use adk_core::{
    ActingConfig, ActingContext, AdkError, AdkIdentity, AppName, Content, ErrorCategory,
    ErrorComponent, EventStream, RunConfig, SessionId, ToolApproval, ToolConfirmationRequest,
    UserId,
};
use adk_runner::Runner;
use async_trait::async_trait;
use futures::StreamExt;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

use super::config::{LiveMessage, LiveRole};
use super::continuation::TranscriptBuffer;
use super::events::{LiveContext, LiveDelegation, LiveEvent};
use super::frames::{DelegationFrame, FrameAssembler};
use super::responses::acting_config;
use super::session::LiveSession;
use super::tokens::{APPEND_TOKEN_LIMIT, estimate_tokens};

/// The longest a delegation waits for the camera frames Live announced with it.
const FRAME_WAIT: Duration = Duration::from_secs(2);
const FRAME_POLL: Duration = Duration::from_millis(20);
/// Held delegations kept for [`DelegationBridge::resume`]; the oldest is dropped past it.
const HELD_MEMORY: usize = 32;

/// What a [`DelegationHandler`] gets with each delegation.
#[derive(Clone)]
#[non_exhaustive]
pub struct DelegationContext {
    /// The session that delegated.
    pub session: Arc<LiveSession>,
    /// The conversation so far, oldest first, trimmed as a session seed is.
    pub transcript: Vec<LiveMessage>,
    /// How many of the last messages of `transcript` no earlier delegation of the bridge
    /// was given; all of them for the first delegation.
    pub new_messages: usize,
    /// The task revision the delegation started at.
    pub revision: u64,
    /// The camera frames Live sent with the delegation, in frame order; usually none.
    pub frames: Vec<DelegationFrame>,
}

impl std::fmt::Debug for DelegationContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DelegationContext")
            .field("session", &self.session.id())
            .field("transcript", &self.transcript.len())
            .field("new_messages", &self.new_messages)
            .field("revision", &self.revision)
            .field("frames", &self.frames.len())
            .finish()
    }
}

/// Runs the tasks a GPT-Live session delegates to the application.
#[async_trait]
pub trait DelegationHandler: Send + Sync {
    /// Runs one client delegation. Progress goes back as `session.thinking.append`, the
    /// verified result as one `session.commentary.append` of at most 500 tokens, both with
    /// the delegation ID.
    ///
    /// # Errors
    ///
    /// The handler's own failure, after it has told Live.
    async fn on_delegation(
        &self,
        delegation: LiveDelegation,
        context: DelegationContext,
    ) -> adk_core::Result<()>;
}

/// Turns each `session.delegation.created` into a governed [`Runner`] run, and the run's
/// outcome into context appends.
///
/// The run is the runner's root agent acting as its configured principal, or as the Live
/// session's acting agent when [`with_acting_context`](Self::with_acting_context) names it,
/// so `authorize_tool_call` decides every tool call as it does in any run. A client
/// delegation carries no task text: the run's message is the conversation, from a
/// transcript the bridge keeps. The first delegation's message carries the conversation so
/// far; each later one carries the conversation since the previous delegation, as the
/// earlier runs' messages are in the ADK session already.
///
/// | During a run | The bridge |
/// |--------------|------------|
/// | A tool call is held for approval | Tells Live through `session.thinking.append` that the task waits for approval and lists the delegation in [`held`](Self::held); the Live delegation stays open. [`resume`](Self::resume) runs the runner's held-call path with the decision and speaks the result to the delegation |
/// | The caller finishes another utterance | Steers it into the newest run ([`Runner::steer`]); a message the run returns unread reaches the next delegation, whose message carries the conversation since the previous one |
/// | Another delegation starts | Runs alongside; every run's result is spoken to its own delegation |
/// | [`stop`](Self::stop) is called | Moves the task revision on: results of the runs in flight are discarded, never spoken; held delegations are dropped and the runs interrupted |
/// | The run ends with an answer | Sends it as one commentary append, cut to 500 estimated tokens, to the current session ([`LiveSession::append_result`]) and keeps it in the transcript |
/// | The run fails | Tells Live through `session.thinking.append`, without the error's text |
/// | Live announces camera frames with the delegation (`video_frame_count`) | Waits up to two seconds for them and passes those that arrived to the run as image parts after the conversation; the run starts without them otherwise |
///
/// The ADK session the runs use must exist before the first delegation.
///
/// # Example
///
/// ```no_run
/// use std::sync::Arc;
/// use adk_core::{SessionId, UserId};
/// use adk_realtime::openai::live::{DelegationBridge, LiveConfig, LiveSessions};
/// use adk_runner::Runner;
///
/// # async fn run(runner: Arc<Runner>) -> Result<(), Box<dyn std::error::Error>> {
/// let live = Arc::new(
///     LiveSessions::new(std::env::var("OPENAI_API_KEY")?)
///         .connect(LiveConfig::new("You track orders. Delegate every order lookup."))
///         .await?,
/// );
/// let bridge = Arc::new(DelegationBridge::new(
///     runner,
///     UserId::try_from("caller-42")?,
///     SessionId::try_from("call-7")?,
/// )?);
/// let delegations = bridge.attach(live.clone());
/// while let Ok(event) = live.next_event().await {
///     // Play output audio; the bridge sees the same events through the session's tap.
///     let _ = event;
/// }
/// delegations.await?;
/// # Ok(()) }
/// ```
pub struct DelegationBridge {
    runner: Arc<Runner>,
    identity: AdkIdentity,
    transcript: Mutex<TranscriptBuffer>,
    /// The session results go to: the latest attached.
    current: Mutex<Option<Arc<LiveSession>>>,
    revision: AtomicU64,
    running: AtomicUsize,
    frames: Mutex<FrameAssembler>,
    /// Transcript messages given to a delegation so far; changed under the transcript lock.
    told: AtomicUsize,
    held: Mutex<VecDeque<Held>>,
    acting: Option<ActingConfig>,
}

/// A delegation whose run holds tool calls for approval. Its Live delegation stays open
/// until [`DelegationBridge::resume`] speaks the result.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct HeldDelegation {
    /// The Live delegation.
    pub delegation_id: String,
    /// The calls held, each naming the agent that made it.
    pub requests: Vec<ToolConfirmationRequest>,
}

/// A held delegation and the session that delegated it.
struct Held {
    delegation: HeldDelegation,
    session: Arc<LiveSession>,
}

impl std::fmt::Debug for DelegationBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DelegationBridge")
            .field("identity", &self.identity)
            .field("revision", &self.revision.load(Ordering::SeqCst))
            .field("running", &self.running.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

/// Counts a run as in flight until dropped.
struct Running<'a>(&'a AtomicUsize);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl DelegationBridge {
    /// A bridge that runs delegations on `runner` in the ADK session `session_id` of
    /// `user_id`.
    ///
    /// # Errors
    ///
    /// The identity error when the runner's app name is not a valid [`AppName`].
    pub fn new(
        runner: Arc<Runner>,
        user_id: UserId,
        session_id: SessionId,
    ) -> adk_core::Result<Self> {
        let app_name = AppName::try_from(runner.app_name().to_string())?;
        Ok(Self {
            identity: AdkIdentity::new(app_name, user_id, session_id),
            runner,
            transcript: Mutex::new(TranscriptBuffer::new()),
            current: Mutex::new(None),
            revision: AtomicU64::new(0),
            running: AtomicUsize::new(0),
            frames: Mutex::new(FrameAssembler::new()),
            told: AtomicUsize::new(0),
            held: Mutex::new(VecDeque::new()),
            acting: None,
        })
    }

    /// Runs delegations as `acting`, the Live session's acting agent: the runner's root
    /// agent acts as `acting.agent`, for its subject and delegation chain, so every receipt,
    /// ledger entry and held call names it.
    #[must_use]
    pub fn with_acting_context(mut self, acting: ActingContext) -> Self {
        self.acting = Some(acting_config(self.runner.root_agent_name(), acting));
        self
    }

    /// Starts from a saved transcript, such as the one of a session this bridge served
    /// before a reconnect.
    #[must_use]
    pub fn with_transcript(self, transcript: TranscriptBuffer) -> Self {
        *self.transcript.lock().unwrap_or_else(PoisonError::into_inner) = transcript;
        self
    }

    /// The conversation so far, to seed a session that replaces the current one.
    pub fn transcript(&self) -> TranscriptBuffer {
        self.transcript.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The current task revision.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// Serves `live` from now on: results of runs still in flight, including those an
    /// earlier session delegated, go to it. Returns the task that follows the session's
    /// events through [`LiveSession::subscribe`]; it ends when the session ends. The
    /// session's events reach the bridge as a reader takes them with
    /// [`LiveSession::next_event`].
    pub fn attach(self: &Arc<Self>, live: Arc<LiveSession>) -> JoinHandle<()> {
        let mut events = live.subscribe();
        *self.current.lock().unwrap_or_else(PoisonError::into_inner) = Some(live.clone());
        let bridge = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(event) => {
                        bridge.observe(&live, &event).await;
                        if matches!(event, LiveEvent::Closed { .. }) {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(missed)) => {
                        tracing::warn!(
                            events.missed = missed,
                            "delegation bridge fell behind the gpt-live session"
                        );
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        })
    }

    /// Takes one event of `live`, for an application that feeds the bridge itself instead
    /// of [`attach`](Self::attach)ing it: transcripts extend the conversation, a finished
    /// utterance steers the runs in flight, camera frames are reassembled, and a client
    /// delegation starts a run.
    pub async fn observe(self: &Arc<Self>, live: &Arc<LiveSession>, event: &LiveEvent) {
        match event {
            LiveEvent::DelegationCreated { delegation, .. } if delegation.target == "client" => {
                let revision = self.revision();
                let (transcript, new_messages) = {
                    let buffer = self.transcript.lock().unwrap_or_else(PoisonError::into_inner);
                    let total = buffer.messages().len();
                    // The last message may still be growing, so the next delegation gets it
                    // again.
                    let told = self.told.swap(total.saturating_sub(1), Ordering::SeqCst);
                    let transcript = buffer.seed();
                    let new_messages = total.saturating_sub(told).min(transcript.len());
                    (transcript, new_messages)
                };
                let session = live.clone();
                let bridge = Arc::clone(self);
                let delegation = delegation.clone();
                tokio::spawn(async move {
                    let frames = bridge.frames_for(&delegation).await;
                    let context =
                        DelegationContext { session, transcript, new_messages, revision, frames };
                    let id = delegation.id.clone();
                    if let Err(error) = bridge.on_delegation(delegation, context).await {
                        tracing::warn!(delegation.id = %id, error.code = %error.code, "gpt-live delegation failed");
                    }
                });
            }
            LiveEvent::VideoChunk { .. } => {
                self.frames.lock().unwrap_or_else(PoisonError::into_inner).push(event);
            }
            LiveEvent::InputTranscript { .. } | LiveEvent::OutputTranscript { .. } => {
                let completed =
                    self.transcript.lock().unwrap_or_else(PoisonError::into_inner).observe(event);
                if let Some(utterance) = completed
                    && utterance.role == LiveRole::User
                    && self.running.load(Ordering::SeqCst) > 0
                {
                    let message = Content::new("user").with_text(utterance.text);
                    match self.runner.steer(&self.identity, message).await {
                        Ok(_receipt) => {
                            tracing::debug!("caller utterance steered into the delegated run")
                        }
                        Err(error) => {
                            tracing::debug!(error.code = %error.code, "caller utterance not steered")
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Stops every delegated run in flight: the runs are interrupted, whatever they still
    /// produce is discarded, and held delegations are dropped. Returns whether a run was
    /// interrupted.
    pub fn stop(&self) -> bool {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.held.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.runner.interrupt_identity(
            self.identity.app_name.as_ref(),
            self.identity.user_id.as_ref(),
            self.identity.session_id.as_ref(),
        )
    }

    /// The frames of `delegation`, after waiting at most [`FRAME_WAIT`] for as many as Live
    /// announced.
    async fn frames_for(&self, delegation: &LiveDelegation) -> Vec<DelegationFrame> {
        let expected = delegation.video_frame_count.unwrap_or(0) as usize;
        let deadline = tokio::time::Instant::now() + FRAME_WAIT;
        loop {
            let arrived = self
                .frames
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .frame_count(&delegation.id);
            if arrived >= expected || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(FRAME_POLL).await;
        }
        self.frames.lock().unwrap_or_else(PoisonError::into_inner).take(&delegation.id)
    }

    /// The delegations whose runs hold tool calls for approval, oldest first.
    pub fn held(&self) -> Vec<HeldDelegation> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|held| held.delegation.clone())
            .collect()
    }

    /// Decides the calls the delegation `delegation_id` holds and finishes it: the run is
    /// resumed through the runner's held-call path with `approval` for each held call, so no
    /// call is authorized as a new one, and its result is spoken to the delegation as one
    /// commentary append. The caller's utterances are steered into the resumed run, and a
    /// call it holds again lists the delegation in [`held`](Self::held) again.
    ///
    /// # Errors
    ///
    /// `realtime.openai_live.no_held_delegation` when the delegation holds nothing, such as
    /// one already resumed or dropped by [`stop`](Self::stop); otherwise the run's own
    /// failure, after Live was told.
    pub async fn resume(
        self: &Arc<Self>,
        delegation_id: &str,
        approval: ToolApproval,
    ) -> adk_core::Result<()> {
        let held = {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            held.iter()
                .position(|held| held.delegation.delegation_id == delegation_id)
                .and_then(|index| held.remove(index))
        };
        let Some(held) = held else {
            return Err(AdkError::new(
                ErrorComponent::Realtime,
                ErrorCategory::NotFound,
                "realtime.openai_live.no_held_delegation",
                format!(
                    "the delegation '{delegation_id}' holds no tool call; list the held ones with \
                     DelegationBridge::held"
                ),
            ));
        };
        let mut config = self.run_config();
        for request in &held.delegation.requests {
            config.tool_approvals.insert(request.fingerprint(), approval.clone());
        }
        self.running.fetch_add(1, Ordering::SeqCst);
        let _running = Running(&self.running);
        let revision = self.revision();
        let started = self
            .runner
            .run_with_config(
                self.identity.user_id.clone(),
                self.identity.session_id.clone(),
                Content::new("user").with_text(""),
                Some(config),
            )
            .await;
        self.finish(delegation_id, &held.session, revision, started).await
    }

    /// The configuration of every run the bridge starts.
    fn run_config(&self) -> RunConfig {
        let mut config = self.runner.run_config().clone();
        if let Some(acting) = &self.acting {
            config.acting = acting.clone();
        }
        config
    }

    /// The session results go to: the latest attached, else `origin`, the one that
    /// delegated.
    fn session_for(&self, origin: &Arc<LiveSession>) -> Arc<LiveSession> {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| origin.clone())
    }

    fn is_current(&self, revision: u64) -> bool {
        self.revision.load(Ordering::SeqCst) == revision
    }

    /// Keeps `delegation` for [`resume`](Self::resume), replacing an earlier hold of it.
    fn hold(&self, delegation: HeldDelegation, session: Arc<LiveSession>) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.retain(|held| held.delegation.delegation_id != delegation.delegation_id);
        if held.len() == HELD_MEMORY
            && let Some(dropped) = held.pop_front()
        {
            tracing::warn!(
                delegation.id = %dropped.delegation.delegation_id,
                "too many held gpt-live delegations; the oldest can no longer be resumed"
            );
        }
        held.push_back(Held { delegation, session });
    }

    /// Reads a run of the delegation `delegation_id` to its end and reports its outcome to
    /// Live: a hold as waiting for approval, an answer as one commentary append, a failure
    /// as such. Nothing is reported once the task revision has moved past `revision`.
    async fn finish(
        &self,
        delegation_id: &str,
        origin: &Arc<LiveSession>,
        revision: u64,
        started: adk_core::Result<EventStream>,
    ) -> adk_core::Result<()> {
        let mut events = match started {
            Ok(events) => events,
            Err(error) => {
                self.report_failure(delegation_id, origin, revision).await;
                return Err(error);
            }
        };
        let mut answer = String::new();
        let mut held = Vec::new();
        while let Some(event) = events.next().await {
            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    self.report_failure(delegation_id, origin, revision).await;
                    return Err(error);
                }
            };
            if let Some(request) = &event.actions.tool_confirmation {
                if self.is_current(revision) {
                    let pending = format!(
                        "The {} step of this task is waiting for approval. Tell the caller it needs approval before it can finish.",
                        request.tool_name
                    );
                    let live = self.session_for(origin);
                    let _ = live
                        .append_context(LiveContext::Thinking, &pending, Some(delegation_id))
                        .await;
                }
                held.push(request.clone());
                // The event's text is the confirmation notice, not the task's answer.
                continue;
            }
            if event.author != "user"
                && event.is_final_response()
                && let Some(content) = event.content()
            {
                let text: Vec<&str> =
                    content.parts.iter().filter_map(adk_core::Part::text).collect();
                if !text.is_empty() {
                    answer = text.join("");
                }
            }
        }
        if !self.is_current(revision) {
            tracing::debug!(delegation.id = %delegation_id, "stale gpt-live delegation result discarded");
            return Ok(());
        }
        if !held.is_empty() {
            let delegation =
                HeldDelegation { delegation_id: delegation_id.to_string(), requests: held };
            self.hold(delegation, origin.clone());
            return Ok(());
        }
        let answer = answer.trim();
        if answer.is_empty() {
            let live = self.session_for(origin);
            let _ = live
                .append_context(
                    LiveContext::Thinking,
                    "The task finished without an answer. Tell the caller and offer to try again.",
                    Some(delegation_id),
                )
                .await;
            return Ok(());
        }
        let answer = fit_append(answer);
        self.transcript.lock().unwrap_or_else(PoisonError::into_inner).push(LiveMessage::new(
            LiveRole::Developer,
            format!("Result of a delegated task: {answer}"),
        ));
        let live = self.session_for(origin);
        live.append_result(delegation_id, &answer).await.map(drop).map_err(|error| {
            AdkError::new(
                ErrorComponent::Realtime,
                ErrorCategory::Unavailable,
                "realtime.openai_live.result_undelivered",
                format!("the delegated result could not be sent to GPT-Live ({})", error.kind()),
            )
        })
    }

    async fn report_failure(&self, delegation_id: &str, origin: &Arc<LiveSession>, revision: u64) {
        if self.is_current(revision) {
            let live = self.session_for(origin);
            let _ = live
                .append_context(
                    LiveContext::Thinking,
                    "The task failed. Tell the caller and offer to try again.",
                    Some(delegation_id),
                )
                .await;
        }
    }
}

#[async_trait]
impl DelegationHandler for DelegationBridge {
    async fn on_delegation(
        &self,
        delegation: LiveDelegation,
        context: DelegationContext,
    ) -> adk_core::Result<()> {
        self.running.fetch_add(1, Ordering::SeqCst);
        let _running = Running(&self.running);
        let mut task =
            Content::new("user").with_text(task_prompt(&context.transcript, context.new_messages));
        if !context.frames.is_empty() {
            task.parts.push(adk_core::Part::text_part(
                "Camera frames Live took for this task, oldest first:",
            ));
            task.parts.extend(context.frames.iter().map(DelegationFrame::to_part));
        }
        let started = self
            .runner
            .run_with_config(
                self.identity.user_id.clone(),
                self.identity.session_id.clone(),
                task,
                Some(self.run_config()),
            )
            .await;
        self.finish(&delegation.id, &context.session, context.revision, started).await
    }
}

/// The run's message: the conversation, since a client delegation carries no task text. Only
/// the last `new_messages` of `transcript` are sent when an earlier delegation saw the rest.
fn task_prompt(transcript: &[LiveMessage], new_messages: usize) -> String {
    let earlier = transcript.len().saturating_sub(new_messages);
    let mut prompt = String::from(if earlier == 0 {
        "The voice assistant delegated a task to you. The delegation carries no task text: work out \
         what the caller wants from the conversation below, whose last line can be cut off, and do \
         it. Answer with a short, verified result the assistant can say aloud.\n\nConversation:\n"
    } else {
        "The voice assistant delegated another task to you. The delegation carries no task text: \
         work out what the caller wants now from the conversation since the previous task, below, \
         whose last line can be cut off, and do it; the earlier conversation is in this session's \
         history. Answer with a short, verified result the assistant can say aloud.\n\n\
         Conversation since the previous task:\n"
    });
    for message in &transcript[earlier..] {
        let speaker = match message.role {
            LiveRole::User => "caller",
            LiveRole::Assistant => "assistant",
            LiveRole::Developer => "note",
        };
        prompt.push_str(speaker);
        prompt.push_str(": ");
        prompt.push_str(&message.text);
        prompt.push('\n');
    }
    prompt
}

/// `text` cut to fit one append, marked with an ellipsis when cut.
fn fit_append(text: &str) -> String {
    if estimate_tokens(text) <= APPEND_TOKEN_LIMIT {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let fits = |count: usize| {
        let cut: String = chars[..count].iter().collect();
        // One token for the ellipsis.
        estimate_tokens(&cut) < APPEND_TOKEN_LIMIT
    };
    let (mut low, mut high) = (0, chars.len());
    while low < high {
        let mid = (low + high).div_ceil(2);
        if fits(mid) { low = mid } else { high = mid - 1 }
    }
    // The estimate is not strictly monotonic in length, so confirm the cut.
    while low > 0 && !fits(low) {
        low -= 1;
    }
    let mut cut: String = chars[..low].iter().collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use adk_core::{Agent, Event, InvocationContext};
    use adk_session::{CreateRequest, InMemorySessionService, SessionService};
    use serde_json::json;
    use tokio::sync::Notify;

    use super::*;
    use crate::openai::live::LiveConfig;
    use crate::openai::live::session::tests::{client, mock, receive, reply, started};

    /// An agent that records its message and answers, optionally after a hold or a wait.
    struct Orders {
        reply: &'static str,
        hold: bool,
        release: Option<Arc<Notify>>,
        heard: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Agent for Orders {
        fn name(&self) -> &str {
            "orders"
        }

        fn description(&self) -> &str {
            "Looks up orders."
        }

        fn sub_agents(&self) -> &[Arc<dyn Agent>] {
            &[]
        }

        async fn run(&self, ctx: Arc<dyn InvocationContext>) -> adk_core::Result<EventStream> {
            let mut heard: Vec<String> = Vec::new();
            for part in &ctx.user_content().parts {
                match part {
                    adk_core::Part::InlineData { mime_type, data, .. } => {
                        heard.push(format!("[image {mime_type} {} bytes]", data.len()));
                    }
                    other => heard.extend(other.text().map(str::to_string)),
                }
            }
            self.heard.lock().unwrap().push(heard.join(""));
            if let Some(release) = &self.release {
                release.notified().await;
            }
            let mut event = Event::new(ctx.invocation_id());
            event.author = "orders".to_string();
            if self.hold {
                event.actions.tool_confirmation =
                    Some(ToolConfirmationRequest::new("refund_order", json!({"id": 7})));
            } else {
                event.llm_response.content = Some(Content::new("model").with_text(self.reply));
            }
            Ok(Box::pin(futures::stream::iter(vec![Ok(event)])))
        }
    }

    async fn runner(agent: Orders) -> Arc<Runner> {
        let sessions = Arc::new(InMemorySessionService::new());
        sessions
            .create(CreateRequest {
                app_name: "desk".into(),
                user_id: "caller".into(),
                session_id: Some("call-1".into()),
                state: HashMap::new(),
            })
            .await
            .unwrap();
        Arc::new(
            Runner::builder()
                .app_name("desk")
                .agent(Arc::new(agent) as Arc<dyn Agent>)
                .session_service(sessions as Arc<dyn SessionService>)
                .build()
                .unwrap(),
        )
    }

    fn bridge(runner: Arc<Runner>) -> Arc<DelegationBridge> {
        let user = UserId::try_from("caller".to_string()).unwrap();
        let session = SessionId::try_from("call-1".to_string()).unwrap();
        Arc::new(DelegationBridge::new(runner, user, session).unwrap())
    }

    async fn delegate(peer: &mut crate::openai::live::session::tests::Peer) {
        for (kind, delta) in [
            ("session.input_transcript.delta", "Where is order 7?"),
            ("session.output_transcript.delta", "Let me check."),
        ] {
            reply(
                peer,
                json!({"type": kind, "event_id": "t", "delta": delta, "start_ms": 0, "end_ms": 1}),
            )
            .await;
        }
        reply(
            peer,
            json!({"type": "session.delegation.created", "offset_ms": 10,
            "delegation": {"id": "del_1", "type": "delegation", "target": "client"}}),
        )
        .await;
    }

    /// Reads the session until it ends, as an application playing audio would.
    async fn read(live: Arc<LiveSession>) {
        while live.next_event().await.is_ok() {}
    }

    #[tokio::test]
    async fn a_delegation_runs_through_the_runner_and_its_result_is_spoken() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            delegate(&mut peer).await;
            let result = receive(&mut peer).await;
            assert_eq!(
                (
                    result["type"].as_str(),
                    result["delegation_id"].as_str(),
                    result["content"].as_str()
                ),
                (Some("session.commentary.append"), Some("del_1"), Some("Order 7 shipped Monday."))
            );
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let orders = Orders {
            reply: "Order 7 shipped Monday.",
            hold: false,
            release: None,
            heard: heard.clone(),
        };
        let bridge = bridge(runner(orders).await);
        let live = Arc::new(client(&url).connect(LiveConfig::new("Track orders.")).await.unwrap());
        let follower = bridge.attach(live.clone());
        read(live).await;
        follower.await.unwrap();
        server.await.unwrap();
        let heard = heard.lock().unwrap().clone();
        assert_eq!(heard.len(), 1);
        assert!(heard[0].contains("caller: Where is order 7?\nassistant: Let me check.\n"));
        let messages = bridge.transcript().messages().to_vec();
        assert_eq!(messages.last().map(|m| m.role), Some(LiveRole::Developer));
    }

    #[tokio::test]
    async fn a_held_call_is_reported_as_waiting_for_approval() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            delegate(&mut peer).await;
            let pending = receive(&mut peer).await;
            assert_eq!(
                (pending["type"].as_str(), pending["delegation_id"].as_str()),
                (Some("session.thinking.append"), Some("del_1"))
            );
            assert!(
                pending["content"]
                    .as_str()
                    .unwrap()
                    .contains("refund_order step of this task is waiting for approval")
            );
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;
        let orders = Orders { reply: "", hold: true, release: None, heard: Arc::default() };
        let bridge = bridge(runner(orders).await);
        let live = Arc::new(client(&url).connect(LiveConfig::new("Track orders.")).await.unwrap());
        let follower = bridge.attach(live.clone());
        read(live).await;
        follower.await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_stopped_delegation_is_discarded_and_never_spoken() {
        let release = Arc::new(Notify::new());
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            delegate(&mut peer).await;
            // Nothing reaches Live before the application closes the session.
            assert_eq!(receive(&mut peer).await["type"], "session.close");
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let orders = Orders {
            reply: "Too late.",
            hold: false,
            release: Some(release.clone()),
            heard: heard.clone(),
        };
        let bridge = bridge(runner(orders).await);
        let live = Arc::new(client(&url).connect(LiveConfig::new("Track orders.")).await.unwrap());
        let follower = bridge.attach(live.clone());
        let reader = tokio::spawn(read(live.clone()));
        while heard.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let before = bridge.revision();
        bridge.stop();
        assert_eq!(bridge.revision(), before + 1);
        release.notify_one();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        live.request_close().await.unwrap();
        reader.await.unwrap();
        follower.await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn announced_camera_frames_reach_the_run_as_images() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            reply(&mut peer, json!({"type": "session.delegation.created", "offset_ms": 10,
                "delegation": {"id": "del_1", "type": "delegation", "target": "client", "video_frame_count": 1}})).await;
            for (index, delta) in [(1, "R0c="), (0, "SlBF")] {
                reply(&mut peer, json!({"type": "session.delegation.video.delta", "delegation_id": "del_1",
                    "frame_index": 0, "offset_ms": 900, "mime_type": "image/jpeg",
                    "chunk_index": index, "chunk_count": 2, "delta": delta})).await;
            }
            assert_eq!(receive(&mut peer).await["type"], "session.commentary.append");
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let orders =
            Orders { reply: "A red mug.", hold: false, release: None, heard: heard.clone() };
        let bridge = bridge(runner(orders).await);
        let live = Arc::new(client(&url).connect(LiveConfig::new("Look.")).await.unwrap());
        let follower = bridge.attach(live.clone());
        read(live).await;
        follower.await.unwrap();
        server.await.unwrap();
        let heard = heard.lock().unwrap().clone();
        assert!(heard[0].ends_with("oldest first:[image image/jpeg 5 bytes]"), "{heard:?}");
    }

    #[tokio::test]
    async fn parallel_delegations_each_speak_their_result() {
        let release = Arc::new(Notify::new());
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            delegate(&mut peer).await;
            reply(
                &mut peer,
                json!({"type": "session.delegation.created", "offset_ms": 20,
                "delegation": {"id": "del_2", "type": "delegation", "target": "client"}}),
            )
            .await;
            let mut spoken = Vec::new();
            for _ in 0..2 {
                let result = receive(&mut peer).await;
                assert_eq!(result["type"], "session.commentary.append");
                spoken.push(result["delegation_id"].as_str().unwrap().to_string());
            }
            spoken.sort();
            assert_eq!(spoken, ["del_1", "del_2"]);
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let orders = Orders {
            reply: "Order 7 shipped Monday.",
            hold: false,
            release: Some(release.clone()),
            heard: heard.clone(),
        };
        let bridge = bridge(runner(orders).await);
        let live = Arc::new(client(&url).connect(LiveConfig::new("Track orders.")).await.unwrap());
        let follower = bridge.attach(live.clone());
        let reader = tokio::spawn(read(live));
        // Both runs are in flight before either finishes.
        while heard.lock().unwrap().len() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        release.notify_waiters();
        reader.await.unwrap();
        follower.await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_later_delegation_carries_only_the_conversation_since_the_previous_one() {
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            delegate(&mut peer).await;
            assert_eq!(receive(&mut peer).await["type"], "session.commentary.append");
            for (kind, delta) in [
                ("session.input_transcript.delta", "And order 8?"),
                ("session.output_transcript.delta", "Checking."),
            ] {
                reply(
                    &mut peer,
                    json!({"type": kind, "event_id": "t", "delta": delta, "start_ms": 0, "end_ms": 1}),
                )
                .await;
            }
            reply(&mut peer, json!({"type": "session.delegation.created", "offset_ms": 30,
                "delegation": {"id": "del_2", "type": "delegation", "target": "client"}}))
            .await;
            assert_eq!(receive(&mut peer).await["type"], "session.commentary.append");
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let orders = Orders { reply: "Shipped.", hold: false, release: None, heard: heard.clone() };
        let bridge = bridge(runner(orders).await);
        let live = Arc::new(client(&url).connect(LiveConfig::new("Track orders.")).await.unwrap());
        let follower = bridge.attach(live.clone());
        read(live).await;
        follower.await.unwrap();
        server.await.unwrap();
        let heard = heard.lock().unwrap().clone();
        assert!(heard[0].contains("caller: Where is order 7?"), "{heard:?}");
        assert!(heard[1].contains("since the previous task"), "{heard:?}");
        assert!(heard[1].contains("caller: And order 8?\nassistant: Checking.\n"), "{heard:?}");
        assert!(!heard[1].contains("Where is order 7?"), "{heard:?}");
    }

    /// A model that calls `move_meeting` once, then answers, recording every request.
    struct Calendar {
        requests: Arc<Mutex<Vec<adk_core::LlmRequest>>>,
    }

    #[async_trait]
    impl adk_core::Llm for Calendar {
        fn name(&self) -> &str {
            "calendar-model"
        }

        async fn generate_content(
            &self,
            request: adk_core::LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<adk_core::LlmResponseStream> {
            let first = {
                let mut requests = self.requests.lock().unwrap();
                requests.push(request);
                requests.len() == 1
            };
            let content = if first {
                Content {
                    role: "model".to_string(),
                    parts: vec![adk_core::Part::FunctionCall {
                        name: "move_meeting".to_string(),
                        args: json!({"from": "15:00", "to": "16:00"}),
                        id: Some("call_1".to_string()),
                        thought_signature: None,
                    }],
                }
            } else {
                Content::new("model").with_text("Moved your 3 pm to 4:30 pm.")
            };
            let response = adk_core::LlmResponse::new(content);
            Ok(Box::pin(futures::stream::iter(vec![Ok(response)])))
        }
    }

    /// A calendar tool that waits for `release` once it has started.
    struct MoveMeeting {
        calls: Arc<Mutex<Vec<serde_json::Value>>>,
        started: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait]
    impl adk_core::Tool for MoveMeeting {
        fn name(&self) -> &str {
            "move_meeting"
        }

        fn description(&self) -> &str {
            "Moves a meeting."
        }

        async fn execute(
            &self,
            _ctx: Arc<dyn adk_core::ToolContext>,
            args: serde_json::Value,
        ) -> adk_core::Result<serde_json::Value> {
            self.calls.lock().unwrap().push(args);
            self.started.notify_one();
            self.release.notified().await;
            Ok(json!({"moved": true}))
        }
    }

    /// Spec 3.8 scenario S2, recorded: the delegated run carries the session's acting agent;
    /// the calendar call is held, Live hears it waits for approval, and the delegation stays
    /// open; the approval resumes the held call, a barge-in during the resumed run reaches
    /// `Runner::steer`, and the result reaches Live as one commentary append.
    #[tokio::test]
    async fn a_held_delegation_resumes_on_approval_and_its_result_is_spoken() {
        use adk_agent::LlmAgentBuilder;
        use adk_core::{AgentId, AgentPrincipal};

        let (tool_started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (started_signal, release_signal) = (tool_started.clone(), release.clone());
        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            for (kind, delta) in [
                ("session.input_transcript.delta", "Move my 3 pm to 4."),
                ("session.output_transcript.delta", "On it."),
            ] {
                reply(
                    &mut peer,
                    json!({"type": kind, "event_id": "t", "delta": delta, "start_ms": 0, "end_ms": 1}),
                )
                .await;
            }
            reply(&mut peer, json!({"type": "session.delegation.created", "offset_ms": 10,
                "delegation": {"id": "del_1", "type": "delegation", "target": "client"}}))
            .await;
            let pending = receive(&mut peer).await;
            assert_eq!(
                (pending["type"].as_str(), pending["delegation_id"].as_str()),
                (Some("session.thinking.append"), Some("del_1"))
            );
            assert!(pending["content"].as_str().unwrap().contains("move_meeting step"));
            // The caller barges in while the approved call runs.
            started_signal.notified().await;
            for (kind, delta) in [
                ("session.input_transcript.delta", "Actually, make it 4:30."),
                ("session.output_transcript.delta", "Sure."),
            ] {
                reply(
                    &mut peer,
                    json!({"type": kind, "event_id": "t", "delta": delta, "start_ms": 0, "end_ms": 1}),
                )
                .await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            release_signal.notify_one();
            // The confirmation notice is never spoken; the resumed result is.
            let result = receive(&mut peer).await;
            assert_eq!(
                (
                    result["type"].as_str(),
                    result["delegation_id"].as_str(),
                    result["content"].as_str()
                ),
                (
                    Some("session.commentary.append"),
                    Some("del_1"),
                    Some("Moved your 3 pm to 4:30 pm.")
                )
            );
            assert!(estimate_tokens(result["content"].as_str().unwrap()) <= APPEND_TOKEN_LIMIT);
            reply(&mut peer, json!({"type": "session.closed", "reason": "close_requested"})).await;
        })
        .await;

        let requests = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let agent = LlmAgentBuilder::new("desk")
            .model(Arc::new(Calendar { requests: requests.clone() }))
            .tool(Arc::new(MoveMeeting { calls: calls.clone(), started: tool_started, release }))
            .build()
            .unwrap();
        let sessions = Arc::new(InMemorySessionService::new());
        sessions
            .create(CreateRequest {
                app_name: "desk".into(),
                user_id: "caller".into(),
                session_id: Some("call-1".into()),
                state: HashMap::new(),
            })
            .await
            .unwrap();
        let policy = adk_core::DeclarativePolicy::builder()
            .require_approval("move_meeting", "calendar changes need a person")
            .build();
        let runner = Arc::new(
            Runner::builder()
                .app_name("desk")
                .agent(Arc::new(agent) as Arc<dyn Agent>)
                .session_service(sessions as Arc<dyn SessionService>)
                .tool_policy(Arc::new(policy))
                .build()
                .unwrap(),
        );
        let voice = AgentPrincipal::new(AgentId::new("desk-voice").unwrap());
        let user = UserId::try_from("caller".to_string()).unwrap();
        let session = SessionId::try_from("call-1".to_string()).unwrap();
        let bridge = Arc::new(
            DelegationBridge::new(runner, user, session)
                .unwrap()
                .with_acting_context(ActingContext::new(voice)),
        );
        let live =
            Arc::new(client(&url).connect(LiveConfig::new("Keep my calendar.")).await.unwrap());
        let follower = bridge.attach(live.clone());
        let reader = tokio::spawn(read(live));

        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while bridge.held().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the calendar call is held");
        let held = bridge.held();
        assert_eq!(held[0].delegation_id, "del_1");
        let request = &held[0].requests[0];
        assert_eq!(request.tool_name, "move_meeting");
        let acting = request.acting.as_deref().map(|acting| acting.agent.id.as_str());
        assert_eq!(acting, Some("desk-voice"));
        assert!(calls.lock().unwrap().is_empty(), "a held call does not run");

        let unknown = bridge.resume("del_9", ToolApproval::approve()).await;
        assert!(
            matches!(unknown, Err(error) if error.code == "realtime.openai_live.no_held_delegation")
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            bridge.resume("del_1", ToolApproval::approve()),
        )
        .await
        .expect("the resumed run finishes")
        .unwrap();
        assert!(bridge.held().is_empty());

        reader.await.unwrap();
        follower.await.unwrap();
        server.await.unwrap();
        assert_eq!(calls.lock().unwrap().len(), 1, "the approved call runs once");
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let steered = requests[1].contents.iter().any(|content| {
            content
                .parts
                .iter()
                .filter_map(adk_core::Part::text)
                .any(|text| text.contains("make it 4:30"))
        });
        assert!(steered, "the barge-in reaches the resumed run's next model call");
    }

    #[test]
    fn a_long_answer_is_cut_to_one_append() {
        let long = "The order shipped on Monday and arrives Friday. ".repeat(200);
        let cut = fit_append(&long);
        assert!(cut.ends_with('…') && estimate_tokens(&cut) <= APPEND_TOKEN_LIMIT);
        assert!(cut.len() > long.len() / 8);
        assert_eq!(fit_append("Short."), "Short.");
    }
}
