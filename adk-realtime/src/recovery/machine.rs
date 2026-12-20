//! The supervisor's pure core.
//!
//! Every transition runs synchronously under one lock and returns the [`SupervisorEffect`]s
//! the async shell carries out after releasing it. Nothing here awaits, spawns or reads a
//! clock, so the laws the property tests state hold for any interleaving the shell produces.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use serde_json::Value;

use super::hook::RecoveryDecision;
use super::policy::RecoveryPolicy;

/// Tool calls whose state the supervisor remembers, oldest answered dropped first.
pub(crate) const CALL_MEMORY: usize = 128;

/// The phase of one generation: one provider session the supervisor reads and writes.
///
/// | Phase | Writes | Leaves for |
/// |-------|--------|------------|
/// | `Open` | reach the provider | `GracefulEndPending`, `Failed` |
/// | `GracefulEndPending` | refused | `GracefulEnded` once the close completes or the stream ends; `Open` when the close fails or is dropped |
/// | `GracefulEnded` | refused | nothing: absorbing |
/// | `Failed` | held or dropped while recovering, then refused | nothing for this generation: recovery opens a new one |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GenerationPhase {
    /// Reads and writes reach the provider.
    Open,
    /// The caller asked to end the session and the provider close is in progress.
    GracefulEndPending,
    /// The session ended on request.
    GracefulEnded,
    /// The transport was lost or the provider ended the session.
    Failed,
}

impl GenerationPhase {
    /// Whether the generation can never change phase again.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::GracefulEnded | Self::Failed)
    }

    /// Whether writes reach the provider.
    pub fn admits_writes(self) -> bool {
        matches!(self, Self::Open)
    }

    /// The phase as a fixed name, for logs and metrics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::GracefulEndPending => "graceful_end_pending",
            Self::GracefulEnded => "graceful_ended",
            Self::Failed => "failed",
        }
    }
}

/// Why a supervisor stopped. Once set it never changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RecoveryOutcome {
    /// The session was closed on request.
    Closed,
    /// The provider ended the session, or an error was terminal; nothing was retried.
    Terminal,
    /// Recovery reached the policy's bound on attempts or recoveries.
    Exhausted,
    /// A governance kill switch was frozen, which stops recovery.
    Frozen,
    /// Tool calls were in flight on a transport whose replacement would not expect their
    /// outputs, so the loss was not recovered.
    CallsInFlight,
}

impl RecoveryOutcome {
    /// The outcome as a fixed name, for logs and metrics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Terminal => "terminal",
            Self::Exhausted => "exhausted",
            Self::Frozen => "frozen",
            Self::CallsInFlight => "calls_in_flight",
        }
    }
}

/// What the supervisor is doing beside reading the current generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Recovery {
    /// Nothing.
    Idle,
    /// Replacing a failed generation; `attempt` counts from 1.
    Recovering { attempt: u32 },
    /// A planned rotation waits for the session to go idle.
    RotationPlanned,
    /// A planned rotation is opening its replacement while the current generation is open.
    Rotating,
    /// Stopped for good.
    Stopped(RecoveryOutcome),
}

/// One event the shell reports to the core.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Input {
    /// The event stream of `generation` ended, classified as `decision`.
    ReaderEnded { generation: u64, decision: RecoveryDecision },
    /// The caller asked to end the session.
    GracefulEndRequested,
    /// The provider close of `generation` completed (or ran out of time).
    GracefulEndCompleted { generation: u64 },
    /// The provider close of `generation` failed or was dropped.
    GracefulEndAborted { generation: u64 },
    /// The provider or the caller asked for a planned rotation.
    RotationRequested,
    /// A rotation that detaches first is letting go of the open generation.
    RotationDetached,
    /// A recovery attempt failed, classified as `decision`.
    AttemptFailed { decision: RecoveryDecision },
    /// A recovery attempt opened a replacement.
    CandidateReady,
    /// A governance kill switch is frozen.
    Frozen,
    /// An output event: a response is in progress.
    Activity,
    /// A response completed.
    ResponseDone,
    /// The tool call's output was sent or queued.
    CallAnswered { call_id: String, output: Value },
}

/// A command the shell carries out after the core's lock is released.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SupervisorEffect {
    /// Publish the state to watchers.
    BroadcastGeneration { generation: u64, phase: GenerationPhase, epoch: u64 },
    /// Wait `delay`, then make attempt `attempt`.
    StartAttempt { attempt: u32, delay: Duration },
    /// Open a rotation's replacement now.
    StartRotation,
    /// Make the candidate generation `generation`, replacing `retired`, and deliver the
    /// writes held meanwhile.
    InstallCandidate { generation: u64, retired: u64 },
    /// Retire generation `generation` without waiting: a newer one took over.
    CloseSessionBackground { generation: u64 },
    /// Close generation `generation` and wait, bounded: the caller asked to end.
    CloseSessionBlocking { generation: u64 },
    /// Close the candidate an attempt opened: the supervisor no longer wants it.
    RetireCandidate,
    /// A planned rotation was dropped.
    CancelPlanned,
    /// The supervisor stopped with `outcome`.
    Stop { outcome: RecoveryOutcome },
}

/// The effects of one transition, in the order the shell carries them out.
#[must_use = "the shell carries out every effect a transition returns"]
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Effects(Vec<SupervisorEffect>);

impl Effects {
    fn push(&mut self, effect: SupervisorEffect) {
        self.0.push(effect);
    }

    /// The effects, in order.
    pub(crate) fn iter(&self) -> std::slice::Iter<'_, SupervisorEffect> {
        self.0.iter()
    }
}

impl IntoIterator for Effects {
    type Item = SupervisorEffect;
    type IntoIter = std::vec::IntoIter<SupervisorEffect>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

/// Where a write goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteAdmission {
    /// To the current generation.
    Forward,
    /// Held until the replacement is installed.
    Queue,
    /// Dropped: time-sensitive input that means nothing to a later generation.
    Drop,
    /// Refused: the session ended.
    Refuse,
}

/// What a write is, for admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteKind {
    /// Must reach the provider in order: tool outputs, text, response requests.
    Control,
    /// Audio, video and buffer controls, dropped while reconnecting.
    Media,
}

/// What the supervisor does with a tool call the provider issued.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CallAdmission {
    /// A new call: deliver it.
    Deliver,
    /// A replay of a call still running: suppress it, so it is neither authorized nor run
    /// again.
    Duplicate,
    /// A replay of an answered call: send the recorded output again under its call ID.
    Reanswer(Value),
}

#[derive(Debug, Clone, PartialEq)]
enum CallState {
    InFlight,
    Answered(Value),
}

/// The tool calls the session issued, by call ID; bounded.
#[derive(Debug, Default)]
pub(crate) struct CallLedger {
    order: VecDeque<String>,
    calls: HashMap<String, CallState>,
}

impl CallLedger {
    fn admit(&mut self, call_id: &str) -> CallAdmission {
        // A provider that sends no call ID cannot be told apart from itself.
        if call_id.is_empty() {
            return CallAdmission::Deliver;
        }
        match self.calls.get(call_id) {
            Some(CallState::InFlight) => CallAdmission::Duplicate,
            Some(CallState::Answered(output)) => CallAdmission::Reanswer(output.clone()),
            None => {
                self.insert(call_id, CallState::InFlight);
                CallAdmission::Deliver
            }
        }
    }

    fn answer(&mut self, call_id: &str, output: Value) {
        if call_id.is_empty() {
            return;
        }
        if let Some(state) = self.calls.get_mut(call_id) {
            *state = CallState::Answered(output);
        } else {
            self.insert(call_id, CallState::Answered(output));
        }
    }

    fn insert(&mut self, call_id: &str, state: CallState) {
        if self.calls.len() >= CALL_MEMORY {
            // The oldest answered call goes first; only a ledger of calls all still running
            // drops one of those.
            let position = self
                .order
                .iter()
                .position(|id| matches!(self.calls.get(id), Some(CallState::Answered(_))))
                .unwrap_or(0);
            if let Some(evicted) = self.order.remove(position) {
                self.calls.remove(&evicted);
            }
        }
        self.order.push_back(call_id.to_string());
        self.calls.insert(call_id.to_string(), state);
    }

    pub(crate) fn in_flight(&self) -> usize {
        self.calls.values().filter(|state| matches!(state, CallState::InFlight)).count()
    }
}

/// What watchers see; a change to it advances the epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Observable {
    generation: u64,
    phase: GenerationPhase,
    recovery: Recovery,
    recoveries: u32,
}

/// The supervisor's state and its transitions.
#[derive(Debug)]
pub(crate) struct SupervisorCore {
    max_attempts: u32,
    max_recoveries: u32,
    policy: RecoveryPolicy,
    preserves_calls: bool,
    generation: u64,
    epoch: u64,
    phase: GenerationPhase,
    recovery: Recovery,
    recoveries: u32,
    /// Whether the replacement in progress is a planned rotation, which is not counted.
    planned: bool,
    /// How many times a rotation's candidate arrived while the session was busy.
    deferrals: u32,
    /// Whether a response is in progress.
    active: bool,
    calls: CallLedger,
}

impl SupervisorCore {
    /// A core whose first generation is `first_generation`, open.
    pub(crate) fn new(
        policy: &RecoveryPolicy,
        preserves_calls: bool,
        first_generation: u64,
    ) -> Self {
        Self {
            max_attempts: policy.max_attempts(),
            max_recoveries: policy.max_recoveries(),
            policy: policy.clone(),
            preserves_calls,
            generation: first_generation,
            epoch: 0,
            phase: GenerationPhase::Open,
            recovery: Recovery::Idle,
            recoveries: 0,
            planned: false,
            deferrals: 0,
            active: false,
            calls: CallLedger::default(),
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn phase(&self) -> GenerationPhase {
        self.phase
    }

    pub(crate) fn recoveries(&self) -> u32 {
        self.recoveries
    }

    /// The outcome, once stopped.
    pub(crate) fn stopped(&self) -> Option<RecoveryOutcome> {
        match self.recovery {
            Recovery::Stopped(outcome) => Some(outcome),
            Recovery::Idle
            | Recovery::Recovering { .. }
            | Recovery::RotationPlanned
            | Recovery::Rotating => None,
        }
    }

    /// Whether an attempt is wanted or running.
    pub(crate) fn attempting(&self) -> bool {
        matches!(self.recovery, Recovery::Recovering { .. } | Recovery::Rotating)
    }

    /// The attempt in progress, 0 when none.
    pub(crate) fn attempt(&self) -> u32 {
        match self.recovery {
            Recovery::Recovering { attempt } => attempt,
            Recovery::Rotating => 1,
            Recovery::Idle | Recovery::RotationPlanned | Recovery::Stopped(_) => 0,
        }
    }

    /// Where a write of `kind` goes. Only an open generation takes writes.
    pub(crate) fn admit_write(&self, kind: WriteKind) -> WriteAdmission {
        match (self.phase, self.recovery) {
            (GenerationPhase::Open, _) => WriteAdmission::Forward,
            (GenerationPhase::Failed, Recovery::Recovering { .. }) => match kind {
                WriteKind::Control => WriteAdmission::Queue,
                WriteKind::Media => WriteAdmission::Drop,
            },
            (
                GenerationPhase::GracefulEndPending
                | GenerationPhase::GracefulEnded
                | GenerationPhase::Failed,
                _,
            ) => WriteAdmission::Refuse,
        }
    }

    /// Admits tool call `call_id`, which counts as activity.
    pub(crate) fn admit_call(&mut self, call_id: &str) -> CallAdmission {
        if self.phase == GenerationPhase::Open {
            self.active = true;
        }
        self.calls.admit(call_id)
    }

    /// Applies `input`, returning the effects to carry out.
    pub(crate) fn apply(&mut self, input: Input) -> Effects {
        let before = self.observable();
        let mut effects = Effects::default();
        match input {
            Input::ReaderEnded { generation, decision } => {
                self.reader_ended(generation, decision, &mut effects);
            }
            Input::GracefulEndRequested => self.graceful_end_requested(&mut effects),
            Input::GracefulEndCompleted { generation } => {
                if generation == self.generation
                    && self.phase == GenerationPhase::GracefulEndPending
                {
                    self.phase = GenerationPhase::GracefulEnded;
                    self.stop(RecoveryOutcome::Closed, &mut effects);
                }
            }
            Input::GracefulEndAborted { generation } => {
                if generation == self.generation
                    && self.phase == GenerationPhase::GracefulEndPending
                {
                    self.phase = GenerationPhase::Open;
                }
            }
            Input::RotationRequested => self.rotation_requested(&mut effects),
            Input::RotationDetached => {
                if self.recovery == Recovery::Rotating && self.phase == GenerationPhase::Open {
                    self.phase = GenerationPhase::Failed;
                    self.recovery = Recovery::Recovering { attempt: 1 };
                }
            }
            Input::AttemptFailed { decision } => self.attempt_failed(decision, &mut effects),
            Input::CandidateReady => self.candidate_ready(&mut effects),
            Input::Frozen => self.frozen(&mut effects),
            Input::Activity => {
                if self.phase == GenerationPhase::Open {
                    self.active = true;
                }
            }
            Input::ResponseDone => {
                self.active = false;
                self.start_planned_when_idle(&mut effects);
            }
            Input::CallAnswered { call_id, output } => {
                self.calls.answer(&call_id, output);
                self.start_planned_when_idle(&mut effects);
            }
        }
        if self.observable() != before {
            self.epoch += 1;
            effects.0.insert(
                0,
                SupervisorEffect::BroadcastGeneration {
                    generation: self.generation,
                    phase: self.phase,
                    epoch: self.epoch,
                },
            );
        }
        effects
    }

    fn observable(&self) -> Observable {
        Observable {
            generation: self.generation,
            phase: self.phase,
            recovery: self.recovery,
            recoveries: self.recoveries,
        }
    }

    fn stop(&mut self, outcome: RecoveryOutcome, effects: &mut Effects) {
        // The first outcome stands.
        let outcome = self.stopped().unwrap_or(outcome);
        self.recovery = Recovery::Stopped(outcome);
        self.planned = false;
        effects.push(SupervisorEffect::Stop { outcome });
    }

    fn busy(&self) -> bool {
        self.active || self.calls.in_flight() > 0
    }

    fn reader_ended(&mut self, generation: u64, decision: RecoveryDecision, effects: &mut Effects) {
        // A retired generation's end is expected and changes nothing.
        if generation != self.generation {
            return;
        }
        match self.phase {
            GenerationPhase::GracefulEndPending => {
                // A close in progress wins the race with the stream's end.
                self.phase = GenerationPhase::GracefulEnded;
                self.stop(RecoveryOutcome::Closed, effects);
            }
            GenerationPhase::GracefulEnded | GenerationPhase::Failed => {
                if let Some(outcome) = self.stopped() {
                    effects.push(SupervisorEffect::Stop { outcome });
                }
            }
            GenerationPhase::Open => {
                self.phase = GenerationPhase::Failed;
                let rotating = self.recovery == Recovery::Rotating;
                if self.recovery == Recovery::RotationPlanned {
                    self.recovery = Recovery::Idle;
                    self.planned = false;
                    effects.push(SupervisorEffect::CancelPlanned);
                }
                match decision {
                    RecoveryDecision::Terminal => self.stop(RecoveryOutcome::Terminal, effects),
                    RecoveryDecision::Recover
                        if self.calls.in_flight() > 0 && !self.preserves_calls =>
                    {
                        self.stop(RecoveryOutcome::CallsInFlight, effects);
                    }
                    RecoveryDecision::Recover
                        if self.max_attempts == 0 || self.recoveries >= self.max_recoveries =>
                    {
                        self.stop(RecoveryOutcome::Exhausted, effects);
                    }
                    RecoveryDecision::Recover => {
                        self.recovery = Recovery::Recovering { attempt: 1 };
                        self.planned = false;
                        // A rotation's attempt already running serves as the first attempt.
                        if !rotating {
                            effects.push(SupervisorEffect::StartAttempt {
                                attempt: 1,
                                delay: self.policy.backoff(1),
                            });
                        }
                    }
                }
            }
        }
    }

    fn graceful_end_requested(&mut self, effects: &mut Effects) {
        if let Some(outcome) = self.stopped() {
            effects.push(SupervisorEffect::Stop { outcome });
            return;
        }
        match self.phase {
            GenerationPhase::Open => {
                if self.recovery == Recovery::RotationPlanned {
                    self.recovery = Recovery::Idle;
                    self.planned = false;
                    effects.push(SupervisorEffect::CancelPlanned);
                }
                self.phase = GenerationPhase::GracefulEndPending;
                effects
                    .push(SupervisorEffect::CloseSessionBlocking { generation: self.generation });
            }
            GenerationPhase::GracefulEndPending | GenerationPhase::GracefulEnded => {}
            GenerationPhase::Failed => self.stop(RecoveryOutcome::Closed, effects),
        }
    }

    fn rotation_requested(&mut self, effects: &mut Effects) {
        if self.phase != GenerationPhase::Open || self.recovery != Recovery::Idle {
            return;
        }
        self.planned = true;
        self.deferrals = 0;
        if self.busy() {
            self.recovery = Recovery::RotationPlanned;
        } else {
            self.recovery = Recovery::Rotating;
            effects.push(SupervisorEffect::StartRotation);
        }
    }

    fn start_planned_when_idle(&mut self, effects: &mut Effects) {
        if self.recovery == Recovery::RotationPlanned
            && self.phase == GenerationPhase::Open
            && !self.busy()
        {
            self.recovery = Recovery::Rotating;
            effects.push(SupervisorEffect::StartRotation);
        }
    }

    fn attempt_failed(&mut self, decision: RecoveryDecision, effects: &mut Effects) {
        match self.recovery {
            Recovery::Rotating => {
                // The open generation carries on; its end, when it comes, is recovered.
                self.recovery = Recovery::Idle;
                self.planned = false;
                effects.push(SupervisorEffect::CancelPlanned);
            }
            Recovery::Recovering { attempt } => match decision {
                RecoveryDecision::Terminal => self.stop(RecoveryOutcome::Terminal, effects),
                RecoveryDecision::Recover if attempt >= self.max_attempts => {
                    self.stop(RecoveryOutcome::Exhausted, effects);
                }
                RecoveryDecision::Recover => {
                    let attempt = attempt + 1;
                    self.recovery = Recovery::Recovering { attempt };
                    effects.push(SupervisorEffect::StartAttempt {
                        attempt,
                        delay: self.policy.backoff(attempt),
                    });
                }
            },
            Recovery::Idle | Recovery::RotationPlanned | Recovery::Stopped(_) => {}
        }
    }

    fn candidate_ready(&mut self, effects: &mut Effects) {
        let installable = match (self.recovery, self.phase) {
            (Recovery::Recovering { .. }, GenerationPhase::Failed) => true,
            (Recovery::Rotating, GenerationPhase::Open) => {
                if self.busy() {
                    // Work started while the replacement opened: a rotation never cuts it.
                    self.deferrals += 1;
                    if self.deferrals >= self.max_attempts.max(1) {
                        self.recovery = Recovery::Idle;
                        self.planned = false;
                        effects.push(SupervisorEffect::CancelPlanned);
                    } else {
                        self.recovery = Recovery::RotationPlanned;
                    }
                    false
                } else {
                    true
                }
            }
            _ => false,
        };
        if !installable {
            effects.push(SupervisorEffect::RetireCandidate);
            return;
        }
        let retired = self.generation;
        if !self.planned {
            self.recoveries += 1;
        }
        self.planned = false;
        self.generation += 1;
        self.phase = GenerationPhase::Open;
        self.recovery = Recovery::Idle;
        self.active = false;
        effects.push(SupervisorEffect::InstallCandidate { generation: self.generation, retired });
        effects.push(SupervisorEffect::CloseSessionBackground { generation: retired });
    }

    fn frozen(&mut self, effects: &mut Effects) {
        match self.recovery {
            Recovery::Recovering { .. } => self.stop(RecoveryOutcome::Frozen, effects),
            Recovery::RotationPlanned | Recovery::Rotating => {
                self.recovery = Recovery::Idle;
                self.planned = false;
                effects.push(SupervisorEffect::CancelPlanned);
            }
            Recovery::Idle | Recovery::Stopped(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn core(preserves_calls: bool) -> SupervisorCore {
        SupervisorCore::new(&RecoveryPolicy::new(), preserves_calls, 1)
    }

    fn effects(core: &mut SupervisorCore, input: Input) -> Vec<SupervisorEffect> {
        core.apply(input).into_iter().collect()
    }

    fn without_broadcast(effects: Vec<SupervisorEffect>) -> Vec<SupervisorEffect> {
        effects
            .into_iter()
            .filter(|effect| !matches!(effect, SupervisorEffect::BroadcastGeneration { .. }))
            .collect()
    }

    #[test]
    fn a_recoverable_loss_starts_an_attempt_and_a_candidate_becomes_the_next_generation() {
        let mut core = core(false);
        let started = effects(
            &mut core,
            Input::ReaderEnded { generation: 1, decision: RecoveryDecision::Recover },
        );
        assert_eq!(
            without_broadcast(started),
            vec![SupervisorEffect::StartAttempt {
                attempt: 1,
                delay: RecoveryPolicy::new().backoff(1)
            }]
        );
        assert_eq!(core.admit_write(WriteKind::Control), WriteAdmission::Queue);
        assert_eq!(core.admit_write(WriteKind::Media), WriteAdmission::Drop);
        let installed = without_broadcast(effects(&mut core, Input::CandidateReady));
        assert_eq!(
            installed,
            vec![
                SupervisorEffect::InstallCandidate { generation: 2, retired: 1 },
                SupervisorEffect::CloseSessionBackground { generation: 1 },
            ]
        );
        assert_eq!(
            (core.generation(), core.phase(), core.recoveries()),
            (2, GenerationPhase::Open, 1)
        );
    }

    #[test]
    fn a_stale_generation_changes_nothing() {
        let mut core = core(false);
        let _ =
            core.apply(Input::ReaderEnded { generation: 1, decision: RecoveryDecision::Recover });
        let _ = core.apply(Input::CandidateReady);
        let epoch = core.epoch();
        assert!(
            effects(
                &mut core,
                Input::ReaderEnded { generation: 1, decision: RecoveryDecision::Terminal }
            )
            .is_empty()
        );
        assert_eq!((core.epoch(), core.phase()), (epoch, GenerationPhase::Open));
    }

    #[test]
    fn attempts_stop_at_the_bound() {
        let mut core = SupervisorCore::new(&RecoveryPolicy::new().with_max_attempts(2), false, 1);
        let _ =
            core.apply(Input::ReaderEnded { generation: 1, decision: RecoveryDecision::Recover });
        let second = without_broadcast(effects(
            &mut core,
            Input::AttemptFailed { decision: RecoveryDecision::Recover },
        ));
        assert!(matches!(second.as_slice(), [SupervisorEffect::StartAttempt { attempt: 2, .. }]));
        let stopped = without_broadcast(effects(
            &mut core,
            Input::AttemptFailed { decision: RecoveryDecision::Recover },
        ));
        assert_eq!(stopped, vec![SupervisorEffect::Stop { outcome: RecoveryOutcome::Exhausted }]);
        assert_eq!(
            without_broadcast(effects(&mut core, Input::CandidateReady)),
            vec![SupervisorEffect::RetireCandidate]
        );
    }

    #[test]
    fn a_terminal_end_is_never_retried() {
        let mut core = core(false);
        let ended = without_broadcast(effects(
            &mut core,
            Input::ReaderEnded { generation: 1, decision: RecoveryDecision::Terminal },
        ));
        assert_eq!(ended, vec![SupervisorEffect::Stop { outcome: RecoveryOutcome::Terminal }]);
        assert_eq!(core.admit_write(WriteKind::Control), WriteAdmission::Refuse);
    }

    #[test]
    fn a_loss_with_a_call_in_flight_is_recovered_only_where_the_replacement_expects_it() {
        for (preserves, recovered) in [(false, false), (true, true)] {
            let mut core = core(preserves);
            assert_eq!(core.admit_call("call-1"), CallAdmission::Deliver);
            let ended = without_broadcast(effects(
                &mut core,
                Input::ReaderEnded { generation: 1, decision: RecoveryDecision::Recover },
            ));
            assert_eq!(
                matches!(ended.as_slice(), [SupervisorEffect::StartAttempt { .. }]),
                recovered,
                "preserves calls: {preserves}: {ended:?}"
            );
        }
    }

    #[test]
    fn a_replayed_call_is_suppressed_while_running_and_reanswered_once_answered() {
        let mut core = core(true);
        assert_eq!(core.admit_call("call-1"), CallAdmission::Deliver);
        assert_eq!(core.admit_call("call-1"), CallAdmission::Duplicate);
        let _ = core
            .apply(Input::CallAnswered { call_id: "call-1".into(), output: json!({"ok": true}) });
        assert_eq!(core.admit_call("call-1"), CallAdmission::Reanswer(json!({"ok": true})));
        // Calls without an ID cannot be told apart, so every one is delivered.
        assert_eq!(core.admit_call(""), CallAdmission::Deliver);
        assert_eq!(core.admit_call(""), CallAdmission::Deliver);
    }

    #[test]
    fn the_call_ledger_is_bounded_and_drops_answered_calls_first() {
        let mut ledger = CallLedger::default();
        assert_eq!(ledger.admit("running"), CallAdmission::Deliver);
        for index in 0..CALL_MEMORY * 2 {
            let id = format!("call-{index}");
            let _ = ledger.admit(&id);
            ledger.answer(&id, json!(index));
        }
        assert_eq!(ledger.calls.len(), CALL_MEMORY);
        assert_eq!(ledger.admit("running"), CallAdmission::Duplicate, "the running call is kept");
    }

    #[test]
    fn a_rotation_waits_for_the_session_to_go_idle() {
        let mut core = core(false);
        let _ = core.apply(Input::Activity);
        assert!(without_broadcast(effects(&mut core, Input::RotationRequested)).is_empty());
        let _ = core.admit_call("call-1");
        assert!(
            without_broadcast(effects(&mut core, Input::ResponseDone)).is_empty(),
            "a call is in flight"
        );
        let started = without_broadcast(effects(
            &mut core,
            Input::CallAnswered { call_id: "call-1".into(), output: json!({}) },
        ));
        assert_eq!(started, vec![SupervisorEffect::StartRotation]);
        let installed = without_broadcast(effects(&mut core, Input::CandidateReady));
        assert!(matches!(
            installed.first(),
            Some(SupervisorEffect::InstallCandidate { generation: 2, .. })
        ));
        assert_eq!(core.recoveries(), 0, "a planned rotation is not a recovery");
    }

    #[test]
    fn a_close_during_recovery_stops_it_and_retires_a_late_candidate() {
        let mut core = core(false);
        let _ =
            core.apply(Input::ReaderEnded { generation: 1, decision: RecoveryDecision::Recover });
        let closed = without_broadcast(effects(&mut core, Input::GracefulEndRequested));
        assert_eq!(closed, vec![SupervisorEffect::Stop { outcome: RecoveryOutcome::Closed }]);
        assert_eq!(
            without_broadcast(effects(&mut core, Input::CandidateReady)),
            vec![SupervisorEffect::RetireCandidate]
        );
    }

    #[test]
    fn a_freeze_stops_recovery() {
        let mut core = core(false);
        let _ =
            core.apply(Input::ReaderEnded { generation: 1, decision: RecoveryDecision::Recover });
        let frozen = without_broadcast(effects(&mut core, Input::Frozen));
        assert_eq!(frozen, vec![SupervisorEffect::Stop { outcome: RecoveryOutcome::Frozen }]);
    }

    fn decision() -> impl Strategy<Value = RecoveryDecision> {
        prop_oneof![Just(RecoveryDecision::Recover), Just(RecoveryDecision::Terminal)]
    }

    /// One step of a run: an input, or a tool call the provider issues.
    #[derive(Debug, Clone)]
    enum Step {
        Input(Input),
        Call(String),
    }

    fn apply(core: &mut SupervisorCore, step: Step) -> Vec<SupervisorEffect> {
        match step {
            Step::Input(input) => core.apply(input).into_iter().collect(),
            Step::Call(call_id) => {
                let _ = core.admit_call(&call_id);
                Vec::new()
            }
        }
    }

    fn step() -> impl Strategy<Value = Step> {
        let call = prop_oneof![Just(String::new()), "call-[0-3]"];
        prop_oneof![
            4 => input(call.clone()).prop_map(Step::Input),
            1 => call.prop_map(Step::Call),
        ]
    }

    fn input(
        call: impl Strategy<Value = String> + Clone + 'static,
    ) -> impl Strategy<Value = Input> {
        prop_oneof![
            (0u64..6, decision())
                .prop_map(|(generation, decision)| Input::ReaderEnded { generation, decision }),
            Just(Input::GracefulEndRequested),
            (0u64..6).prop_map(|generation| Input::GracefulEndCompleted { generation }),
            (0u64..6).prop_map(|generation| Input::GracefulEndAborted { generation }),
            Just(Input::RotationRequested),
            Just(Input::RotationDetached),
            decision().prop_map(|decision| Input::AttemptFailed { decision }),
            Just(Input::CandidateReady),
            Just(Input::CandidateReady),
            Just(Input::Frozen),
            Just(Input::Activity),
            Just(Input::ResponseDone),
            call.prop_map(|call_id| Input::CallAnswered { call_id, output: json!({}) }),
        ]
    }

    fn policy() -> impl Strategy<Value = RecoveryPolicy> {
        (0u32..5, 0u32..5, 0u64..2_000, 0u64..10_000).prop_map(
            |(attempts, recoveries, initial, ceiling)| {
                RecoveryPolicy::new()
                    .with_max_attempts(attempts)
                    .with_max_recoveries(recoveries)
                    .with_backoff(Duration::from_millis(initial), Duration::from_millis(ceiling))
            },
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// Over any sequence of inputs: generation and epoch never decrease, the generation
        /// moves only by installing a candidate and then by exactly one, a stopped supervisor
        /// stays stopped with its first outcome and opens no generation, and a generation
        /// that ended or failed never changes phase again.
        #[test]
        fn terminal_states_absorb_and_counters_are_monotonic(
            policy in policy(),
            preserves in any::<bool>(),
            steps in proptest::collection::vec(step(), 0..80),
        ) {
            let mut core = SupervisorCore::new(&policy, preserves, 1);
            for step in steps {
                let (generation, epoch, phase, stopped) =
                    (core.generation(), core.epoch(), core.phase(), core.stopped());
                let effects = apply(&mut core, step.clone());
                prop_assert!(core.epoch() >= epoch);
                prop_assert!(core.generation() >= generation);
                let installed = effects
                    .iter()
                    .any(|effect| matches!(effect, SupervisorEffect::InstallCandidate { .. }));
                if installed {
                    prop_assert_eq!(core.generation(), generation + 1);
                    prop_assert_eq!(core.phase(), GenerationPhase::Open);
                } else {
                    prop_assert_eq!(core.generation(), generation, "{:?}", step);
                }
                if let Some(outcome) = stopped {
                    prop_assert_eq!(core.stopped(), Some(outcome));
                    prop_assert!(!installed);
                }
                if phase.is_terminal() && !installed {
                    prop_assert_eq!(core.phase(), phase, "{:?}", step);
                }
                for effect in &effects {
                    if let SupervisorEffect::StartAttempt { attempt, delay } = effect {
                        prop_assert!(*attempt >= 1 && *attempt <= policy.max_attempts());
                        prop_assert!(*delay <= policy.max_backoff());
                    }
                }
                prop_assert!(core.recoveries() <= policy.max_recoveries());
            }
        }

        /// Writes reach the provider exactly when the current generation is open.
        #[test]
        fn writes_are_admitted_only_in_open(
            policy in policy(),
            preserves in any::<bool>(),
            steps in proptest::collection::vec(step(), 0..80),
        ) {
            let mut core = SupervisorCore::new(&policy, preserves, 1);
            for step in steps {
                let _ = apply(&mut core, step);
                for kind in [WriteKind::Control, WriteKind::Media] {
                    let forwarded = core.admit_write(kind) == WriteAdmission::Forward;
                    prop_assert_eq!(forwarded, core.phase() == GenerationPhase::Open);
                }
            }
        }

        /// A pending graceful end always resolves: the close completing, failing, or the
        /// stream of the generation ending leaves `GracefulEndPending`, and only `Open` or
        /// `GracefulEnded` follow it.
        #[test]
        fn a_pending_graceful_end_always_resolves(
            policy in policy(),
            preserves in any::<bool>(),
            steps in proptest::collection::vec(step(), 0..60),
            resolution in 0u8..3,
            decision in decision(),
        ) {
            let mut core = SupervisorCore::new(&policy, preserves, 1);
            for step in steps {
                let pending = core.phase() == GenerationPhase::GracefulEndPending;
                let _ = apply(&mut core, step);
                if pending {
                    prop_assert!(matches!(
                        core.phase(),
                        GenerationPhase::GracefulEndPending
                            | GenerationPhase::GracefulEnded
                            | GenerationPhase::Open
                    ));
                }
            }
            let _ = core.apply(Input::GracefulEndRequested);
            if core.phase() == GenerationPhase::GracefulEndPending {
                let generation = core.generation();
                let _ = core.apply(match resolution {
                    0 => Input::GracefulEndCompleted { generation },
                    1 => Input::GracefulEndAborted { generation },
                    _ => Input::ReaderEnded { generation, decision },
                });
                prop_assert_ne!(core.phase(), GenerationPhase::GracefulEndPending);
                if resolution != 1 {
                    prop_assert_eq!(core.stopped(), Some(RecoveryOutcome::Closed));
                }
            }
        }
    }
}
