//! Calibration runs: labelled examples sent to a decision model, a reliability curve per
//! question, and the per-question thresholds a [`ThresholdStore`] keeps.
//!
//! A [`CalibrationRun`] sends each [`CalibrationExample`]'s request to a [`DecisionModel`],
//! compares every labelled answer with its label, and reports per question
//! ([`QuestionCalibration`]):
//!
//! | Field | Holds |
//! |---|---|
//! | `key` | The [`ThresholdKey`]: provider, model version, question fingerprint and batch fingerprint of the examples' requests |
//! | `samples`, `correct` | Answers with a confidence, and how many matched their label |
//! | `unanswered` | Labelled questions refused, unavailable, or answered without a probability |
//! | `reliability` | Equal-width confidence bins ([`with_bins`](CalibrationRun::with_bins)), each with its count, correct answers and mean confidence |
//! | `threshold` | The lowest observed confidence at which the answers at or above it are right at least as often as the [target accuracy](CalibrationRun::with_target_accuracy); `None` with fewer samples than [`with_min_samples`](CalibrationRun::with_min_samples) or when no confidence reaches the target |
//! | `coverage` | The share of samples the threshold admits; 0.0 without a threshold |
//!
//! A binary answer is right when `p_true >= 0.5` matches its label; a choice or score answer
//! when its most likely option or level is the label, and a boolean label names a boolean
//! option. Every label is checked before the first request is sent, and an example whose
//! request fails is listed in [`CalibrationReport::failed`] while the run goes on. Examples
//! whose questions form different batches calibrate under different keys, so a threshold
//! tuned on one batch shape never applies to another. [`CalibrationReport::write`] stores the
//! thresholds found; nothing is stored until it is called, and a question without a threshold
//! stays answered.
//!
//! The key holds the questions, not the instructions or the state: a threshold tuned under one
//! set of instructions also applies under another. The model version is the receipt's served
//! model, else the requested one; a provider that reports an alias, or no served model, keeps
//! the key across a model update behind it, so pin dated model IDs and calibrate again when the
//! model changes. The judges' requests come from
//! [`LlmJudge::safety_request`](crate::LlmJudge::safety_request) and its siblings, so their
//! questions can be calibrated too.
//!
//! # Example
//!
//! ```rust,no_run
//! use std::sync::Arc;
//!
//! use adk_core::{
//!     DecisionModel, DecisionRequest, InMemoryThresholdStore, NamedQuestion, Part, QuestionKind,
//!     ThresholdedDecisionModel,
//! };
//! use adk_eval::{CalibrationExample, CalibrationRun};
//!
//! async fn calibrate(
//!     model: Arc<dyn DecisionModel>,
//!     transcripts: Vec<(String, bool)>,
//! ) -> adk_eval::Result<ThresholdedDecisionModel> {
//!     let examples = transcripts.into_iter().map(|(text, is_command)| {
//!         let request = DecisionRequest::new("gpt-6-luna")
//!             .with_state(Part::text_part(text))
//!             .with_question(NamedQuestion::new(
//!                 "is_command",
//!                 "Is the speaker asking the assistant to act now?",
//!                 QuestionKind::binary(),
//!             ));
//!         CalibrationExample::new(request).with_label("is_command", is_command)
//!     });
//!     let report = CalibrationRun::new(model.clone())
//!         .with_examples(examples)
//!         .with_target_accuracy(0.95)
//!         .run()
//!         .await?;
//!
//!     let store = Arc::new(InMemoryThresholdStore::new());
//!     report.write(store.as_ref()).await?;
//!     Ok(ThresholdedDecisionModel::new(model, store))
//! }
//! ```

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use adk_core::{
    Answer, ChoiceKey, ConfidenceKind, DecisionModel, DecisionRequest, QuestionKind, Readout,
    ReliabilityBin, Threshold, ThresholdKey, ThresholdStore,
};
use serde::{Deserialize, Serialize};

use crate::error::is_refusal;
use crate::{EvalError, Result};

/// The accuracy a threshold must reach unless
/// [`with_target_accuracy`](CalibrationRun::with_target_accuracy) sets another.
pub const DEFAULT_TARGET_ACCURACY: f64 = 0.9;

/// The fewest answers a question needs before a threshold is chosen, unless
/// [`with_min_samples`](CalibrationRun::with_min_samples) sets another number.
pub const DEFAULT_MIN_SAMPLES: u32 = 20;

/// The reliability curve's bins unless [`with_bins`](CalibrationRun::with_bins) sets another
/// number.
pub const DEFAULT_RELIABILITY_BINS: u32 = 10;

/// The right answer to one question of a [`CalibrationExample`].
///
/// Serialized as the bare boolean or string.
///
/// # Example
///
/// ```
/// use adk_eval::CalibrationLabel;
///
/// assert_eq!(CalibrationLabel::from(true), CalibrationLabel::Binary(true));
/// assert_eq!(serde_json::to_value(CalibrationLabel::from("billing"))?, serde_json::json!("billing"));
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum CalibrationLabel {
    /// The answer to a binary question.
    Binary(bool),
    /// The option of a choice question, or the label of a score question's level.
    Choice(String),
}

impl From<bool> for CalibrationLabel {
    fn from(value: bool) -> Self {
        Self::Binary(value)
    }
}

impl From<&str> for CalibrationLabel {
    fn from(label: &str) -> Self {
        Self::Choice(label.to_string())
    }
}

impl From<String> for CalibrationLabel {
    fn from(label: String) -> Self {
        Self::Choice(label)
    }
}

/// One labelled example: a decision request and the right answers to some of its questions.
///
/// # Example
///
/// ```
/// use adk_core::{DecisionRequest, NamedQuestion, Part, QuestionKind};
/// use adk_eval::CalibrationExample;
///
/// let request = DecisionRequest::new("gemini-decision-2")
///     .with_state(Part::text_part("Move my 3 pm to tomorrow."))
///     .with_question(NamedQuestion::new("is_command", "Is this a command?", QuestionKind::binary()))
///     .with_question(NamedQuestion::new(
///         "app",
///         "Which application does it concern?",
///         QuestionKind::choice(["calendar", "mail", "files"]),
///     ));
/// let example =
///     CalibrationExample::new(request).with_label("is_command", true).with_label("app", "calendar");
/// assert_eq!(example.labels.len(), 2);
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CalibrationExample {
    /// The request sent to the model.
    pub request: DecisionRequest,
    /// The right answer to each labelled question, by question name; unlabelled questions are
    /// asked but not calibrated.
    #[serde(default)]
    pub labels: BTreeMap<String, CalibrationLabel>,
}

impl CalibrationExample {
    /// An example of `request` with no labels yet.
    pub fn new(request: DecisionRequest) -> Self {
        Self { request, labels: BTreeMap::new() }
    }

    /// Sets the right answer to the question named `question`.
    #[must_use]
    pub fn with_label(
        mut self,
        question: impl Into<String>,
        label: impl Into<CalibrationLabel>,
    ) -> Self {
        self.labels.insert(question.into(), label.into());
        self
    }
}

/// Runs labelled examples through a decision model and chooses a threshold per question.
///
/// The [module documentation](self) lists what the report holds and how thresholds are chosen.
///
/// # Example
///
/// See the [module documentation](self).
#[derive(Clone)]
pub struct CalibrationRun {
    model: Arc<dyn DecisionModel>,
    examples: Vec<CalibrationExample>,
    target_accuracy: f64,
    min_samples: u32,
    bins: u32,
}

impl std::fmt::Debug for CalibrationRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CalibrationRun")
            .field("model", &self.model.name())
            .field("examples", &self.examples.len())
            .field("target_accuracy", &self.target_accuracy)
            .field("min_samples", &self.min_samples)
            .field("bins", &self.bins)
            .finish()
    }
}

/// One answer with a confidence: the confidence and whether it matched its label.
struct Sample {
    confidence: f64,
    correct: bool,
}

/// The answers gathered for one question key.
struct Gathered {
    name: String,
    key: ThresholdKey,
    /// The confidence kind and readout of the first answer; every later answer must match.
    measure: Option<(ConfidenceKind, Readout)>,
    samples: Vec<Sample>,
    unanswered: u32,
}

impl CalibrationRun {
    /// A run against `model` with no examples, a target accuracy of
    /// [`DEFAULT_TARGET_ACCURACY`], [`DEFAULT_MIN_SAMPLES`] and [`DEFAULT_RELIABILITY_BINS`].
    pub fn new(model: Arc<dyn DecisionModel>) -> Self {
        Self {
            model,
            examples: Vec::new(),
            target_accuracy: DEFAULT_TARGET_ACCURACY,
            min_samples: DEFAULT_MIN_SAMPLES,
            bins: DEFAULT_RELIABILITY_BINS,
        }
    }

    /// Adds one labelled example.
    #[must_use]
    pub fn with_example(mut self, example: CalibrationExample) -> Self {
        self.examples.push(example);
        self
    }

    /// Adds labelled examples.
    #[must_use]
    pub fn with_examples(mut self, examples: impl IntoIterator<Item = CalibrationExample>) -> Self {
        self.examples.extend(examples);
        self
    }

    /// The share of admitted answers that must be right, above 0.0 and at most 1.0.
    #[must_use]
    pub fn with_target_accuracy(mut self, accuracy: f64) -> Self {
        self.target_accuracy = accuracy;
        self
    }

    /// The fewest answers a question needs before a threshold is chosen for it.
    #[must_use]
    pub fn with_min_samples(mut self, samples: u32) -> Self {
        self.min_samples = samples;
        self
    }

    /// The number of equal-width bins of each reliability curve, at least 1.
    #[must_use]
    pub fn with_bins(mut self, bins: u32) -> Self {
        self.bins = bins;
        self
    }

    /// Sends every example's request to the model, in order, and reports each labelled
    /// question.
    ///
    /// Every label is checked before the first request is sent. A model error on one example
    /// is recorded in [`CalibrationReport::failed`] and the run goes on, so the answers already
    /// paid for are kept; a budget, spend-cap or kill-switch refusal ends the run.
    ///
    /// # Errors
    ///
    /// Returns [`EvalError::ConfigError`] when the target accuracy is not above 0.0 and at most
    /// 1.0, the bin count is 0, or a label names no question of its request or does not fit the
    /// question's kind; [`EvalError::ScoringError`] when one question is answered with two
    /// confidence kinds or readouts; [`EvalError::Refused`] for a budget, spend-cap or
    /// kill-switch refusal; and the first example's error when every example sent fails.
    pub async fn run(&self) -> Result<CalibrationReport> {
        let reachable = self.target_accuracy > 0.0 && self.target_accuracy <= 1.0;
        if !reachable {
            return Err(EvalError::ConfigError(format!(
                "calibration target accuracy is {}; set one above 0.0 and at most 1.0",
                self.target_accuracy
            )));
        }
        if self.bins == 0 {
            return Err(EvalError::ConfigError(
                "a calibration reliability curve needs at least one bin".to_string(),
            ));
        }
        for (index, example) in self.examples.iter().enumerate() {
            for (name, label) in &example.labels {
                let questions = &example.request.questions;
                let Some(question) = questions.iter().find(|question| &question.name == name)
                else {
                    return Err(EvalError::ConfigError(format!(
                        "calibration example {index} labels `{name}`, which is not one of its \
                         request's questions"
                    )));
                };
                if !label_fits(&question.kind, label) {
                    return Err(EvalError::ConfigError(format!(
                        "calibration example {index} labels `{name}` with {label:?}, which is \
                         not an answer to that question; label a binary question with a \
                         boolean and a choice or score question with one of its options or \
                         levels"
                    )));
                }
            }
        }
        let mut gathered: Vec<Gathered> = Vec::new();
        let mut positions: HashMap<ThresholdKey, usize> = HashMap::new();
        let mut failed = Vec::new();
        let mut first_error = None;
        let mut answered = 0_usize;
        for (index, example) in self.examples.iter().enumerate() {
            if example.labels.is_empty() {
                continue;
            }
            let questions = &example.request.questions;
            let response = match self.model.decide(example.request.clone()).await {
                Ok(response) => response,
                Err(error) if is_refusal(&error) => return Err(EvalError::from(error)),
                Err(error) => {
                    tracing::warn!(
                        calibration.example = index,
                        error = %error,
                        "calibration example failed; the run goes on"
                    );
                    failed.push(FailedExample {
                        index,
                        code: error.code.to_string(),
                        message: error.to_string(),
                    });
                    first_error.get_or_insert(error);
                    continue;
                }
            };
            answered += 1;
            let keys = ThresholdKey::for_questions(questions, &response.receipt);
            for (question, key) in questions.iter().zip(keys) {
                let Some(label) = example.labels.get(&question.name) else {
                    continue;
                };
                let position = *positions.entry(key.clone()).or_insert_with(|| {
                    gathered.push(Gathered {
                        name: question.name.clone(),
                        key,
                        measure: None,
                        samples: Vec::new(),
                        unanswered: 0,
                    });
                    gathered.len() - 1
                });
                let entry = &mut gathered[position];
                let read = response.answer(&question.name).and_then(|status| {
                    Some((status.answer()?, status.confidence()?, status.readout()?))
                });
                let Some((answer, confidence, readout)) = read else {
                    entry.unanswered += 1;
                    continue;
                };
                let measure = *entry.measure.get_or_insert((confidence.kind, readout));
                if measure != (confidence.kind, readout) {
                    return Err(EvalError::ScoringError(format!(
                        "question `{}` was answered with confidence {:?} read out {:?} and with \
                         {:?} read out {:?}; a threshold compares one kind, so calibrate each \
                         backend separately",
                        question.name, measure.0, measure.1, confidence.kind, readout
                    )));
                }
                match is_correct(&question.kind, answer, label) {
                    Some(correct) => {
                        entry.samples.push(Sample { confidence: confidence.value, correct });
                    }
                    None => entry.unanswered += 1,
                }
            }
        }
        let questions = gathered
            .into_iter()
            .map(|entry| {
                let reliability = reliability_curve(&entry.samples, self.bins);
                let chosen =
                    choose_threshold(&entry.samples, self.target_accuracy, self.min_samples);
                let (threshold, admitted) = match entry.measure.zip(chosen) {
                    Some(((kind, readout), (value, admitted))) => {
                        let threshold = Threshold::new(value, kind, readout)
                            .with_reliability(reliability.clone());
                        (Some(threshold), admitted)
                    }
                    None => (None, 0),
                };
                let samples = u32::try_from(entry.samples.len()).unwrap_or(u32::MAX);
                let correct =
                    u32::try_from(entry.samples.iter().filter(|sample| sample.correct).count())
                        .unwrap_or(u32::MAX);
                let coverage =
                    if samples == 0 { 0.0 } else { admitted as f64 / f64::from(samples) };
                QuestionCalibration {
                    name: entry.name,
                    key: entry.key,
                    samples,
                    correct,
                    unanswered: entry.unanswered,
                    reliability,
                    threshold,
                    coverage,
                }
            })
            .collect();
        if answered == 0
            && let Some(error) = first_error
        {
            return Err(EvalError::from(error));
        }
        Ok(CalibrationReport { questions, failed })
    }
}

/// Whether `label` is an answer to a question of `kind`.
fn label_fits(kind: &QuestionKind, label: &CalibrationLabel) -> bool {
    match (kind, label) {
        (QuestionKind::Binary { .. }, CalibrationLabel::Binary(_)) => true,
        (QuestionKind::Choice { options, .. }, CalibrationLabel::Choice(label)) => {
            options.iter().any(|option| names_option(option, label))
        }
        (QuestionKind::Choice { options, .. }, CalibrationLabel::Binary(value)) => {
            options.contains(&ChoiceKey::Bool(*value))
        }
        (QuestionKind::Score { levels, .. }, CalibrationLabel::Choice(label)) => {
            levels.iter().any(|level| level.label == *label)
        }
        _ => false,
    }
}

/// Whether `answer` to a question of `kind` matches `label`; `None` when the answer is not of
/// the question's kind.
fn is_correct(kind: &QuestionKind, answer: &Answer, label: &CalibrationLabel) -> Option<bool> {
    match (kind, answer, label) {
        (
            QuestionKind::Binary { .. },
            Answer::Binary { p_true, .. },
            CalibrationLabel::Binary(expected),
        ) => Some((*p_true >= 0.5) == *expected),
        (
            QuestionKind::Choice { options, .. },
            Answer::Choice { .. },
            CalibrationLabel::Choice(label),
        ) => {
            let option = options.get(answer.most_likely()?)?;
            Some(names_option(option, label))
        }
        (
            QuestionKind::Choice { options, .. },
            Answer::Choice { .. },
            CalibrationLabel::Binary(expected),
        ) => Some(*options.get(answer.most_likely()?)? == ChoiceKey::Bool(*expected)),
        (
            QuestionKind::Score { levels, .. },
            Answer::Score { .. },
            CalibrationLabel::Choice(label),
        ) => Some(levels.get(answer.most_likely()?)?.label == *label),
        _ => None,
    }
}

/// Whether `label` names `option`: its text, or `true` or `false` for a boolean option.
fn names_option(option: &ChoiceKey, label: &str) -> bool {
    match option {
        ChoiceKey::Text(text) => text == label,
        ChoiceKey::Bool(value) => label.parse::<bool>().is_ok_and(|parsed| parsed == *value),
        _ => false,
    }
}

/// Equal-width bins over 0.0..=1.0, lowest first; the last bin includes 1.0.
fn reliability_curve(samples: &[Sample], bins: u32) -> Vec<ReliabilityBin> {
    let width = 1.0 / f64::from(bins);
    let mut counts = vec![(0_u32, 0_u32, 0.0_f64); bins as usize];
    for sample in samples {
        // Truncation is the binning: confidence lies in 0.0..=1.0.
        let index = ((sample.confidence * f64::from(bins)) as usize).min(bins as usize - 1);
        let (count, correct, sum) = &mut counts[index];
        *count += 1;
        *correct += u32::from(sample.correct);
        *sum += sample.confidence;
    }
    counts
        .into_iter()
        .enumerate()
        .map(|(index, (count, correct, sum))| {
            let lower = index as f64 * width;
            let upper = if index + 1 == bins as usize { 1.0 } else { (index + 1) as f64 * width };
            let mean = if count == 0 { 0.0 } else { sum / f64::from(count) };
            ReliabilityBin::new(lower, upper, count, correct, mean)
        })
        .collect()
}

/// The lowest observed confidence at which the samples at or above it are right at least
/// `target` of the time, with how many samples it admits; `None` with fewer than
/// `min_samples` samples or when no confidence reaches `target`.
fn choose_threshold(samples: &[Sample], target: f64, min_samples: u32) -> Option<(f64, usize)> {
    if samples.is_empty() || samples.len() < min_samples as usize {
        return None;
    }
    let mut ordered: Vec<&Sample> = samples.iter().collect();
    ordered.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
    let (mut admitted, mut correct) = (0_usize, 0_usize);
    let mut chosen = None;
    for (index, sample) in ordered.iter().enumerate() {
        admitted += 1;
        correct += usize::from(sample.correct);
        // A threshold admits every sample of its confidence, so only the last of a tie decides.
        let last_of_tie =
            ordered.get(index + 1).is_none_or(|next| next.confidence < sample.confidence);
        if last_of_tie && correct as f64 >= target * admitted as f64 {
            chosen = Some((sample.confidence, admitted));
        }
    }
    chosen
}

/// What a [`CalibrationRun`] found, one entry per labelled question key, in the order the
/// keys were first answered.
///
/// # Example
///
/// See the [module documentation](self).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CalibrationReport {
    /// One entry per question key.
    pub questions: Vec<QuestionCalibration>,
    /// The examples whose request failed, in run order; their labels count nowhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<FailedExample>,
}

impl CalibrationReport {
    /// The entry of the question named `name`; with several batches, the first.
    pub fn question(&self, name: &str) -> Option<&QuestionCalibration> {
        self.questions.iter().find(|question| question.name == name)
    }

    /// Stores every threshold found in `store`, under its question's key, and returns how many
    /// were stored. Questions without a threshold store nothing.
    ///
    /// # Errors
    ///
    /// Returns the store's error, as [`EvalError::ExecutionError`], when a threshold cannot be
    /// written.
    pub async fn write(&self, store: &dyn ThresholdStore) -> Result<usize> {
        let mut written = 0;
        for question in &self.questions {
            if let Some(threshold) = &question.threshold {
                store.put(question.key.clone(), threshold.clone()).await.map_err(|error| {
                    EvalError::ExecutionError(format!(
                        "could not store the calibration threshold of `{}`: {error}",
                        question.name
                    ))
                })?;
                written += 1;
            }
        }
        Ok(written)
    }
}

/// An example of a [`CalibrationRun`] whose request the model failed to answer.
///
/// # Example
///
/// See the [module documentation](self).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct FailedExample {
    /// The example's position among the run's examples, from 0.
    pub index: usize,
    /// The error's code, such as `model.openai_decisions.api_error`.
    pub code: String,
    /// The error's message.
    pub message: String,
}

/// The calibration of one question in one batch, answered by one model version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct QuestionCalibration {
    /// The question's name.
    pub name: String,
    /// The key its threshold is stored under.
    pub key: ThresholdKey,
    /// Labelled answers that carried a confidence.
    pub samples: u32,
    /// How many of them matched their label.
    pub correct: u32,
    /// Labelled questions refused, unavailable, or answered without a probability.
    pub unanswered: u32,
    /// The reliability curve, lowest bin first.
    pub reliability: Vec<ReliabilityBin>,
    /// The threshold chosen; `None` with too few samples or when no confidence reaches the
    /// target accuracy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<Threshold>,
    /// The share of samples the threshold admits; 0.0 without a threshold.
    pub coverage: f64,
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use adk_core::{
        AdkError, AnswerStatus, Confidence, DecisionOutcome, DecisionProfile, DecisionResponse,
        ErrorCategory, ErrorComponent, InMemoryThresholdStore, NamedAnswer, NamedQuestion, Part,
        Receipt, SPEND_LIMIT_EXCEEDED_CODE, ThresholdedDecisionModel, async_trait,
    };

    use super::*;

    /// Answers every binary question with the `p_true` written in the request's state.
    struct Stated;

    #[async_trait]
    impl DecisionModel for Stated {
        fn name(&self) -> &str {
            "stated"
        }

        fn profile(&self) -> DecisionProfile {
            DecisionProfile::new(Readout::Native)
        }

        async fn decide(&self, request: DecisionRequest) -> adk_core::Result<DecisionResponse> {
            let p_true: f64 =
                request.state.iter().find_map(Part::text).and_then(|t| t.parse().ok()).unwrap();
            let receipt = Receipt::new(&request.model, request.input_digest()).with_provider("lab");
            let answers = request
                .questions
                .iter()
                .map(|question| {
                    let confidence =
                        Confidence::new(p_true.max(1.0 - p_true), ConfidenceKind::MaxProbability);
                    let answer = Answer::binary(p_true).unwrap();
                    let status = AnswerStatus::answered(answer, confidence, Readout::Native);
                    NamedAnswer::new(&question.name, status)
                })
                .collect();
            Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
        }
    }

    fn binary(name: &str) -> NamedQuestion {
        NamedQuestion::new(name, format!("Is it {name}?"), QuestionKind::binary())
    }

    fn request(p_true: f64, names: &[&str]) -> DecisionRequest {
        names.iter().fold(
            DecisionRequest::new("lab-1").with_state(Part::text_part(p_true.to_string())),
            |request, name| request.with_question(binary(name)),
        )
    }

    /// Ten right at 0.95, five right and five wrong at 0.85, five wrong at 0.75.
    fn examples(names: &[&str]) -> Vec<CalibrationExample> {
        let mut examples = Vec::new();
        let mut add = |p_true: f64, label: bool, count: usize| {
            for _ in 0..count {
                let example = names
                    .iter()
                    .fold(CalibrationExample::new(request(p_true, names)), |example, name| {
                        example.with_label(*name, label)
                    });
                examples.push(example);
            }
        };
        add(0.95, true, 10);
        add(0.85, true, 5);
        add(0.85, false, 5);
        add(0.75, false, 5);
        examples
    }

    #[tokio::test]
    async fn the_threshold_is_the_lowest_confidence_that_reaches_the_target() {
        let report = CalibrationRun::new(Arc::new(Stated))
            .with_examples(examples(&["command"]))
            .with_min_samples(10)
            .run()
            .await
            .unwrap();

        let command = report.question("command").unwrap();
        assert_eq!((command.samples, command.correct, command.unanswered), (25, 15, 0));
        let threshold = command.threshold.clone().unwrap();
        assert_eq!(
            (threshold.min_confidence, threshold.kind, threshold.readout),
            (0.95, ConfidenceKind::MaxProbability, Readout::Native)
        );
        assert_eq!(threshold.reliability, command.reliability);
        assert!((command.coverage - 0.4).abs() < 1e-9);

        let filled: Vec<(usize, u32, u32)> = command
            .reliability
            .iter()
            .enumerate()
            .filter(|(_, bin)| bin.count > 0)
            .map(|(index, bin)| (index, bin.count, bin.correct))
            .collect();
        assert_eq!(filled, vec![(7, 5, 0), (8, 10, 5), (9, 10, 10)]);
        assert_eq!(command.reliability.len(), 10);
        assert_eq!(command.reliability[9].upper, 1.0);

        let relaxed = CalibrationRun::new(Arc::new(Stated))
            .with_examples(examples(&["command"]))
            .with_min_samples(10)
            .with_target_accuracy(0.6)
            .run()
            .await
            .unwrap();
        assert_eq!(relaxed.questions[0].threshold.as_ref().unwrap().min_confidence, 0.75);
    }

    #[tokio::test]
    async fn too_few_samples_or_an_unreachable_target_choose_no_threshold() {
        let few = CalibrationRun::new(Arc::new(Stated))
            .with_examples(examples(&["command"]))
            .with_min_samples(30)
            .run()
            .await
            .unwrap();
        assert_eq!(few.questions[0].samples, 25);
        assert_eq!(few.questions[0].threshold, None, "25 samples are fewer than 30");

        let unreachable = CalibrationRun::new(Arc::new(Stated))
            .with_examples(examples(&["command"]).into_iter().skip(10))
            .with_min_samples(5)
            .with_target_accuracy(0.9)
            .run()
            .await
            .unwrap();
        assert_eq!(unreachable.questions[0].threshold, None);
        assert_eq!(unreachable.questions[0].coverage, 0.0);
        let store = InMemoryThresholdStore::new();
        assert_eq!(unreachable.write(&store).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn thresholds_written_for_one_batch_never_apply_to_another() {
        let report = CalibrationRun::new(Arc::new(Stated))
            .with_examples(examples(&["command", "grave"]))
            .with_min_samples(10)
            .run()
            .await
            .unwrap();
        assert_eq!(report.questions.len(), 2);
        let store = Arc::new(InMemoryThresholdStore::new());
        assert_eq!(report.write(store.as_ref()).await.unwrap(), 2);

        let model = ThresholdedDecisionModel::new(Arc::new(Stated), store);
        let unsure = |response: &DecisionResponse, name: &str| {
            matches!(response.answer(name), Some(AnswerStatus::Unsure { .. }))
        };
        let tuned = model.decide(request(0.85, &["command", "grave"])).await.unwrap();
        assert!(unsure(&tuned, "command") && unsure(&tuned, "grave"));
        let confident = model.decide(request(0.95, &["command", "grave"])).await.unwrap();
        assert!(!unsure(&confident, "command"));

        for batch in [&["command"][..], &["grave", "command"][..], &["command", "grave", "app"][..]]
        {
            let response = model.decide(request(0.85, batch)).await.unwrap();
            assert!(
                response.answers.iter().all(|a| matches!(a.status, AnswerStatus::Answered { .. })),
                "batch {batch:?} was not calibrated: {response:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_label_that_fits_no_question_is_refused() {
        let wrong_name =
            CalibrationExample::new(request(0.9, &["command"])).with_label("cmd", true);
        let wrong_kind =
            CalibrationExample::new(request(0.9, &["command"])).with_label("command", "yes");
        for example in [wrong_name, wrong_kind] {
            let error = CalibrationRun::new(Arc::new(Stated))
                .with_example(example)
                .run()
                .await
                .unwrap_err();
            assert!(matches!(error, EvalError::ConfigError(_)), "{error}");
        }
        let error = CalibrationRun::new(Arc::new(Stated))
            .with_target_accuracy(0.0)
            .run()
            .await
            .unwrap_err();
        assert!(matches!(error, EvalError::ConfigError(_)));
    }

    /// [`Stated`], except that the state `fail` fails the call and `refuse` is refused by a
    /// spend cap; counts the calls it receives.
    #[derive(Default)]
    struct Flaky {
        calls: AtomicUsize,
    }

    fn upstream_error() -> AdkError {
        AdkError::model("upstream unavailable")
    }

    #[async_trait]
    impl DecisionModel for Flaky {
        fn name(&self) -> &str {
            "flaky"
        }

        fn profile(&self) -> DecisionProfile {
            DecisionProfile::new(Readout::Native)
        }

        async fn decide(&self, request: DecisionRequest) -> adk_core::Result<DecisionResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match request.state.iter().find_map(Part::text) {
                Some("fail") => Err(upstream_error()),
                Some("refuse") => Err(AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::Forbidden,
                    SPEND_LIMIT_EXCEEDED_CODE,
                    "spend cap reached",
                )),
                _ => Stated.decide(request).await,
            }
        }
    }

    fn stated(text: &str) -> CalibrationExample {
        let request = DecisionRequest::new("lab-1")
            .with_state(Part::text_part(text))
            .with_question(binary("command"));
        CalibrationExample::new(request).with_label("command", true)
    }

    #[tokio::test]
    async fn every_label_is_checked_before_the_first_call() {
        let model = Arc::new(Flaky::default());
        let mut examples = examples(&["command"]);
        examples.push(CalibrationExample::new(request(0.9, &["command"])).with_label("cmd", true));

        let error =
            CalibrationRun::new(model.clone()).with_examples(examples).run().await.unwrap_err();

        assert!(matches!(error, EvalError::ConfigError(_)), "{error}");
        assert_eq!(model.calls.load(Ordering::SeqCst), 0, "no call is paid for before the check");
    }

    #[tokio::test]
    async fn a_failed_example_is_recorded_and_the_run_goes_on() {
        let model = Arc::new(Flaky::default());
        let mut examples = examples(&["command"]);
        examples.insert(3, stated("fail"));

        let report = CalibrationRun::new(model.clone())
            .with_examples(examples)
            .with_min_samples(10)
            .run()
            .await
            .unwrap();

        assert_eq!(model.calls.load(Ordering::SeqCst), 26);
        let error = upstream_error();
        let failed =
            FailedExample { index: 3, code: error.code.to_string(), message: error.to_string() };
        assert_eq!(report.failed, vec![failed]);
        let command = report.question("command").unwrap();
        assert_eq!((command.samples, command.correct, command.unanswered), (25, 15, 0));
        assert_eq!(command.threshold.as_ref().unwrap().min_confidence, 0.95);
    }

    #[tokio::test]
    async fn a_refusal_ends_the_run_and_a_run_with_no_answer_fails() {
        let mut refused = examples(&["command"]);
        refused.insert(2, stated("refuse"));
        let model = Arc::new(Flaky::default());
        let error =
            CalibrationRun::new(model.clone()).with_examples(refused).run().await.unwrap_err();
        assert!(error.is_refusal(), "{error}");
        assert_eq!(model.calls.load(Ordering::SeqCst), 3, "nothing is sent after a refusal");

        let error = CalibrationRun::new(Arc::new(Flaky::default()))
            .with_examples([stated("fail"), stated("fail")])
            .run()
            .await
            .unwrap_err();
        assert!(
            matches!(&error, EvalError::AgentError(message) if message.contains("upstream unavailable")),
            "{error}"
        );
    }

    /// Answers every choice question with 0.9 on its first option.
    struct First;

    #[async_trait]
    impl DecisionModel for First {
        fn name(&self) -> &str {
            "first"
        }

        fn profile(&self) -> DecisionProfile {
            DecisionProfile::new(Readout::Native)
        }

        async fn decide(&self, request: DecisionRequest) -> adk_core::Result<DecisionResponse> {
            let receipt = Receipt::new(&request.model, request.input_digest()).with_provider("lab");
            let answers = request
                .questions
                .iter()
                .map(|question| {
                    let confidence = Confidence::new(0.9, ConfidenceKind::MaxProbability);
                    let answer = Answer::choice(vec![0.9, 0.1]).unwrap();
                    let status = AnswerStatus::answered(answer, confidence, Readout::Native);
                    NamedAnswer::new(&question.name, status)
                })
                .collect();
            Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
        }
    }

    #[tokio::test]
    async fn a_boolean_label_names_a_boolean_option() {
        let example = |label: serde_json::Value| {
            let request = DecisionRequest::new("lab-1")
                .with_state(Part::text_part("Send it now."))
                .with_question(NamedQuestion::new(
                    "act",
                    "Should the assistant act?",
                    QuestionKind::choice([true, false]),
                ));
            let label: CalibrationLabel = serde_json::from_value(label).unwrap();
            CalibrationExample::new(request).with_label("act", label)
        };

        let report = CalibrationRun::new(Arc::new(First))
            .with_examples([example(serde_json::json!(true)), example(serde_json::json!(false))])
            .with_min_samples(1)
            .run()
            .await
            .unwrap();

        let act = report.question("act").unwrap();
        assert_eq!((act.samples, act.correct, act.unanswered), (2, 1, 0));
        let choice = QuestionKind::choice([true, false]);
        assert!(!label_fits(&QuestionKind::choice(["yes", "no"]), &CalibrationLabel::Binary(true)));
        assert!(label_fits(&choice, &CalibrationLabel::Binary(false)));
    }

    #[test]
    fn choice_and_score_answers_are_read_by_their_most_likely_option() {
        let choice = QuestionKind::choice(["calendar", "mail"]);
        let answer = Answer::choice(vec![0.2, 0.8]).unwrap();
        assert_eq!(is_correct(&choice, &answer, &"mail".into()), Some(true));
        assert_eq!(is_correct(&choice, &answer, &"calendar".into()), Some(false));
        let score = QuestionKind::score(["low", "high"]);
        let answer = Answer::score(vec![0.9, 0.1]).unwrap();
        assert_eq!(is_correct(&score, &answer, &"low".into()), Some(true));
        assert_eq!(is_correct(&score, &Answer::binary(0.9).unwrap(), &"low".into()), None);
    }
}
