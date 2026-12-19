//! Post-condition checks: after a governed action runs, whether it left the state the call
//! expected (spec 3.8 §7.3, §7.11).
//!
//! A tool states what a call should leave with [`CallIntent::expecting`](crate::CallIntent::expecting).
//! An agent given a [`PostCondition`] checks it once the call has run; a failed check returns the
//! step unmade, so the model reads that the action did not take effect instead of a result
//! that claims it did:
//!
//! | Check | The model reads |
//! |-------|-----------------|
//! | [`Met`](PostConditionOutcome::Met) | The tool's result |
//! | [`Unmet`](PostConditionOutcome::Unmet), or the check failed | `{"status": "unmade", "note": ...}`, status [`ToolResultStatus::Unmade`](crate::ToolResultStatus::Unmade) |
//!
//! A failed check stops an ordered batch ([`Tool::batch_group`](crate::Tool::batch_group)) as
//! any call that did not complete does, and [`perform_checked`] stops an actuator batch at the
//! first unmet check.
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

use async_trait::async_trait;

use crate::{
    ActuationOutput, AdkError, Answer, AnswerStatus, BatchActuation, ComputerAction,
    ComputerActuator, DecisionModel, DecisionRequest, ErrorCategory, ErrorComponent, NamedQuestion,
    Part, QuestionKind, Result, Screenshot,
};

/// Code of the error [`perform_checked`] stops a batch with when a check is unmet.
pub const POST_CONDITION_UNMET_CODE: &str = "post_condition.unmet";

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
    /// An implementation's error when the check cannot be made; the agent then returns the
    /// step unmade, as for an unmet check.
    async fn check(
        &self,
        screenshot: Option<&Screenshot>,
        expectation: &str,
    ) -> Result<PostConditionOutcome>;
}

/// Captures the screen and checks `expectation` after a call of `tool_name` ran, and returns
/// the note the step is returned unmade with, or `None` when the check is met. A check that
/// fails to run is unmet; `LlmAgent` and `CodeActAgent` share this step.
///
/// # Example
///
/// ```rust
/// use adk_core::{PostCondition, PostConditionOutcome, Result, Screenshot, async_trait};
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
/// # futures::executor::block_on(async {
/// let note = adk_core::verify_post_condition(&NeverSeen, "save", "the dialog is closed").await;
/// assert_eq!(note.as_deref(), Some("the dialog is still open"));
/// # });
/// ```
pub async fn verify_post_condition(
    check: &dyn PostCondition,
    tool_name: &str,
    expectation: &str,
) -> Option<String> {
    let checked = match check.capture().await {
        Ok(screenshot) => check.check(screenshot.as_ref(), expectation).await,
        Err(error) => Err(error),
    };
    let note = match checked {
        Ok(PostConditionOutcome::Met) => return None,
        Ok(PostConditionOutcome::Unmet { note }) => note,
        Err(error) => format!(
            "Tool '{tool_name}' ran, but whether it left the expected state ({expectation}) \
             could not be checked: {}. Treat the step as not done.",
            error.message
        ),
    };
    tracing::info!(
        tool.name = %tool_name,
        post_condition.expectation = %expectation,
        "post-condition unmet; the step is returned unmade"
    );
    Some(note)
}

/// Performs `steps` in order, checking each step's expectation, when it has one, after its
/// action, and stops at the first action that fails or check that is unmet; reuses
/// [`BatchActuation`], whose `failure` is then a [`POST_CONDITION_UNMET_CODE`] error with the
/// check's note.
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
/// # futures::executor::block_on(async {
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
        if let Some(expectation) = expectation
            && let Some(note) = verify_post_condition(check, "computer", &expectation).await
        {
            let unmet = AdkError::new(
                ErrorComponent::Tool,
                ErrorCategory::Internal,
                POST_CONDITION_UNMET_CODE,
                note,
            );
            return BatchActuation::new(outputs, Some(unmet));
        }
    }
    BatchActuation::new(outputs, None)
}

/// The name of the question [`DecisionPostCondition`] asks.
const SEEN_QUESTION: &str = "expected_state_seen";

/// A [`PostCondition`] that asks a [`DecisionModel`] whether a screenshot shows the expected
/// state: met when the probability of yes reaches [`min_probability`](Self::with_min_probability)
/// (0.5 by default). A refused, unsure or unavailable answer, or no screenshot, is unmet.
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
/// assert!(!check.check(None, "the dialog is closed").await?.is_met());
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
}

impl std::fmt::Debug for DecisionPostCondition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecisionPostCondition")
            .field("model", &self.model.name())
            .field("model_id", &self.model_id)
            .field("captures", &self.actuator.is_some())
            .field("min_probability", &self.min_probability)
            .finish()
    }
}

impl DecisionPostCondition {
    /// Asks `model_id` on `model`; empty asks the backend's default model.
    pub fn new(model: Arc<dyn DecisionModel>, model_id: impl Into<String>) -> Self {
        Self { model, model_id: model_id.into(), actuator: None, min_probability: 0.5 }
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
            return Ok(PostConditionOutcome::unmet(format!(
                "No screenshot was taken after the action, so it cannot be confirmed that \
                 {expectation}. Treat the step as not done."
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
                return Ok(PostConditionOutcome::unmet(format!(
                    "The check could not confirm that {expectation}. Treat the step as not done."
                )));
            }
        };
        Ok(if p_true >= self.min_probability {
            PostConditionOutcome::Met
        } else {
            PostConditionOutcome::unmet(format!(
                "After the action the screen does not show that {expectation} (probability \
                 {p_true:.2}). Treat the step as not done."
            ))
        })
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

    #[tokio::test]
    async fn a_decision_below_the_floor_is_unmet() {
        assert_eq!(
            verify_post_condition(&check(Some(0.9)), "save", "the file is saved").await,
            None
        );
        let unmet = verify_post_condition(&check(Some(0.2)), "save", "the file is saved").await;
        assert!(unmet.unwrap().contains("does not show that the file is saved"));
        let refused = verify_post_condition(&check(None), "save", "the file is saved").await;
        assert!(refused.unwrap().contains("could not confirm"));
    }

    #[tokio::test]
    async fn no_screenshot_is_unmet() {
        let blind = DecisionPostCondition::new(Arc::new(Seen(Some(1.0))), "model");
        let note = verify_post_condition(&blind, "save", "the file is saved").await.unwrap();
        assert!(note.contains("No screenshot was taken"), "{note}");
    }

    #[tokio::test]
    async fn a_check_that_fails_to_run_is_unmet() {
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

        let note = verify_post_condition(&Broken, "save", "the file is saved").await.unwrap();
        assert!(note.contains("could not be checked: the checker is offline"), "{note}");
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
