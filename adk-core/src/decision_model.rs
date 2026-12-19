//! Decision models: a model answers named, bounded questions about a state with one probability
//! vector per question, a confidence that names its kind, how the probabilities were produced,
//! and a receipt.
//!
//! | Item | Use |
//! |---|---|
//! | [`DecisionModel`] | the trait every decision backend implements: native decision APIs, logprob readouts over generative models, and prompted models |
//! | [`DecisionRequest`] | the state ([`Part`]s), instructions and [`NamedQuestion`]s of one call |
//! | [`QuestionKind`] | binary, choice among [`ChoiceKey`]s, score over [`ScoreLevel`]s, or a provider's own kind sent verbatim |
//! | [`DecisionResponse`] | a [`DecisionOutcome`], one [`NamedAnswer`] per question, and the call's [`Receipt`] |
//! | [`AnswerStatus`] | answered, refused, unsure or unavailable; an answer carries an [`Answer`], a [`Confidence`] and a [`Readout`] |
//! | [`DecisionProfile`] | what a backend accepts; [`DecisionProfile::check`] refuses a request before it is sent |
//! | [`normalize_probabilities`] | turns non-negative weights into a probability vector that sums to 1 |
//!
//! | Rule | Behaviour |
//! |---|---|
//! | Order | A response holds one answer per question, in request order, whatever its outcome |
//! | Probabilities | A binary answer is `p_true`; a choice or score answer is one probability per option or level, in request order, summing to 1 within [`PROBABILITY_TOLERANCE`] |
//! | Block and refusal | A provider that blocks the whole request returns [`DecisionOutcome::Blocked`] with every answer [`AnswerStatus::Refused`] ([`DecisionResponse::blocked`]); a refusal of one question is that answer's status |
//! | Provenance | Every answer names its [`Readout`], so a threshold tuned on native probabilities is never applied to prompted ones |
//! | Limits | A backend checks the request against its [`DecisionProfile`] before sending it |
//! | Metering | A backend calls its provider inside the current [`ModelCallScope`](crate::ModelCallScope) ([`meter_usage`](crate::meter_usage)), so run budgets and the spend ledger apply |
//! | No authority | A probability or confidence authorizes nothing: thresholds are the caller's, and policy decides |
//!
//! The `conformance` feature adds `decision_model_conformance_tests!`, the suite every backend
//! passes.
//!
//! # Example
//!
//! ```rust
//! use adk_core::{
//!     Answer, AnswerStatus, Confidence, ConfidenceKind, DecisionModel, DecisionOutcome,
//!     DecisionProfile, DecisionRequest, DecisionResponse, NamedAnswer, NamedQuestion, Part,
//!     QuestionKind, Readout, Receipt, Result, async_trait,
//! };
//!
//! /// Answers every question with an even distribution.
//! struct Even;
//!
//! #[async_trait]
//! impl DecisionModel for Even {
//!     fn name(&self) -> &str {
//!         "even"
//!     }
//!
//!     fn profile(&self) -> DecisionProfile {
//!         DecisionProfile::new(Readout::Native).with_max_questions(16)
//!     }
//!
//!     async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
//!         self.profile().check(&request)?;
//!         let mut answers = Vec::with_capacity(request.questions.len());
//!         for question in &request.questions {
//!             let answer = match &question.kind {
//!                 QuestionKind::Binary { .. } => Answer::binary(0.5)?,
//!                 QuestionKind::Choice { options, .. } => Answer::choice(vec![1.0; options.len()])?,
//!                 QuestionKind::Score { levels, .. } => Answer::score(vec![1.0; levels.len()])?,
//!                 _ => {
//!                     let status = AnswerStatus::unavailable("this model answers no extension kind");
//!                     answers.push(NamedAnswer::new(&question.name, status));
//!                     continue;
//!                 }
//!             };
//!             let confidence = Confidence::new(
//!                 answer.max_probability().unwrap_or_default(),
//!                 ConfidenceKind::MaxProbability,
//!             );
//!             let status = AnswerStatus::answered(answer, confidence, Readout::Native);
//!             answers.push(NamedAnswer::new(&question.name, status));
//!         }
//!         let receipt = Receipt::new(&request.model, request.input_digest());
//!         Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
//!     }
//! }
//!
//! # async fn demo() -> Result<()> {
//! let request = DecisionRequest::new("even-1")
//!     .with_state(Part::text_part("Customer: I was charged twice this month."))
//!     .with_question(NamedQuestion::new(
//!         "refund",
//!         "Does the customer ask for a refund?",
//!         QuestionKind::binary(),
//!     ))
//!     .with_question(NamedQuestion::new(
//!         "team",
//!         "Which team should answer?",
//!         QuestionKind::choice(["billing", "support"]),
//!     ));
//! let response = Even.decide(request).await?;
//! assert_eq!(response.answers[1].name, "team");
//! let answer = response.answer("team").and_then(AnswerStatus::answer);
//! assert_eq!(answer.and_then(Answer::most_likely), Some(0));
//! # Ok(())
//! # }
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(demo()).unwrap();
//! ```

use std::collections::HashSet;
use std::fmt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{AdkError, EndUser, ErrorCategory, ErrorComponent, Part, Receipt, Result};

/// Code of the error [`DecisionProfile::check`] returns when a request breaks a limit of the
/// profile.
pub const DECISION_PROFILE_CODE: &str = "decision.profile";

/// Code of the error [`DecisionProfile::check`] returns when a request is malformed whatever
/// the backend: no questions, a repeated name, a choice with fewer than two options.
pub const DECISION_INVALID_REQUEST_CODE: &str = "decision.invalid_request";

/// Code of the error [`normalize_probabilities`] and the [`Answer`] constructors return for
/// weights that make no probability vector.
pub const DECISION_INVALID_PROBABILITIES_CODE: &str = "decision.invalid_probabilities";

/// How far from 1 the sum of a probability vector may be, and how far outside 0..=1 a binary
/// probability may be before [`Answer::binary`] refuses it.
pub const PROBABILITY_TOLERANCE: f64 = 1e-6;

/// One call to a decision model: the model, what the questions are about, instructions, the
/// questions, and provider options.
///
/// # Example
///
/// ```rust
/// use adk_core::{DecisionOptions, DecisionRequest, NamedQuestion, Part, QuestionKind};
///
/// let request = DecisionRequest::new("gpt-6-luna")
///     .with_instruction(Part::text_part("Answer about the support ticket."))
///     .with_state(Part::text_part("The export button does nothing since the update."))
///     .with_question(NamedQuestion::new(
///         "severity",
///         "How severe is the problem?",
///         QuestionKind::score(["cosmetic", "degraded", "blocking"]),
///     ))
///     .with_options(DecisionOptions::new().with_cache_key("support-triage"));
/// assert_eq!(request.questions.len(), 1);
/// assert!(request.input_digest().starts_with("sha256:"));
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DecisionRequest {
    /// The model identifier; empty asks the backend's default model.
    pub model: String,
    /// What the questions are about: text, images, documents.
    #[serde(default)]
    pub state: Vec<Part>,
    /// Instructions that apply to every question.
    #[serde(default)]
    pub instructions: Vec<Part>,
    /// Answered in this order; names are unique and invisible to the model where the API allows.
    pub questions: Vec<NamedQuestion>,
    /// Caching, end-user identity, priority and provider-specific fields.
    #[serde(default)]
    pub options: DecisionOptions,
}

impl DecisionRequest {
    /// A request to `model` with no state, instructions or questions yet.
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            state: Vec::new(),
            instructions: Vec::new(),
            questions: Vec::new(),
            options: DecisionOptions::default(),
        }
    }

    /// Appends a part to the state the questions are about.
    pub fn with_state(mut self, part: Part) -> Self {
        self.state.push(part);
        self
    }

    /// Appends an instruction that applies to every question.
    pub fn with_instruction(mut self, part: Part) -> Self {
        self.instructions.push(part);
        self
    }

    /// Appends a question; answers come back in the order questions were added.
    pub fn with_question(mut self, question: NamedQuestion) -> Self {
        self.questions.push(question);
        self
    }

    /// Replaces the provider options.
    pub fn with_options(mut self, options: DecisionOptions) -> Self {
        self.options = options;
        self
    }

    /// `sha256:<hex>` over the request's canonical body, media included: the value a
    /// backend puts in its [`Receipt::input_digest`].
    ///
    /// The body is the model, the state and instructions as [`Receipt::canonical_part`] gives
    /// each part, the questions and the options, with object keys sorted at every level. Two
    /// requests digest alike exactly when they ask the same model the same questions about the
    /// same state.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{DecisionRequest, NamedQuestion, Part, QuestionKind};
    ///
    /// let ask = |bytes: Vec<u8>| {
    ///     DecisionRequest::new("gemini-decision-2")
    ///         .with_state(Part::inline_data("image/png", bytes))
    ///         .with_question(NamedQuestion::new("cat", "Is there a cat?", QuestionKind::binary()))
    /// };
    /// assert_eq!(ask(vec![1, 2]).input_digest(), ask(vec![1, 2]).input_digest());
    /// assert_ne!(ask(vec![1, 2]).input_digest(), ask(vec![1, 3]).input_digest());
    /// ```
    pub fn input_digest(&self) -> String {
        let body = serde_json::json!({
            "model": self.model,
            "state": canonical_parts(&self.state),
            "instructions": canonical_parts(&self.instructions),
            "questions": serde_json::to_value(&self.questions).unwrap_or(Value::Null),
            "options": serde_json::to_value(&self.options).unwrap_or(Value::Null),
        });
        Receipt::digest_json(&body)
    }
}

/// One question: a name unique in its request, the full question for the model, and its kind.
///
/// Some providers never show the model the name, so `text` states the whole question.
///
/// # Example
///
/// ```rust
/// use adk_core::{NamedQuestion, QuestionKind};
///
/// let question = NamedQuestion::new(
///     "is_command",
///     "Is the speaker asking the assistant to do something now?",
///     QuestionKind::described_binary("A request to act now", "Thinking aloud or talking to someone else"),
/// );
/// assert_eq!(question.name, "is_command");
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct NamedQuestion {
    /// The key its answer comes back under; unique in its request.
    pub name: String,
    /// The whole question, as the model reads it.
    pub text: String,
    /// What kind of answer it takes.
    pub kind: QuestionKind,
}

impl NamedQuestion {
    /// The question `text`, answered under `name`, of `kind`.
    pub fn new(name: impl Into<String>, text: impl Into<String>, kind: QuestionKind) -> Self {
        Self { name: name.into(), text: text.into(), kind }
    }
}

/// The kind of answer a question takes.
///
/// Variants are non-exhaustive: build them with the constructors and match them with `..`.
///
/// # Example
///
/// ```rust
/// use adk_core::QuestionKind;
/// use serde_json::json;
///
/// let kind = QuestionKind::described_choice([("billing", "Charges and refunds"), ("support", "")]);
/// assert_eq!(
///     serde_json::to_value(&kind)?,
///     json!({ "type": "choice", "options": ["billing", "support"], "descriptions": ["Charges and refunds", ""] }),
/// );
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
#[non_exhaustive]
pub enum QuestionKind {
    /// Is the question true of the state? Answered with [`Answer::Binary`].
    #[non_exhaustive]
    Binary {
        /// What true means, when the question alone does not say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        true_description: Option<String>,
        /// What false means, when the question alone does not say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        false_description: Option<String>,
    },
    /// Which one of the options fits? Answered with [`Answer::Choice`].
    #[non_exhaustive]
    Choice {
        /// At least two distinct options, in the order the answer's probabilities follow.
        options: Vec<ChoiceKey>,
        /// What each option means, one entry per option; empty when the options speak for
        /// themselves.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        descriptions: Vec<Option<String>>,
    },
    /// Which level of a rubric fits? Answered with [`Answer::Score`].
    #[non_exhaustive]
    Score {
        /// At least two levels, lowest first, in the order the answer's probabilities follow.
        levels: Vec<ScoreLevel>,
    },
    /// Sent verbatim to the named provider, such as a System One `box` question.
    #[non_exhaustive]
    Extension {
        /// The provider the question is for.
        provider: String,
        /// The question as that provider takes it.
        body: Value,
    },
}

impl QuestionKind {
    /// A binary question with no descriptions of true and false.
    pub fn binary() -> Self {
        Self::Binary { true_description: None, false_description: None }
    }

    /// A binary question that says what true and false mean.
    pub fn described_binary(
        true_description: impl Into<String>,
        false_description: impl Into<String>,
    ) -> Self {
        Self::Binary {
            true_description: Some(true_description.into()),
            false_description: Some(false_description.into()),
        }
    }

    /// A choice among `options`, in order, without descriptions.
    pub fn choice<K: Into<ChoiceKey>>(options: impl IntoIterator<Item = K>) -> Self {
        Self::Choice {
            options: options.into_iter().map(Into::into).collect(),
            descriptions: Vec::new(),
        }
    }

    /// A choice among options, in order, each with what it means.
    pub fn described_choice<K: Into<ChoiceKey>, D: Into<String>>(
        options: impl IntoIterator<Item = (K, D)>,
    ) -> Self {
        let (options, descriptions): (Vec<ChoiceKey>, Vec<Option<String>>) = options
            .into_iter()
            .map(|(option, description)| (option.into(), Some(description.into())))
            .unzip();
        Self::Choice { options, descriptions }
    }

    /// A score over `levels`, lowest first.
    pub fn score<L: Into<ScoreLevel>>(levels: impl IntoIterator<Item = L>) -> Self {
        Self::Score { levels: levels.into_iter().map(Into::into).collect() }
    }

    /// A question of a kind only `provider` offers, sent as `body`.
    pub fn extension(provider: impl Into<String>, body: Value) -> Self {
        Self::Extension { provider: provider.into(), body }
    }
}

/// One option of a choice question: a text value, or a boolean where the provider takes one.
///
/// Serialized as the bare string or boolean.
///
/// # Example
///
/// ```rust
/// use adk_core::ChoiceKey;
///
/// assert_eq!(ChoiceKey::from("billing").to_string(), "billing");
/// assert_eq!(serde_json::to_value(ChoiceKey::from(true))?, serde_json::json!(true));
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum ChoiceKey {
    /// A text option, such as `billing`.
    Text(String),
    /// A boolean option, which OpenAI Decisions accepts.
    Bool(bool),
}

impl fmt::Display for ChoiceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f.write_str(text),
            Self::Bool(value) => write!(f, "{value}"),
        }
    }
}

impl From<&str> for ChoiceKey {
    fn from(text: &str) -> Self {
        Self::Text(text.to_string())
    }
}

impl From<String> for ChoiceKey {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<bool> for ChoiceKey {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

/// One level of a score question: a label and, optionally, what it means.
///
/// # Example
///
/// ```rust
/// use adk_core::ScoreLevel;
///
/// let level = ScoreLevel::new("high").with_description("Money moves or data is deleted");
/// assert_eq!(level.label, "high");
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ScoreLevel {
    /// The level's label.
    pub label: String,
    /// What the level means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl ScoreLevel {
    /// A level labelled `label`, without a description.
    pub fn new(label: impl Into<String>) -> Self {
        Self { label: label.into(), description: None }
    }

    /// Sets what the level means.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

impl From<&str> for ScoreLevel {
    fn from(label: &str) -> Self {
        Self::new(label)
    }
}

impl From<String> for ScoreLevel {
    fn from(label: String) -> Self {
        Self::new(label)
    }
}

/// Provider options of a decision request; every option is unset by default.
///
/// # Example
///
/// ```rust
/// use adk_core::{DecisionOptions, EndUser};
///
/// let options = DecisionOptions::new()
///     .with_cache_key("tenant-7")
///     .with_end_user(EndUser::hashed(b"application salt", "user-42"))
///     .with_priority()
///     .with_extension("openai", serde_json::json!({ "prompt_cache_options": { "ttl": "30m" } }));
/// assert!(options.priority);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct DecisionOptions {
    /// A cache routing key, for providers that cache decision prompts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_key: Option<String>,
    /// The end user the request is made for, as an opaque identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_user: Option<EndUser>,
    /// Asks for priority processing where the provider offers it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub priority: bool,
    /// Provider-specific fields, keyed by provider.
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub extensions: Map<String, Value>,
}

impl DecisionOptions {
    /// Options with nothing set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the cache routing key.
    pub fn with_cache_key(mut self, key: impl Into<String>) -> Self {
        self.cache_key = Some(key.into());
        self
    }

    /// Sets the end user the request is made for.
    pub fn with_end_user(mut self, end_user: EndUser) -> Self {
        self.end_user = Some(end_user);
        self
    }

    /// Asks for priority processing.
    pub fn with_priority(mut self) -> Self {
        self.priority = true;
        self
    }

    /// Sets the fields for `provider`, replacing any set before.
    pub fn with_extension(mut self, provider: impl Into<String>, fields: Value) -> Self {
        self.extensions.insert(provider.into(), fields);
        self
    }
}

/// What a decision model answered: the outcome, one answer per question in request order, and
/// the call's receipt.
///
/// # Example
///
/// ```rust
/// use adk_core::{DecisionOutcome, DecisionRequest, DecisionResponse, NamedQuestion, QuestionKind, Receipt};
///
/// let request = DecisionRequest::new("gemini-decision-2")
///     .with_question(NamedQuestion::new("cat", "Is there a cat?", QuestionKind::binary()));
/// let receipt = Receipt::new(&request.model, request.input_digest());
/// let response = DecisionResponse::blocked(&request, "safety", receipt);
/// assert_eq!(response.outcome, DecisionOutcome::blocked("safety"));
/// assert!(response.answer("cat").and_then(|status| status.answer()).is_none());
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DecisionResponse {
    /// Whether the request was answered or blocked as a whole.
    pub outcome: DecisionOutcome,
    /// One answer per question, in request order.
    pub answers: Vec<NamedAnswer>,
    /// What the call asked for, was served, used and cost.
    pub receipt: Receipt,
}

impl DecisionResponse {
    /// A response with `outcome`, `answers` in request order, and `receipt`.
    pub fn new(outcome: DecisionOutcome, answers: Vec<NamedAnswer>, receipt: Receipt) -> Self {
        Self { outcome, answers, receipt }
    }

    /// The response to a request the provider blocked as a whole: outcome
    /// [`DecisionOutcome::Blocked`], and every question [`AnswerStatus::Refused`] with `reason`.
    pub fn blocked(request: &DecisionRequest, reason: impl Into<String>, receipt: Receipt) -> Self {
        let reason = reason.into();
        let answers = request
            .questions
            .iter()
            .map(|question| {
                NamedAnswer::new(question.name.clone(), AnswerStatus::refused(reason.clone()))
            })
            .collect();
        Self { outcome: DecisionOutcome::Blocked { reason }, answers, receipt }
    }

    /// The status of the answer to the question named `name`.
    pub fn answer(&self, name: &str) -> Option<&AnswerStatus> {
        self.answers.iter().find(|answer| answer.name == name).map(|answer| &answer.status)
    }
}

/// Whether a request was answered. A whole-request block (Gemini) is an outcome; a single
/// refusal is an answer status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
#[non_exhaustive]
pub enum DecisionOutcome {
    /// The provider answered; each answer's status says how.
    Answered,
    /// The provider blocked the whole request, and every answer is refused.
    #[non_exhaustive]
    Blocked {
        /// The provider's reason, such as `safety` or `prohibited_content`.
        reason: String,
    },
}

impl DecisionOutcome {
    /// A whole-request block for `reason`.
    pub fn blocked(reason: impl Into<String>) -> Self {
        Self::Blocked { reason: reason.into() }
    }
}

/// The answer to one question, under the question's name.
///
/// # Example
///
/// ```rust
/// use adk_core::{AnswerStatus, NamedAnswer};
///
/// let answer = NamedAnswer::new("team", AnswerStatus::refused("medical advice"))
///     .with_rationale("The ticket asks for a diagnosis.");
/// assert_eq!(answer.rationale.as_deref(), Some("The ticket asks for a diagnosis."));
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct NamedAnswer {
    /// The name of the question answered.
    pub name: String,
    /// How it was answered.
    pub status: AnswerStatus,
    /// The model's reason for its answer, in its words, when the backend reports one; prompted
    /// models do, decision APIs do not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

impl NamedAnswer {
    /// The answer to the question `name`, without a rationale.
    pub fn new(name: impl Into<String>, status: AnswerStatus) -> Self {
        Self { name: name.into(), status, rationale: None }
    }

    /// Sets the model's reason for its answer.
    pub fn with_rationale(mut self, rationale: impl Into<String>) -> Self {
        self.rationale = Some(rationale.into());
        self
    }
}

/// How one question was answered.
///
/// Variants are non-exhaustive: build them with the constructors and match them with `..`.
///
/// # Example
///
/// ```rust
/// use adk_core::{Answer, AnswerStatus, Confidence, ConfidenceKind, Readout};
///
/// let answer = Answer::binary(0.93)?;
/// let status = AnswerStatus::answered(answer.clone(), Confidence::new(0.93, ConfidenceKind::MaxProbability), Readout::Native);
/// assert_eq!(status.answer(), Some(&answer));
/// assert_eq!(status.readout(), Some(Readout::Native));
/// assert_eq!(AnswerStatus::refused("medical advice").answer(), None);
/// # Ok::<(), adk_core::AdkError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
#[non_exhaustive]
pub enum AnswerStatus {
    /// The model answered.
    #[non_exhaustive]
    Answered {
        /// The probabilities.
        answer: Answer,
        /// How sure the model is, and by which measure.
        confidence: Confidence,
        /// How the probabilities were produced.
        readout: Readout,
    },
    /// The model declined this question; the others may still be answered.
    #[non_exhaustive]
    Refused {
        /// The provider's reason.
        reason: String,
    },
    /// Answered, but below the threshold the caller stored for this question.
    ///
    /// An unsure answer is never acted on as a confident one: the decision gate holds the
    /// call, the model approver escalates, `RoutedLlm` escalates to the stronger route, a judge
    /// fails the case, and the `Decider` marks its [`Decision`](crate::Decision) `unsure`, which
    /// `DecisionNode` and `DecisionAgent` route as a decision below their least confidence:
    /// to the fallback, or an error without one.
    #[non_exhaustive]
    Unsure {
        /// The probabilities.
        answer: Answer,
        /// How sure the model is, and by which measure.
        confidence: Confidence,
        /// How the probabilities were produced.
        readout: Readout,
    },
    /// The backend could not answer this question, such as a kind it does not support.
    #[non_exhaustive]
    Unavailable {
        /// Why no answer could be produced.
        reason: String,
    },
}

impl AnswerStatus {
    /// An answer.
    pub fn answered(answer: Answer, confidence: Confidence, readout: Readout) -> Self {
        Self::Answered { answer, confidence, readout }
    }

    /// An answer below the caller's threshold.
    pub fn unsure(answer: Answer, confidence: Confidence, readout: Readout) -> Self {
        Self::Unsure { answer, confidence, readout }
    }

    /// A refusal of this question for `reason`.
    pub fn refused(reason: impl Into<String>) -> Self {
        Self::Refused { reason: reason.into() }
    }

    /// No answer could be produced, for `reason`.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable { reason: reason.into() }
    }

    /// The probabilities of an answered or unsure question.
    pub fn answer(&self) -> Option<&Answer> {
        match self {
            Self::Answered { answer, .. } | Self::Unsure { answer, .. } => Some(answer),
            Self::Refused { .. } | Self::Unavailable { .. } => None,
        }
    }

    /// The confidence of an answered or unsure question.
    pub fn confidence(&self) -> Option<Confidence> {
        match self {
            Self::Answered { confidence, .. } | Self::Unsure { confidence, .. } => {
                Some(*confidence)
            }
            Self::Refused { .. } | Self::Unavailable { .. } => None,
        }
    }

    /// How the probabilities of an answered or unsure question were produced.
    pub fn readout(&self) -> Option<Readout> {
        match self {
            Self::Answered { readout, .. } | Self::Unsure { readout, .. } => Some(*readout),
            Self::Refused { .. } | Self::Unavailable { .. } => None,
        }
    }
}

/// The probabilities of one answer, in the question's option or level order.
///
/// Build answers with [`Answer::binary`], [`Answer::choice`] and [`Answer::score`], which
/// check and normalise the probabilities. A deserialised answer is not checked, so a consumer
/// that acts on one reads [`is_normalized`](Self::is_normalized) first.
///
/// # Example
///
/// ```rust
/// use adk_core::Answer;
///
/// let answer = Answer::choice(vec![3.0, 1.0])?;
/// assert_eq!(answer, Answer::choice(vec![0.75, 0.25])?);
/// assert_eq!(answer.most_likely(), Some(0));
/// assert_eq!(answer.max_probability(), Some(0.75));
/// assert!(Answer::binary(1.2).is_err());
/// # Ok::<(), adk_core::AdkError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum Answer {
    /// The probability that a binary question is true.
    #[non_exhaustive]
    Binary {
        /// The probability of true, from 0 to 1.
        p_true: f64,
    },
    /// One probability per option, in request order.
    #[non_exhaustive]
    Choice {
        /// Probabilities summing to 1.
        probabilities: Vec<f64>,
    },
    /// One probability per level, in request order.
    #[non_exhaustive]
    Score {
        /// Probabilities summing to 1.
        probabilities: Vec<f64>,
    },
    /// The answer to an extension question, as its provider gave it.
    Extension(Value),
}

impl Answer {
    /// A binary answer; a probability within [`PROBABILITY_TOLERANCE`] outside 0..=1 is
    /// clamped.
    ///
    /// # Errors
    ///
    /// `InvalidInput` with code [`DECISION_INVALID_PROBABILITIES_CODE`] when `p_true` is not a
    /// number between 0 and 1.
    pub fn binary(p_true: f64) -> Result<Self> {
        if !(-PROBABILITY_TOLERANCE..=1.0 + PROBABILITY_TOLERANCE).contains(&p_true) {
            return Err(invalid_probabilities(format!(
                "the probability of true is {p_true}; a probability lies between 0 and 1"
            )));
        }
        Ok(Self::Binary { p_true: p_true.clamp(0.0, 1.0) })
    }

    /// A choice answer from one non-negative weight per option, normalised to sum to 1.
    ///
    /// # Errors
    ///
    /// See [`normalize_probabilities`].
    pub fn choice(weights: Vec<f64>) -> Result<Self> {
        Ok(Self::Choice { probabilities: normalize_probabilities(weights)? })
    }

    /// A score answer from one non-negative weight per level, normalised to sum to 1.
    ///
    /// # Errors
    ///
    /// See [`normalize_probabilities`].
    pub fn score(weights: Vec<f64>) -> Result<Self> {
        Ok(Self::Score { probabilities: normalize_probabilities(weights)? })
    }

    /// An extension answer, as its provider gave it.
    pub fn extension(value: Value) -> Self {
        Self::Extension(value)
    }

    /// Whether the answer's probabilities are what the constructors produce: a binary
    /// probability in 0..=1, or a choice or score vector of numbers in 0..=1 that sums to 1
    /// within [`PROBABILITY_TOLERANCE`]. An extension answer is always `true`.
    ///
    /// Deserialising bypasses the constructors, so an answer read from a proxy or a store can
    /// hold a vector such as `[0.5, 0.5, 0.9]`; the decision gate, the model approver and the
    /// `Decider` refuse to act on one.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::Answer;
    ///
    /// assert!(Answer::choice(vec![3.0, 1.0])?.is_normalized());
    /// let proxied: Answer = serde_json::from_value(serde_json::json!({
    ///     "type": "score", "value": { "probabilities": [0.5, 0.5, 0.9] }
    /// }))?;
    /// assert!(!proxied.is_normalized());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn is_normalized(&self) -> bool {
        match self {
            Self::Binary { p_true } => (0.0..=1.0).contains(p_true),
            Self::Choice { probabilities } | Self::Score { probabilities } => {
                !probabilities.is_empty()
                    && probabilities.iter().all(|probability| (0.0..=1.0).contains(probability))
                    && (probabilities.iter().sum::<f64>() - 1.0).abs() <= PROBABILITY_TOLERANCE
            }
            Self::Extension(_) => true,
        }
    }

    /// The probability of the most likely outcome: `max(p_true, 1 - p_true)`, or the largest
    /// probability of a choice or score. `None` for an extension answer.
    pub fn max_probability(&self) -> Option<f64> {
        match self {
            Self::Binary { p_true } => Some(p_true.max(1.0 - p_true)),
            Self::Choice { probabilities } | Self::Score { probabilities } => {
                probabilities.iter().copied().reduce(f64::max)
            }
            Self::Extension(_) => None,
        }
    }

    /// The index of the most likely option or level, the first on a tie. `None` for a binary
    /// or extension answer.
    pub fn most_likely(&self) -> Option<usize> {
        match self {
            Self::Choice { probabilities } | Self::Score { probabilities } => {
                let mut best: Option<(usize, f64)> = None;
                for (index, probability) in probabilities.iter().copied().enumerate() {
                    if best.is_none_or(|(_, top)| probability > top) {
                        best = Some((index, probability));
                    }
                }
                best.map(|(index, _)| index)
            }
            Self::Binary { .. } | Self::Extension(_) => None,
        }
    }
}

/// How sure a model is of an answer, and by which measure; thresholds compare only values of
/// the same kind.
///
/// # Example
///
/// ```rust
/// use adk_core::{Confidence, ConfidenceKind};
///
/// let confidence = Confidence::new(1.3, ConfidenceKind::Prompted);
/// assert_eq!(confidence.value, 1.0);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Confidence {
    /// From 0.0 to 1.0.
    pub value: f64,
    /// What the value measures.
    pub kind: ConfidenceKind,
}

impl Confidence {
    /// A confidence of `value`, clamped to 0.0..=1.0 (a value that is not a number becomes
    /// 0.0), measured as `kind`.
    pub fn new(value: f64, kind: ConfidenceKind) -> Self {
        let value = if value.is_nan() { 0.0 } else { value.clamp(0.0, 1.0) };
        Self { value, kind }
    }
}

/// What a confidence value measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConfidenceKind {
    /// The probability of the most likely outcome.
    MaxProbability,
    /// A measure that accounts for the spread of a score distribution (Gemini Decision 2).
    SpreadAware,
    /// One minus the entropy of the distribution over its maximum (System One servers).
    NormalizedEntropy,
    /// The model's own estimate, stated in its reply.
    Prompted,
    /// A measure the provider defines and does not publish.
    ProviderDefined,
}

/// How an answer's probabilities were produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Readout {
    /// A decision model's own probabilities.
    Native,
    /// A softmax over the log probabilities of label tokens of a generative model.
    LogprobReadout,
    /// A readout passed through a calibrator fitted on labelled data.
    Recalibrated,
    /// Frequencies over several sampled answers.
    Sampled,
    /// Estimates a generative model stated in its reply.
    Prompted,
}

/// What a decision backend accepts and how it answers, checked before a request is sent.
///
/// [`DecisionProfile::new`] sets no limits; the builder methods set them.
///
/// # Example
///
/// ```rust
/// use adk_core::{DecisionProfile, Readout};
///
/// let profile = DecisionProfile::new(Readout::Native)
///     .with_max_questions(1_000)
///     .with_max_choices(255)
///     .with_max_score_levels(255)
///     .with_image_state(true)
///     .with_batch_shape_sensitive(true);
/// assert_eq!(profile.max_questions, 1_000);
/// assert!(!profile.per_question_refusal);
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DecisionProfile {
    /// The most questions one request may ask.
    pub max_questions: u32,
    /// The most options one choice question may offer.
    pub max_choices: u32,
    /// The most levels one score question may have.
    pub max_score_levels: u32,
    /// Whether the state and instructions may carry images.
    pub image_state: bool,
    /// Whether the provider refuses single questions ([`AnswerStatus::Refused`]) rather than
    /// only whole requests.
    pub per_question_refusal: bool,
    /// Whether an answer depends on the other questions of its batch, so a threshold tuned on
    /// one batch shape does not carry to another.
    pub batch_shape_sensitive: bool,
    /// How the backend's answers are produced.
    pub readout: Readout,
    /// Whether the provider caches decision prompts.
    pub caches: bool,
}

impl DecisionProfile {
    /// A profile with answers produced by `readout`, no limits (`u32::MAX`), text state only,
    /// no per-question refusal, no batch-shape sensitivity and no caching.
    pub fn new(readout: Readout) -> Self {
        Self {
            max_questions: u32::MAX,
            max_choices: u32::MAX,
            max_score_levels: u32::MAX,
            image_state: false,
            per_question_refusal: false,
            batch_shape_sensitive: false,
            readout,
            caches: false,
        }
    }

    /// Sets the most questions one request may ask.
    pub fn with_max_questions(mut self, max: u32) -> Self {
        self.max_questions = max;
        self
    }

    /// Sets the most options one choice question may offer.
    pub fn with_max_choices(mut self, max: u32) -> Self {
        self.max_choices = max;
        self
    }

    /// Sets the most levels one score question may have.
    pub fn with_max_score_levels(mut self, max: u32) -> Self {
        self.max_score_levels = max;
        self
    }

    /// Sets whether the state and instructions may carry images.
    pub fn with_image_state(mut self, accepted: bool) -> Self {
        self.image_state = accepted;
        self
    }

    /// Sets whether the provider refuses single questions.
    pub fn with_per_question_refusal(mut self, refuses: bool) -> Self {
        self.per_question_refusal = refuses;
        self
    }

    /// Sets whether an answer depends on the other questions of its batch.
    pub fn with_batch_shape_sensitive(mut self, sensitive: bool) -> Self {
        self.batch_shape_sensitive = sensitive;
        self
    }

    /// Sets whether the provider caches decision prompts.
    pub fn with_caches(mut self, caches: bool) -> Self {
        self.caches = caches;
        self
    }

    /// Checks `request` before it is sent: first that it is well formed, then that it fits
    /// this profile.
    ///
    /// A well-formed request has at least one question; every question has a unique,
    /// non-empty name and non-empty text; a choice offers at least two non-empty options whose
    /// text forms differ (so `true` and `"true"` collide) and one description per option or
    /// none; a score has at least two levels with distinct, non-empty labels; an extension
    /// names its provider.
    ///
    /// # Errors
    ///
    /// `InvalidInput` with code [`DECISION_INVALID_REQUEST_CODE`] naming the first rule a
    /// malformed request breaks, and with code [`DECISION_PROFILE_CODE`] naming the first limit
    /// of this profile it breaks: the number of questions, of a choice's options, of a score's
    /// levels, or an image when the profile takes text state only.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::{DECISION_PROFILE_CODE, DecisionProfile, DecisionRequest, NamedQuestion, QuestionKind, Readout};
    ///
    /// let profile = DecisionProfile::new(Readout::Native).with_max_questions(1);
    /// let request = DecisionRequest::new("gpt-6-luna")
    ///     .with_question(NamedQuestion::new("rain", "Is it raining?", QuestionKind::binary()))
    ///     .with_question(NamedQuestion::new("cold", "Is it cold?", QuestionKind::binary()));
    /// let error = profile.check(&request).unwrap_err();
    /// assert_eq!(error.code, DECISION_PROFILE_CODE);
    /// assert!(error.message.contains("at most 1"), "{error}");
    /// ```
    pub fn check(&self, request: &DecisionRequest) -> Result<()> {
        validate_request(request)?;
        let asked = request.questions.len();
        if exceeds(asked, self.max_questions) {
            return Err(profile_error(format!(
                "the decision request asks {asked} questions and this decision model answers at \
                 most {} per request; split the questions into smaller batches",
                self.max_questions
            )));
        }
        for question in &request.questions {
            let name = &question.name;
            match &question.kind {
                QuestionKind::Choice { options, .. }
                    if exceeds(options.len(), self.max_choices) =>
                {
                    return Err(profile_error(format!(
                        "question `{name}` offers {} options and this decision model accepts at \
                         most {}; merge options or split the question",
                        options.len(),
                        self.max_choices
                    )));
                }
                QuestionKind::Score { levels } if exceeds(levels.len(), self.max_score_levels) => {
                    return Err(profile_error(format!(
                        "question `{name}` has {} score levels and this decision model accepts \
                         at most {}; use a coarser rubric",
                        levels.len(),
                        self.max_score_levels
                    )));
                }
                QuestionKind::Binary { .. }
                | QuestionKind::Choice { .. }
                | QuestionKind::Score { .. }
                | QuestionKind::Extension { .. } => {}
            }
        }
        if !self.image_state
            && let Some(mime_type) = request
                .state
                .iter()
                .chain(&request.instructions)
                .filter_map(Part::mime_type)
                .find(|mime_type| is_image(mime_type))
        {
            return Err(profile_error(format!(
                "the decision request carries an image ({mime_type}) and this decision model \
                 takes text state only; describe the image in text or use a model that accepts \
                 images"
            )));
        }
        Ok(())
    }
}

/// A model that answers named, bounded questions about a state: binary, choice and score
/// questions, each answered with probabilities, a confidence and a [`Readout`].
///
/// A backend checks each request against its [`profile`](Self::profile) with
/// [`DecisionProfile::check`] before sending it, answers every question in request order,
/// normalises probabilities with the [`Answer`] constructors, maps a whole-request block to
/// [`DecisionResponse::blocked`], and fills the [`Receipt`] with the requested model,
/// [`DecisionRequest::input_digest`], and the served model and request id the provider
/// reports. The [module documentation](self) has an implementation.
#[async_trait]
pub trait DecisionModel: Send + Sync {
    /// The backend's name, such as `openai-decisions`.
    fn name(&self) -> &str;

    /// What the backend accepts and how it answers.
    fn profile(&self) -> DecisionProfile;

    /// Answers every question of `request`.
    ///
    /// Runs inside the current [`ModelCallScope`](crate::ModelCallScope), so budgets and the
    /// spend ledger apply.
    ///
    /// # Errors
    ///
    /// The [`DecisionProfile::check`] error for a request the backend does not accept, before
    /// anything is sent; the provider's error when the call fails. A block or a refusal is a
    /// response, not an error.
    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse>;
}

/// Normalises non-negative weights into probabilities that sum to 1 within
/// [`PROBABILITY_TOLERANCE`], keeping their order and proportions.
///
/// # Errors
///
/// `InvalidInput` with code [`DECISION_INVALID_PROBABILITIES_CODE`] when `weights` is empty,
/// holds a negative or non-finite entry, or is all zeros.
///
/// # Example
///
/// ```rust
/// let probabilities = adk_core::normalize_probabilities(vec![2.0, 0.0, 6.0])?;
/// assert_eq!(probabilities, vec![0.25, 0.0, 0.75]);
/// assert!(adk_core::normalize_probabilities(vec![0.0, 0.0]).is_err());
/// # Ok::<(), adk_core::AdkError>(())
/// ```
pub fn normalize_probabilities(weights: Vec<f64>) -> Result<Vec<f64>> {
    if weights.is_empty() {
        return Err(invalid_probabilities(
            "a probability vector needs at least one entry".to_string(),
        ));
    }
    if let Some((index, weight)) =
        weights.iter().enumerate().find(|(_, weight)| !weight.is_finite() || **weight < 0.0)
    {
        return Err(invalid_probabilities(format!(
            "entry {index} of the probability vector is {weight}; every entry must be a finite, \
             non-negative number"
        )));
    }
    // Scaling by the largest weight first keeps the sum finite for weights near `f64::MAX`.
    let largest = weights.iter().copied().fold(0.0_f64, f64::max);
    if largest <= 0.0 {
        return Err(invalid_probabilities(
            "every entry of the probability vector is zero; at least one needs some probability"
                .to_string(),
        ));
    }
    let scaled: Vec<f64> = weights.into_iter().map(|weight| weight / largest).collect();
    let total: f64 = scaled.iter().sum();
    Ok(scaled.into_iter().map(|weight| weight / total).collect())
}

fn invalid_request(message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::InvalidInput,
        DECISION_INVALID_REQUEST_CODE,
        message,
    )
}

fn profile_error(message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::InvalidInput,
        DECISION_PROFILE_CODE,
        message,
    )
}

fn invalid_probabilities(message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::InvalidInput,
        DECISION_INVALID_PROBABILITIES_CODE,
        message,
    )
}

fn canonical_parts(parts: &[Part]) -> Value {
    Value::Array(parts.iter().map(Receipt::canonical_part).collect())
}

/// Whether `count` items pass a limit of `max`.
fn exceeds(count: usize, max: u32) -> bool {
    !u32::try_from(count).is_ok_and(|count| count <= max)
}

fn is_image(mime_type: &str) -> bool {
    mime_type.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("image/"))
}

fn validate_request(request: &DecisionRequest) -> Result<()> {
    if request.questions.is_empty() {
        return Err(invalid_request("a decision request needs at least one question".to_string()));
    }
    let mut names = HashSet::new();
    for (index, question) in request.questions.iter().enumerate() {
        let name = question.name.as_str();
        if name.trim().is_empty() {
            return Err(invalid_request(format!(
                "question {index} of the decision request has an empty name; give every question \
                 a unique name"
            )));
        }
        if !names.insert(name) {
            return Err(invalid_request(format!(
                "the decision request repeats the question name `{name}`; give every question a \
                 unique name"
            )));
        }
        if question.text.trim().is_empty() {
            return Err(invalid_request(format!(
                "question `{name}` has no text; write the whole question, since some providers \
                 never show the model its name"
            )));
        }
        match &question.kind {
            QuestionKind::Binary { .. } => {}
            QuestionKind::Choice { options, descriptions } => {
                if options.len() < 2 {
                    return Err(invalid_request(format!(
                        "question `{name}` offers {} option(s); a choice needs at least two",
                        options.len()
                    )));
                }
                if !descriptions.is_empty() && descriptions.len() != options.len() {
                    return Err(invalid_request(format!(
                        "question `{name}` describes {} options but offers {}; give one \
                         description per option, or none",
                        descriptions.len(),
                        options.len()
                    )));
                }
                // Options are compared as the model reads them, so `true` and `"true"` collide.
                let mut seen = HashSet::new();
                for option in options {
                    if let ChoiceKey::Text(text) = option
                        && text.trim().is_empty()
                    {
                        return Err(invalid_request(format!(
                            "question `{name}` has an option with an empty name"
                        )));
                    }
                    if !seen.insert(option.to_string()) {
                        return Err(invalid_request(format!(
                            "question `{name}` repeats the option `{option}`; give each option a \
                             distinct value"
                        )));
                    }
                }
            }
            QuestionKind::Score { levels } => {
                if levels.len() < 2 {
                    return Err(invalid_request(format!(
                        "question `{name}` has {} score level(s); a score needs at least two",
                        levels.len()
                    )));
                }
                let mut seen = HashSet::new();
                for level in levels {
                    let label = level.label.as_str();
                    if label.trim().is_empty() {
                        return Err(invalid_request(format!(
                            "question `{name}` has a score level with an empty label"
                        )));
                    }
                    if !seen.insert(label) {
                        return Err(invalid_request(format!(
                            "question `{name}` repeats the score label `{label}`; give each level \
                             a distinct label"
                        )));
                    }
                }
            }
            QuestionKind::Extension { provider, .. } => {
                if provider.trim().is_empty() {
                    return Err(invalid_request(format!(
                        "question `{name}` is an extension question with no provider; name the \
                         provider it is sent to"
                    )));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn question(name: &str, kind: QuestionKind) -> NamedQuestion {
        NamedQuestion::new(name, format!("Question {name}?"), kind)
    }

    fn request(questions: Vec<NamedQuestion>) -> DecisionRequest {
        questions.into_iter().fold(DecisionRequest::new("model-1"), DecisionRequest::with_question)
    }

    fn code(profile: &DecisionProfile, request: &DecisionRequest) -> &'static str {
        match profile.check(request) {
            Ok(()) => "ok",
            Err(error) => error.code,
        }
    }

    #[test]
    fn a_well_formed_request_within_the_profile_passes() {
        let profile = DecisionProfile::new(Readout::Native)
            .with_max_questions(3)
            .with_max_choices(3)
            .with_max_score_levels(3);
        let request = request(vec![
            question("a", QuestionKind::binary()),
            question("b", QuestionKind::described_choice([("x", "first"), ("y", "second")])),
            question("c", QuestionKind::score(["low", "mid", "high"])),
        ]);
        assert!(profile.check(&request).is_ok());
    }

    #[test]
    fn malformed_requests_are_refused_whatever_the_profile() {
        let profile = DecisionProfile::new(Readout::Prompted).with_image_state(true);
        let cases = [
            request(vec![]),
            request(vec![question(" ", QuestionKind::binary())]),
            request(vec![
                question("a", QuestionKind::binary()),
                question("a", QuestionKind::binary()),
            ]),
            request(vec![NamedQuestion::new("a", "  ", QuestionKind::binary())]),
            request(vec![question("a", QuestionKind::choice(["only"]))]),
            request(vec![question("a", QuestionKind::choice(["x", "x"]))]),
            request(vec![question("a", QuestionKind::choice(["x", ""]))]),
            request(vec![question(
                "a",
                QuestionKind::Choice {
                    options: vec!["x".into(), "y".into()],
                    descriptions: vec![Some("x".to_string())],
                },
            )]),
            request(vec![question("a", QuestionKind::score(["one"]))]),
            request(vec![question("a", QuestionKind::score(["low", " "]))]),
            request(vec![question("a", QuestionKind::extension("", json!({})))]),
            // Labels and options the model reads alike would answer as one.
            request(vec![question("a", QuestionKind::score(["ok", "ok", "bad"]))]),
            request(vec![question(
                "a",
                QuestionKind::Choice {
                    options: vec![ChoiceKey::Bool(true), ChoiceKey::from("true")],
                    descriptions: Vec::new(),
                },
            )]),
        ];
        for (index, case) in cases.iter().enumerate() {
            assert_eq!(code(&profile, case), DECISION_INVALID_REQUEST_CODE, "case {index}");
        }
    }

    #[test]
    fn each_limit_of_the_profile_is_named() {
        let profile = DecisionProfile::new(Readout::Native)
            .with_max_questions(2)
            .with_max_choices(2)
            .with_max_score_levels(2);
        let too_many = request(vec![
            question("a", QuestionKind::binary()),
            question("b", QuestionKind::binary()),
            question("c", QuestionKind::binary()),
        ]);
        let error = profile.check(&too_many).unwrap_err();
        assert_eq!(
            (error.code, error.category),
            (DECISION_PROFILE_CODE, ErrorCategory::InvalidInput)
        );
        assert!(error.message.contains("asks 3 questions") && error.message.contains("at most 2"));

        let options = request(vec![question("pick", QuestionKind::choice(["x", "y", "z"]))]);
        let error = profile.check(&options).unwrap_err();
        assert!(error.message.contains("`pick` offers 3 options"), "{error}");

        let levels = request(vec![question("rate", QuestionKind::score(["a", "b", "c"]))]);
        let error = profile.check(&levels).unwrap_err();
        assert!(error.message.contains("`rate` has 3 score levels"), "{error}");

        let image = request(vec![question("a", QuestionKind::binary())])
            .with_state(Part::inline_data("IMAGE/PNG", vec![1]));
        let error = profile.check(&image).unwrap_err();
        assert!(error.message.contains("IMAGE/PNG"), "{error}");
        assert!(profile.clone().with_image_state(true).check(&image).is_ok());

        let instruction = request(vec![question("a", QuestionKind::binary())])
            .with_instruction(Part::file_data("image/jpeg", "https://example.com/a.jpg"));
        assert_eq!(code(&profile, &instruction), DECISION_PROFILE_CODE);
        let pdf = request(vec![question("a", QuestionKind::binary())])
            .with_state(Part::inline_data("application/pdf", vec![1]));
        assert!(profile.check(&pdf).is_ok());
    }

    #[test]
    fn probabilities_normalise_and_bad_weights_are_refused() {
        assert_eq!(normalize_probabilities(vec![1.0, 3.0]).unwrap(), vec![0.25, 0.75]);
        let huge = normalize_probabilities(vec![f64::MAX, f64::MAX]).unwrap();
        assert_eq!(huge, vec![0.5, 0.5]);
        for weights in
            [vec![], vec![0.0, 0.0], vec![1.0, -0.5], vec![f64::NAN, 1.0], vec![f64::INFINITY]]
        {
            let error = normalize_probabilities(weights.clone()).unwrap_err();
            assert_eq!(error.code, DECISION_INVALID_PROBABILITIES_CODE, "{weights:?}");
        }
        assert_eq!(Answer::binary(1.0 + 1e-9).unwrap(), Answer::Binary { p_true: 1.0 });
        assert!(Answer::binary(-0.01).is_err());
        assert!(Answer::binary(f64::NAN).is_err());
    }

    #[test]
    fn answers_report_their_most_likely_outcome() {
        let tied = Answer::score(vec![1.0, 2.0, 2.0]).unwrap();
        assert_eq!(tied.most_likely(), Some(1));
        assert_eq!(tied.max_probability(), Some(0.4));
        assert_eq!(Answer::binary(0.2).unwrap().max_probability(), Some(0.8));
        assert_eq!(Answer::binary(0.2).unwrap().most_likely(), None);
        assert_eq!(Answer::extension(json!({ "box": [0, 0, 1, 1] })).max_probability(), None);
        assert_eq!(Confidence::new(f64::NAN, ConfidenceKind::Prompted).value, 0.0);
        assert_eq!(Confidence::new(-1.0, ConfidenceKind::Prompted).value, 0.0);
    }

    #[test]
    fn a_blocked_response_refuses_every_question_in_order() {
        let request = request(vec![
            question("a", QuestionKind::binary()),
            question("b", QuestionKind::binary()),
        ]);
        let receipt = Receipt::new("model-1", request.input_digest());
        let response = DecisionResponse::blocked(&request, "safety", receipt.clone());
        assert_eq!(
            response,
            DecisionResponse::new(
                DecisionOutcome::blocked("safety"),
                vec![
                    NamedAnswer::new("a", AnswerStatus::refused("safety")),
                    NamedAnswer::new("b", AnswerStatus::refused("safety")),
                ],
                receipt,
            )
        );
        assert_eq!(response.answer("b"), Some(&AnswerStatus::refused("safety")));
        assert_eq!(response.answer("c"), None);
    }

    #[test]
    fn the_wire_form_is_tagged_and_round_trips() {
        let answer = AnswerStatus::answered(
            Answer::choice(vec![1.0, 1.0]).unwrap(),
            Confidence::new(0.5, ConfidenceKind::MaxProbability),
            Readout::LogprobReadout,
        );
        assert_eq!(
            serde_json::to_value(&answer).unwrap(),
            json!({
                "type": "answered",
                "answer": { "type": "choice", "value": { "probabilities": [0.5, 0.5] } },
                "confidence": { "value": 0.5, "kind": "max_probability" },
                "readout": "logprob_readout"
            })
        );
        assert_eq!(
            serde_json::to_value(Answer::binary(0.25).unwrap()).unwrap(),
            json!({ "type": "binary", "value": { "pTrue": 0.25 } })
        );
        assert_eq!(
            serde_json::to_value(Answer::extension(json!([1, 2]))).unwrap(),
            json!({ "type": "extension", "value": [1, 2] })
        );
        assert_eq!(
            serde_json::to_value(QuestionKind::described_binary("yes", "no")).unwrap(),
            json!({ "type": "binary", "trueDescription": "yes", "falseDescription": "no" })
        );
        assert_eq!(
            serde_json::to_value(DecisionOutcome::blocked("safety")).unwrap(),
            json!({ "type": "blocked", "reason": "safety" })
        );
        assert_eq!(serde_json::to_value(DecisionOptions::new()).unwrap(), json!({}));

        let request = request(vec![
            question("a", QuestionKind::choice([ChoiceKey::Bool(true), ChoiceKey::Bool(false)])),
            question(
                "b",
                QuestionKind::score([
                    ScoreLevel::new("low").with_description("calm"),
                    "high".into(),
                ]),
            ),
            question("c", QuestionKind::extension("systemone", json!({ "type": "box" }))),
        ])
        .with_state(Part::text_part("state"))
        .with_options(DecisionOptions::new().with_priority().with_cache_key("k"));
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["questions"][0]["kind"]["options"], json!([true, false]));
        assert_eq!(value["options"], json!({ "cacheKey": "k", "priority": true }));
        assert_eq!(serde_json::from_value::<DecisionRequest>(value).unwrap(), request);

        let receipt = Receipt::new("model-1", request.input_digest());
        let response = DecisionResponse::new(
            DecisionOutcome::Answered,
            vec![
                NamedAnswer::new("a", answer),
                NamedAnswer::new("b", AnswerStatus::unavailable("x")),
            ],
            receipt,
        );
        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(value["outcome"], json!({ "type": "answered" }));
        assert_eq!(serde_json::from_value::<DecisionResponse>(value).unwrap(), response);
    }

    #[test]
    fn the_input_digest_covers_questions_options_and_media() {
        let base = request(vec![question("a", QuestionKind::binary())])
            .with_state(Part::inline_data("image/png", vec![1, 2, 3]));
        let digest = base.input_digest();
        assert!(digest.starts_with("sha256:"));
        assert_eq!(digest, base.clone().input_digest());
        let variants = [
            base.clone().with_question(question("b", QuestionKind::binary())),
            base.clone().with_options(DecisionOptions::new().with_priority()),
            base.clone().with_instruction(Part::text_part("be brief")),
            request(vec![question("a", QuestionKind::binary())])
                .with_state(Part::inline_data("image/png", vec![1, 2, 4])),
        ];
        for variant in variants {
            assert_ne!(variant.input_digest(), digest);
        }
    }
}
