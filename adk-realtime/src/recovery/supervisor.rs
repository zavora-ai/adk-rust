//! The supervisor's async shell: it reads and writes the current generation, carries out the
//! core's effects outside its lock, and runs recovery attempts as bounded tasks.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use adk_core::{GovernanceControl, ModelCallScope};
use async_trait::async_trait;
use futures::Stream;
use parking_lot::Mutex;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::hook::{
    Attachment, RealtimeRecovery, RecoveryCause, RecoveryContext, RecoveryDecision, RecoverySignal,
    SessionEnd,
};
use super::machine::{
    CallAdmission, Effects, GenerationPhase, Input, RecoveryOutcome, SupervisorCore,
    SupervisorEffect, WriteAdmission, WriteKind,
};
use super::policy::{RecoveryPolicy, jittered};
use crate::audio::{AudioChunk, AudioFormat};
use crate::config::RealtimeConfig;
use crate::error::{RealtimeError, Result};
use crate::events::{ClientEvent, ServerEvent, ToolResponse};
use crate::model::{BoxedModel, RealtimeModel};
use crate::session::{BoxedSession, ContextMutationOutcome, DisconnectReason, RealtimeSession};

/// A snapshot of a supervisor, published on every change.
///
/// # Example
///
/// ```rust
/// use adk_realtime::recovery::{GenerationPhase, RecoverySupervisor};
///
/// fn report(supervisor: &RecoverySupervisor) {
///     let status = supervisor.status();
///     if status.phase == GenerationPhase::Failed {
///         tracing::warn!(recovery.attempt = status.attempt, "realtime session reconnecting");
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RecoveryStatus {
    /// The current generation, from 1; it rises by one with each replacement.
    pub generation: u64,
    /// Rises with every published change.
    pub epoch: u64,
    /// The current generation's phase.
    pub phase: GenerationPhase,
    /// Whether a replacement is being opened.
    pub recovering: bool,
    /// The attempt in progress, from 1; 0 when none.
    pub attempt: u32,
    /// Recoveries so far; planned rotations are not counted.
    pub recoveries: u32,
    /// Why the supervisor stopped, once it has.
    pub outcome: Option<RecoveryOutcome>,
    /// Audio, video and buffer writes dropped while reconnecting.
    pub dropped_writes: u64,
    /// The provider session ID of the current generation.
    pub session_id: String,
}

/// A write that must reach the provider in order, held while the session reconnects.
#[derive(Debug, Clone)]
enum ControlWrite {
    ToolResponse(ToolResponse),
    ToolOutput(ToolResponse),
    Text(String),
    CreateResponse,
    Event(ClientEvent),
}

impl ControlWrite {
    async fn send(&self, session: &dyn RealtimeSession) -> Result<()> {
        match self {
            Self::ToolResponse(response) => session.send_tool_response(response.clone()).await,
            Self::ToolOutput(response) => session.send_tool_output(response.clone()).await,
            Self::Text(text) => session.send_text(text).await,
            Self::CreateResponse => session.create_response().await,
            Self::Event(event) => session.send_event(event.clone()).await,
        }
    }

    fn answer(&self) -> Option<&ToolResponse> {
        match self {
            Self::ToolResponse(response) | Self::ToolOutput(response) => Some(response),
            Self::Text(_) | Self::CreateResponse | Self::Event(_) => None,
        }
    }
}

/// A time-sensitive write, dropped while the session reconnects.
enum MediaWrite<'a> {
    Audio(&'a AudioChunk),
    AudioBase64(&'a str),
    Video { mime_type: &'a str, data: &'a str },
    Commit,
    Clear,
    Interrupt,
    Truncate { item_id: &'a str, content_index: u32, heard: Duration },
    Event(ClientEvent),
}

impl MediaWrite<'_> {
    async fn send(self, session: &dyn RealtimeSession) -> Result<()> {
        match self {
            Self::Audio(chunk) => session.send_audio(chunk).await,
            Self::AudioBase64(audio) => session.send_audio_base64(audio).await,
            Self::Video { mime_type, data } => session.send_video_frame(mime_type, data).await,
            Self::Commit => session.commit_audio().await,
            Self::Clear => session.clear_audio().await,
            Self::Interrupt => session.interrupt().await,
            Self::Truncate { item_id, content_index, heard } => {
                session.truncate_audio(item_id, content_index, heard).await
            }
            Self::Event(event) => session.send_event(event).await,
        }
    }
}

/// Client events that mean nothing to a later generation.
fn is_media_event(event: &ClientEvent) -> bool {
    matches!(
        event,
        ClientEvent::AudioDelta { .. }
            | ClientEvent::InputAudioBufferCommit
            | ClientEvent::InputAudioBufferClear
            | ClientEvent::ResponseCancel
            | ClientEvent::ConversationItemTruncate { .. }
            | ClientEvent::OutputAudioBufferClear
    )
}

/// Errors that mean the transport is gone rather than that the request was wrong.
fn is_transport_error(error: &RealtimeError) -> bool {
    matches!(
        error,
        RealtimeError::ConnectionError(_)
            | RealtimeError::NotConnected
            | RealtimeError::SessionClosed
            | RealtimeError::IoError(_)
            | RealtimeError::Timeout(_)
    )
}

/// Ends no hook can turn into a recovery: governance, money and the request's own faults.
fn is_always_terminal(end: &SessionEnd<'_>) -> bool {
    matches!(
        end,
        SessionEnd::Error(
            RealtimeError::SpendRefused(_)
                | RealtimeError::AuthError(_)
                | RealtimeError::ConfigError(_)
                | RealtimeError::ToolError(_)
                | RealtimeError::OutputBlocked { .. }
                | RealtimeError::AudioFormatError(_)
        )
    )
}

fn decide(hook: &dyn RealtimeRecovery, end: &SessionEnd<'_>) -> RecoveryDecision {
    if is_always_terminal(end) { RecoveryDecision::Terminal } else { hook.classify(end) }
}

fn decision_name(decision: RecoveryDecision) -> &'static str {
    match decision {
        RecoveryDecision::Recover => "recover",
        RecoveryDecision::Terminal => "terminal",
    }
}

type Detach = Box<dyn FnOnce() -> futures::future::BoxFuture<'static, Result<()>> + Send>;

/// The generation the supervisor reads and writes.
struct Slot {
    generation: u64,
    session: Arc<dyn RealtimeSession>,
    detach: Option<Detach>,
    retired: bool,
}

impl Slot {
    fn new(generation: u64, attachment: Attachment) -> Self {
        Self { generation, session: attachment.session, detach: attachment.detach, retired: false }
    }

    /// The slot's retirement, once.
    fn retirement(&mut self) -> Option<Retirement> {
        if self.retired {
            return None;
        }
        self.retired = true;
        Some(Retirement {
            generation: self.generation,
            session: Arc::clone(&self.session),
            detach: self.detach.take(),
        })
    }
}

/// Letting go of a session another generation replaced, or one the supervisor no longer wants.
struct Retirement {
    generation: u64,
    session: Arc<dyn RealtimeSession>,
    detach: Option<Detach>,
}

impl Retirement {
    fn candidate(attachment: Attachment) -> Self {
        Self { generation: 0, session: attachment.session, detach: attachment.detach }
    }

    async fn run(self, timeout: Duration) {
        let finished = match self.detach {
            Some(detach) => tokio::time::timeout(timeout, detach()).await,
            None => tokio::time::timeout(timeout, self.session.close()).await,
        };
        match finished {
            Ok(Ok(())) => {
                tracing::debug!(recovery.generation = self.generation, "retired realtime session");
            }
            Ok(Err(error)) => tracing::debug!(
                recovery.generation = self.generation,
                error.kind = error.kind(),
                "retiring a realtime session failed; it is released"
            ),
            Err(_) => tracing::warn!(
                recovery.generation = self.generation,
                timeout.ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                "retiring a realtime session timed out; it is released"
            ),
        }
    }
}

/// The state the supervisor, its tasks and its handles share.
struct Shared {
    first_session_id: String,
    hook: Arc<dyn RealtimeRecovery>,
    policy: RecoveryPolicy,
    controls: Mutex<Vec<GovernanceControl>>,
    scope: Option<ModelCallScope>,
    model: Option<BoxedModel>,
    config: Mutex<Option<RealtimeConfig>>,
    /// Lock order: the status channel, then `core`, then `slot`, then `ending`. None is held
    /// across an await.
    core: Mutex<SupervisorCore>,
    slot: Mutex<Slot>,
    /// The error the stream ends with once the supervisor stops.
    ending: Mutex<Option<RealtimeError>>,
    /// A generation that returned an error no recovery may follow.
    poisoned: AtomicU64,
    queue: Mutex<VecDeque<ControlWrite>>,
    /// Serializes control writes with the installation of a new generation, so held writes
    /// reach it before any later one.
    write_order: tokio::sync::Mutex<()>,
    status: watch::Sender<RecoveryStatus>,
    dropped: AtomicU64,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Shared {
    fn new(
        first: Attachment,
        hook: Arc<dyn RealtimeRecovery>,
        policy: RecoveryPolicy,
        model: Option<(BoxedModel, RealtimeConfig)>,
        first_generation: u64,
        controls: Vec<GovernanceControl>,
    ) -> Arc<Self> {
        let core = SupervisorCore::new(&policy, hook.preserves_in_flight_calls(), first_generation);
        let first_session_id = first.session_id().to_string();
        let status = RecoveryStatus {
            generation: first_generation,
            epoch: 0,
            phase: GenerationPhase::Open,
            recovering: false,
            attempt: 0,
            recoveries: 0,
            outcome: None,
            dropped_writes: 0,
            session_id: first_session_id.clone(),
        };
        let (model, config) =
            model.map_or((None, None), |(model, config)| (Some(model), Some(config)));
        Arc::new(Self {
            first_session_id,
            hook,
            policy,
            controls: Mutex::new(controls),
            scope: ModelCallScope::current(),
            model,
            config: Mutex::new(config),
            core: Mutex::new(core),
            slot: Mutex::new(Slot::new(first_generation, first)),
            ending: Mutex::new(None),
            poisoned: AtomicU64::new(0),
            queue: Mutex::new(VecDeque::new()),
            write_order: tokio::sync::Mutex::new(()),
            status: watch::Sender::new(status),
            dropped: AtomicU64::new(0),
            tasks: Mutex::new(Vec::new()),
        })
    }

    fn status(&self) -> RecoveryStatus {
        let core = self.core.lock();
        let slot = self.slot.lock();
        RecoveryStatus {
            generation: core.generation(),
            epoch: core.epoch(),
            phase: core.phase(),
            recovering: core.attempting(),
            attempt: core.attempt(),
            recoveries: core.recoveries(),
            outcome: core.stopped(),
            dropped_writes: self.dropped.load(Ordering::Relaxed),
            session_id: slot.session.session_id().to_string(),
        }
    }

    fn publish(&self) {
        // Read under the channel's lock, so a slower publisher never replaces a newer state.
        self.status.send_if_modified(|status| {
            let next = self.status();
            let changed = *status != next;
            *status = next;
            changed
        });
    }

    fn count_dropped(&self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
        self.publish();
    }

    fn is_frozen(&self) -> bool {
        self.controls.lock().iter().any(|control| control.check().is_err())
            || self.scope.as_ref().is_some_and(|scope| scope.check_governance().is_err())
    }

    /// Resolves once one of the supervisor's kill switches is frozen.
    async fn frozen(&self) {
        let controls = self.controls.lock().clone();
        if controls.is_empty() {
            return std::future::pending().await;
        }
        let refusals = controls.iter().map(|control| Box::pin(control.refused()));
        let _ = futures::future::select_all(refusals).await;
    }

    /// Resolves once the supervisor has stopped.
    async fn stopped(&self) {
        let mut status = self.status.subscribe();
        let _ = status.wait_for(|status| status.outcome.is_some()).await;
    }

    /// Resolves once generation `generation` is no longer the open one, bounded by `limit`.
    async fn left(&self, generation: u64, limit: Duration) {
        let mut status = self.status.subscribe();
        let _ = tokio::time::timeout(
            limit,
            status.wait_for(|status| {
                status.generation != generation
                    || status.phase != GenerationPhase::Open
                    || status.outcome.is_some()
            }),
        )
        .await;
    }

    /// Applies `input` and carries out its effects.
    fn apply(self: &Arc<Self>, input: Input) {
        let effects = self.core.lock().apply(input);
        self.carry_out(effects);
    }

    fn carry_out(self: &Arc<Self>, effects: Effects) {
        for effect in effects {
            self.carry_out_one(effect);
        }
    }

    fn carry_out_one(self: &Arc<Self>, effect: SupervisorEffect) {
        match effect {
            SupervisorEffect::BroadcastGeneration { .. } => self.publish(),
            SupervisorEffect::StartAttempt { attempt, delay } => {
                self.spawn(Arc::clone(self).attempt(RecoveryCause::TransportLost, attempt, delay));
            }
            SupervisorEffect::StartRotation => {
                self.spawn(Arc::clone(self).attempt(RecoveryCause::Rotation, 1, Duration::ZERO));
            }
            SupervisorEffect::Stop { outcome } => {
                tracing::info!(
                    session.id = %self.first_session_id,
                    recovery.outcome = outcome.as_str(),
                    "realtime session recovery stopped"
                );
                self.publish();
            }
            SupervisorEffect::CancelPlanned => {
                tracing::debug!(session.id = %self.first_session_id, "planned rotation dropped");
            }
            SupervisorEffect::InstallCandidate { .. }
            | SupervisorEffect::CloseSessionBackground { .. }
            | SupervisorEffect::CloseSessionBlocking { .. }
            | SupervisorEffect::RetireCandidate => {
                // Only a candidate's arrival and a close produce these, and the code holding
                // the sessions involved carries them out.
            }
        }
    }

    fn spawn(&self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        let handle = tokio::spawn(task);
        let mut tasks = self.tasks.lock();
        tasks.retain(|task| !task.is_finished());
        tasks.push(handle);
    }

    fn freeze(self: &Arc<Self>) {
        tracing::warn!(session.id = %self.first_session_id, "a governance freeze stops realtime session recovery");
        self.apply(Input::Frozen);
    }

    /// One attempt at opening the next generation, after `delay`.
    async fn attempt(self: Arc<Self>, cause: RecoveryCause, attempt: u32, delay: Duration) {
        if !delay.is_zero() {
            let wait = jittered(delay, uuid::Uuid::new_v4().as_u128() as u64);
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.stopped() => return,
                () = self.frozen() => return self.freeze(),
            }
        }
        if self.is_frozen() {
            return self.freeze();
        }
        if !self.core.lock().attempting() {
            return;
        }
        if self.hook.requires_detach_before_attach() {
            if cause == RecoveryCause::Rotation {
                // Held so writes made from here on wait for the replacement.
                let _order = self.write_order.lock().await;
                self.apply(Input::RotationDetached);
                if self.core.lock().phase() != GenerationPhase::Failed {
                    return;
                }
            }
            let retirement = self.slot.lock().retirement();
            if let Some(retirement) = retirement {
                retirement.run(self.policy.close_timeout()).await;
            }
        }
        let (generation, previous) = {
            let slot = self.slot.lock();
            (slot.generation, slot.session.session_id().to_string())
        };
        let config = self.config.lock().clone();
        let mut context = RecoveryContext::new(cause, attempt, generation, &previous);
        if let (Some(model), Some(config)) = (self.model.as_deref(), config.as_ref()) {
            context = context.with_model(model, config);
        }
        tracing::info!(
            session.id = %self.first_session_id,
            recovery.cause = cause.as_str(),
            recovery.attempt = attempt,
            recovery.generation = generation,
            "reconnecting realtime session"
        );
        let recover = self.hook.recover(&context);
        let recover = async {
            match self.scope.clone() {
                Some(scope) => scope.within(recover).await,
                None => recover.await,
            }
        };
        let opened = tokio::select! {
            opened = tokio::time::timeout(self.policy.attempt_timeout(), recover) => opened,
            () = self.stopped() => return,
            () = self.frozen() => return self.freeze(),
        };
        match opened {
            Ok(Ok(candidate)) => self.install(candidate).await,
            Ok(Err(error)) => self.attempt_failed(attempt, error),
            Err(_) => self.attempt_failed(
                attempt,
                RealtimeError::Timeout(format!(
                    "a recovery attempt did not open a session within {:?}",
                    self.policy.attempt_timeout()
                )),
            ),
        }
    }

    fn attempt_failed(self: &Arc<Self>, attempt: u32, error: RealtimeError) {
        let decision = decide(self.hook.as_ref(), &SessionEnd::Error(&error));
        tracing::warn!(
            session.id = %self.first_session_id,
            recovery.attempt = attempt,
            recovery.decision = decision_name(decision),
            error.kind = error.kind(),
            "realtime session recovery attempt failed"
        );
        let effects = {
            let mut core = self.core.lock();
            let effects = core.apply(Input::AttemptFailed { decision });
            if core.stopped() == Some(RecoveryOutcome::Terminal)
                && decision == RecoveryDecision::Terminal
            {
                *self.ending.lock() = Some(error);
            }
            effects
        };
        self.carry_out(effects);
    }

    /// Makes `candidate` the current generation, or retires it when the supervisor no longer
    /// wants it, then delivers the writes held meanwhile.
    async fn install(self: &Arc<Self>, candidate: Attachment) {
        if self.is_frozen() {
            self.freeze();
            self.spawn(Retirement::candidate(candidate).run(self.policy.close_timeout()));
            return;
        }
        let _order = self.write_order.lock().await;
        let mut candidate = Some(candidate);
        let (effects, mut replaced, installed) = {
            let mut core = self.core.lock();
            let effects = core.apply(Input::CandidateReady);
            let mut replaced = None;
            let mut installed = None;
            for effect in effects.iter() {
                if let SupervisorEffect::InstallCandidate { generation, .. } = effect
                    && let Some(attachment) = candidate.take()
                {
                    let session = Arc::clone(&attachment.session);
                    let slot = std::mem::replace(
                        &mut *self.slot.lock(),
                        Slot::new(*generation, attachment),
                    );
                    replaced = Some(slot);
                    installed = Some(session);
                    // The loss this replaces no longer ends the stream.
                    self.ending.lock().take();
                }
            }
            (effects, replaced, installed)
        };
        for effect in effects {
            match effect {
                SupervisorEffect::InstallCandidate { generation, retired } => tracing::info!(
                    session.id = %self.first_session_id,
                    recovery.generation = generation,
                    recovery.retired = retired,
                    "realtime session reconnected"
                ),
                SupervisorEffect::CloseSessionBackground { .. } => {
                    if let Some(retirement) = replaced.as_mut().and_then(Slot::retirement) {
                        self.spawn(retirement.run(self.policy.close_timeout()));
                    }
                }
                SupervisorEffect::RetireCandidate => {
                    if let Some(attachment) = candidate.take() {
                        self.spawn(
                            Retirement::candidate(attachment).run(self.policy.close_timeout()),
                        );
                    }
                }
                other => self.carry_out_one(other),
            }
        }
        if let Some(session) = installed {
            self.flush(session.as_ref()).await;
        }
    }

    /// Delivers the held writes to a new generation, in order. Called with `write_order` held.
    async fn flush(&self, session: &dyn RealtimeSession) {
        loop {
            let Some(write) = self.queue.lock().pop_front() else { return };
            match tokio::time::timeout(self.policy.write_timeout(), write.send(session)).await {
                Ok(Ok(())) => {}
                failed => {
                    let kind = match &failed {
                        Ok(Err(error)) => error.kind(),
                        _ => "timeout",
                    };
                    tracing::warn!(
                        session.id = %self.first_session_id,
                        error.kind = kind,
                        "delivering held writes to the reconnected session failed; they wait for the next one"
                    );
                    self.queue.lock().push_front(write);
                    return;
                }
            }
        }
    }

    /// Where a write of `kind` goes, and the generation it would reach.
    fn admit(&self, kind: WriteKind) -> (WriteAdmission, u64, Arc<dyn RealtimeSession>) {
        let core = self.core.lock();
        let slot = self.slot.lock();
        (core.admit_write(kind), slot.generation, Arc::clone(&slot.session))
    }

    fn enqueue(&self, write: ControlWrite) -> Result<()> {
        let mut queue = self.queue.lock();
        if queue.len() >= self.policy.max_queued_writes() {
            return Err(RealtimeError::connection(
                "the realtime session is reconnecting and its write queue is full; retry once \
                 it reopens, or raise RecoveryPolicy::with_max_queued_writes",
            ));
        }
        queue.push_back(write);
        Ok(())
    }

    fn answered(self: &Arc<Self>, write: &ControlWrite) {
        if let Some(response) = write.answer() {
            self.apply(Input::CallAnswered {
                call_id: response.call_id.clone(),
                output: response.output.clone(),
            });
        }
    }

    /// Sends a write that must reach the provider in order: forwarded while the generation
    /// is open, held while it reconnects.
    async fn control(self: &Arc<Self>, write: ControlWrite) -> Result<()> {
        let mut failure: Option<(u64, RealtimeError)> = None;
        loop {
            let order = self.write_order.lock().await;
            let (admission, generation, session) = self.admit(WriteKind::Control);
            match admission {
                WriteAdmission::Forward => {
                    if let Some((failed, error)) = failure.take() {
                        // One retry, and only on the generation that replaced the failed one.
                        if failed == generation {
                            return Err(error);
                        }
                    }
                    let sent = tokio::time::timeout(
                        self.policy.write_timeout(),
                        write.send(session.as_ref()),
                    )
                    .await;
                    let error = match sent {
                        Ok(Ok(())) => {
                            drop(order);
                            self.answered(&write);
                            return Ok(());
                        }
                        Ok(Err(error)) if !is_transport_error(&error) => return Err(error),
                        Ok(Err(error)) => error,
                        Err(_) => RealtimeError::Timeout(format!(
                            "a write to the realtime session did not finish within {:?}",
                            self.policy.write_timeout()
                        )),
                    };
                    if self.core.lock().stopped().is_some() {
                        return Err(error);
                    }
                    drop(order);
                    // The transport's loss reached the write before the reader: wait, bounded,
                    // for the reader to see it.
                    self.left(generation, self.policy.write_timeout()).await;
                    failure = Some((generation, error));
                }
                WriteAdmission::Queue => {
                    self.enqueue(write.clone())?;
                    drop(order);
                    self.answered(&write);
                    return Ok(());
                }
                WriteAdmission::Drop | WriteAdmission::Refuse => {
                    return Err(failure.map_or(RealtimeError::SessionClosed, |(_, error)| error));
                }
            }
        }
    }

    /// Sends a time-sensitive write: forwarded while the generation is open, dropped while it
    /// reconnects.
    async fn media(&self, write: MediaWrite<'_>) -> Result<()> {
        let (admission, _, session) = self.admit(WriteKind::Media);
        match admission {
            WriteAdmission::Forward => {
                match tokio::time::timeout(
                    self.policy.write_timeout(),
                    write.send(session.as_ref()),
                )
                .await
                {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(error))
                        if !is_transport_error(&error) || self.core.lock().stopped().is_some() =>
                    {
                        Err(error)
                    }
                    Ok(Err(_)) | Err(_) => {
                        self.count_dropped();
                        Ok(())
                    }
                }
            }
            WriteAdmission::Queue | WriteAdmission::Drop => {
                self.count_dropped();
                Ok(())
            }
            WriteAdmission::Refuse => Err(RealtimeError::SessionClosed),
        }
    }

    /// Applies the hook's observation and the call ledger to one event. `None` when the event
    /// is a replay the caller must not see.
    ///
    /// Synchronous, so a caller that drops `next_event` mid-read loses nothing: the answer to
    /// a replayed call is sent by a task of its own.
    fn deliver(self: &Arc<Self>, event: ServerEvent) -> Option<ServerEvent> {
        if let Some(RecoverySignal::RotationRequested { time_left }) = self.hook.observe(&event) {
            tracing::info!(
                session.id = %self.first_session_id,
                rotation.time_left_ms =
                    time_left.map(|left| u64::try_from(left.as_millis()).unwrap_or(u64::MAX)),
                "provider requested a realtime session rotation"
            );
            self.apply(Input::RotationRequested);
        }
        if let ServerEvent::FunctionCallDone { call_id, .. } = &event {
            let admission = self.core.lock().admit_call(call_id);
            match admission {
                CallAdmission::Deliver => {}
                CallAdmission::Duplicate => {
                    tracing::debug!(tool.call_id = %call_id, "replayed tool call still running; suppressed");
                    return None;
                }
                CallAdmission::Reanswer(output) => {
                    tracing::debug!(tool.call_id = %call_id, "replayed tool call answered again");
                    let response = ToolResponse { call_id: call_id.clone(), output };
                    let shared = Arc::clone(self);
                    self.spawn(async move {
                        let call_id = response.call_id.clone();
                        if let Err(error) =
                            shared.control(ControlWrite::ToolResponse(response)).await
                        {
                            tracing::warn!(
                                tool.call_id = %call_id,
                                error.kind = error.kind(),
                                "answering a replayed tool call failed"
                            );
                        }
                    });
                    return None;
                }
            }
        } else if matches!(event, ServerEvent::ResponseDone { .. }) {
            self.apply(Input::ResponseDone);
        } else if matches!(
            event,
            ServerEvent::ResponseCreated { .. }
                | ServerEvent::OutputItemAdded { .. }
                | ServerEvent::AudioDelta { .. }
                | ServerEvent::TextDelta { .. }
                | ServerEvent::TranscriptDelta { .. }
                | ServerEvent::FunctionCallDelta { .. }
        ) {
            self.apply(Input::Activity);
        }
        Some(event)
    }

    /// Records that generation `generation` ended, classified as `decision`, and carries out
    /// what follows. `error` is the stream's end should recovery stop.
    fn ended(
        self: &Arc<Self>,
        generation: u64,
        decision: RecoveryDecision,
        close_code: Option<u16>,
        error: Option<RealtimeError>,
    ) {
        let decision = if self.poisoned.load(Ordering::Acquire) == generation {
            RecoveryDecision::Terminal
        } else {
            decision
        };
        tracing::info!(
            session.id = %self.first_session_id,
            recovery.generation = generation,
            recovery.decision = decision_name(decision),
            close.code = close_code,
            error.kind = error.as_ref().map(RealtimeError::kind),
            "realtime session transport ended"
        );
        let effects = {
            let mut core = self.core.lock();
            let open = core.generation() == generation && core.phase() == GenerationPhase::Open;
            let effects = core.apply(Input::ReaderEnded { generation, decision });
            if open {
                *self.ending.lock() = error;
            }
            effects
        };
        self.carry_out(effects);
    }
}

/// Supervises one realtime session and recovers it through a provider's
/// [`RealtimeRecovery`] hook within a [`RecoveryPolicy`].
///
/// It implements [`RealtimeSession`], so it stands wherever the session it supervises did.
/// Each provider session it reads is a *generation*; when one ends and the hook classifies
/// the end as recoverable, the supervisor opens the next and carries on reading it.
///
/// | Preserved across a recovery | How |
/// |-----------------------------|-----|
/// | The session ID callers see | [`session_id`](RealtimeSession::session_id) stays the first generation's |
/// | Tool calls in flight | Their outputs reach the next generation under their original call IDs; a replayed call is never delivered twice — suppressed while it runs, answered again with its recorded output once answered |
/// | Tool outputs, text and response requests | Held (bounded) while reconnecting and delivered in order |
/// | Metering and spend caps | Each attempt runs in the [`ModelCallScope`](adk_core::ModelCallScope) current when the supervisor was created; a [`RealtimeRunner`](crate::RealtimeRunner)'s meter sits above the supervisor and is never reset |
/// | Governance | A frozen kill switch stops recovery; spend, auth, config and tool errors are never recovered |
///
/// | Not preserved | Why |
/// |---------------|-----|
/// | Audio, video and buffer writes made while reconnecting | Dropped and counted in [`RecoveryStatus::dropped_writes`]: speech that reached no session cannot be replayed into a later one |
/// | Events the old transport had not delivered | Gone with the transport; a provider that replays them (GPT-Live sideband) replays them to the new generation |
///
/// Without a supervisor nothing is recovered, as before.
///
/// # Example
///
/// ```rust,no_run
/// use std::sync::Arc;
///
/// use adk_realtime::recovery::{RealtimeRecovery, RecoveryPolicy, RecoverySupervisor};
/// use adk_realtime::{BoxedModel, RealtimeConfig, RealtimeSession, Result};
///
/// async fn talk(model: BoxedModel, hook: Arc<dyn RealtimeRecovery>) -> Result<()> {
///     let session =
///         RecoverySupervisor::connect(model, RealtimeConfig::default(), hook, RecoveryPolicy::new())
///             .await?;
///     session.send_text("Hello").await?;
///     session.create_response().await?;
///     while let Some(event) = session.next_event().await {
///         let _event = event?;
///     }
///     Ok(())
/// }
/// ```
pub struct RecoverySupervisor {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for RecoverySupervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoverySupervisor").field("status", &self.shared.status()).finish()
    }
}

impl RecoverySupervisor {
    /// Supervises `first`, a session already opened. The hook's
    /// [`RecoveryContext`] carries no model, so the hook reattaches on its own — as
    /// [`LiveSidebandRecovery`](super::LiveSidebandRecovery) does.
    ///
    /// Recovery attempts run in the [`ModelCallScope`](adk_core::ModelCallScope) current when
    /// this is called.
    pub fn new(first: Attachment, hook: Arc<dyn RealtimeRecovery>, policy: RecoveryPolicy) -> Self {
        Self { shared: Shared::new(first, hook, policy, None, 1, Vec::new()) }
    }

    /// Connects `model` with `config` and supervises the session. The hook's
    /// [`RecoveryContext`] carries both, so it can reconnect the same model.
    ///
    /// # Errors
    ///
    /// The model's error when the first connection fails; it is not retried.
    pub async fn connect(
        model: BoxedModel,
        config: RealtimeConfig,
        hook: Arc<dyn RealtimeRecovery>,
        policy: RecoveryPolicy,
    ) -> Result<Self> {
        let session = model.connect(config.clone()).await?;
        Ok(Self {
            shared: Shared::new(session.into(), hook, policy, Some((model, config)), 1, Vec::new()),
        })
    }

    /// Stops recovery while `control` is frozen: no attempt starts, and one in progress is
    /// abandoned.
    #[must_use]
    pub fn with_governance(self, control: GovernanceControl) -> Self {
        {
            let mut controls = self.shared.controls.lock();
            if !controls.iter().any(|existing| existing.same_as(&control)) {
                controls.push(control);
            }
        }
        self
    }

    /// The supervisor's state now.
    pub fn status(&self) -> RecoveryStatus {
        self.shared.status()
    }

    /// A handle that reads the supervisor's state and asks for a planned rotation.
    pub fn handle(&self) -> RecoveryHandle {
        RecoveryHandle { target: Arc::new(Mutex::new(Arc::downgrade(&self.shared))) }
    }
}

impl Drop for RecoverySupervisor {
    fn drop(&mut self) {
        for task in self.shared.tasks.lock().drain(..) {
            task.abort();
        }
    }
}

/// Clears a pending graceful end unless the close it waits for completes.
struct EndGuard {
    shared: Arc<Shared>,
    generation: u64,
    armed: bool,
}

impl EndGuard {
    fn complete(mut self) {
        self.armed = false;
        self.shared.apply(Input::GracefulEndCompleted { generation: self.generation });
    }
}

impl Drop for EndGuard {
    fn drop(&mut self) {
        if self.armed {
            {
                let mut slot = self.shared.slot.lock();
                if slot.generation == self.generation {
                    slot.retired = false;
                }
            }
            self.shared.apply(Input::GracefulEndAborted { generation: self.generation });
        }
    }
}

#[async_trait]
impl RealtimeSession for RecoverySupervisor {
    /// The first generation's session ID, for the supervisor's whole life.
    fn session_id(&self) -> &str {
        &self.shared.first_session_id
    }

    fn is_connected(&self) -> bool {
        let core = self.shared.core.lock();
        core.phase() == GenerationPhase::Open && self.shared.slot.lock().session.is_connected()
    }

    fn disconnect_reason(&self) -> Option<DisconnectReason> {
        self.shared.slot.lock().session.disconnect_reason()
    }

    async fn send_audio(&self, audio: &AudioChunk) -> Result<()> {
        self.shared.media(MediaWrite::Audio(audio)).await
    }

    async fn send_audio_base64(&self, audio_base64: &str) -> Result<()> {
        self.shared.media(MediaWrite::AudioBase64(audio_base64)).await
    }

    async fn send_text(&self, text: &str) -> Result<()> {
        self.shared.control(ControlWrite::Text(text.to_string())).await
    }

    async fn send_video_frame(&self, mime_type: &str, data_base64: &str) -> Result<()> {
        self.shared.media(MediaWrite::Video { mime_type, data: data_base64 }).await
    }

    async fn send_tool_response(&self, response: ToolResponse) -> Result<()> {
        self.shared.control(ControlWrite::ToolResponse(response)).await
    }

    async fn send_tool_output(&self, response: ToolResponse) -> Result<()> {
        self.shared.control(ControlWrite::ToolOutput(response)).await
    }

    async fn commit_audio(&self) -> Result<()> {
        self.shared.media(MediaWrite::Commit).await
    }

    async fn clear_audio(&self) -> Result<()> {
        self.shared.media(MediaWrite::Clear).await
    }

    async fn create_response(&self) -> Result<()> {
        self.shared.control(ControlWrite::CreateResponse).await
    }

    async fn interrupt(&self) -> Result<()> {
        self.shared.media(MediaWrite::Interrupt).await
    }

    async fn truncate_audio(
        &self,
        item_id: &str,
        content_index: u32,
        heard: Duration,
    ) -> Result<()> {
        self.shared.media(MediaWrite::Truncate { item_id, content_index, heard }).await
    }

    async fn send_event(&self, event: ClientEvent) -> Result<()> {
        if is_media_event(&event) {
            self.shared.media(MediaWrite::Event(event)).await
        } else {
            self.shared.control(ControlWrite::Event(event)).await
        }
    }

    async fn next_event(&self) -> Option<Result<ServerEvent>> {
        let shared = &self.shared;
        loop {
            let (stopped, phase, generation, session) = {
                let core = shared.core.lock();
                let slot = shared.slot.lock();
                (core.stopped(), core.phase(), slot.generation, Arc::clone(&slot.session))
            };
            if stopped.is_some() {
                return shared.ending.lock().take().map(Err);
            }
            if !matches!(phase, GenerationPhase::Open | GenerationPhase::GracefulEndPending) {
                // Reconnecting: wait for the next generation or the end.
                let mut status = shared.status.subscribe();
                let _ = status
                    .wait_for(|status| status.generation != generation || status.outcome.is_some())
                    .await;
                continue;
            }
            let mut status = shared.status.subscribe();
            let read = tokio::select! {
                read = session.next_event() => read,
                _ = status.wait_for(|status| status.generation != generation || status.outcome.is_some()) => continue,
            };
            match read {
                Some(Ok(event)) => {
                    if let Some(event) = shared.deliver(event) {
                        return Some(Ok(event));
                    }
                }
                Some(Err(error)) => {
                    let decision = decide(shared.hook.as_ref(), &SessionEnd::Error(&error));
                    if decision == RecoveryDecision::Terminal {
                        // Delivered as the session would deliver it; the generation's end,
                        // when it follows, is not recovered.
                        shared.poisoned.store(generation, Ordering::Release);
                        return Some(Err(error));
                    }
                    shared.ended(generation, decision, None, Some(error));
                }
                None => {
                    let reason = session.disconnect_reason();
                    let decision = decide(
                        shared.hook.as_ref(),
                        &SessionEnd::Closed { reason: reason.as_ref() },
                    );
                    shared.ended(generation, decision, reason.and_then(|reason| reason.code), None);
                }
            }
        }
    }

    fn events(&self) -> Pin<Box<dyn Stream<Item = Result<ServerEvent>> + Send + '_>> {
        Box::pin(async_stream::stream! {
            while let Some(event) = self.next_event().await {
                yield event;
            }
        })
    }

    /// Ends the session: the current generation's own `close`, bounded by
    /// [`RecoveryPolicy::close_timeout`]. A close that fails reopens the generation; one that
    /// times out ends it anyway. During recovery it stops recovering.
    async fn close(&self) -> Result<()> {
        let shared = &self.shared;
        let effects = {
            let mut core = shared.core.lock();
            let effects = core.apply(Input::GracefulEndRequested);
            if core.stopped() == Some(RecoveryOutcome::Closed) {
                shared.ending.lock().take();
            }
            effects
        };
        let blocking = effects.iter().find_map(|effect| match effect {
            SupervisorEffect::CloseSessionBlocking { generation } => Some(*generation),
            _ => None,
        });
        shared.carry_out(effects);
        let Some(generation) = blocking else {
            if shared.core.lock().stopped().is_some() {
                // Stopped already: let go of the generation that ended, once.
                let retirement = shared.slot.lock().retirement();
                if let Some(Retirement { session, .. }) = retirement {
                    let _ =
                        tokio::time::timeout(shared.policy.close_timeout(), session.close()).await;
                }
            }
            return Ok(());
        };
        let session = {
            let mut slot = shared.slot.lock();
            slot.retired = true;
            Arc::clone(&slot.session)
        };
        let guard = EndGuard { shared: Arc::clone(shared), generation, armed: true };
        match tokio::time::timeout(shared.policy.close_timeout(), session.close()).await {
            Ok(Ok(())) => {
                guard.complete();
                Ok(())
            }
            Ok(Err(error)) => {
                // The armed guard reopens the generation.
                drop(guard);
                Err(error)
            }
            Err(_) => {
                tracing::warn!(
                    session.id = %shared.first_session_id,
                    "the realtime session did not close in time; it is ended anyway"
                );
                guard.complete();
                Ok(())
            }
        }
    }

    async fn mutate_context(&self, config: RealtimeConfig) -> Result<ContextMutationOutcome> {
        let shared = &self.shared;
        let _order = shared.write_order.lock().await;
        let (admission, _, session) = shared.admit(WriteKind::Control);
        match admission {
            WriteAdmission::Forward => {
                let outcome = session.mutate_context(config.clone()).await?;
                if matches!(outcome, ContextMutationOutcome::Applied) {
                    let mut stored = shared.config.lock();
                    if stored.is_some() {
                        *stored = Some(config);
                    }
                }
                Ok(outcome)
            }
            WriteAdmission::Queue | WriteAdmission::Drop => Err(RealtimeError::NotConnected),
            WriteAdmission::Refuse => Err(RealtimeError::SessionClosed),
        }
    }
}

/// Reads a supervisor's state and asks it for a planned rotation, without owning it.
///
/// A [`RecoveringModel`]'s handle follows the latest session the model connected, so a
/// [`RealtimeRunner`](crate::RealtimeRunner) that reconnects keeps one handle.
///
/// # Example
///
/// ```rust
/// use adk_realtime::recovery::RecoveryHandle;
///
/// fn rotate_before_maintenance(handle: &RecoveryHandle) {
///     if !handle.rotate() {
///         tracing::debug!("no open realtime session to rotate");
///     }
/// }
/// ```
#[derive(Clone)]
pub struct RecoveryHandle {
    target: Arc<Mutex<Weak<Shared>>>,
}

impl std::fmt::Debug for RecoveryHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryHandle").field("status", &self.status()).finish()
    }
}

impl RecoveryHandle {
    fn shared(&self) -> Option<Arc<Shared>> {
        self.target.lock().upgrade()
    }

    /// The supervised session's state, while it exists.
    pub fn status(&self) -> Option<RecoveryStatus> {
        self.shared().map(|shared| shared.status())
    }

    /// A receiver that sees every published change, while the session exists.
    pub fn watch(&self) -> Option<watch::Receiver<RecoveryStatus>> {
        self.shared().map(|shared| shared.status.subscribe())
    }

    /// Asks for a planned rotation: a new generation is opened once the session is idle.
    /// Returns whether an open session took the request.
    pub fn rotate(&self) -> bool {
        let Some(shared) = self.shared() else { return false };
        if shared.core.lock().phase() != GenerationPhase::Open {
            return false;
        }
        shared.apply(Input::RotationRequested);
        true
    }
}

/// A [`RealtimeModel`] whose sessions are supervised: each `connect` returns a
/// [`RecoverySupervisor`] over the inner model's session.
///
/// [`RealtimeRunnerBuilder::recovery`](crate::runner::RealtimeRunnerBuilder::recovery) wraps
/// the runner's model in one; build one yourself to supervise sessions outside a runner.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
///
/// use adk_realtime::recovery::{RealtimeRecovery, RecoveringModel, RecoveryPolicy};
/// use adk_realtime::BoxedModel;
///
/// fn supervised(model: BoxedModel, hook: Arc<dyn RealtimeRecovery>) -> BoxedModel {
///     Arc::new(RecoveringModel::new(model, hook, RecoveryPolicy::new()))
/// }
/// ```
pub struct RecoveringModel {
    inner: BoxedModel,
    hook: Arc<dyn RealtimeRecovery>,
    policy: RecoveryPolicy,
    controls: Vec<GovernanceControl>,
    latest: Arc<Mutex<Weak<Shared>>>,
}

impl std::fmt::Debug for RecoveringModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveringModel")
            .field("provider", &self.inner.provider())
            .field("model_id", &self.inner.model_id())
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl RecoveringModel {
    /// Supervises every session `inner` connects, recovering through `hook` within `policy`.
    pub fn new(inner: BoxedModel, hook: Arc<dyn RealtimeRecovery>, policy: RecoveryPolicy) -> Self {
        Self {
            inner,
            hook,
            policy,
            controls: Vec::new(),
            latest: Arc::new(Mutex::new(Weak::new())),
        }
    }

    /// Stops recovery while `control` is frozen.
    #[must_use]
    pub fn with_governance(mut self, control: GovernanceControl) -> Self {
        if !self.controls.iter().any(|existing| existing.same_as(&control)) {
            self.controls.push(control);
        }
        self
    }

    /// A handle that follows the latest session this model connected.
    pub fn handle(&self) -> RecoveryHandle {
        RecoveryHandle { target: Arc::clone(&self.latest) }
    }

    /// The bounds sessions are recovered within.
    pub fn policy(&self) -> &RecoveryPolicy {
        &self.policy
    }
}

#[async_trait]
impl RealtimeModel for RecoveringModel {
    fn provider(&self) -> &str {
        self.inner.provider()
    }

    fn model_id(&self) -> &str {
        self.inner.model_id()
    }

    fn supports_realtime(&self) -> bool {
        self.inner.supports_realtime()
    }

    fn answers_on_its_own(&self) -> bool {
        self.inner.answers_on_its_own()
    }

    fn supported_input_formats(&self) -> Vec<AudioFormat> {
        self.inner.supported_input_formats()
    }

    fn supported_output_formats(&self) -> Vec<AudioFormat> {
        self.inner.supported_output_formats()
    }

    fn available_voices(&self) -> Vec<&str> {
        self.inner.available_voices()
    }

    async fn connect(&self, config: RealtimeConfig) -> Result<BoxedSession> {
        let session = self.inner.connect(config.clone()).await?;
        // Generations keep rising across the sessions one model connects.
        let first_generation = self
            .latest
            .lock()
            .upgrade()
            .map_or(1, |previous| previous.core.lock().generation() + 1);
        let shared = Shared::new(
            session.into(),
            Arc::clone(&self.hook),
            self.policy.clone(),
            Some((Arc::clone(&self.inner), config)),
            first_generation,
            self.controls.clone(),
        );
        *self.latest.lock() = Arc::downgrade(&shared);
        Ok(Box::new(RecoverySupervisor { shared }))
    }
}
