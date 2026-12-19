//! Calibration thresholds for decision models: the caller's stored thresholds, keyed so a
//! threshold tuned on one model and one batch of questions never applies to another.
//!
//! A threshold says how confident an answer must be to count as [`AnswerStatus::Answered`]; an
//! answer below it becomes [`AnswerStatus::Unsure`]. Thresholds belong to the caller: they are
//! written by the caller, or by a calibration run the caller starts (`adk_eval::CalibrationRun`),
//! and nothing in the framework sets one.
//!
//! | Item | Use |
//! |---|---|
//! | [`ThresholdKey`] | `(provider, model version, question fingerprint, batch fingerprint)` |
//! | [`Threshold`] | the lowest admitted confidence, the [`ConfidenceKind`] and [`Readout`] it was tuned on, and its reliability curve |
//! | [`ThresholdStore`] | where thresholds are kept; [`InMemoryThresholdStore`] keeps them in memory |
//! | [`apply_thresholds`] | turns each answer below its stored threshold into [`AnswerStatus::Unsure`] |
//! | [`ThresholdedDecisionModel`] | a [`DecisionModel`] that applies the stored thresholds to every response of another |
//!
//! | Rule | Behaviour |
//! |---|---|
//! | Question fingerprint | `sha256:<hex>` over the canonical question: its name, text and kind, object keys sorted |
//! | Batch fingerprint | `sha256:<hex>` over the ordered list of the request's question fingerprints, so a threshold tuned on one batch shape never applies to another — Gemini Decision 2 answers depend on the batch |
//! | Model version | The served model the receipt reports, otherwise the requested model |
//! | Provider | The receipt's provider; empty when it reports none |
//! | No threshold | An answer whose key has no stored threshold stays [`AnswerStatus::Answered`], never [`AnswerStatus::Unsure`] |
//! | Provenance | A threshold applies only to answers of the [`ConfidenceKind`] and [`Readout`] it was tuned on; any other answer is left as it is, with a warning |
//! | Statuses | Only [`AnswerStatus::Answered`] changes; refused, unavailable and unsure answers are left as they are |
//!
//! # Example
//!
//! ```
//! use std::sync::Arc;
//!
//! use adk_core::{
//!     Answer, AnswerStatus, Confidence, ConfidenceKind, DecisionModel, DecisionOutcome,
//!     DecisionProfile, DecisionRequest, DecisionResponse, InMemoryThresholdStore, NamedAnswer,
//!     NamedQuestion, Part, QuestionKind, Readout, Receipt, Result, Threshold, ThresholdKey,
//!     ThresholdStore, ThresholdedDecisionModel, async_trait,
//! };
//!
//! /// Answers every binary question `true` with probability 0.8.
//! struct Leaning;
//!
//! #[async_trait]
//! impl DecisionModel for Leaning {
//!     fn name(&self) -> &str {
//!         "leaning"
//!     }
//!
//!     fn profile(&self) -> DecisionProfile {
//!         DecisionProfile::new(Readout::Native)
//!     }
//!
//!     async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
//!         let receipt = Receipt::new(&request.model, request.input_digest()).with_provider("lab");
//!         let mut answers = Vec::new();
//!         for question in &request.questions {
//!             let confidence = Confidence::new(0.8, ConfidenceKind::MaxProbability);
//!             let status = AnswerStatus::answered(Answer::binary(0.8)?, confidence, Readout::Native);
//!             answers.push(NamedAnswer::new(&question.name, status));
//!         }
//!         Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
//!     }
//! }
//!
//! # async fn demo() -> Result<()> {
//! let request = DecisionRequest::new("lab-decider-1")
//!     .with_state(Part::text_part("Delete every file in the folder."))
//!     .with_question(NamedQuestion::new("command", "Is this a command?", QuestionKind::binary()))
//!     .with_question(NamedQuestion::new("grave", "Is the action grave?", QuestionKind::binary()));
//!
//! // Only `grave` has a threshold, tuned on this model and this batch of two questions.
//! let store = Arc::new(InMemoryThresholdStore::new());
//! let receipt = Receipt::new("lab-decider-1", "").with_provider("lab");
//! let keys = ThresholdKey::for_questions(&request.questions, &receipt);
//! let threshold = Threshold::new(0.9, ConfidenceKind::MaxProbability, Readout::Native);
//! store.put(keys[1].clone(), threshold).await?;
//!
//! let model = ThresholdedDecisionModel::new(Arc::new(Leaning), store);
//! let response = model.decide(request).await?;
//! assert!(matches!(response.answer("command"), Some(AnswerStatus::Answered { .. })));
//! assert!(matches!(response.answer("grave"), Some(AnswerStatus::Unsure { .. })));
//! # Ok(())
//! # }
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(demo()).unwrap();
//! ```

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::{
    AnswerStatus, Confidence, ConfidenceKind, DecisionModel, DecisionProfile, DecisionRequest,
    DecisionResponse, NamedQuestion, Readout, Receipt, Result,
};

/// What a stored threshold applies to: one question of one batch, answered by one model
/// version of one provider.
///
/// # Example
///
/// ```
/// use adk_core::{NamedQuestion, QuestionKind, Receipt, ThresholdKey};
///
/// let command = NamedQuestion::new("command", "Is this a command?", QuestionKind::binary());
/// let grave = NamedQuestion::new("grave", "Is the action grave?", QuestionKind::binary());
/// let receipt = Receipt::new("gpt-6-luna", "").with_served_model("gpt-6-luna-2026-12-01").with_provider("openai");
///
/// let alone = ThresholdKey::for_questions(&[command.clone()], &receipt);
/// let paired = ThresholdKey::for_questions(&[command, grave], &receipt);
/// assert_eq!(alone[0].model_version, "gpt-6-luna-2026-12-01");
/// assert_eq!(alone[0].question_fingerprint, paired[0].question_fingerprint);
/// assert_ne!(alone[0], paired[0], "the same question in another batch has another key");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ThresholdKey {
    /// The provider that answered, such as `openai` or `gemini`; empty when its receipt
    /// reports none.
    pub provider: String,
    /// The model version that answered: the served model, otherwise the requested model.
    pub model_version: String,
    /// [`ThresholdKey::question_fingerprint`] of the question.
    pub question_fingerprint: String,
    /// [`ThresholdKey::batch_fingerprint`] of the request's questions.
    pub batch_fingerprint: String,
}

impl ThresholdKey {
    /// The key of a question with `question_fingerprint`, in a batch with
    /// `batch_fingerprint`, answered by `model_version` of `provider`.
    pub fn new(
        provider: impl Into<String>,
        model_version: impl Into<String>,
        question_fingerprint: impl Into<String>,
        batch_fingerprint: impl Into<String>,
    ) -> Self {
        Self {
            provider: provider.into(),
            model_version: model_version.into(),
            question_fingerprint: question_fingerprint.into(),
            batch_fingerprint: batch_fingerprint.into(),
        }
    }

    /// One key per question of `questions`, in order, for answers whose response carries
    /// `receipt`: the provider and model version come from the receipt, the fingerprints from
    /// the questions.
    pub fn for_questions(questions: &[NamedQuestion], receipt: &Receipt) -> Vec<Self> {
        let provider = receipt.provider.clone().unwrap_or_default();
        let model_version =
            receipt.served_model.clone().unwrap_or_else(|| receipt.requested_model.clone());
        let fingerprints: Vec<String> = questions.iter().map(Self::question_fingerprint).collect();
        let batch = batch_of(&fingerprints);
        fingerprints
            .into_iter()
            .map(|question| Self::new(provider.clone(), model_version.clone(), question, &batch))
            .collect()
    }

    /// `sha256:<hex>` over the canonical form of `question`: its name, text and kind, with
    /// object keys sorted at every level.
    pub fn question_fingerprint(question: &NamedQuestion) -> String {
        Receipt::digest_json(&serde_json::to_value(question).unwrap_or(Value::Null))
    }

    /// `sha256:<hex>` over the ordered list of the question fingerprints of `questions`.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{NamedQuestion, QuestionKind, ThresholdKey};
    ///
    /// let a = NamedQuestion::new("a", "Is it raining?", QuestionKind::binary());
    /// let b = NamedQuestion::new("b", "Is it cold?", QuestionKind::binary());
    /// assert_ne!(
    ///     ThresholdKey::batch_fingerprint(&[a.clone(), b.clone()]),
    ///     ThresholdKey::batch_fingerprint(&[b, a]),
    /// );
    /// ```
    pub fn batch_fingerprint(questions: &[NamedQuestion]) -> String {
        let fingerprints: Vec<String> = questions.iter().map(Self::question_fingerprint).collect();
        batch_of(&fingerprints)
    }
}

fn batch_of(fingerprints: &[String]) -> String {
    Receipt::digest_json(&Value::from(fingerprints))
}

/// The lowest confidence at which an answer counts as answered, the measure it applies to, and
/// the reliability curve it was chosen from.
///
/// # Example
///
/// ```
/// use adk_core::{Confidence, ConfidenceKind, Readout, Threshold};
///
/// let threshold = Threshold::new(0.85, ConfidenceKind::MaxProbability, Readout::Native);
/// let native = |value| Confidence::new(value, ConfidenceKind::MaxProbability);
/// assert_eq!(threshold.admits(native(0.9), Readout::Native), Some(true));
/// assert_eq!(threshold.admits(native(0.6), Readout::Native), Some(false));
/// assert_eq!(threshold.admits(native(0.9), Readout::Prompted), None, "another readout");
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Threshold {
    /// An answer whose confidence is below this value is unsure; from 0.0 to 1.0.
    pub min_confidence: f64,
    /// The measure the threshold compares.
    pub kind: ConfidenceKind,
    /// The readout of the answers the threshold was tuned on.
    pub readout: Readout,
    /// The reliability curve the threshold was chosen from, lowest bin first; empty when the
    /// threshold was set by hand.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reliability: Vec<ReliabilityBin>,
}

impl Threshold {
    /// A threshold of `min_confidence`, clamped to 0.0..=1.0, for confidences of `kind` read
    /// out as `readout`. A value that is not a number becomes 1.0, so it admits only certain
    /// answers.
    pub fn new(min_confidence: f64, kind: ConfidenceKind, readout: Readout) -> Self {
        let min_confidence =
            if min_confidence.is_nan() { 1.0 } else { min_confidence.clamp(0.0, 1.0) };
        Self { min_confidence, kind, readout, reliability: Vec::new() }
    }

    /// Records the reliability curve the threshold was chosen from.
    #[must_use]
    pub fn with_reliability(mut self, reliability: Vec<ReliabilityBin>) -> Self {
        self.reliability = reliability;
        self
    }

    /// Whether an answer with `confidence`, read out as `readout`, reaches the threshold;
    /// `None` when its kind or readout is not the one the threshold was tuned on.
    pub fn admits(&self, confidence: Confidence, readout: Readout) -> Option<bool> {
        (confidence.kind == self.kind && readout == self.readout)
            .then_some(confidence.value >= self.min_confidence)
    }
}

/// One bin of a reliability curve: the answers whose confidence fell in `lower..upper` (the
/// last bin includes 1.0), how many of them were right, and their mean confidence.
///
/// # Example
///
/// ```
/// use adk_core::ReliabilityBin;
///
/// let bin = ReliabilityBin::new(0.8, 0.9, 40, 34, 0.85);
/// assert_eq!(bin.accuracy(), Some(0.85));
/// assert_eq!(ReliabilityBin::new(0.0, 0.1, 0, 0, 0.0).accuracy(), None);
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ReliabilityBin {
    /// The lowest confidence in the bin.
    pub lower: f64,
    /// The confidence the bin ends before; the last bin includes it.
    pub upper: f64,
    /// How many answers fell in the bin.
    pub count: u32,
    /// How many of them were right.
    pub correct: u32,
    /// Their mean confidence; 0.0 for an empty bin.
    pub mean_confidence: f64,
}

impl ReliabilityBin {
    /// A bin over `lower..upper` holding `count` answers, `correct` of them right, with
    /// `mean_confidence`.
    pub fn new(lower: f64, upper: f64, count: u32, correct: u32, mean_confidence: f64) -> Self {
        Self { lower, upper, count, correct, mean_confidence }
    }

    /// The share of the bin's answers that were right; `None` for an empty bin.
    pub fn accuracy(&self) -> Option<f64> {
        if self.count == 0 {
            return None;
        }
        Some(f64::from(self.correct) / f64::from(self.count))
    }
}

/// Where a caller's thresholds are kept.
///
/// # Example
///
/// ```
/// use adk_core::{
///     ConfidenceKind, InMemoryThresholdStore, Readout, Threshold, ThresholdKey, ThresholdStore,
/// };
///
/// # async fn demo() -> adk_core::Result<()> {
/// let store = InMemoryThresholdStore::new();
/// let key = ThresholdKey::new("openai", "gpt-6-luna", "sha256:q", "sha256:b");
/// let threshold = Threshold::new(0.9, ConfidenceKind::MaxProbability, Readout::Native);
/// store.put(key.clone(), threshold.clone()).await?;
/// assert_eq!(store.get(&key).await?, Some(threshold));
/// # Ok(())
/// # }
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(demo()).unwrap();
/// ```
#[async_trait]
pub trait ThresholdStore: fmt::Debug + Send + Sync {
    /// The threshold stored under `key`, if any.
    ///
    /// # Errors
    ///
    /// Returns the store's error when it cannot be read.
    async fn get(&self, key: &ThresholdKey) -> Result<Option<Threshold>>;

    /// Stores `threshold` under `key`, replacing any threshold stored there.
    ///
    /// # Errors
    ///
    /// Returns the store's error when it cannot be written.
    async fn put(&self, key: ThresholdKey, threshold: Threshold) -> Result<()>;
}

/// A [`ThresholdStore`] that keeps thresholds in memory, for tests and short-lived processes.
///
/// # Example
///
/// See [`ThresholdStore`].
#[derive(Debug, Default)]
pub struct InMemoryThresholdStore {
    thresholds: RwLock<HashMap<ThresholdKey, Threshold>>,
}

impl InMemoryThresholdStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl ThresholdStore for InMemoryThresholdStore {
    async fn get(&self, key: &ThresholdKey) -> Result<Option<Threshold>> {
        Ok(self.thresholds.read().await.get(key).cloned())
    }

    async fn put(&self, key: ThresholdKey, threshold: Threshold) -> Result<()> {
        self.thresholds.write().await.insert(key, threshold);
        Ok(())
    }
}

/// Turns each answer of `response` whose confidence is below the threshold stored for it into
/// [`AnswerStatus::Unsure`]; `questions` are the questions of the request it answers, in order.
///
/// The [module documentation](self) lists the rules: an answer with no stored threshold stays
/// answered, and a threshold applies only to the confidence kind and readout it was tuned on.
///
/// # Errors
///
/// Returns the store's error when a threshold cannot be read.
///
/// # Example
///
/// See the [module documentation](self).
pub async fn apply_thresholds(
    store: &dyn ThresholdStore,
    questions: &[NamedQuestion],
    mut response: DecisionResponse,
) -> Result<DecisionResponse> {
    let keys = ThresholdKey::for_questions(questions, &response.receipt);
    let positions: HashMap<&str, usize> = questions
        .iter()
        .enumerate()
        .map(|(index, question)| (question.name.as_str(), index))
        .collect();
    for named in &mut response.answers {
        let AnswerStatus::Answered { confidence, readout, .. } = &named.status else {
            continue;
        };
        let (confidence, readout) = (*confidence, *readout);
        let Some(key) = positions.get(named.name.as_str()).map(|&index| &keys[index]) else {
            continue;
        };
        let Some(threshold) = store.get(key).await? else {
            continue;
        };
        match threshold.admits(confidence, readout) {
            Some(true) => {}
            Some(false) => {
                let status =
                    std::mem::replace(&mut named.status, AnswerStatus::unavailable(String::new()));
                named.status = match status {
                    AnswerStatus::Answered { answer, confidence, readout } => {
                        AnswerStatus::unsure(answer, confidence, readout)
                    }
                    other @ (AnswerStatus::Refused { .. }
                    | AnswerStatus::Unsure { .. }
                    | AnswerStatus::Unavailable { .. }) => other,
                };
            }
            None => tracing::warn!(
                decision.question = %named.name,
                threshold.kind = ?threshold.kind,
                threshold.readout = ?threshold.readout,
                answer.kind = ?confidence.kind,
                answer.readout = ?readout,
                "stored decision threshold was tuned on another confidence kind or readout; \
                 the answer is left as it is"
            ),
        }
    }
    Ok(response)
}

/// A [`DecisionModel`] that answers with another and applies the caller's stored thresholds to
/// every response ([`apply_thresholds`]).
///
/// Its name and profile are the inner model's.
///
/// # Example
///
/// See the [module documentation](self).
#[derive(Clone)]
pub struct ThresholdedDecisionModel {
    inner: Arc<dyn DecisionModel>,
    store: Arc<dyn ThresholdStore>,
}

impl fmt::Debug for ThresholdedDecisionModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThresholdedDecisionModel")
            .field("inner", &self.inner.name())
            .field("store", &self.store)
            .finish()
    }
}

impl ThresholdedDecisionModel {
    /// A model that answers with `inner` and applies the thresholds in `store`.
    pub fn new(inner: Arc<dyn DecisionModel>, store: Arc<dyn ThresholdStore>) -> Self {
        Self { inner, store }
    }
}

#[async_trait]
impl DecisionModel for ThresholdedDecisionModel {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn profile(&self) -> DecisionProfile {
        self.inner.profile()
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        let questions = request.questions.clone();
        let response = self.inner.decide(request).await?;
        apply_thresholds(self.store.as_ref(), &questions, response).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Answer, DecisionOutcome, NamedAnswer, QuestionKind};

    fn question(name: &str) -> NamedQuestion {
        NamedQuestion::new(name, format!("Is {name} true?"), QuestionKind::binary())
    }

    fn receipt() -> Receipt {
        Receipt::new("gemini-decision-2", "sha256:in").with_provider("gemini")
    }

    fn answered(name: &str, confidence: f64) -> NamedAnswer {
        let status = AnswerStatus::answered(
            Answer::binary(confidence).unwrap(),
            Confidence::new(confidence, ConfidenceKind::MaxProbability),
            Readout::Native,
        );
        NamedAnswer::new(name, status)
    }

    fn response(answers: Vec<NamedAnswer>) -> DecisionResponse {
        DecisionResponse::new(DecisionOutcome::Answered, answers, receipt())
    }

    fn native(min_confidence: f64) -> Threshold {
        Threshold::new(min_confidence, ConfidenceKind::MaxProbability, Readout::Native)
    }

    fn is_unsure(response: &DecisionResponse, name: &str) -> bool {
        matches!(response.answer(name), Some(AnswerStatus::Unsure { .. }))
    }

    #[tokio::test]
    async fn a_threshold_applies_only_to_the_batch_it_was_tuned_on() {
        let store = InMemoryThresholdStore::new();
        let tuned = [question("command"), question("grave")];
        let key = ThresholdKey::for_questions(&tuned, &receipt())[0].clone();
        store.put(key, native(0.9)).await.unwrap();

        let low = || answered("command", 0.7);
        let same = apply_thresholds(&store, &tuned, response(vec![low(), answered("grave", 0.7)]))
            .await
            .unwrap();
        assert!(is_unsure(&same, "command"));
        assert!(!is_unsure(&same, "grave"), "no threshold was stored for `grave`");

        let alone = [question("command")];
        let reordered = [question("grave"), question("command")];
        let extended = [question("command"), question("grave"), question("app")];
        for batch in [&alone[..], &reordered[..], &extended[..]] {
            let answers = batch.iter().map(|q| answered(&q.name, 0.7)).collect();
            let applied = apply_thresholds(&store, batch, response(answers)).await.unwrap();
            assert!(
                applied.answers.iter().all(|a| matches!(a.status, AnswerStatus::Answered { .. })),
                "a threshold tuned on another batch never applies: {applied:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_threshold_applies_only_to_the_model_version_it_was_tuned_on() {
        let store = InMemoryThresholdStore::new();
        let batch = [question("command")];
        let key = ThresholdKey::for_questions(&batch, &receipt())[0].clone();
        store.put(key, native(0.9)).await.unwrap();

        let mut other = response(vec![answered("command", 0.7)]);
        other.receipt = receipt().with_served_model("gemini-decision-2-002");
        let applied = apply_thresholds(&store, &batch, other).await.unwrap();
        assert!(!is_unsure(&applied, "command"));
    }

    #[tokio::test]
    async fn answers_at_or_above_the_threshold_and_other_statuses_are_unchanged() {
        let store = InMemoryThresholdStore::new();
        let batch = [question("a"), question("b"), question("c")];
        for key in ThresholdKey::for_questions(&batch, &receipt()) {
            store.put(key, native(0.8)).await.unwrap();
        }
        let answers = vec![
            answered("a", 0.8),
            NamedAnswer::new("b", AnswerStatus::refused("safety")),
            NamedAnswer::new("c", AnswerStatus::unavailable("no extension kinds")),
        ];
        let original = response(answers);
        let applied = apply_thresholds(&store, &batch, original.clone()).await.unwrap();
        assert_eq!(applied, original);
    }

    #[tokio::test]
    async fn a_threshold_of_another_kind_or_readout_is_not_applied() {
        let store = InMemoryThresholdStore::new();
        let batch = [question("a")];
        let key = ThresholdKey::for_questions(&batch, &receipt())[0].clone();
        store
            .put(key, Threshold::new(0.9, ConfidenceKind::SpreadAware, Readout::Native))
            .await
            .unwrap();
        let original = response(vec![answered("a", 0.5)]);
        let applied = apply_thresholds(&store, &batch, original.clone()).await.unwrap();
        assert_eq!(applied, original);
    }

    #[tokio::test]
    async fn the_unsure_answer_keeps_its_probabilities() {
        let store = InMemoryThresholdStore::new();
        let batch = [question("a")];
        let key = ThresholdKey::for_questions(&batch, &receipt())[0].clone();
        store.put(key, native(0.9)).await.unwrap();
        let applied =
            apply_thresholds(&store, &batch, response(vec![answered("a", 0.6)])).await.unwrap();
        let expected = AnswerStatus::unsure(
            Answer::binary(0.6).unwrap(),
            Confidence::new(0.6, ConfidenceKind::MaxProbability),
            Readout::Native,
        );
        assert_eq!(applied.answers[0].status, expected);
    }

    #[test]
    fn fingerprints_cover_name_text_and_kind_and_the_key_takes_the_served_model() {
        let base = question("a");
        let fingerprint = ThresholdKey::question_fingerprint(&base);
        assert!(fingerprint.starts_with("sha256:"));
        assert_eq!(fingerprint, ThresholdKey::question_fingerprint(&question("a")));
        let changed = [
            NamedQuestion::new("b", "Is a true?", QuestionKind::binary()),
            NamedQuestion::new("a", "Is a false?", QuestionKind::binary()),
            NamedQuestion::new("a", "Is a true?", QuestionKind::choice(["yes", "no"])),
        ];
        for question in &changed {
            assert_ne!(ThresholdKey::question_fingerprint(question), fingerprint);
        }

        let served = receipt().with_served_model("gemini-decision-2-002");
        let key = ThresholdKey::for_questions(std::slice::from_ref(&base), &served).remove(0);
        let expected = ThresholdKey::new(
            "gemini",
            "gemini-decision-2-002",
            fingerprint.clone(),
            ThresholdKey::batch_fingerprint(&[base]),
        );
        assert_eq!(key, expected);
        let unserved = Receipt::new("m", "");
        let key = ThresholdKey::for_questions(&[question("a")], &unserved).remove(0);
        assert_eq!((key.provider.as_str(), key.model_version.as_str()), ("", "m"));
    }

    #[test]
    fn thresholds_clamp_and_round_trip() {
        assert_eq!(native(1.4).min_confidence, 1.0);
        assert_eq!(native(-0.2).min_confidence, 0.0);
        assert_eq!(native(f64::NAN).min_confidence, 1.0);
        let threshold =
            native(0.85).with_reliability(vec![ReliabilityBin::new(0.8, 0.9, 10, 9, 0.84)]);
        let value = serde_json::to_value(&threshold).unwrap();
        assert_eq!(value["minConfidence"], 0.85);
        assert_eq!(value["reliability"][0]["meanConfidence"], 0.84);
        assert_eq!(serde_json::from_value::<Threshold>(value).unwrap(), threshold);
    }
}
