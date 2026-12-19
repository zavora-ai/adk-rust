//! Typed decisions: a model picks one of a fixed set of options and states why and how sure
//! it is.
//!
//! | Item | Use |
//! |---|---|
//! | [`Choice`] | a type whose values a model can decide, such as an enum of routes |
//! | [`decide`] | one decision of type `T` with a model, in the current [`ModelCallScope`] |
//! | [`Decider`] | the same with an instruction, an explicit scope or an output cap; [`Decider::decide_among`] decides among options known only at run time; [`Decider::with_decision_model`] sends the choice to any [`DecisionModel`] |
//! | [`Decision`] | the choice, the option's name, the model's rationale and its confidence |
//! | [`PromptedDecisionModel`] | the [`DecisionModel`] over any [`Llm`]: each question asked the way [`Decider`] asks |
//!
//! The request carries a JSON response schema whose `choice` is an `enum` of the option names,
//! so a provider with structured outputs (Anthropic `output_config.format`, OpenAI `strict`
//! JSON schema, Gemini `responseSchema`) constrains the reply to a valid option. No tool is
//! declared and no `tool_choice` is forced, which models that reject forced tool use accept.
//! A provider without structured outputs is asked for the same JSON in the prompt, and the
//! reply is validated: a choice that names no option is an error, never a guess.
//!
//! A [`Decider`] asks one choice question of a [`PromptedDecisionModel`] over its model, and
//! reads the [`Decision`] from the answer. [`Decider::with_decision_model`] sends the same
//! question to another backend, such as a native decision API.
//!
//! Every call goes through a [`ModelCallScope`], so it counts against the run's budget and
//! spend ledger and is refused before it reaches the provider when a limit is reached.
//!
//! # Example
//!
//! ```rust,no_run
//! use std::sync::Arc;
//!
//! use adk_core::{Choice, ChoiceOption, Llm, decide};
//!
//! #[derive(Debug, PartialEq)]
//! enum Route {
//!     Billing,
//!     Technical,
//! }
//!
//! impl Choice for Route {
//!     fn options() -> Vec<ChoiceOption> {
//!         vec![
//!             ChoiceOption::new("billing", "Invoices, refunds and payment problems"),
//!             ChoiceOption::new("technical", "Errors, outages and how-to questions"),
//!         ]
//!     }
//!
//!     fn from_option(name: &str) -> Option<Self> {
//!         match name {
//!             "billing" => Some(Self::Billing),
//!             "technical" => Some(Self::Technical),
//!             _ => None,
//!         }
//!     }
//! }
//!
//! async fn route(model: Arc<dyn Llm>) -> adk_core::Result<()> {
//!     let decision = decide::<Route>(model, "I was charged twice this month").await?;
//!     println!("{:?} ({:.2}): {}", decision.choice, decision.confidence, decision.rationale);
//!     Ok(())
//! }
//! ```

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::receipt::ReceiptDraft;
use crate::{
    AdkError, Answer, AnswerStatus, CachePolicy, Confidence, ConfidenceKind, Content,
    DecisionModel, DecisionOutcome, DecisionProfile, DecisionRequest, DecisionResponse,
    ErrorCategory, ErrorComponent, GenerateContentConfig, Llm, LlmRequest, ModelCallScope,
    NamedAnswer, NamedQuestion, Part, QuestionKind, Readout, Receipt, RequestOptions, Result,
    ServiceTier,
};

/// One option of a decision: the name the model answers with and what it means.
///
/// # Example
///
/// ```rust
/// let option = adk_core::ChoiceOption::new("billing", "Invoices, refunds and payment problems");
/// assert_eq!(option.name, "billing");
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ChoiceOption {
    /// The name the model answers with.
    pub name: String,
    /// What choosing it means, shown to the model.
    pub description: String,
}

impl ChoiceOption {
    /// An option named `name`, described by `description`.
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self { name: name.into(), description: description.into() }
    }
}

/// A type whose values a model can decide among: a fixed set of named options.
///
/// Implement it for an enum of routes, labels or next actions, or derive it with
/// `#[derive(Choice)]` from `adk-rust-macros`, then call [`decide`]. Option names must be
/// distinct and non-empty; [`from_option`](Self::from_option) maps each name back to its value.
///
/// # Example
///
/// ```rust
/// use adk_core::{Choice, ChoiceOption};
///
/// enum Next {
///     Answer,
///     Escalate,
/// }
///
/// impl Choice for Next {
///     fn options() -> Vec<ChoiceOption> {
///         vec![
///             ChoiceOption::new("answer", "The question can be answered from the docs"),
///             ChoiceOption::new("escalate", "A person must decide"),
///         ]
///     }
///
///     fn from_option(name: &str) -> Option<Self> {
///         match name {
///             "answer" => Some(Self::Answer),
///             "escalate" => Some(Self::Escalate),
///             _ => None,
///         }
///     }
/// }
///
/// assert!(matches!(Next::from_option("escalate"), Some(Next::Escalate)));
/// ```
pub trait Choice: Sized {
    /// The options, in the order the model sees them.
    fn options() -> Vec<ChoiceOption>;

    /// The value of the option named `name`, or `None` when no option has that name.
    fn from_option(name: &str) -> Option<Self>;
}

/// What a model decided: the choice, the name of the option it picked, why, and how sure it
/// is.
///
/// # Example
///
/// ```rust
/// let decision: adk_core::Decision<String> = serde_json::from_value(serde_json::json!({
///     "choice": "billing", "option": "billing", "rationale": "a double charge", "confidence": 0.9
/// }))?;
/// assert_eq!(decision.option, "billing");
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Decision<T> {
    /// The value decided.
    pub choice: T,
    /// The name of the option picked.
    pub option: String,
    /// The model's reason, in its words; empty when it gave none.
    pub rationale: String,
    /// The model's confidence from 0.0 to 1.0; 0.0 when it stated none.
    pub confidence: f64,
    /// Whether a decision model answered below the threshold stored for its question
    /// ([`AnswerStatus::Unsure`]): the option is the most probable, but not one to act on as a
    /// confident answer. A router routes it as it routes a decision below its least confidence.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unsure: bool,
}

impl<T> Decision<T> {
    /// The same decision with its choice mapped by `f`.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Decision<U> {
        Decision {
            choice: f(self.choice),
            option: self.option,
            rationale: self.rationale,
            confidence: self.confidence,
            unsure: self.unsure,
        }
    }
}

/// Decides one [`Choice`] with `model` about `input`, in the current [`ModelCallScope`].
///
/// # Errors
///
/// See [`Decider::decide_among`].
///
/// # Example
///
/// See the [module documentation](self).
pub async fn decide<T: Choice>(model: Arc<dyn Llm>, input: &str) -> Result<Decision<T>> {
    Decider::new(model).decide(input).await
}

/// Makes typed decisions with a model: an instruction, an optional explicit
/// [`ModelCallScope`], and an output cap.
///
/// Without [`with_scope`](Self::with_scope) a call is metered against the scope current
/// when it runs ([`ModelCallScope::within`]), as `LlmAgent` tools and workflow agents set
/// it, and runs unmetered outside one.
///
/// A decision is one choice question, named `decision`, whose text is the instruction and
/// whose state is the input. By default a [`PromptedDecisionModel`] over the decider's model
/// answers it; [`with_decision_model`](Self::with_decision_model) sends it to another
/// [`DecisionModel`].
///
/// # Example
///
/// ```rust,no_run
/// use std::sync::Arc;
///
/// use adk_core::{ChoiceOption, Decider, Llm};
///
/// async fn triage(model: Arc<dyn Llm>, ticket: &str) -> adk_core::Result<String> {
///     let options = [
///         ChoiceOption::new("urgent", "Production is down or data is at risk"),
///         ChoiceOption::new("normal", "Everything else"),
///     ];
///     let decision = Decider::new(model)
///         .with_instruction("Triage the support ticket.")
///         .decide_among(&options, ticket)
///         .await?;
///     Ok(decision.choice)
/// }
/// ```
#[derive(Clone)]
pub struct Decider {
    model: Arc<dyn Llm>,
    instruction: Option<String>,
    scope: Option<ModelCallScope>,
    max_output_tokens: Option<i32>,
    decision_model: Option<Arc<dyn DecisionModel>>,
}

impl std::fmt::Debug for Decider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("Decider");
        debug
            .field("model", &self.model.name())
            .field("instruction", &self.instruction)
            .field("scoped", &self.scope.is_some());
        if let Some(decision_model) = &self.decision_model {
            debug.field("decision_model", &decision_model.name());
        }
        debug.finish_non_exhaustive()
    }
}

/// The decision code of a reply that names no option.
const INVALID_CHOICE: &str = "decision.invalid_choice";

/// The name of the one question a [`Decider`] asks.
const DECIDER_QUESTION: &str = "decision";

/// What a [`Decider`] asks without an instruction.
const DEFAULT_INSTRUCTION: &str = "Decide which option fits the input best.";

impl Decider {
    /// A decider that asks `model`.
    pub fn new(model: Arc<dyn Llm>) -> Self {
        Self {
            model,
            instruction: None,
            scope: None,
            max_output_tokens: None,
            decision_model: None,
        }
    }

    /// What to decide and how, shown to the model before the options; by default "Decide
    /// which option fits the input best."
    #[must_use]
    pub fn with_instruction(mut self, instruction: impl Into<String>) -> Self {
        self.instruction = Some(instruction.into());
        self
    }

    /// Meters every call against `scope`, whether or not another scope is current; a
    /// [decision model](Self::with_decision_model) runs with `scope` current.
    #[must_use]
    pub fn with_scope(mut self, scope: ModelCallScope) -> Self {
        self.scope = Some(scope);
        self
    }

    /// Caps the reply; by default the provider's limit applies, which leaves room for models
    /// that count thinking against it. A [decision model](Self::with_decision_model) applies
    /// its own limits.
    #[must_use]
    pub fn with_max_output_tokens(mut self, tokens: i32) -> Self {
        self.max_output_tokens = Some(tokens);
        self
    }

    /// Sends each decision to `decision_model` instead of a [`PromptedDecisionModel`] over the
    /// decider's model, with the [explicit scope](Self::with_scope), when set, current.
    ///
    /// The decision is the option with the highest probability (the first on a tie); its
    /// confidence is the answer's [`Confidence`] value and its rationale the answer's
    /// [`NamedAnswer::rationale`]. A decision among one option makes no call: it is that
    /// option, with confidence 1.0.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    ///
    /// use adk_core::{ChoiceOption, Decider, DecisionModel, Llm};
    ///
    /// async fn route(
    ///     model: Arc<dyn Llm>,
    ///     decisions: Arc<dyn DecisionModel>,
    ///     ticket: &str,
    /// ) -> adk_core::Result<String> {
    ///     let options = [
    ///         ChoiceOption::new("billing", "Invoices, refunds and payment problems"),
    ///         ChoiceOption::new("technical", "Errors, outages and how-to questions"),
    ///     ];
    ///     let decision = Decider::new(model)
    ///         .with_decision_model(decisions)
    ///         .decide_among(&options, ticket)
    ///         .await?;
    ///     Ok(decision.option)
    /// }
    /// ```
    #[must_use]
    pub fn with_decision_model(mut self, decision_model: Arc<dyn DecisionModel>) -> Self {
        self.decision_model = Some(decision_model);
        self
    }

    /// Decides one value of `T` about `input`.
    ///
    /// # Errors
    ///
    /// See [`decide_among`](Self::decide_among); also `decision.invalid_options` when
    /// [`Choice::from_option`] does not map one of `T`'s own option names.
    pub async fn decide<T: Choice>(&self, input: &str) -> Result<Decision<T>> {
        let decision = self.decide_among(&T::options(), input).await?;
        let Some(choice) = T::from_option(&decision.option) else {
            return Err(invalid_options(format!(
                "option `{}` is one of the type's options but from_option does not map it",
                decision.option
            )));
        };
        Ok(decision.map(|_| choice))
    }

    /// Decides one of `options` about `input`; the decision's choice is the option's name.
    ///
    /// # Errors
    ///
    /// Returns `decision.invalid_options` when `options` is empty or repeats or leaves out a
    /// name, `decision.invalid_choice` when the reply names no option, and the model's error
    /// when the call fails or is refused, such as an exhausted run budget. A
    /// [decision model](Self::with_decision_model) also fails it with `decision.blocked` or
    /// `decision.refused` (`Forbidden`) when it blocks or refuses the question, and
    /// `decision.unavailable` (`Unavailable`) when it cannot answer it.
    pub async fn decide_among(
        &self,
        options: &[ChoiceOption],
        input: &str,
    ) -> Result<Decision<String>> {
        validate(options)?;
        let instruction = self.instruction.as_deref().unwrap_or(DEFAULT_INSTRUCTION);
        let kind = QuestionKind::described_choice(
            options.iter().map(|option| (option.name.as_str(), option.description.as_str())),
        );
        let request = DecisionRequest::new("")
            .with_state(Part::text_part(input))
            .with_question(NamedQuestion::new(DECIDER_QUESTION, instruction, kind));
        let response = match (&self.decision_model, options) {
            // Unchecked, since a decider's options may number one, which a choice question
            // refuses, and its instruction may be blank.
            (None, _) => {
                let prompted = PromptedDecisionModel {
                    model: self.model.clone(),
                    scope: self.scope.clone(),
                    max_output_tokens: self.max_output_tokens,
                    image_state: true,
                };
                prompted.respond(&request).await?
            }
            (Some(_), [only]) => {
                return Ok(Decision {
                    choice: only.name.clone(),
                    option: only.name.clone(),
                    rationale: String::new(),
                    confidence: 1.0,
                    unsure: false,
                });
            }
            (Some(decision_model), _) => match &self.scope {
                Some(scope) => scope.clone().within(decision_model.decide(request)).await?,
                None => decision_model.decide(request).await?,
            },
        };
        let decision = read_answer(&response, options)?;
        tracing::debug!(
            decision.option = %decision.option,
            decision.confidence = decision.confidence,
            "decision made"
        );
        Ok(decision)
    }
}

/// A [`DecisionModel`] over any [`Llm`]: each question is asked as a choice among its options
/// with a JSON response schema, the way [`Decider`] asks, and the option the model names is the
/// answer.
///
/// | Question | Asked as | Answer |
/// |---|---|---|
/// | [`QuestionKind::Binary`] | a choice between `true` and `false`, described by the question's descriptions | [`Answer::Binary`], `p_true` 1.0 or 0.0 |
/// | [`QuestionKind::Choice`] | a choice among its options and their descriptions | [`Answer::Choice`], all probability on the option named |
/// | [`QuestionKind::Score`] | a choice among its levels and their descriptions | [`Answer::Score`], all probability on the level named |
/// | [`QuestionKind::Extension`] | not asked | [`AnswerStatus::Unavailable`] |
///
/// The model states one answer, not a distribution, so the answer's probability vector names
/// that one option; the model's stated confidence is the answer's [`Confidence`]
/// ([`ConfidenceKind::Prompted`]), its rationale is [`NamedAnswer::rationale`], and every
/// readout is [`Readout::Prompted`]. A reply that names no option fails the request with
/// `decision.invalid_choice`; it is never guessed.
///
/// | Request | Sent as |
/// |---|---|
/// | Questions | One call each, in request order, metered against the [explicit scope](Self::with_scope) or the current one |
/// | `instructions` | Their text before the question; images and documents after the prompt |
/// | `state` | Its text as the `<input>`; images and documents after the prompt |
/// | `model` | The call's model; empty sends the wrapped model's name |
/// | `options` | The cache key, end user and priority as [`RequestOptions`] in `extensions["adk"]`; provider `extensions` under their own keys |
///
/// The profile ([`DecisionModel::profile`]) sets no limits but the model's own, takes images
/// unless [`with_image_state`](Self::with_image_state) says otherwise, refuses no single
/// question and, since each question is its own call, is not batch-shape sensitive. The receipt
/// names the request's model (or the wrapped model's) and
/// [`DecisionRequest::input_digest`], with the served model, provider and request id the last
/// call reports and the usage and cost of every call added up.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
///
/// use adk_core::{
///     Answer, Content, DecisionModel, DecisionRequest, Llm, LlmRequest, LlmResponse,
///     LlmResponseStream, NamedQuestion, Part, PromptedDecisionModel, QuestionKind, Readout,
///     Result, async_trait,
/// };
///
/// /// Answers every decision with `billing`.
/// struct Billing;
///
/// #[async_trait]
/// impl Llm for Billing {
///     fn name(&self) -> &str {
///         "claude-sonnet-5-5"
///     }
///
///     async fn generate_content(&self, _req: LlmRequest, _stream: bool) -> Result<LlmResponseStream> {
///         let reply = r#"{"choice": "billing", "rationale": "A double charge.", "confidence": 0.9}"#;
///         let response = LlmResponse {
///             content: Some(Content::new("model").with_text(reply)),
///             turn_complete: true,
///             ..Default::default()
///         };
///         Ok(Box::pin(futures::stream::iter(vec![Ok(response)])))
///     }
/// }
///
/// # async fn demo() -> Result<()> {
/// let model = PromptedDecisionModel::new(Arc::new(Billing));
/// let request = DecisionRequest::new("")
///     .with_state(Part::text_part("I was charged twice this month."))
///     .with_question(NamedQuestion::new(
///         "team",
///         "Which team should answer?",
///         QuestionKind::choice(["billing", "support"]),
///     ));
/// let response = model.decide(request).await?;
/// let team = &response.answers[0];
/// assert_eq!(team.status.answer(), Some(&Answer::choice(vec![1.0, 0.0])?));
/// assert_eq!(team.status.confidence().map(|confidence| confidence.value), Some(0.9));
/// assert_eq!(team.status.readout(), Some(Readout::Prompted));
/// assert_eq!(team.rationale.as_deref(), Some("A double charge."));
/// assert_eq!(response.receipt.requested_model, "claude-sonnet-5-5");
/// # Ok(())
/// # }
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(demo()).unwrap();
/// ```
#[derive(Clone)]
pub struct PromptedDecisionModel {
    model: Arc<dyn Llm>,
    scope: Option<ModelCallScope>,
    max_output_tokens: Option<i32>,
    image_state: bool,
}

impl std::fmt::Debug for PromptedDecisionModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptedDecisionModel")
            .field("model", &self.model.name())
            .field("scoped", &self.scope.is_some())
            .field("max_output_tokens", &self.max_output_tokens)
            .field("image_state", &self.image_state)
            .finish()
    }
}

impl PromptedDecisionModel {
    /// A decision model that asks `model`, metered against the current scope, with no output
    /// cap, taking images.
    pub fn new(model: Arc<dyn Llm>) -> Self {
        Self { model, scope: None, max_output_tokens: None, image_state: true }
    }

    /// Meters every call against `scope`, whether or not another scope is current.
    #[must_use]
    pub fn with_scope(mut self, scope: ModelCallScope) -> Self {
        self.scope = Some(scope);
        self
    }

    /// Caps each reply; by default the provider's limit applies, which leaves room for models
    /// that count thinking against it.
    #[must_use]
    pub fn with_max_output_tokens(mut self, tokens: i32) -> Self {
        self.max_output_tokens = Some(tokens);
        self
    }

    /// Declares whether the model takes images; a model that does not has a request carrying
    /// one refused before it is sent, with `decision.profile`.
    #[must_use]
    pub fn with_image_state(mut self, accepted: bool) -> Self {
        self.image_state = accepted;
        self
    }

    /// Answers every question of `request` without checking it against the profile.
    ///
    /// An error after a call was paid for carries the receipt of every call made so far, summed
    /// as the response's receipt would be, under
    /// [`DECISION_TURN_RECEIPTS_KEY`](crate::DECISION_TURN_RECEIPTS_KEY) in its metadata.
    pub(crate) async fn respond(&self, request: &DecisionRequest) -> Result<DecisionResponse> {
        let model =
            if request.model.is_empty() { self.model.name() } else { request.model.as_str() };
        let mut receipt = Receipt::new(model, request.input_digest());
        let mut calls = Vec::new();
        let mut paid = false;
        let mut answers = Vec::with_capacity(request.questions.len());
        for question in &request.questions {
            let (kind, options) = match &question.kind {
                QuestionKind::Binary { true_description, false_description } => (
                    AnswerKind::Binary,
                    vec![
                        ChoiceOption::new("true", true_description.as_deref().unwrap_or("Yes")),
                        ChoiceOption::new("false", false_description.as_deref().unwrap_or("No")),
                    ],
                ),
                QuestionKind::Choice { options, descriptions } => (
                    AnswerKind::Choice,
                    options
                        .iter()
                        .enumerate()
                        .map(|(index, option)| {
                            let description = descriptions.get(index).and_then(Option::as_deref);
                            ChoiceOption::new(option.to_string(), description.unwrap_or_default())
                        })
                        .collect(),
                ),
                QuestionKind::Score { levels } => (
                    AnswerKind::Score,
                    levels
                        .iter()
                        .map(|level| {
                            let description = level.description.as_deref().unwrap_or_default();
                            ChoiceOption::new(level.label.clone(), description)
                        })
                        .collect(),
                ),
                QuestionKind::Extension { provider, .. } => {
                    let status = AnswerStatus::unavailable(format!(
                        "a prompted decision model asks no `{provider}` extension question; \
                         send it to a {provider} decision model"
                    ));
                    answers.push(NamedAnswer::new(question.name.clone(), status));
                    continue;
                }
            };
            let asked = self.ask(request, model, &question.text, &options, &mut calls).await;
            paid |= !calls.is_empty();
            for call in calls.drain(..) {
                receipt.absorb(call);
            }
            let decision = match asked {
                Ok(decision) => decision,
                Err(error) if paid => {
                    return Err(crate::decision_turn::with_receipts(error, &[receipt]));
                }
                Err(error) => return Err(error),
            };
            let picked: Vec<f64> = options
                .iter()
                .map(|option| if option.name == decision.option { 1.0 } else { 0.0 })
                .collect();
            let answer = match kind {
                AnswerKind::Binary => Answer::binary(picked.first().copied().unwrap_or_default())?,
                AnswerKind::Choice => Answer::choice(picked)?,
                AnswerKind::Score => Answer::score(picked)?,
            };
            let confidence = Confidence::new(decision.confidence, ConfidenceKind::Prompted);
            let status = AnswerStatus::answered(answer, confidence, Readout::Prompted);
            let mut named = NamedAnswer::new(question.name.clone(), status);
            if !decision.rationale.is_empty() {
                named = named.with_rationale(decision.rationale);
            }
            answers.push(named);
        }
        Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
    }

    /// Asks `question` about `request`'s state as a choice among `options`, adds the call's
    /// receipt to `calls` once a response of it arrives, and reads the option the reply names.
    ///
    /// The request's text instructions are a `system` content, apart from the state, which
    /// the `user` content holds inside `<input>` with every closing `</input` escaped, so state
    /// text cannot end the block and pass as instructions.
    async fn ask(
        &self,
        request: &DecisionRequest,
        model: &str,
        question: &str,
        options: &[ChoiceOption],
        calls: &mut Vec<Receipt>,
    ) -> Result<Decision<String>> {
        validate(options)?;
        let mut listed = String::new();
        for option in options {
            listed.push_str(&format!("- `{}`: {}\n", option.name, option.description));
        }
        let instructions =
            request.instructions.iter().filter_map(Part::text).collect::<Vec<_>>().join("\n\n");
        let attachments: Vec<Part> = request
            .instructions
            .iter()
            .chain(&request.state)
            .filter(|part| part.text().is_none())
            .cloned()
            .collect();
        let state = request.state.iter().filter_map(Part::text).collect::<Vec<_>>().join("\n\n");
        let mut input = String::with_capacity(state.len());
        let mut copied = 0;
        for (at, _) in state.match_indices("</") {
            if state.get(at..at + 7).is_some_and(|tag| tag.eq_ignore_ascii_case("</input")) {
                input.push_str(&state[copied..at]);
                input.push_str("<\\/");
                copied = at + 2;
            }
        }
        input.push_str(&state[copied..]);
        if !attachments.is_empty() {
            if !input.is_empty() {
                input.push_str("\n\n");
            }
            input.push_str("The files attached after this message are part of the input.");
        }
        let prompt = format!(
            "{question}\n\nOptions:\n{listed}\n<input>\n{input}\n</input>\n\nReply with only a \
             JSON object: {{\"choice\": \"<the name of one option>\", \"rationale\": \"<why, in \
             one or two sentences>\", \"confidence\": <a number from 0 to 1>}}."
        );
        let mut contents = Vec::with_capacity(2);
        if !instructions.is_empty() {
            contents.push(Content::new("system").with_text(instructions));
        }
        let mut content = Content::new("user").with_text(prompt);
        content.parts.extend(attachments);
        contents.push(content);
        let mut config = GenerateContentConfig {
            response_schema: Some(decision_schema(options)),
            max_output_tokens: self.max_output_tokens,
            ..Default::default()
        };
        config.extensions.extend(request.options.extensions.clone());
        let mut neutral = RequestOptions::new();
        if let Some(key) = &request.options.cache_key {
            neutral = neutral.with_cache(CachePolicy::new().with_key(key.clone()));
        }
        if let Some(end_user) = &request.options.end_user {
            neutral = neutral.with_end_user(end_user.clone());
        }
        if request.options.priority {
            neutral = neutral.with_service_tier(ServiceTier::Priority);
        }
        // Applied only when set: unset options would remove an `adk` entry the caller passed.
        if neutral != RequestOptions::default() {
            neutral.apply(&mut config);
        }
        let llm_request = LlmRequest::new(model, contents).with_config(config);
        let mut stream = match &self.scope {
            Some(scope) => scope.generate(self.model.as_ref(), llm_request, false).await?,
            None => crate::generate_metered(self.model.as_ref(), llm_request, false).await?,
        };
        let mut call = ReceiptDraft::new(model.to_string(), String::new(), None, Vec::new());
        let mut reply = String::new();
        while let Some(response) = stream.next().await {
            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    call.observe_error(&error);
                    calls.extend(call.finish());
                    return Err(error);
                }
            };
            call.observe(&response);
            if response.partial {
                continue;
            }
            if let Some(content) = &response.content {
                reply.extend(content.parts.iter().filter_map(Part::text));
            }
        }
        calls.extend(call.finish());
        read_decision(&reply, options)
    }
}

#[async_trait]
impl DecisionModel for PromptedDecisionModel {
    /// The wrapped model's name.
    fn name(&self) -> &str {
        self.model.name()
    }

    fn profile(&self) -> DecisionProfile {
        DecisionProfile::new(Readout::Prompted).with_image_state(self.image_state)
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        self.profile().check(&request)?;
        self.respond(&request).await
    }
}

/// The kind of answer a prompted question takes.
enum AnswerKind {
    Binary,
    Choice,
    Score,
}

/// The decision a decision model's response holds for a [`Decider`]'s question.
fn read_answer(response: &DecisionResponse, options: &[ChoiceOption]) -> Result<Decision<String>> {
    let failed = |category: ErrorCategory, code: &'static str, message: String| {
        AdkError::new(ErrorComponent::Model, category, code, message)
    };
    if let DecisionOutcome::Blocked { reason } = &response.outcome {
        return Err(failed(
            ErrorCategory::Forbidden,
            "decision.blocked",
            format!("the decision model blocked the decision: {reason}"),
        ));
    }
    let Some(named) = response.answers.iter().find(|answer| answer.name == DECIDER_QUESTION) else {
        return Err(failed(
            ErrorCategory::Internal,
            INVALID_CHOICE,
            format!("the decision model's response holds no answer to `{DECIDER_QUESTION}`"),
        ));
    };
    match &named.status {
        AnswerStatus::Answered { answer, confidence, .. }
        | AnswerStatus::Unsure { answer, confidence, .. } => {
            let option = match answer {
                Answer::Choice { probabilities }
                    if probabilities.len() == options.len() && answer.is_normalized() =>
                {
                    answer.most_likely().and_then(|index| options.get(index))
                }
                Answer::Binary { .. }
                | Answer::Choice { .. }
                | Answer::Score { .. }
                | Answer::Extension(_) => None,
            };
            let Some(option) = option else {
                return Err(failed(
                    ErrorCategory::Internal,
                    INVALID_CHOICE,
                    format!(
                        "the decision model's answer is not a probability distribution over the \
                         {} options; its answer: {answer:?}",
                        options.len()
                    ),
                ));
            };
            Ok(Decision {
                choice: option.name.clone(),
                option: option.name.clone(),
                rationale: named.rationale.clone().unwrap_or_default(),
                confidence: confidence.value,
                unsure: matches!(named.status, AnswerStatus::Unsure { .. }),
            })
        }
        AnswerStatus::Refused { reason } => Err(failed(
            ErrorCategory::Forbidden,
            "decision.refused",
            format!("the decision model refused the decision: {reason}"),
        )),
        AnswerStatus::Unavailable { reason } => Err(failed(
            ErrorCategory::Unavailable,
            "decision.unavailable",
            format!("the decision model could not answer the decision: {reason}"),
        )),
    }
}

fn invalid_options(message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Agent,
        ErrorCategory::InvalidInput,
        "decision.invalid_options",
        message,
    )
}

fn validate(options: &[ChoiceOption]) -> Result<()> {
    if options.is_empty() {
        return Err(invalid_options("a decision needs at least one option".to_string()));
    }
    let mut seen = HashSet::new();
    for option in options {
        if option.name.trim().is_empty() {
            return Err(invalid_options("an option of a decision has an empty name".to_string()));
        }
        if !seen.insert(option.name.as_str()) {
            return Err(invalid_options(format!(
                "the options of a decision repeat the name `{}`; give each a distinct name",
                option.name
            )));
        }
    }
    Ok(())
}

/// The response schema of a decision, in the subset every provider's structured output
/// accepts: no numeric bounds, every property required, closed objects.
fn decision_schema(options: &[ChoiceOption]) -> Value {
    let names: Vec<&str> = options.iter().map(|option| option.name.as_str()).collect();
    json!({
        "type": "object",
        "properties": {
            "choice": {"type": "string", "enum": names},
            "rationale": {"type": "string"},
            "confidence": {"type": "number"}
        },
        "required": ["choice", "rationale", "confidence"],
        "additionalProperties": false
    })
}

/// The option `answer` names: exactly, else ignoring case and the quotes, backticks and
/// trailing period a model may wrap a name in.
fn match_option<'a>(answer: &str, options: &'a [ChoiceOption]) -> Option<&'a ChoiceOption> {
    let cleaned = answer.trim().trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '.')).trim();
    options
        .iter()
        .find(|option| option.name == cleaned)
        .or_else(|| options.iter().find(|option| option.name.eq_ignore_ascii_case(cleaned)))
}

/// The first JSON object in `text`: the whole text, a fenced block, or the first balanced
/// braces in prose.
fn json_object(text: &str) -> Option<serde_json::Map<String, Value>> {
    let trimmed = text.trim();
    if let Ok(Value::Object(object)) = serde_json::from_str(trimmed) {
        return Some(object);
    }
    let start = trimmed.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, ch) in trimmed[start..].char_indices() {
        match ch {
            _ if escaped => escaped = false,
            '\\' if in_string => escaped = true,
            '"' => in_string = !in_string,
            '{' if !in_string => depth += 1,
            '}' if !in_string => {
                depth -= 1;
                if depth == 0 {
                    let candidate = &trimmed[start..start + offset + 1];
                    return match serde_json::from_str(candidate) {
                        Ok(Value::Object(object)) => Some(object),
                        _ => None,
                    };
                }
            }
            _ => {}
        }
    }
    None
}

/// Reads the decision in `reply`: its JSON object, or a reply that is only an option's name.
fn read_decision(reply: &str, options: &[ChoiceOption]) -> Result<Decision<String>> {
    let names = || options.iter().map(|option| option.name.as_str()).collect::<Vec<_>>().join(", ");
    let (answer, rationale, confidence) = match json_object(reply) {
        Some(object) => (
            object.get("choice").and_then(Value::as_str).unwrap_or_default().to_string(),
            object.get("rationale").and_then(Value::as_str).unwrap_or_default().trim().to_string(),
            object
                .get("confidence")
                .and_then(Value::as_f64)
                .filter(|confidence| confidence.is_finite())
                .map_or(0.0, |confidence| confidence.clamp(0.0, 1.0)),
        ),
        // A provider that ignores the schema may answer with the bare name.
        None => (reply.to_string(), String::new(), 0.0),
    };
    let option = match_option(&answer, options).ok_or_else(|| {
        AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::Internal,
            INVALID_CHOICE,
            format!(
                "the model's decision names no option (expected one of: {}); its reply: {}",
                names(),
                truncate(reply, 300)
            ),
        )
    })?;
    Ok(Decision {
        choice: option.name.clone(),
        option: option.name.clone(),
        rationale,
        confidence,
        unsure: false,
    })
}

fn truncate(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Vec<ChoiceOption> {
        vec![
            ChoiceOption::new("billing", "Invoices and refunds"),
            ChoiceOption::new("technical", "Errors and outages"),
        ]
    }

    #[test]
    fn a_json_reply_is_read_and_its_confidence_clamped() {
        let decision = read_decision(
            "```json\n{\"choice\": \"Billing\", \"rationale\": \"double charge\", \"confidence\": 1.4}\n```",
            &options(),
        )
        .unwrap();
        assert_eq!(
            decision,
            Decision {
                choice: "billing".to_string(),
                option: "billing".to_string(),
                rationale: "double charge".to_string(),
                confidence: 1.0,
                unsure: false,
            }
        );
    }

    #[test]
    fn a_bare_option_name_is_a_decision_without_rationale() {
        let decision = read_decision(" `technical`. ", &options()).unwrap();
        assert_eq!((decision.option.as_str(), decision.confidence), ("technical", 0.0));
    }

    #[test]
    fn a_reply_that_names_no_option_is_refused() {
        for reply in [
            "{\"choice\": \"sales\", \"rationale\": \"\", \"confidence\": 0.9}",
            "probably billing?",
        ] {
            let error = read_decision(reply, &options()).unwrap_err();
            assert_eq!(error.code, INVALID_CHOICE, "{reply}");
            assert!(error.message.contains("billing, technical"), "{error}");
        }
    }

    #[test]
    fn options_must_be_distinct_and_named() {
        assert!(validate(&options()).is_ok());
        assert!(validate(&[]).is_err());
        let repeated = [ChoiceOption::new("a", "x"), ChoiceOption::new("a", "y")];
        assert_eq!(validate(&repeated).unwrap_err().code, "decision.invalid_options");
        assert!(validate(&[ChoiceOption::new(" ", "x")]).is_err());
    }

    #[test]
    fn the_schema_enumerates_the_options_without_bounds() {
        let schema = decision_schema(&options());
        assert_eq!(schema["properties"]["choice"]["enum"], json!(["billing", "technical"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        let text = schema.to_string();
        assert!(!text.contains("minimum") && !text.contains("maximum"), "{text}");
    }
}
