//! Post-condition checks: after a governed action runs, whether it left the state the call
//! expected (spec 3.8 §7.3, §7.11).
//!
//! A tool states what a call should leave with [`CallIntent::expecting`](crate::CallIntent::expecting).
//! An agent given a [`PostCondition`] checks it once the call has run ([`verify_post_condition`]).
//! The call ran, so what the model reads depends on whether repeating it is safe
//! ([`PostConditionCheck::unconfirmed`]):
//!
//! | Check | Read-only or idempotent tool | Any other tool |
//! |-------|------------------------------|----------------|
//! | [`Met`](PostConditionCheck::Met) | The tool's result | The tool's result |
//! | [`Unmet`](PostConditionCheck::Unmet) | `{"status": "unmade", "note": ...}`, status [`Unmade`](crate::ToolResultStatus::Unmade) | An outcome-unknown answer saying the call ran but the expected state was not seen, status [`OutcomeUnknown`](crate::ToolResultStatus::OutcomeUnknown) |
//! | [`Unchecked`](PostConditionCheck::Unchecked): the check failed, timed out or the kill switch stopped it | As unmet | The interrupted-call answer ("may have taken effect"), status `OutcomeUnknown` |
//!
//! A call that was not confirmed stops an ordered batch ([`Tool::batch_group`](crate::Tool::batch_group))
//! as any call that did not complete does, and [`perform_checked`] stops an actuator batch at the
//! first check that is not met.
//!
//! # Example
//!
//! ```rust
//! use adk_core::{PostCondition, PostConditionOutcome, Result, Screenshot, async_trait};
//!
//! /// Passes when the screen is not blank.
//! #[derive(Debug)]
//! struct NotBlank;
//!
//! #[async_trait]
//! impl PostCondition for NotBlank {
//!     async fn check(
//!         &self,
//!         screenshot: Option<&Screenshot>,
//!         expectation: &str,
//!     ) -> Result<PostConditionOutcome> {
//!         Ok(match screenshot {
//!             Some(shot) if !shot.data.is_empty() => PostConditionOutcome::Met,
//!             _ => PostConditionOutcome::unmet(format!("nothing on screen shows {expectation}")),
//!         })
//!     }
//! }
//! ```

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use crate::{
    ActuationOutput, AdkError, Answer, AnswerStatus, BatchActuation, ComputerAction,
    ComputerActuator, DecisionModel, DecisionRequest, ErrorCategory, ErrorComponent, NamedQuestion,
    Part, QuestionKind, Result, RunConfig, Screenshot, ToolEffect, ToolResultStatus,
};

/// Code of the error [`perform_checked`] stops a batch with when a check is not met.
pub const POST_CONDITION_UNMET_CODE: &str = "post_condition.unmet";

/// How long [`verify_post_condition`] waits for a check by default
/// ([`PostCondition::timeout`]).
pub const DEFAULT_POST_CONDITION_TIMEOUT: Duration = Duration::from_secs(30);

/// What a [`PostCondition`] found after an action.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PostConditionOutcome {
    /// The action left the expected state.
    Met,
    /// It did not; `note` tells the model what was seen.
    #[non_exhaustive]
    Unmet {
        /// What the check saw instead, for the model.
        note: String,
    },
}

impl PostConditionOutcome {
    /// An unmet check that tells the model `note`.
    pub fn unmet(note: impl Into<String>) -> Self {
        Self::Unmet { note: note.into() }
    }

    /// Whether the action left the expected state.
    pub fn is_met(&self) -> bool {
        matches!(self, Self::Met)
    }
}

/// Checks, after a governed action ran, that it left the state its call expected.
///
/// Give one to an agent (`LlmAgentBuilder::post_condition`,
/// `CodeActAgentBuilder::post_condition`); [`DecisionPostCondition`] asks a
/// [`DecisionModel`] about a screenshot.
#[async_trait]
pub trait PostCondition: Send + Sync + std::fmt::Debug {
    /// Takes the screenshot [`check`](Self::check) reads, after the action. The default takes
    /// none.
    ///
    /// # Errors
    ///
    /// An implementation's error when the screen cannot be read.
    async fn capture(&self) -> Result<Option<Screenshot>> {
        Ok(None)
    }

    /// Checks `expectation` against `screenshot`, the screen after the action.
    ///
    /// # Errors
    ///
    /// An implementation's error when the check cannot be made, such as no screenshot or a
    /// checker that cannot tell; the agent then treats the call's outcome as unknown
    /// ([`PostConditionCheck::Unchecked`]).
    async fn check(
        &self,
        screenshot: Option<&Screenshot>,
        expectation: &str,
    ) -> Result<PostConditionOutcome>;

    /// How long [`capture`](Self::capture) and [`check`](Self::check) together may take before
    /// the check counts as not made. The call holds its resource lane meanwhile. The default is
    /// [`DEFAULT_POST_CONDITION_TIMEOUT`].
    fn timeout(&self) -> Duration {
        DEFAULT_POST_CONDITION_TIMEOUT
    }
}

/// What [`verify_post_condition`] found after a call ran.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PostConditionCheck {
    /// The call left the expected state.
    Met,
    /// The check ran and did not see the expected state; `note` says what it saw.
    Unmet {
        /// What the check saw instead.
        note: String,
    },
    /// The check could not be made: it failed, ran past [`PostCondition::timeout`], or the
    /// run's kill switch stopped it. Whether the call took effect is unknown.
    Unchecked {
        /// Why the check was not made.
        reason: String,
    },
}

/// How an agent answers a call that ran and whose post-condition was not confirmed
/// ([`PostConditionCheck::unconfirmed`]).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct UnconfirmedCall {
    /// The function response the model reads in place of the tool's result.
    pub response: Value,
    /// The answer's status.
    pub status: ToolResultStatus,
    /// Whether repeating the call could repeat its effect. The agent then holds a later call
    /// with the same tool and arguments in the run for a person, and keeps the call's
    /// action-ledger record: completed as succeeded when the check ran, begun when it could
    /// not be made, so a replay is answered with an unknown outcome.
    pub repeat_needs_approval: bool,
}

impl PostConditionCheck {
    /// The answer for a call of `tool_name`, whose tool has `effect`, that ran and expected
    /// `expectation`: `None` when the check is met.
    ///
    /// A read-only or idempotent call is returned unmade, since repeating it is safe. Any
    /// other call ran and may have taken effect, so the model reads an outcome-unknown answer
    /// that says to check before repeating it, never that the step was not done (spec 3.8
    /// §7.11).
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{PostConditionCheck, ToolEffect, ToolResultStatus};
    ///
    /// let unmet = PostConditionCheck::Unmet { note: "no invoice is listed as sent".into() };
    /// let send = unmet.unconfirmed("send_invoice", "the invoice shows as sent", ToolEffect::NonIdempotent);
    /// let send = send.unwrap();
    /// assert_eq!(send.status, ToolResultStatus::OutcomeUnknown);
    /// assert!(send.repeat_needs_approval);
    ///
    /// let save = unmet.unconfirmed("save", "the file is saved", ToolEffect::Idempotent).unwrap();
    /// assert_eq!(save.status, ToolResultStatus::Unmade);
    /// assert!(PostConditionCheck::Met.unconfirmed("save", "saved", ToolEffect::Idempotent).is_none());
    /// ```
    pub fn unconfirmed(
        &self,
        tool_name: &str,
        expectation: &str,
        effect: ToolEffect,
    ) -> Option<UnconfirmedCall> {
        let unchecked = |reason: &str| {
            format!(
                "Tool '{tool_name}' ran, but whether it left the expected state ({expectation}) \
                 could not be checked: {reason}"
            )
        };
        let (response, status) = match (self, effect.is_retry_safe()) {
            (Self::Met, _) => return None,
            (Self::Unmet { note }, true) => {
                (serde_json::json!({ "status": "unmade", "note": note }), ToolResultStatus::Unmade)
            }
            (Self::Unchecked { reason }, true) => (
                serde_json::json!({ "status": "unmade", "note": format!("{}.", unchecked(reason)) }),
                ToolResultStatus::Unmade,
            ),
            (Self::Unmet { note }, false) => (
                crate::outcome_unknown_response(format!(
                    "Tool '{tool_name}' ran, but the expected state ({expectation}) was not seen \
                     afterwards: {note}. The call may have taken effect; check its result before \
                     calling it again, since a repeat can do it twice."
                )),
                ToolResultStatus::OutcomeUnknown,
            ),
            (Self::Unchecked { reason }, false) => (
                crate::interrupted_call_response(&unchecked(reason)),
                ToolResultStatus::OutcomeUnknown,
            ),
        };
        Some(UnconfirmedCall { response, status, repeat_needs_approval: !effect.is_retry_safe() })
    }
}

/// Captures the screen and checks `expectation` after a call of `tool_name` ran.
///
/// The check is bounded by [`PostCondition::timeout`] and stops when the run's kill switch
/// refuses work (`config`'s [`governance_refused`](RunConfig::governance_refused)); a check
/// that fails, times out or is stopped is [`Unchecked`](PostConditionCheck::Unchecked), never
/// unmet. `LlmAgent` and `CodeActAgent` share this step.
///
/// # Example
///
/// ```rust
/// use adk_core::{PostCondition, PostConditionCheck, PostConditionOutcome, Result, RunConfig, Screenshot, async_trait};
///
/// #[derive(Debug)]
/// struct NeverSeen;
///
/// #[async_trait]
/// impl PostCondition for NeverSeen {
///     async fn check(&self, _shot: Option<&Screenshot>, _expected: &str) -> Result<PostConditionOutcome> {
///         Ok(PostConditionOutcome::unmet("the dialog is still open"))
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let config = RunConfig::default();
/// let checked = adk_core::verify_post_condition(&config, &NeverSeen, "save", "the dialog is closed").await;
/// assert_eq!(checked, PostConditionCheck::Unmet { note: "the dialog is still open".into() });
/// # }
/// ```
pub async fn verify_post_condition(
    config: &RunConfig,
    check: &dyn PostCondition,
    tool_name: &str,
    expectation: &str,
) -> PostConditionCheck {
    let limit = check.timeout();
    let run = async {
        match check.capture().await {
            Ok(screenshot) => check.check(screenshot.as_ref(), expectation).await,
            Err(error) => Err(error),
        }
    };
    let checked = tokio::select! {
        biased;
        refusal = config.governance_refused() => PostConditionCheck::Unchecked {
            reason: format!("the check was stopped: {}", refusal.message),
        },
        checked = tokio::time::timeout(limit, run) => match checked {
            Ok(Ok(PostConditionOutcome::Met)) => PostConditionCheck::Met,
            Ok(Ok(PostConditionOutcome::Unmet { note })) => PostConditionCheck::Unmet { note },
            Ok(Err(error)) => PostConditionCheck::Unchecked { reason: error.message },
            Err(_) => PostConditionCheck::Unchecked {
                reason: format!("the check did not finish within {limit:?}"),
            },
        },
    };
    match &checked {
        PostConditionCheck::Met => {}
        PostConditionCheck::Unmet { .. } => tracing::info!(
            tool.name = %tool_name,
            post_condition.expectation = %expectation,
            "post-condition unmet"
        ),
        PostConditionCheck::Unchecked { reason } => tracing::warn!(
            tool.name = %tool_name,
            post_condition.expectation = %expectation,
            post_condition.reason = %reason,
            "post-condition could not be checked"
        ),
    }
    checked
}

/// Performs `steps` in order, checking each step's expectation, when it has one, after its
/// action, and stops at the first action that fails or check that is not met; reuses
/// [`BatchActuation`], whose `failure` is then a [`POST_CONDITION_UNMET_CODE`] error with the
/// check's note, or why the check could not be made.
///
/// # Example
///
/// ```rust
/// use adk_core::{
///     ActuationOutput, ComputerAction, ComputerActuator, PostCondition, PostConditionOutcome,
///     Result, Screenshot, async_trait, perform_checked, POST_CONDITION_UNMET_CODE,
/// };
///
/// struct Keyboard;
///
/// #[async_trait]
/// impl ComputerActuator for Keyboard {
///     fn display_size(&self) -> Option<(u32, u32)> {
///         None
///     }
///     async fn perform(&self, _action: ComputerAction) -> Result<ActuationOutput> {
///         Ok(ActuationOutput::Done)
///     }
/// }
///
/// #[derive(Debug)]
/// struct NothingChanges;
///
/// #[async_trait]
/// impl PostCondition for NothingChanges {
///     async fn check(&self, _shot: Option<&Screenshot>, expected: &str) -> Result<PostConditionOutcome> {
///         Ok(PostConditionOutcome::unmet(format!("not seen: {expected}")))
///     }
/// }
///
/// # tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(async {
/// let batch = perform_checked(
///     &Keyboard,
///     vec![
///         (ComputerAction::Type { text: "report".into() }, None),
///         (ComputerAction::Type { text: "\n".into() }, Some("the report opens".into())),
///         (ComputerAction::Type { text: "never typed".into() }, None),
///     ],
///     &NothingChanges,
/// )
/// .await;
/// assert_eq!(batch.outputs.len(), 2);
/// assert_eq!(batch.failure.unwrap().code, POST_CONDITION_UNMET_CODE);
/// # });
/// ```
pub async fn perform_checked(
    actuator: &dyn ComputerActuator,
    steps: Vec<(ComputerAction, Option<String>)>,
    check: &dyn PostCondition,
) -> BatchActuation {
    let mut outputs = Vec::with_capacity(steps.len());
    for (action, expectation) in steps {
        match actuator.perform(action).await {
            Ok(output) => outputs.push(output),
            Err(error) => return BatchActuation::new(outputs, Some(error)),
        }
        let Some(expectation) = expectation else { continue };
        let note =
            match verify_post_condition(&RunConfig::default(), check, "computer", &expectation)
                .await
            {
                PostConditionCheck::Met => continue,
                PostConditionCheck::Unmet { note } => note,
                PostConditionCheck::Unchecked { reason } => {
                    format!("whether {expectation} could not be checked: {reason}")
                }
            };
        let unmet = AdkError::new(
            ErrorComponent::Tool,
            ErrorCategory::Internal,
            POST_CONDITION_UNMET_CODE,
            note,
        );
        return BatchActuation::new(outputs, Some(unmet));
    }
    BatchActuation::new(outputs, None)
}

/// The name of the question [`DecisionPostCondition`] asks.
const SEEN_QUESTION: &str = "expected_state_seen";

/// A [`PostCondition`] that asks a [`DecisionModel`] whether a screenshot shows the expected
/// state: met when the probability of yes reaches [`min_probability`](Self::with_min_probability)
/// (0.5 by default), unmet below it. A refused, unsure or unavailable answer, or no screenshot,
/// is a check that could not be made (an error), so the agent treats the outcome as unknown.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
///
/// use adk_core::{
///     Answer, AnswerStatus, Confidence, ConfidenceKind, DecisionModel, DecisionOutcome,
///     DecisionPostCondition, DecisionProfile, DecisionRequest, DecisionResponse, NamedAnswer,
///     PostCondition, Readout, Receipt, Result, Screenshot, async_trait,
/// };
///
/// /// Sees the expected state with probability 0.9.
/// struct Sees;
///
/// #[async_trait]
/// impl DecisionModel for Sees {
///     fn name(&self) -> &str {
///         "sees"
///     }
///     fn profile(&self) -> DecisionProfile {
///         DecisionProfile::new(Readout::Native)
///     }
///     async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
///         let status = AnswerStatus::answered(
///             Answer::binary(0.9)?,
///             Confidence::new(0.9, ConfidenceKind::MaxProbability),
///             Readout::Native,
///         );
///         let receipt = Receipt::new(&request.model, request.input_digest());
///         let answers = vec![NamedAnswer::new(request.questions[0].name.clone(), status)];
///         Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
///     }
/// }
///
/// # fn main() -> Result<()> {
/// # futures::executor::block_on(async {
/// let check = DecisionPostCondition::new(Arc::new(Sees), "gpt-6-luna").with_min_probability(0.8);
/// let shot = Screenshot { mime_type: "image/png".into(), data: vec![1], width: 1, height: 1 };
/// assert!(check.check(Some(&shot), "the dialog is closed").await?.is_met());
/// assert!(check.check(None, "the dialog is closed").await.is_err());
/// # Ok(())
/// # })
/// # }
/// ```
#[derive(Clone)]
pub struct DecisionPostCondition {
    model: Arc<dyn DecisionModel>,
    model_id: String,
    actuator: Option<Arc<dyn ComputerActuator>>,
    min_probability: f64,
    timeout: Duration,
}

impl std::fmt::Debug for DecisionPostCondition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecisionPostCondition")
            .field("model", &self.model.name())
            .field("model_id", &self.model_id)
            .field("captures", &self.actuator.is_some())
            .field("min_probability", &self.min_probability)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl DecisionPostCondition {
    /// Asks `model_id` on `model`; empty asks the backend's default model.
    pub fn new(model: Arc<dyn DecisionModel>, model_id: impl Into<String>) -> Self {
        Self {
            model,
            model_id: model_id.into(),
            actuator: None,
            min_probability: 0.5,
            timeout: DEFAULT_POST_CONDITION_TIMEOUT,
        }
    }

    /// Takes the screenshot after each action from `actuator`.
    #[must_use]
    pub fn with_actuator(mut self, actuator: Arc<dyn ComputerActuator>) -> Self {
        self.actuator = Some(actuator);
        self
    }

    /// The probability of yes a check needs to be met, clamped to 0..=1.
    #[must_use]
    pub fn with_min_probability(mut self, min_probability: f64) -> Self {
        self.min_probability = min_probability.clamp(0.0, 1.0);
        self
    }

    /// How long the screenshot and the decision may take together; the default is
    /// [`DEFAULT_POST_CONDITION_TIMEOUT`].
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[async_trait]
impl PostCondition for DecisionPostCondition {
    async fn capture(&self) -> Result<Option<Screenshot>> {
        let Some(actuator) = &self.actuator else { return Ok(None) };
        match actuator.perform(ComputerAction::Screenshot).await? {
            ActuationOutput::Image(screenshot) => Ok(Some(screenshot)),
            ActuationOutput::Done | ActuationOutput::Cursor(_) => Ok(None),
        }
    }

    async fn check(
        &self,
        screenshot: Option<&Screenshot>,
        expectation: &str,
    ) -> Result<PostConditionOutcome> {
        let Some(screenshot) = screenshot else {
            return Err(AdkError::tool(format!(
                "no screenshot was taken after the action, so it cannot be confirmed that \
                 {expectation}"
            )));
        };
        let request = DecisionRequest::new(self.model_id.clone())
            .with_instruction(Part::text_part(
                "You check whether a computer action had its intended effect. Answer from the \
                 screenshot alone.",
            ))
            // Built directly, since `Part::inline_data` panics on an oversized image; the
            // backend refuses one, and a check that fails is unmet.
            .with_state(Part::InlineData {
                mime_type: screenshot.mime_type.clone(),
                data: screenshot.data.clone(),
                uri: None,
                annotations: None,
            })
            .with_question(NamedQuestion::new(
                SEEN_QUESTION,
                format!("Does the screenshot show this: {expectation}"),
                QuestionKind::described_binary(
                    "The screenshot shows it",
                    "The screenshot does not show it, or it cannot be told",
                ),
            ));
        let response = self.model.decide(request).await?;
        let p_true = match response.answer(SEEN_QUESTION) {
            Some(AnswerStatus::Answered { answer: Answer::Binary { p_true }, .. }) => *p_true,
            _ => {
                return Err(AdkError::tool(format!(
                    "the decision model could not tell whether {expectation}"
                )));
            }
        };
        Ok(if p_true >= self.min_probability {
            PostConditionOutcome::Met
        } else {
            PostConditionOutcome::unmet(format!(
                "after the action the screen does not show that {expectation} (probability \
                 {p_true:.2})"
            ))
        })
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Confidence, ConfidenceKind, DecisionOutcome, DecisionProfile, DecisionResponse,
        NamedAnswer, Readout, Receipt,
    };

    /// Answers the seen question with `p_true`, or refuses it.
    struct Seen(Option<f64>);

    #[async_trait]
    impl DecisionModel for Seen {
        fn name(&self) -> &str {
            "seen"
        }
        fn profile(&self) -> DecisionProfile {
            DecisionProfile::new(Readout::Native)
        }
        async fn decide(&self, request: DecisionRequest) -> Result<crate::DecisionResponse> {
            assert!(
                matches!(request.state.as_slice(), [Part::InlineData { .. }]),
                "the screenshot is the state"
            );
            let status = match self.0 {
                Some(p) => AnswerStatus::answered(
                    Answer::binary(p)?,
                    Confidence::new(p.max(1.0 - p), ConfidenceKind::MaxProbability),
                    Readout::Native,
                ),
                None => AnswerStatus::refused("cannot tell"),
            };
            let receipt = Receipt::new(&request.model, request.input_digest());
            let answers = vec![NamedAnswer::new(SEEN_QUESTION, status)];
            Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
        }
    }

    /// Takes a one-pixel screenshot, and performs every other action.
    struct Screen;

    #[async_trait]
    impl ComputerActuator for Screen {
        fn display_size(&self) -> Option<(u32, u32)> {
            Some((1, 1))
        }
        async fn perform(&self, action: ComputerAction) -> Result<ActuationOutput> {
            Ok(match action {
                ComputerAction::Screenshot => ActuationOutput::Image(shot()),
                _ => ActuationOutput::Done,
            })
        }
    }

    fn shot() -> Screenshot {
        Screenshot { mime_type: "image/png".into(), data: vec![7], width: 1, height: 1 }
    }

    fn check(answer: Option<f64>) -> DecisionPostCondition {
        DecisionPostCondition::new(Arc::new(Seen(answer)), "model").with_actuator(Arc::new(Screen))
    }

    /// `check` as `verify_post_condition` reports it under a run without a kill switch.
    async fn verify(check: &dyn PostCondition) -> PostConditionCheck {
        verify_post_condition(&RunConfig::default(), check, "save", "the file is saved").await
    }

    /// E-AGENT-1: a decision below the floor is unmet; a refused one is a check not made.
    #[tokio::test]
    async fn a_decision_below_the_floor_is_unmet_and_a_refused_one_is_unchecked() {
        assert_eq!(verify(&check(Some(0.9))).await, PostConditionCheck::Met);
        let PostConditionCheck::Unmet { note } = verify(&check(Some(0.2))).await else {
            panic!("a low probability is unmet");
        };
        assert!(note.contains("does not show that the file is saved"), "{note}");
        let PostConditionCheck::Unchecked { reason } = verify(&check(None)).await else {
            panic!("a refused answer is a check not made");
        };
        assert!(reason.contains("could not tell"), "{reason}");
    }

    #[tokio::test]
    async fn no_screenshot_is_a_check_not_made() {
        let blind = DecisionPostCondition::new(Arc::new(Seen(Some(1.0))), "model");
        let PostConditionCheck::Unchecked { reason } = verify(&blind).await else {
            panic!("no screenshot is a check not made");
        };
        assert!(reason.contains("no screenshot was taken"), "{reason}");
    }

    /// E-CORE-7: a check that runs past its timeout is not made, and the wait ends there.
    #[tokio::test(start_paused = true)]
    async fn a_check_past_its_timeout_is_unchecked() {
        #[derive(Debug)]
        struct Stalled;

        #[async_trait]
        impl PostCondition for Stalled {
            async fn check(
                &self,
                _screenshot: Option<&Screenshot>,
                _expectation: &str,
            ) -> Result<PostConditionOutcome> {
                std::future::pending().await
            }

            fn timeout(&self) -> Duration {
                Duration::from_secs(5)
            }
        }

        let started = tokio::time::Instant::now();
        let PostConditionCheck::Unchecked { reason } = verify(&Stalled).await else {
            panic!("a stalled check is not made");
        };
        assert!(reason.contains("did not finish within 5s"), "{reason}");
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    /// E-CORE-7: a freeze stops a check that is waiting, and it is not made.
    #[tokio::test]
    async fn a_freeze_stops_a_check_in_progress() {
        #[derive(Debug)]
        struct Stalled;

        #[async_trait]
        impl PostCondition for Stalled {
            async fn check(
                &self,
                _screenshot: Option<&Screenshot>,
                _expectation: &str,
            ) -> Result<PostConditionOutcome> {
                std::future::pending().await
            }
        }

        let control = crate::GovernanceControl::new();
        let config = RunConfig::builder().governance(control.clone()).build();
        let checked = verify_post_condition(&config, &Stalled, "save", "the file is saved");
        tokio::pin!(checked);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut checked).await.is_err(),
            "the check waits"
        );
        control.freeze("incident");
        let PostConditionCheck::Unchecked { reason } = checked.await else {
            panic!("a frozen run's check is not made");
        };
        assert!(reason.contains("the check was stopped"), "{reason}");
    }

    /// E-AGENT-1: an unconfirmed non-idempotent call is never answered as not done.
    #[test]
    fn an_unconfirmed_call_that_can_repeat_its_effect_is_an_unknown_outcome() {
        let unmet = PostConditionCheck::Unmet { note: "no invoice is listed".into() };
        let unchecked = PostConditionCheck::Unchecked { reason: "the checker is offline".into() };
        for check in [&unmet, &unchecked] {
            let answer = check
                .unconfirmed("send_invoice", "the invoice shows as sent", ToolEffect::NonIdempotent)
                .unwrap();
            assert_eq!(answer.status, ToolResultStatus::OutcomeUnknown);
            assert!(answer.repeat_needs_approval);
            assert!(crate::is_outcome_unknown(&answer.response), "{}", answer.response);
            let detail = answer.response["detail"].as_str().unwrap();
            assert!(detail.contains("may have taken effect"), "{detail}");
            assert!(!detail.contains("not done"), "{detail}");
        }
        for effect in [ToolEffect::ReadOnly, ToolEffect::Idempotent] {
            let answer = unmet.unconfirmed("save", "the file is saved", effect).unwrap();
            assert_eq!(
                answer,
                UnconfirmedCall {
                    response: serde_json::json!({ "status": "unmade", "note": "no invoice is listed" }),
                    status: ToolResultStatus::Unmade,
                    repeat_needs_approval: false,
                }
            );
        }
    }

    #[tokio::test]
    async fn a_check_that_fails_to_run_is_unchecked() {
        #[derive(Debug)]
        struct Broken;

        #[async_trait]
        impl PostCondition for Broken {
            async fn check(
                &self,
                _screenshot: Option<&Screenshot>,
                _expectation: &str,
            ) -> Result<PostConditionOutcome> {
                Err(AdkError::tool("the checker is offline"))
            }
        }

        assert_eq!(
            verify(&Broken).await,
            PostConditionCheck::Unchecked { reason: "the checker is offline".into() }
        );
    }

    #[tokio::test]
    async fn an_unmet_check_stops_an_actuator_batch() {
        let steps = vec![
            (ComputerAction::Type { text: "a".into() }, Some("a is typed".into())),
            (ComputerAction::Type { text: "b".into() }, None),
        ];
        let met = perform_checked(&Screen, steps.clone(), &check(Some(0.9))).await;
        assert!(met.is_complete());
        assert_eq!(met.outputs.len(), 2);

        let stopped = perform_checked(&Screen, steps, &check(Some(0.1))).await;
        assert_eq!(stopped.outputs, [ActuationOutput::Done]);
        assert_eq!(stopped.failure.unwrap().code, POST_CONDITION_UNMET_CODE);
    }
}
