//! Client delegations as governed `Runner` runs.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use adk_core::{
    ActingConfig, ActingContext, AdkError, AdkIdentity, AppName, Content, ErrorCategory,
    ErrorComponent, EventStream, RunConfig, SessionId, ToolApproval, ToolConfirmationRequest,
    UserId,
};
use adk_runner::Runner;
use futures::StreamExt;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

use super::config::HistoryRole;
use super::events::MuseVoiceEvent;
use super::session::MuseVoiceSession;
use super::transcript::MuseTranscript;

/// Held delegations kept for [`MuseDelegationBridge::resume`]; the oldest is dropped past it.
const HELD_MEMORY: usize = 32;

/// The acting configuration under which the runner's root agent `root` acts as `acting`.
pub(super) fn acting_config(root: &str, acting: ActingContext) -> ActingConfig {
    let mut config = ActingConfig::default().with_principal(root, acting.agent);
    config.on_behalf_of = acting.on_behalf_of;
    config.delegation_chain = acting.delegation_chain;
    config
}

/// A client delegation whose run holds tool calls for approval. It is answered when
/// [`MuseDelegationBridge::resume`] decides them.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct MuseHeldDelegation {
    /// The Muse delegation.
    pub delegation_id: String,
    /// The calls held, each naming the agent that made it.
    pub requests: Vec<ToolConfirmationRequest>,
}

struct Held {
    delegation: MuseHeldDelegation,
    session: Arc<MuseVoiceSession>,
}

/// Counts a run as in flight until dropped.
struct Running<'a>(&'a AtomicUsize);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Turns each client delegation of a Muse Realtime Voice session
/// ([`MuseVoiceEvent::DelegationCreated`]) into a governed [`Runner`] run, and the run's
/// answer into the delegation's result.
///
/// The run is the runner's root agent acting as its configured principal, or as the voice
/// session's acting agent when [`with_acting_context`](Self::with_acting_context) names it, so
/// `authorize_tool_call` decides every tool call as it does in any run. A Muse delegation
/// carries no task text: the run's message is the conversation, from a transcript the bridge
/// keeps. The first delegation's message carries the conversation so far; each later one
/// carries the conversation since the previous delegation, as the earlier runs' messages are
/// in the ADK session already.
///
/// | During a run | The bridge |
/// |--------------|------------|
/// | A tool call is held for approval | Tells the voice model through a developer instruction that the task waits for approval, and lists the delegation in [`held`](Self::held). [`resume`](Self::resume) runs the runner's held-call path with the decision and answers the delegation |
/// | The caller finishes another utterance | Steers it into the newest run ([`Runner::steer`]) |
/// | [`stop`](Self::stop) is called | Moves the task revision on: results of the runs in flight are discarded, held delegations dropped and the runs interrupted |
/// | The run ends with an answer | Sends it as the delegation's `delegation_output` commentary, cut to 1,024 estimated tokens, and asks for a reply once none is playing, since Muse does not speak a commentary on its own ([`MuseVoiceSession::send_result`]) |
/// | The run fails | Tells the voice model through a developer instruction, without the error's text |
///
/// The ADK session the runs use must exist before the first delegation.
///
/// # Example
///
/// ```no_run
/// use std::sync::Arc;
/// use adk_core::{SessionId, UserId};
/// use adk_realtime::muse::{MuseDelegation, MuseDelegationBridge, MuseVoiceConfig, MuseVoiceSessions};
/// use adk_runner::Runner;
///
/// # async fn run(runner: Arc<Runner>) -> Result<(), Box<dyn std::error::Error>> {
/// let config = MuseVoiceConfig::new("You track orders. Delegate every order lookup.")
///     .with_delegation(MuseDelegation::Client)
///     .with_delegation_instructions("The backend looks up orders and delivery windows.");
/// let session = Arc::new(MuseVoiceSessions::new(std::env::var("META_API_KEY")?).connect(config).await?);
/// let bridge = Arc::new(MuseDelegationBridge::new(
///     runner,
///     UserId::try_from("caller-42")?,
///     SessionId::try_from("call-7")?,
/// )?);
/// let delegations = bridge.attach(session.clone());
/// while let Ok(event) = session.next_event().await {
///     // Play output audio; the bridge sees the same events through the session's tap.
///     let _ = event;
/// }
/// delegations.await?;
/// # Ok(()) }
/// ```
pub struct MuseDelegationBridge {
    runner: Arc<Runner>,
    identity: AdkIdentity,
    transcript: Mutex<MuseTranscript>,
    /// The session results go to: the latest attached.
    current: Mutex<Option<Arc<MuseVoiceSession>>>,
    revision: AtomicU64,
    running: AtomicUsize,
    /// Transcript messages given to a delegation so far; changed under the transcript lock.
    told: AtomicUsize,
    held: Mutex<VecDeque<Held>>,
    acting: Option<ActingConfig>,
}

impl std::fmt::Debug for MuseDelegationBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuseDelegationBridge")
            .field("identity", &self.identity)
            .field("revision", &self.revision.load(Ordering::SeqCst))
            .field("running", &self.running.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl MuseDelegationBridge {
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
            transcript: Mutex::new(MuseTranscript::new()),
            current: Mutex::new(None),
            revision: AtomicU64::new(0),
            running: AtomicUsize::new(0),
            told: AtomicUsize::new(0),
            held: Mutex::new(VecDeque::new()),
            acting: None,
        })
    }

    /// Runs delegations as `acting`, the voice session's acting agent: the runner's root
    /// agent acts as `acting.agent`, for its subject and delegation chain, so every receipt,
    /// ledger entry and held call names it.
    #[must_use]
    pub fn with_acting_context(mut self, acting: ActingContext) -> Self {
        self.acting = Some(acting_config(self.runner.root_agent_name(), acting));
        self
    }

    /// Starts from a saved transcript, such as the one of a session this bridge served before
    /// a reconnect.
    #[must_use]
    pub fn with_transcript(self, transcript: MuseTranscript) -> Self {
        *self.transcript.lock().unwrap_or_else(PoisonError::into_inner) = transcript;
        self
    }

    /// The conversation so far.
    pub fn transcript(&self) -> MuseTranscript {
        self.transcript.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The current task revision.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// Serves `session` from now on: results of runs still in flight, including those an
    /// earlier session delegated, go to it. Returns the task that follows the session's
    /// events through [`MuseVoiceSession::subscribe`]; it ends when the session ends. The
    /// events reach the bridge as a reader takes them with
    /// [`MuseVoiceSession::next_event`].
    pub fn attach(self: &Arc<Self>, session: Arc<MuseVoiceSession>) -> JoinHandle<()> {
        let mut events = session.subscribe();
        *self.current.lock().unwrap_or_else(PoisonError::into_inner) = Some(session.clone());
        let bridge = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(event) => {
                        bridge.observe(&session, &event).await;
                        if matches!(event, MuseVoiceEvent::Closed { .. }) {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(missed)) => {
                        tracing::warn!(
                            events.missed = missed,
                            "muse delegation bridge fell behind the session"
                        );
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        })
    }

    /// Takes one event of `session`, for an application that feeds the bridge itself instead
    /// of [`attach`](Self::attach)ing it: transcripts extend the conversation, a finished
    /// utterance steers the runs in flight, and a client delegation starts a run.
    pub async fn observe(
        self: &Arc<Self>,
        session: &Arc<MuseVoiceSession>,
        event: &MuseVoiceEvent,
    ) {
        match event {
            MuseVoiceEvent::DelegationCreated { delegation_id } => {
                let revision = self.revision();
                let message = {
                    let buffer = self.transcript.lock().unwrap_or_else(PoisonError::into_inner);
                    let total = buffer.messages().len();
                    let told = self.told.swap(total, Ordering::SeqCst);
                    task_prompt(&buffer, total.saturating_sub(told))
                };
                let bridge = Arc::clone(self);
                let session = session.clone();
                let delegation_id = delegation_id.clone();
                tokio::spawn(async move {
                    bridge.running.fetch_add(1, Ordering::SeqCst);
                    let _running = Running(&bridge.running);
                    let started = bridge
                        .runner
                        .run_with_config(
                            bridge.identity.user_id.clone(),
                            bridge.identity.session_id.clone(),
                            Content::new("user").with_text(message),
                            Some(bridge.run_config()),
                        )
                        .await;
                    if let Err(error) =
                        bridge.finish(&delegation_id, &session, revision, started).await
                    {
                        tracing::warn!(delegation.id = %delegation_id, error.code = %error.code, "muse delegation failed");
                    }
                });
            }
            MuseVoiceEvent::InputTranscriptCompleted { .. }
            | MuseVoiceEvent::OutputTranscriptDone { .. } => {
                let utterance =
                    self.transcript.lock().unwrap_or_else(PoisonError::into_inner).observe(event);
                if let Some(utterance) = utterance
                    && self.running.load(Ordering::SeqCst) > 0
                {
                    let message = Content::new("user").with_text(utterance);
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

    /// The delegations whose runs hold tool calls for approval, oldest first.
    pub fn held(&self) -> Vec<MuseHeldDelegation> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|held| held.delegation.clone())
            .collect()
    }

    /// Decides the calls the delegation `delegation_id` holds and finishes it: the run is
    /// resumed through the runner's held-call path with `approval` for each held call, so no
    /// call is authorized as a new one, and its answer becomes the delegation's result. A call
    /// it holds again lists the delegation in [`held`](Self::held) again.
    ///
    /// # Errors
    ///
    /// `realtime.muse.no_held_delegation` when the delegation holds nothing, such as one
    /// already resumed or dropped by [`stop`](Self::stop); otherwise the run's own failure,
    /// after the voice model was told.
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
                "realtime.muse.no_held_delegation",
                format!(
                    "the delegation '{delegation_id}' holds no tool call; list the held ones with \
                     MuseDelegationBridge::held"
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

    fn run_config(&self) -> RunConfig {
        let mut config = self.runner.run_config().clone();
        if let Some(acting) = &self.acting {
            config.acting = acting.clone();
        }
        config
    }

    /// The session results go to: the latest attached, else `origin`.
    fn session_for(&self, origin: &Arc<MuseVoiceSession>) -> Arc<MuseVoiceSession> {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| origin.clone())
    }

    fn is_current(&self, revision: u64) -> bool {
        self.revision.load(Ordering::SeqCst) == revision
    }

    /// Tells the voice model `note` and has it said once no reply is playing.
    async fn tell(&self, origin: &Arc<MuseVoiceSession>, note: &str) {
        let session = self.session_for(origin);
        if session.instruct(note).await.is_ok() {
            let _ = session.reply_when_idle().await;
        }
    }

    /// Reads a run of the delegation `delegation_id` to its end and reports its outcome: a
    /// hold as waiting for approval, an answer as the delegation's result, a failure as such.
    /// Nothing is reported once the task revision has moved past `revision`.
    async fn finish(
        &self,
        delegation_id: &str,
        origin: &Arc<MuseVoiceSession>,
        revision: u64,
        started: adk_core::Result<EventStream>,
    ) -> adk_core::Result<()> {
        const FAILED: &str = "The delegated task failed. Tell the caller and offer to try again.";
        let mut events = match started {
            Ok(events) => events,
            Err(error) => {
                if self.is_current(revision) {
                    self.tell(origin, FAILED).await;
                }
                return Err(error);
            }
        };
        let mut answer = String::new();
        let mut held = Vec::new();
        while let Some(event) = events.next().await {
            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    if self.is_current(revision) {
                        self.tell(origin, FAILED).await;
                    }
                    return Err(error);
                }
            };
            if let Some(request) = &event.actions.tool_confirmation {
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
            tracing::debug!(delegation.id = %delegation_id, "stale muse delegation result discarded");
            return Ok(());
        }
        if let Some(first) = held.first() {
            let pending = format!(
                "The {} step of the delegated task is waiting for approval. Tell the caller it needs approval before it can finish.",
                first.tool_name
            );
            self.tell(origin, &pending).await;
            let delegation =
                MuseHeldDelegation { delegation_id: delegation_id.to_string(), requests: held };
            let mut kept = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            kept.retain(|held| held.delegation.delegation_id != delegation_id);
            if kept.len() == HELD_MEMORY
                && let Some(dropped) = kept.pop_front()
            {
                tracing::warn!(delegation.id = %dropped.delegation.delegation_id, "too many held muse delegations; the oldest can no longer be resumed");
            }
            kept.push_back(Held { delegation, session: origin.clone() });
            return Ok(());
        }
        let answer = answer.trim();
        if answer.is_empty() {
            self.tell(origin, "The delegated task finished without an answer. Tell the caller and offer to try again.").await;
            return Ok(());
        }
        self.transcript.lock().unwrap_or_else(PoisonError::into_inner).push(
            super::HistoryItem::new(
                HistoryRole::Developer,
                format!("Result of a delegated task: {answer}"),
            ),
        );
        let session = self.session_for(origin);
        session.send_result(delegation_id, answer).await.map_err(|error| {
            AdkError::new(
                ErrorComponent::Realtime,
                ErrorCategory::Unavailable,
                "realtime.muse.result_undelivered",
                format!("the delegated result could not be sent to Muse ({})", error.kind()),
            )
        })
    }
}

/// The run's message: the conversation, since a Muse delegation carries no task text. Only
/// the last `new_messages` are sent when an earlier delegation saw the rest.
fn task_prompt(transcript: &MuseTranscript, new_messages: usize) -> String {
    let seed = transcript.seed();
    let earlier = seed.len().saturating_sub(new_messages);
    let mut prompt = String::from(if earlier == 0 {
        "The voice assistant delegated a task to you. The delegation carries no task text: work out \
         what the caller wants from the conversation below and do it. Answer with a short, verified \
         result the assistant can say aloud.\n\nConversation:\n"
    } else {
        "The voice assistant delegated another task to you. The delegation carries no task text: \
         work out what the caller wants now from the conversation since the previous task, below, \
         and do it; the earlier conversation is in this session's history. Answer with a short, \
         verified result the assistant can say aloud.\n\nConversation since the previous task:\n"
    });
    for message in &seed[earlier..] {
        let speaker = match message.role {
            HistoryRole::User => "caller",
            HistoryRole::Assistant => "assistant",
            HistoryRole::Developer => "note",
        };
        prompt.push_str(speaker);
        prompt.push_str(": ");
        prompt.push_str(&message.text);
        prompt.push('\n');
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::muse::config::HistoryItem;

    #[test]
    fn the_task_prompt_carries_the_conversation_since_the_previous_task() {
        let mut transcript = MuseTranscript::new();
        transcript.push(HistoryItem::new(HistoryRole::User, "Where is order 1042?"));
        transcript.push(HistoryItem::new(HistoryRole::Assistant, "Let me check."));
        let first = task_prompt(&transcript, 2);
        assert!(first.contains("caller: Where is order 1042?\nassistant: Let me check.\n"));
        transcript.push(HistoryItem::new(HistoryRole::User, "And order 7?"));
        let next = task_prompt(&transcript, 1);
        assert!(next.contains("since the previous task"));
        assert!(next.ends_with("caller: And order 7?\n") && !next.contains("1042"));
    }
}
