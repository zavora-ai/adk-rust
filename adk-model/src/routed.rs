//! Decision routing: [`RoutedLlm`] sends each request to one of several models, chosen by a
//! [`DecisionModel`](adk_core::DecisionModel) or named per request, and escalates to the next model when the choice is
//! unsure or the chosen model fails.
//!
//! Routes are ordered, usually from the cheapest model to the most capable. For each request:
//!
//! | Step | What happens |
//! |------|--------------|
//! | [`RequestOptions::model`](adk_core::RequestOptions::model) names a route (by route name, else by the model of exactly one route) | That route serves the call alone, and no decision is asked ([`RouteReason::Override`]) |
//! | Otherwise, with a [`DecisionRouter`] | The router asks its decision model one choice question about the latest user text: which route fits. The same question about the same text reuses the last choice, so the steps of a tool loop take one route and pay for one decision |
//! | The answer is confident | The most likely route serves the call ([`RouteReason::Decided`]) |
//! | The answer is [`AnswerStatus::Unsure`](adk_core::AnswerStatus::Unsure), or below the router's minimum confidence | The route after the most likely one serves it ([`RouteReason::Escalated`]) |
//! | No answer: refused, unavailable, blocked, a failed decision call, an answer that is not a choice over every route, or no user text | The no-answer route serves it, the last and most capable by default ([`RouteReason::NoAnswer`]) |
//! | No router | The default route serves it ([`RouteReason::Default`]) |
//! | The serving route fails on an escalation trigger before its first response | The next route up serves it, as in [`FallbackLlm`] |
//!
//! No answer is the weakest signal a router can give, so it never sends a request to a cheaper
//! route than an unsure answer would.
//!
//! A decision only picks a model; it never authorizes anything. A provider's policy stop
//! ([`AdkError::is_policy_stop`](adk_core::AdkError::is_policy_stop)) is final: it matches no escalation trigger, so the request
//! never goes to another route after one, and a policy stop from the decision model fails the
//! call before any route is asked.
//!
//! Under a [`ModelCallScope`](adk_core::ModelCallScope) the decision call and every model attempt are metered on their
//! own, with their own receipts.

use std::collections::VecDeque;
use std::sync::Arc;

use adk_core::{
    AdkError, Answer, AnswerStatus, DataDestination, DataLocality, DecisionModel, DecisionOutcome,
    DecisionRequest, ErrorCategory, ErrorComponent, Llm, LlmRequest, LlmResponse,
    LlmResponseStream, ModelCallScope, NamedQuestion, NativeWebSearch, Part, QuestionKind,
    RequestOptions, Result, SchemaAdapter,
};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};

use crate::fallback::{FallbackLlm, FallbackTrigger};

/// The `provider_metadata` key every complete [`RoutedLlm`] response carries: the route that
/// served the call, its model, why it was chosen ([`RouteReason`]) and the decision's
/// confidence when one was asked.
///
/// # Example
///
/// ```rust
/// use adk_model::routed::ROUTED_METADATA_KEY;
///
/// assert_eq!(ROUTED_METADATA_KEY, "routed");
/// ```
pub const ROUTED_METADATA_KEY: &str = "routed";

/// The name of the choice question a [`DecisionRouter`] asks.
pub const ROUTE_QUESTION_NAME: &str = "route";

/// The code of the error a [`RoutedLlm`] returns when [`RequestOptions::model`] names no route.
pub const UNKNOWN_ROUTE_CODE: &str = "model.routed.unknown_model";

/// The code of the error a [`RoutedLlm`] returns when [`RequestOptions::model`] names no route
/// but the model of more than one.
///
/// # Example
///
/// ```rust
/// use adk_model::routed::AMBIGUOUS_ROUTE_CODE;
///
/// assert_eq!(AMBIGUOUS_ROUTE_CODE, "model.routed.ambiguous_model");
/// ```
pub const AMBIGUOUS_ROUTE_CODE: &str = "model.routed.ambiguous_model";

/// The code of the error [`RoutedLlmBuilder::build`] returns for an invalid set of routes.
pub const INVALID_ROUTES_CODE: &str = "model.routed.invalid";

const DEFAULT_QUESTION: &str = "Which model should handle the latest user request?";
/// How many choices a [`DecisionRouter`] remembers by default.
const DEFAULT_CACHE_CAPACITY: usize = 256;

/// One model a [`RoutedLlm`] can send a request to, under a name the router chooses by.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
/// use adk_model::routed::Route;
/// use adk_model::{ScriptedLlm, ScriptedResponse};
///
/// let model = Arc::new(ScriptedLlm::new("gemini-3.5-flash-lite", Vec::<ScriptedResponse>::new()));
/// let route = Route::new("fast", model).with_description("Short factual questions and greetings");
/// assert_eq!(route.name(), "fast");
/// assert_eq!(route.model().name(), "gemini-3.5-flash-lite");
/// ```
#[derive(Clone)]
pub struct Route {
    name: String,
    description: Option<String>,
    model: Arc<dyn Llm>,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Route")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("model", &self.model.name())
            .finish()
    }
}

impl Route {
    /// A route named `name` to `model`. The decision model sees the name as an option, so make
    /// it say what the route is for.
    pub fn new(name: impl Into<String>, model: Arc<dyn Llm>) -> Self {
        Self { name: name.into(), description: None, model }
    }

    /// Describes when the route fits; the decision model reads it beside the name.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// The route's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// When the route fits, if described.
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// The model the route sends requests to.
    pub fn model(&self) -> &Arc<dyn Llm> {
        &self.model
    }
}

/// Why a [`RoutedLlm`] sent a request to its route.
///
/// # Example
///
/// ```rust
/// use adk_model::routed::RouteReason;
///
/// assert_eq!(RouteReason::Escalated.as_str(), "escalated");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RouteReason {
    /// The decision model chose the route with confidence.
    Decided,
    /// The decision model was unsure, so the route after its choice serves the call.
    Escalated,
    /// No router is set, so the default route serves the call.
    Default,
    /// [`RequestOptions::model`] named the route.
    Override,
    /// The router got no answer it could read, so the no-answer route serves the call.
    NoAnswer,
}

impl RouteReason {
    /// The reason's name in tracing and in [`ROUTED_METADATA_KEY`] metadata.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decided => "decided",
            Self::Escalated => "escalated",
            Self::Default => "default",
            Self::Override => "override",
            Self::NoAnswer => "no_answer",
        }
    }
}

impl std::fmt::Display for RouteReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Chooses a [`RoutedLlm`] route by asking a [`DecisionModel`] one choice question about the
/// latest user text, with the route names as options.
///
/// The answer's most likely route serves the call. An [`AnswerStatus::Unsure`] answer, or one
/// whose confidence is below [`with_min_confidence`](Self::with_min_confidence), escalates to
/// the next route. Calibrate the minimum confidence on labelled traffic for the decision model
/// and question you use; none is set by default.
///
/// The router remembers its last 256 choices by the decision request's
/// [`input_digest`](DecisionRequest::input_digest), so the same question about the same latest
/// user text is asked once; [`with_cache_capacity`](Self::with_cache_capacity) changes or turns
/// off the memory. A call that gave no answer is not remembered.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
/// use adk_core::{Content, LlmRequest, PromptedDecisionModel};
/// use adk_model::routed::{DecisionRouter, Route};
/// use adk_model::{ScriptedLlm, ScriptedResponse};
///
/// let fast = Arc::new(ScriptedLlm::new("gemini-3.5-flash-lite", Vec::<ScriptedResponse>::new()));
/// let deep = Arc::new(ScriptedLlm::new("gemini-4-carbon", Vec::<ScriptedResponse>::new()));
/// let routes = [
///     Route::new("fast", fast.clone()).with_description("Greetings and short factual questions"),
///     Route::new("deep", deep).with_description("Multi-step reasoning, planning and code"),
/// ];
/// let router = DecisionRouter::new(Arc::new(PromptedDecisionModel::new(fast)))
///     .with_instruction("Pick the cheapest route that answers well.")
///     .with_min_confidence(0.7);
///
/// let request = LlmRequest::new("", vec![Content::new("user").with_text("Plan a three-city trip.")]);
/// let decision = router.decision_request(&request, &routes).unwrap();
/// assert_eq!(decision.questions[0].name, "route");
/// ```
pub struct DecisionRouter {
    model: Arc<dyn DecisionModel>,
    decision_model: String,
    question: String,
    instructions: Vec<String>,
    min_confidence: Option<f64>,
    data_locality: DataLocality,
    data_destinations: Vec<DataDestination>,
    cache_capacity: usize,
    /// Recent choices by decision input digest, oldest first.
    cache: tokio::sync::Mutex<VecDeque<(String, Choice)>>,
}

impl std::fmt::Debug for DecisionRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecisionRouter")
            .field("model", &self.model.name())
            .field("decision_model", &self.decision_model)
            .field("question", &self.question)
            .field("instructions", &self.instructions)
            .field("min_confidence", &self.min_confidence)
            .field("data_locality", &self.data_locality)
            .field("data_destinations", &self.data_destinations)
            .field("cache_capacity", &self.cache_capacity)
            .finish_non_exhaustive()
    }
}

/// The route a request takes and why.
#[derive(Debug, Clone, Copy)]
struct Choice {
    index: usize,
    reason: RouteReason,
    confidence: Option<f64>,
}

impl DecisionRouter {
    /// A router that asks `model`, at its default model, which route fits.
    pub fn new(model: Arc<dyn DecisionModel>) -> Self {
        Self {
            model,
            decision_model: String::new(),
            question: DEFAULT_QUESTION.to_string(),
            instructions: Vec::new(),
            min_confidence: None,
            data_locality: DataLocality::Remote,
            data_destinations: Vec::new(),
            cache_capacity: DEFAULT_CACHE_CAPACITY,
            cache: tokio::sync::Mutex::default(),
        }
    }

    /// Asks the decision backend's `model` instead of its default.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.decision_model = model.into();
        self
    }

    /// Replaces the question the decision model answers; it should ask which option fits the
    /// request.
    pub fn with_question(mut self, question: impl Into<String>) -> Self {
        self.question = question.into();
        self
    }

    /// Adds an instruction the decision model reads before the question.
    pub fn with_instruction(mut self, instruction: impl Into<String>) -> Self {
        self.instructions.push(instruction.into());
        self
    }

    /// Escalates when the answer's confidence is below `min_confidence`, as for an
    /// [`AnswerStatus::Unsure`] answer.
    pub fn with_min_confidence(mut self, min_confidence: f64) -> Self {
        self.min_confidence = Some(min_confidence);
        self
    }

    /// Declares where the decision model sends the latest user text, which a [`RoutedLlm`]
    /// reports with its routes'. Undeclared, a [`DecisionModel`] may send it anywhere, so the
    /// router counts as [`DataLocality::Remote`] with unknown destinations.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::sync::Arc;
    /// use adk_core::{DataLocality, Llm, PromptedDecisionModel};
    /// use adk_model::routed::{DecisionRouter, Route, RoutedLlm};
    /// use adk_model::{ScriptedLlm, ScriptedResponse};
    ///
    /// let local = Arc::new(
    ///     ScriptedLlm::new("local", Vec::<ScriptedResponse>::new())
    ///         .with_data_locality(DataLocality::InProcess),
    /// );
    /// let router = DecisionRouter::new(Arc::new(PromptedDecisionModel::new(local.clone())));
    /// let model = RoutedLlm::builder()
    ///     .route(Route::new("local", local.clone()))
    ///     .router(router.with_data_locality(DataLocality::InProcess))
    ///     .build()?;
    /// assert_eq!(model.data_locality(), DataLocality::InProcess);
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    pub fn with_data_locality(mut self, locality: DataLocality) -> Self {
        self.data_locality = locality;
        self
    }

    /// Declares one destination the decision model sends the latest user text to; a
    /// [`RoutedLlm`] lists it with its routes' destinations once every destination is known.
    pub fn with_data_destination(mut self, destination: DataDestination) -> Self {
        if !self.data_destinations.contains(&destination) {
            self.data_destinations.push(destination);
        }
        self
    }

    /// Remembers the last `entries` choices; 0 asks the decision model on every call.
    pub fn with_cache_capacity(mut self, entries: usize) -> Self {
        self.cache_capacity = entries;
        self
    }

    /// The decision request the router sends for `request`: the text of its latest user turn
    /// as the state, and one choice question named [`ROUTE_QUESTION_NAME`] whose options are
    /// the route names, with their descriptions. `None` when `request` has no user text.
    pub fn decision_request(
        &self,
        request: &LlmRequest,
        routes: &[Route],
    ) -> Option<DecisionRequest> {
        let text =
            request.contents.iter().rev().filter(|content| content.role == "user").find_map(
                |content| {
                    let texts: Vec<&str> = content.parts.iter().filter_map(Part::text).collect();
                    (!texts.is_empty()).then(|| texts.join("\n"))
                },
            )?;
        // A route without a description is described by its name, since a described choice
        // describes every option.
        let kind = if routes.iter().any(|route| route.description.is_some()) {
            QuestionKind::described_choice(routes.iter().map(|route| {
                (
                    route.name.clone(),
                    route.description.clone().unwrap_or_else(|| route.name.clone()),
                )
            }))
        } else {
            QuestionKind::choice(routes.iter().map(|route| route.name.clone()))
        };
        let mut decision = DecisionRequest::new(self.decision_model.clone())
            .with_state(Part::text_part(text))
            .with_question(NamedQuestion::new(ROUTE_QUESTION_NAME, self.question.clone(), kind));
        for instruction in &self.instructions {
            decision = decision.with_instruction(Part::text_part(instruction.clone()));
        }
        Some(decision)
    }

    /// Chooses the route for `request`; `no_answer` when no answer can be read.
    async fn choose(
        &self,
        request: &LlmRequest,
        routes: &[Route],
        no_answer: usize,
    ) -> Result<Choice> {
        let fallback = Choice { index: no_answer, reason: RouteReason::NoAnswer, confidence: None };
        let Some(decision) = self.decision_request(request, routes) else {
            tracing::debug!("the request has no user text to route by; using the no-answer route");
            return Ok(fallback);
        };
        let key = decision.input_digest();
        if let Some((_, choice)) =
            self.cache.lock().await.iter().rev().find(|(cached, _)| *cached == key)
        {
            return Ok(*choice);
        }
        let response = match self.model.decide(decision).await {
            Ok(response) => response,
            // A budget, ledger or kill-switch refusal, or a policy stop, ends the call here.
            Err(error) if error.component != ErrorComponent::Model || error.is_policy_stop() => {
                return Err(error);
            }
            Err(error) => {
                tracing::warn!(
                    error.code = error.code,
                    error = %error,
                    "the route decision failed; using the no-answer route"
                );
                return Ok(fallback);
            }
        };
        if !matches!(response.outcome, DecisionOutcome::Answered) {
            tracing::warn!(outcome = ?response.outcome, "the route decision was blocked; using the no-answer route");
            return Ok(fallback);
        }
        let last = routes.len().saturating_sub(1);
        let escalate = |index: usize| (index + 1).min(last);
        // Only a normalised choice over every route names one; any other answer is no answer.
        let route_of = |answer: &Answer| match answer {
            Answer::Choice { probabilities, .. }
                if probabilities.len() == routes.len() && answer.is_normalized() =>
            {
                answer.most_likely()
            }
            _ => {
                tracing::warn!(answer = ?answer, "the route decision is not a choice over every route");
                None
            }
        };
        let choice = match response.answer(ROUTE_QUESTION_NAME) {
            Some(AnswerStatus::Answered { answer, confidence, .. }) => match route_of(answer) {
                Some(index) if self.min_confidence.is_some_and(|min| confidence.value < min) => {
                    Choice {
                        index: escalate(index),
                        reason: RouteReason::Escalated,
                        confidence: Some(confidence.value),
                    }
                }
                Some(index) => Choice {
                    index,
                    reason: RouteReason::Decided,
                    confidence: Some(confidence.value),
                },
                None => fallback,
            },
            Some(AnswerStatus::Unsure { answer, confidence, .. }) => match route_of(answer) {
                Some(index) => Choice {
                    index: escalate(index),
                    reason: RouteReason::Escalated,
                    confidence: Some(confidence.value),
                },
                None => fallback,
            },
            Some(status) => {
                tracing::debug!(status = ?status, "the route decision has no answer; using the no-answer route");
                fallback
            }
            None => fallback,
        };
        if choice.reason != RouteReason::NoAnswer && self.cache_capacity > 0 {
            let mut cache = self.cache.lock().await;
            while cache.len() >= self.cache_capacity {
                cache.pop_front();
            }
            cache.push_back((key, choice));
        }
        Ok(choice)
    }
}

/// An [`Llm`] over several models: each request goes to the route a [`DecisionRouter`]
/// chooses, or the one [`RequestOptions::model`] names, and escalates to the next route when
/// the choice is unsure or the route fails.
///
/// The [module documentation](crate::routed) lists the steps. Escalation on failure uses the
/// [`FallbackLlm`] triggers ([`FallbackTrigger::DEFAULT`] unless configured), so a failure
/// after the first response, or a policy stop, reaches the caller. A route named by
/// [`RequestOptions::model`] serves the call alone; the option is removed from the request it
/// receives.
///
/// | Signal | Where |
/// |--------|-------|
/// | Which route served the call and why | `provider_metadata["routed"]` ([`ROUTED_METADATA_KEY`]) on every complete response, and a `debug` tracing event |
/// | That a route failed and the next one answered | `provider_metadata["fallback"]`, as [`FallbackLlm`] marks it |
/// | What the decision and each attempt cost | Under a run, the decision's receipt and one spend-ledger entry per attempt |
///
/// Like [`FallbackLlm`], it reports the first route's [`name`](Llm::name) and
/// [`schema_adapter`](Llm::schema_adapter), the smallest [`context_window`](Llm::context_window)
/// of its routes, and the [`data_locality`](Llm::data_locality) and
/// [`data_destinations`](Llm::data_destinations) of every route, since a call may reach any of
/// them. With a router, the decision model's are among them too: it reads the latest user text,
/// so it counts as [`DataLocality::Remote`] with unknown destinations unless the router declares
/// them ([`DecisionRouter::with_data_locality`], [`DecisionRouter::with_data_destination`]).
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
/// use adk_core::{
///     Answer, AnswerStatus, Confidence, ConfidenceKind, Content, DecisionModel, DecisionOutcome,
///     DecisionProfile, DecisionRequest, DecisionResponse, Llm, LlmRequest, NamedAnswer, Readout,
///     Receipt, RequestOptions, async_trait,
/// };
/// use adk_model::routed::{DecisionRouter, Route, RoutedLlm};
/// use adk_model::{ScriptedLlm, ScriptedResponse};
/// use futures::StreamExt;
///
/// /// Answers "deep" with 55% confidence.
/// struct Hesitant;
///
/// #[async_trait]
/// impl DecisionModel for Hesitant {
///     fn name(&self) -> &str {
///         "hesitant"
///     }
///     fn profile(&self) -> DecisionProfile {
///         DecisionProfile::new(Readout::Native)
///     }
///     async fn decide(&self, request: DecisionRequest) -> adk_core::Result<DecisionResponse> {
///         let status = AnswerStatus::unsure(
///             Answer::choice(vec![0.55, 0.45])?,
///             Confidence::new(0.55, ConfidenceKind::MaxProbability),
///             Readout::Native,
///         );
///         let receipt = Receipt::new("hesitant", request.input_digest());
///         Ok(DecisionResponse::new(DecisionOutcome::Answered, vec![NamedAnswer::new("route", status)], receipt))
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> adk_core::Result<()> {
/// let fast = Arc::new(ScriptedLlm::new("gemini-3.5-flash-lite", [ScriptedResponse::text("Hi.")]));
/// let deep = Arc::new(ScriptedLlm::new("gemini-4-carbon", [ScriptedResponse::text("A plan.")]));
/// let model = RoutedLlm::builder()
///     .route(Route::new("fast", fast.clone()))
///     .route(Route::new("deep", deep.clone()))
///     .router(DecisionRouter::new(Arc::new(Hesitant)))
///     .build()?;
///
/// // Unsure about "fast", so the call escalates to "deep".
/// let request = LlmRequest::new(model.name(), vec![Content::new("user").with_text("Plan my week.")]);
/// let response = model.generate_content(request, false).await?.next().await.unwrap()?;
/// assert_eq!(response.provider_metadata.unwrap()["routed"]["reason"], "escalated");
/// assert!(fast.last_request().is_none());
///
/// // A per-request override skips the decision.
/// let mut request = LlmRequest::new(model.name(), vec![Content::new("user").with_text("Hello.")]);
/// RequestOptions::new().with_model("fast").apply_to_request(&mut request);
/// let response = model.generate_content(request, false).await?.next().await.unwrap()?;
/// assert_eq!(response.provider_metadata.unwrap()["routed"]["reason"], "override");
/// # Ok(())
/// # }
/// ```
pub struct RoutedLlm {
    routes: Vec<Route>,
    router: Option<DecisionRouter>,
    default_route: usize,
    no_answer_route: usize,
    triggers: Vec<FallbackTrigger>,
}

impl std::fmt::Debug for RoutedLlm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoutedLlm")
            .field("routes", &self.routes)
            .field("router", &self.router)
            .field("default_route", &self.routes[self.default_route].name)
            .field("no_answer_route", &self.routes[self.no_answer_route].name)
            .field("triggers", &self.triggers)
            .finish()
    }
}

/// Builds a [`RoutedLlm`]: its routes in order, the router, the default and no-answer routes
/// and the escalation triggers.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
/// use adk_core::Llm;
/// use adk_model::fallback::FallbackTrigger;
/// use adk_model::routed::{Route, RoutedLlm};
/// use adk_model::{ScriptedLlm, ScriptedResponse};
///
/// let fast = Arc::new(ScriptedLlm::new("gemini-3.5-flash-lite", Vec::<ScriptedResponse>::new()));
/// let deep = Arc::new(ScriptedLlm::new("gemini-4-carbon", Vec::<ScriptedResponse>::new()));
/// let model = RoutedLlm::builder()
///     .route(Route::new("fast", fast))
///     .route(Route::new("deep", deep))
///     .default_route("deep")
///     .no_answer_route("deep")
///     .never_escalate_on(FallbackTrigger::ModelNotFound)
///     .build()?;
/// assert_eq!(model.default_route().name(), "deep");
/// assert_eq!(model.no_answer_route().name(), "deep");
/// assert_eq!(model.name(), "gemini-3.5-flash-lite");
/// # Ok::<(), adk_core::AdkError>(())
/// ```
#[derive(Debug, Default)]
pub struct RoutedLlmBuilder {
    routes: Vec<Route>,
    router: Option<DecisionRouter>,
    default_route: Option<String>,
    no_answer_route: Option<String>,
    triggers: Option<Vec<FallbackTrigger>>,
}

impl RoutedLlm {
    /// Starts a builder with no routes, no router, the first route as the default, the last as
    /// the no-answer route and the [default escalation triggers](FallbackTrigger::DEFAULT).
    pub fn builder() -> RoutedLlmBuilder {
        RoutedLlmBuilder::default()
    }

    /// The routes, in escalation order.
    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    /// The route a request takes when there is no router.
    pub fn default_route(&self) -> &Route {
        &self.routes[self.default_route]
    }

    /// The route a request takes when the router gets no answer it can read.
    pub fn no_answer_route(&self) -> &Route {
        &self.routes[self.no_answer_route]
    }

    /// The triggers that move a failed call to the next route.
    pub fn triggers(&self) -> &[FallbackTrigger] {
        &self.triggers
    }

    /// Routes `request` and sends it, metering the decision and every attempt against `scope`
    /// when there is one.
    async fn generate(
        &self,
        scope: Option<&ModelCallScope>,
        mut request: LlmRequest,
        stream: bool,
    ) -> Result<LlmResponseStream> {
        let mut options = RequestOptions::from_request(&request)?;
        let choice = match options.model.take() {
            Some(named) => {
                let index = self.named_route(&named)?;
                options.apply_to_request(&mut request);
                Choice { index, reason: RouteReason::Override, confidence: None }
            }
            None => match (&self.router, scope) {
                (Some(router), Some(scope)) => {
                    scope
                        .clone()
                        .within(router.choose(&request, &self.routes, self.no_answer_route))
                        .await?
                }
                (Some(router), None) => {
                    router.choose(&request, &self.routes, self.no_answer_route).await?
                }
                (None, _) => Choice {
                    index: self.default_route,
                    reason: RouteReason::Default,
                    confidence: None,
                },
            },
        };
        let route = &self.routes[choice.index];
        tracing::debug!(
            routed.route = %route.name,
            routed.model = %route.model.name(),
            routed.reason = choice.reason.as_str(),
            routed.confidence = choice.confidence,
            "routed the request"
        );
        let chain = if choice.reason == RouteReason::Override {
            &self.routes[choice.index..=choice.index]
        } else {
            &self.routes[choice.index..]
        };
        let mut builder =
            FallbackLlm::builder(route.model.clone()).triggers(self.triggers.iter().copied());
        for next in &chain[1..] {
            builder = builder.fallback(next.model.clone());
        }
        let chain = builder.build();
        let responses = match scope {
            Some(scope) => chain.generate_content_metered(scope, request, stream).await?,
            None => chain.generate_content(request, stream).await?,
        };
        let mut marker = json!({
            "route": route.name,
            "model": route.model.name(),
            "reason": choice.reason.as_str(),
        });
        if let Some(confidence) = choice.confidence {
            marker["confidence"] = json!(confidence);
        }
        Ok(Box::pin(responses.map(move |item| {
            item.map(|mut response| {
                if !response.partial {
                    mark(&mut response, &marker);
                }
                response
            })
        })))
    }

    /// The route `named` names: a route by its name, else the one route whose model it is.
    fn named_route(&self, named: &str) -> Result<usize> {
        if let Some(index) = self.routes.iter().position(|route| route.name == named) {
            return Ok(index);
        }
        let names: Vec<&str> = self.routes.iter().map(|route| route.name.as_str()).collect();
        let serving: Vec<usize> = (0..self.routes.len())
            .filter(|index| self.routes[*index].model.name() == named)
            .collect();
        match serving.as_slice() {
            [index] => Ok(*index),
            [] => Err(AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::InvalidInput,
                UNKNOWN_ROUTE_CODE,
                format!(
                    "RequestOptions::model names `{named}`, which is neither a route nor a \
                     route's model; name one of the routes {names:?}"
                ),
            )),
            several => {
                let serving: Vec<&str> =
                    several.iter().map(|index| self.routes[*index].name.as_str()).collect();
                Err(AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::InvalidInput,
                    AMBIGUOUS_ROUTE_CODE,
                    format!(
                        "RequestOptions::model names `{named}`, the model of the routes \
                         {serving:?}; name the route instead"
                    ),
                ))
            }
        }
    }
}

/// Adds the routed marker to `response`'s provider metadata, keeping what the provider set.
fn mark(response: &mut LlmResponse, marker: &Value) {
    match response.provider_metadata.get_or_insert_with(|| json!({})) {
        Value::Object(fields) => {
            fields.insert(ROUTED_METADATA_KEY.to_string(), marker.clone());
        }
        other => {
            let original = std::mem::take(other);
            *other = json!({ "provider": original, ROUTED_METADATA_KEY: marker.clone() });
        }
    }
}

impl RoutedLlmBuilder {
    /// Appends `route`, after the routes already added; escalation moves to later routes.
    pub fn route(mut self, route: Route) -> Self {
        self.routes.push(route);
        self
    }

    /// Chooses routes with `router`. Without one, every request takes the default route
    /// unless [`RequestOptions::model`] names another.
    pub fn router(mut self, router: DecisionRouter) -> Self {
        self.router = Some(router);
        self
    }

    /// Sends a request to the route named `name` when there is no router; the first route by
    /// default.
    pub fn default_route(mut self, name: impl Into<String>) -> Self {
        self.default_route = Some(name.into());
        self
    }

    /// Sends a request to the route named `name` when the router gets no answer it can read —
    /// a refused, unavailable or blocked decision, a failed decision call, an answer that is
    /// not a choice over every route, or no user text; the last, most capable route by
    /// default.
    pub fn no_answer_route(mut self, name: impl Into<String>) -> Self {
        self.no_answer_route = Some(name.into());
        self
    }

    /// Escalates a failed call to the next route when `trigger` matches.
    pub fn escalate_on(mut self, trigger: FallbackTrigger) -> Self {
        let triggers = self.triggers.get_or_insert_with(|| FallbackTrigger::DEFAULT.to_vec());
        if !triggers.contains(&trigger) {
            triggers.push(trigger);
        }
        self
    }

    /// Returns the error when `trigger` matches, instead of escalating.
    pub fn never_escalate_on(mut self, trigger: FallbackTrigger) -> Self {
        self.triggers
            .get_or_insert_with(|| FallbackTrigger::DEFAULT.to_vec())
            .retain(|existing| *existing != trigger);
        self
    }

    /// Builds the routed model.
    ///
    /// # Errors
    ///
    /// Returns `InvalidInput` with code [`INVALID_ROUTES_CODE`] when there is no route, a
    /// route name is empty or repeated, the default or no-answer route names no route, or the
    /// router's decision model takes fewer choices than there are routes, so it could never
    /// answer.
    pub fn build(self) -> Result<RoutedLlm> {
        let invalid = |message: String| {
            AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::InvalidInput,
                INVALID_ROUTES_CODE,
                message,
            )
        };
        if self.routes.is_empty() {
            return Err(invalid(
                "a RoutedLlm needs at least one route; add one with RoutedLlmBuilder::route"
                    .to_string(),
            ));
        }
        for (index, route) in self.routes.iter().enumerate() {
            if route.name.trim().is_empty() {
                return Err(invalid(format!(
                    "route {index} has an empty name; name every route, since the router \
                     chooses by name"
                )));
            }
            if self.routes[..index].iter().any(|earlier| earlier.name == route.name) {
                return Err(invalid(format!(
                    "the route name `{}` is used twice; give every route its own name",
                    route.name
                )));
            }
        }
        let position = |name: &Option<String>, role: &str, unset: usize| match name {
            Some(name) => {
                self.routes.iter().position(|route| &route.name == name).ok_or_else(|| {
                    invalid(format!("the {role} route `{name}` is not one of the routes"))
                })
            }
            None => Ok(unset),
        };
        let default_route = position(&self.default_route, "default", 0)?;
        let no_answer_route = position(&self.no_answer_route, "no-answer", self.routes.len() - 1)?;
        if let Some(router) = &self.router {
            let profile = router.model.profile();
            let routes = self.routes.len();
            if profile.max_questions == 0
                || !u32::try_from(routes).is_ok_and(|routes| routes <= profile.max_choices)
            {
                return Err(invalid(format!(
                    "the router's decision model `{}` takes {} questions of at most {} choices, \
                     and routing asks one question with {routes} choices; use fewer routes or \
                     another decision model",
                    router.model.name(),
                    profile.max_questions,
                    profile.max_choices
                )));
            }
        }
        Ok(RoutedLlm {
            routes: self.routes,
            router: self.router,
            default_route,
            no_answer_route,
            triggers: self.triggers.unwrap_or_else(|| FallbackTrigger::DEFAULT.to_vec()),
        })
    }
}

#[async_trait]
impl Llm for RoutedLlm {
    fn name(&self) -> &str {
        self.routes[0].model.name()
    }

    async fn generate_content(&self, req: LlmRequest, stream: bool) -> Result<LlmResponseStream> {
        self.generate(None, req, stream).await
    }

    async fn generate_content_metered(
        &self,
        scope: &ModelCallScope,
        req: LlmRequest,
        stream: bool,
    ) -> Result<LlmResponseStream> {
        self.generate(Some(scope), req, stream).await
    }

    fn schema_adapter(&self) -> &dyn SchemaAdapter {
        self.routes[0].model.schema_adapter()
    }

    fn uses_interactions_api(&self) -> bool {
        self.routes.iter().any(|route| route.model.uses_interactions_api())
    }

    // A call reaches one route, and another only after a failure that bills nothing, unless
    // a refusal escalates: then every attempt may be billed.
    fn max_cost_micro_usd(&self, request: &LlmRequest) -> Option<u64> {
        let bounds = self
            .routes
            .iter()
            .map(|route| {
                let mut attempt = request.clone();
                attempt.model = route.model.name().to_string();
                route.model.max_cost_micro_usd(&attempt)
            })
            .collect::<Option<Vec<u64>>>()?;
        if self.triggers.contains(&FallbackTrigger::Refusal) {
            Some(bounds.into_iter().fold(0u64, u64::saturating_add))
        } else {
            bounds.into_iter().max()
        }
    }

    fn context_window(&self) -> Option<u64> {
        self.routes.iter().filter_map(|route| route.model.context_window()).min()
    }

    fn native_web_search(&self) -> Option<NativeWebSearch> {
        let mut searches = self.routes.iter().map(|route| route.model.native_web_search());
        let first = searches.next()??;
        searches.all(|search| search == Some(first)).then_some(first)
    }

    fn native_compaction(&self) -> Option<adk_core::NativeCompaction> {
        let mut compactions = self.routes.iter().map(|route| route.model.native_compaction());
        let first = compactions.next()??;
        compactions.all(|compaction| compaction == Some(first)).then_some(first)
    }

    fn data_locality(&self) -> DataLocality {
        DataLocality::least_local(
            self.routes
                .iter()
                .map(|route| route.model.data_locality())
                .chain(self.router.as_ref().map(|router| router.data_locality)),
        )
    }

    fn data_destinations(&self) -> Vec<DataDestination> {
        let mut destinations = Vec::new();
        let declared = self
            .routes
            .iter()
            .map(|route| route.model.data_destinations())
            .chain(self.router.as_ref().map(|router| router.data_destinations.clone()));
        for theirs in declared {
            if theirs.is_empty() {
                return Vec::new();
            }
            for destination in theirs {
                if !destinations.contains(&destination) {
                    destinations.push(destination);
                }
            }
        }
        destinations
    }

    /// Prewarms the default route; the other routes are prewarmed too, and their failures
    /// only logged.
    async fn prewarm(&self) -> Result<()> {
        for (index, route) in self.routes.iter().enumerate() {
            if index != self.default_route
                && let Err(error) = route.model.prewarm().await
            {
                tracing::debug!(model = route.model.name(), error = %error, "a route did not prewarm");
            }
        }
        self.routes[self.default_route].model.prewarm().await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::{ScriptedLlm, ScriptedResponse};
    use adk_core::{
        BudgetTracker, Confidence, ConfidenceKind, Content, DecisionProfile, DecisionResponse,
        NamedAnswer, Readout, Receipt, RunBudget,
    };

    /// What the stub decision model answers.
    enum Reply {
        Status(AnswerStatus),
        Error(fn() -> AdkError),
        Blocked,
        Missing,
    }

    struct StubDecisions {
        reply: Reply,
        profile: DecisionProfile,
        asked: Mutex<Vec<DecisionRequest>>,
        /// Whether each call ran under a current `ModelCallScope`, where backends meter.
        scoped: Mutex<Vec<bool>>,
    }

    impl StubDecisions {
        fn new(reply: Reply) -> Arc<Self> {
            Self::with_profile(reply, DecisionProfile::new(Readout::Native))
        }

        fn with_profile(reply: Reply, profile: DecisionProfile) -> Arc<Self> {
            Arc::new(Self { reply, profile, asked: Mutex::default(), scoped: Mutex::default() })
        }

        fn asked(&self) -> Vec<DecisionRequest> {
            self.asked.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl DecisionModel for StubDecisions {
        fn name(&self) -> &str {
            "stub-decisions"
        }

        fn profile(&self) -> DecisionProfile {
            self.profile.clone()
        }

        async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
            self.asked.lock().unwrap().push(request.clone());
            self.scoped.lock().unwrap().push(ModelCallScope::current().is_some());
            let receipt = Receipt::new("stub", request.input_digest());
            let answers = match &self.reply {
                Reply::Status(status) => {
                    vec![NamedAnswer::new(ROUTE_QUESTION_NAME, status.clone())]
                }
                Reply::Error(error) => return Err(error()),
                Reply::Blocked => {
                    return Ok(DecisionResponse::blocked(&request, "safety", receipt));
                }
                Reply::Missing => Vec::new(),
            };
            Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
        }
    }

    fn answered(probabilities: Vec<f64>, confidence: f64) -> Reply {
        Reply::Status(AnswerStatus::answered(
            Answer::choice(probabilities).unwrap(),
            Confidence::new(confidence, ConfidenceKind::MaxProbability),
            Readout::Native,
        ))
    }

    fn unavailable() -> AdkError {
        AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::Unavailable,
            "model.test.unavailable",
            "overloaded",
        )
    }

    fn policy_stop() -> AdkError {
        AdkError::policy_stop("openai", "cyber_policy", "stopped by the cyber policy")
    }

    /// Three routes, cheapest first, each answering with its own name.
    struct Routes {
        fast: Arc<ScriptedLlm>,
        mid: Arc<ScriptedLlm>,
        deep: Arc<ScriptedLlm>,
    }

    impl Routes {
        fn new(fast: Vec<ScriptedResponse>) -> Self {
            Self {
                fast: Arc::new(ScriptedLlm::new("fast-model", fast)),
                mid: Arc::new(ScriptedLlm::new(
                    "mid-model",
                    [ScriptedResponse::text("mid"), ScriptedResponse::text("mid")],
                )),
                deep: Arc::new(ScriptedLlm::new(
                    "deep-model",
                    [ScriptedResponse::text("deep"), ScriptedResponse::text("deep")],
                )),
            }
        }

        fn builder(&self) -> RoutedLlmBuilder {
            RoutedLlm::builder()
                .route(Route::new("fast", self.fast.clone()).with_description("small talk"))
                .route(Route::new("mid", self.mid.clone()))
                .route(Route::new("deep", self.deep.clone()).with_description("hard problems"))
        }

        fn served(&self) -> [usize; 3] {
            [self.fast.requests().len(), self.mid.requests().len(), self.deep.requests().len()]
        }
    }

    fn user(text: &str) -> LlmRequest {
        LlmRequest::new("routed", vec![Content::new("user").with_text(text)])
    }

    /// The first response's text and its `routed` marker.
    async fn ask(model: &RoutedLlm, request: LlmRequest) -> Result<(String, Value)> {
        let response = model.generate_content(request, false).await?.next().await.unwrap()?;
        let text = response.content.as_ref().and_then(|c| c.parts[0].text()).unwrap().to_string();
        Ok((text, response.provider_metadata.unwrap()[ROUTED_METADATA_KEY].clone()))
    }

    #[tokio::test]
    async fn a_confident_answer_routes_to_the_chosen_model() {
        let routes = Routes::new(vec![ScriptedResponse::text("fast")]);
        let decisions = StubDecisions::new(answered(vec![0.9, 0.05, 0.05], 0.9));
        let model = routes
            .builder()
            .router(DecisionRouter::new(decisions.clone()).with_instruction("Be frugal."))
            .build()
            .unwrap();

        let (text, marker) = ask(&model, user("hello there")).await.unwrap();

        assert_eq!(text, "fast");
        assert_eq!(
            marker,
            json!({ "route": "fast", "model": "fast-model", "reason": "decided", "confidence": 0.9 })
        );
        assert_eq!(routes.served(), [1, 0, 0]);
        let asked = decisions.asked();
        let expected = DecisionRequest::new("")
            .with_state(Part::text_part("hello there"))
            .with_instruction(Part::text_part("Be frugal."))
            .with_question(NamedQuestion::new(
                ROUTE_QUESTION_NAME,
                DEFAULT_QUESTION,
                QuestionKind::described_choice([
                    ("fast", "small talk"),
                    ("mid", "mid"),
                    ("deep", "hard problems"),
                ]),
            ));
        assert_eq!(asked, vec![expected]);
    }

    #[tokio::test]
    async fn an_unsure_answer_escalates_to_the_next_route() {
        let routes = Routes::new(vec![ScriptedResponse::text("fast")]);
        let unsure = Reply::Status(AnswerStatus::unsure(
            Answer::choice(vec![0.5, 0.3, 0.2]).unwrap(),
            Confidence::new(0.5, ConfidenceKind::MaxProbability),
            Readout::Native,
        ));
        let model = routes
            .builder()
            .router(DecisionRouter::new(StubDecisions::new(unsure)))
            .build()
            .unwrap();

        let (text, marker) = ask(&model, user("plan my week")).await.unwrap();

        assert_eq!((text.as_str(), marker["reason"].as_str()), ("mid", Some("escalated")));
        assert_eq!(routes.served(), [0, 1, 0]);
    }

    #[tokio::test]
    async fn a_low_confidence_answer_escalates_and_the_last_route_stays() {
        let routes = Routes::new(vec![]);
        let model = routes
            .builder()
            .router(
                DecisionRouter::new(StubDecisions::new(answered(vec![0.1, 0.3, 0.6], 0.6)))
                    .with_min_confidence(0.7),
            )
            .build()
            .unwrap();

        let (text, marker) = ask(&model, user("prove this theorem")).await.unwrap();

        assert_eq!((text.as_str(), marker["reason"].as_str()), ("deep", Some("escalated")));
        assert_eq!(routes.served(), [0, 0, 1]);
    }

    #[tokio::test]
    async fn a_failed_route_escalates_but_a_policy_stop_does_not_fail_over() {
        let routes = Routes::new(vec![ScriptedResponse::error(unavailable())]);
        let model = routes
            .builder()
            .router(DecisionRouter::new(StubDecisions::new(answered(vec![0.8, 0.1, 0.1], 0.8))))
            .build()
            .unwrap();
        let response = model
            .generate_content(user("hello"), false)
            .await
            .unwrap()
            .next()
            .await
            .unwrap()
            .unwrap();
        let metadata = response.provider_metadata.unwrap();
        assert_eq!(metadata["routed"]["route"], "fast");
        assert_eq!(metadata["fallback"]["model"], "mid-model");
        assert_eq!(routes.served(), [1, 1, 0]);

        // Escalating on `Forbidden` failures, the category of a policy stop, still stops here.
        let routes = Routes::new(vec![ScriptedResponse::error(policy_stop())]);
        let model = routes
            .builder()
            .router(DecisionRouter::new(StubDecisions::new(answered(vec![0.8, 0.1, 0.1], 0.8))))
            .escalate_on(FallbackTrigger::AuthFailure)
            .build()
            .unwrap();
        let error = ask(&model, user("hello")).await.unwrap_err();
        assert!(error.is_policy_stop(), "{error}");
        assert_eq!(routes.served(), [1, 0, 0]);
    }

    #[tokio::test]
    async fn a_policy_stop_from_the_decision_model_reaches_no_route() {
        let routes = Routes::new(vec![ScriptedResponse::text("fast")]);
        let model = routes
            .builder()
            .router(DecisionRouter::new(StubDecisions::new(Reply::Error(policy_stop))))
            .build()
            .unwrap();

        let error = ask(&model, user("hello")).await.unwrap_err();

        assert!(error.is_policy_stop(), "{error}");
        assert_eq!(routes.served(), [0, 0, 0]);
    }

    /// Every way a router can get no answer, malformed answers included.
    fn no_answers() -> Vec<Reply> {
        let confident = |answer: Answer| {
            Reply::Status(AnswerStatus::answered(
                answer,
                Confidence::new(1.0, ConfidenceKind::MaxProbability),
                Readout::Native,
            ))
        };
        vec![
            Reply::Error(unavailable),
            Reply::Status(AnswerStatus::refused("no")),
            Reply::Status(AnswerStatus::unavailable("down")),
            Reply::Blocked,
            Reply::Missing,
            // A choice over one route of three, one that is not normalised, a score, and a
            // binary answer.
            confident(Answer::choice(vec![1.0]).unwrap()),
            confident(
                serde_json::from_value(json!({
                    "type": "choice", "value": { "probabilities": [0.9, 0.2, 0.2] }
                }))
                .unwrap(),
            ),
            confident(Answer::score(vec![1.0, 0.0, 0.0]).unwrap()),
            confident(Answer::binary(1.0).unwrap()),
            Reply::Status(AnswerStatus::unsure(
                Answer::choice(vec![0.6, 0.4]).unwrap(),
                Confidence::new(0.6, ConfidenceKind::MaxProbability),
                Readout::Native,
            )),
        ]
    }

    #[tokio::test]
    async fn no_answer_takes_the_most_capable_route() {
        for reply in no_answers() {
            let label = match &reply {
                Reply::Status(status) => format!("{status:?}"),
                Reply::Error(_) => "error".to_string(),
                Reply::Blocked => "blocked".to_string(),
                Reply::Missing => "missing".to_string(),
            };
            let routes = Routes::new(vec![]);
            let model = routes
                .builder()
                .router(DecisionRouter::new(StubDecisions::new(reply)))
                .build()
                .unwrap();
            let (text, marker) = ask(&model, user("hello")).await.unwrap();
            assert_eq!(
                marker,
                json!({ "route": "deep", "model": "deep-model", "reason": "no_answer" }),
                "{label}"
            );
            assert_eq!((text.as_str(), routes.served()), ("deep", [0, 0, 1]), "{label}");
        }
    }

    #[tokio::test]
    async fn the_no_answer_route_is_configurable_and_the_default_route_serves_without_a_router() {
        let routes = Routes::new(vec![]);
        let model = routes
            .builder()
            .router(DecisionRouter::new(StubDecisions::new(Reply::Blocked)))
            .no_answer_route("mid")
            .build()
            .unwrap();
        let (_, marker) = ask(&model, user("hello")).await.unwrap();
        assert_eq!(marker["route"], "mid");

        let routes = Routes::new(vec![]);
        let model = routes.builder().default_route("deep").build().unwrap();
        let (_, marker) = ask(&model, user("hello")).await.unwrap();
        assert_eq!(marker, json!({ "route": "deep", "model": "deep-model", "reason": "default" }));
    }

    #[tokio::test]
    async fn a_policy_stop_after_a_partial_chunk_reaches_the_caller_and_no_other_route() {
        let mut chunk = LlmResponse::new(Content::new("model").with_text("Hel"));
        chunk.partial = true;
        chunk.turn_complete = false;
        let routes = Routes::new(vec![ScriptedResponse::stream([chunk]).then_error(policy_stop())]);
        let model = routes
            .builder()
            .router(DecisionRouter::new(StubDecisions::new(answered(vec![0.8, 0.1, 0.1], 0.8))))
            .escalate_on(FallbackTrigger::AuthFailure)
            .build()
            .unwrap();

        let mut responses = model.generate_content(user("hello"), true).await.unwrap();
        let first = responses.next().await.unwrap().unwrap();
        let error = responses.next().await.unwrap().unwrap_err();

        assert!(first.partial);
        assert!(error.is_policy_stop(), "{error}");
        assert!(responses.next().await.is_none());
        assert_eq!(routes.served(), [1, 0, 0]);
    }

    #[tokio::test]
    async fn the_same_text_is_decided_once() {
        let routes =
            Routes::new(vec![ScriptedResponse::text("fast"), ScriptedResponse::text("fast")]);
        let decisions = StubDecisions::new(answered(vec![0.9, 0.05, 0.05], 0.9));
        let model =
            routes.builder().router(DecisionRouter::new(decisions.clone())).build().unwrap();

        ask(&model, user("hello")).await.unwrap();
        let (_, marker) = ask(&model, user("hello")).await.unwrap();

        assert_eq!(marker["reason"], "decided");
        assert_eq!(decisions.asked().len(), 1);
        assert_eq!(routes.served(), [2, 0, 0]);

        // No answer is not remembered, and a router without memory asks every time.
        let decisions = StubDecisions::new(Reply::Blocked);
        let model = Routes::new(vec![])
            .builder()
            .router(DecisionRouter::new(decisions.clone()))
            .build()
            .unwrap();
        ask(&model, user("hello")).await.unwrap();
        ask(&model, user("hello")).await.unwrap();
        assert_eq!(decisions.asked().len(), 2);
        let decisions = StubDecisions::new(answered(vec![0.05, 0.05, 0.9], 0.9));
        let model = Routes::new(vec![])
            .builder()
            .router(DecisionRouter::new(decisions.clone()).with_cache_capacity(0))
            .build()
            .unwrap();
        ask(&model, user("hello")).await.unwrap();
        ask(&model, user("hello")).await.unwrap();
        assert_eq!(decisions.asked().len(), 2);
    }

    #[test]
    fn the_decision_model_counts_toward_data_locality() {
        let local = |name: &str| {
            Arc::new(
                ScriptedLlm::new(name, Vec::<ScriptedResponse>::new())
                    .with_data_locality(DataLocality::InProcess),
            )
        };
        let routes = || {
            RoutedLlm::builder()
                .route(Route::new("small", local("small")))
                .route(Route::new("large", local("large")))
        };
        let decisions = || DecisionRouter::new(StubDecisions::new(Reply::Blocked));

        assert_eq!(routes().build().unwrap().data_locality(), DataLocality::InProcess);
        let routed = routes().router(decisions()).build().unwrap();
        assert_eq!(
            (routed.data_locality(), routed.data_destinations()),
            (DataLocality::Remote, vec![])
        );
        let declared = routes()
            .router(decisions().with_data_locality(DataLocality::Loopback))
            .build()
            .unwrap();
        assert_eq!(declared.data_locality(), DataLocality::Loopback);
    }

    #[tokio::test]
    async fn request_options_model_overrides_the_router() {
        let routes = Routes::new(vec![]);
        let decisions = StubDecisions::new(answered(vec![0.9, 0.05, 0.05], 0.9));
        let model =
            routes.builder().router(DecisionRouter::new(decisions.clone())).build().unwrap();

        for named in ["deep", "deep-model"] {
            let mut request = user("hello");
            RequestOptions::new()
                .with_model(named)
                .with_effort(adk_core::EffortLevel::High)
                .apply_to_request(&mut request);
            let (text, marker) = ask(&model, request).await.unwrap();
            assert_eq!((text.as_str(), marker["reason"].as_str()), ("deep", Some("override")));
        }
        assert!(decisions.asked().is_empty());
        let sent = RequestOptions::from_request(&routes.deep.last_request().unwrap()).unwrap();
        assert_eq!(sent, RequestOptions::new().with_effort(adk_core::EffortLevel::High));

        let mut request = user("hello");
        RequestOptions::new().with_model("gpt-6.3-astra").apply_to_request(&mut request);
        let error = ask(&model, request).await.unwrap_err();
        assert_eq!(error.code, UNKNOWN_ROUTE_CODE);
    }

    #[tokio::test]
    async fn a_route_name_wins_and_a_shared_model_name_is_ambiguous() {
        let sol = Arc::new(ScriptedLlm::new(
            "sol",
            [ScriptedResponse::text("low"), ScriptedResponse::text("high")],
        ));
        let other = Arc::new(ScriptedLlm::new("other", [ScriptedResponse::text("named sol")]));
        let model = RoutedLlm::builder()
            .route(Route::new("sol-low", sol.clone()))
            .route(Route::new("sol-high", sol.clone()))
            .route(Route::new("sol", other))
            .build()
            .unwrap();
        let named = |name: &str| {
            let mut request = user("hello");
            RequestOptions::new().with_model(name).apply_to_request(&mut request);
            request
        };

        let (text, marker) = ask(&model, named("sol")).await.unwrap();
        assert_eq!((text.as_str(), marker["route"].as_str()), ("named sol", Some("sol")));

        let model = RoutedLlm::builder()
            .route(Route::new("sol-low", sol.clone()))
            .route(Route::new("sol-high", sol))
            .build()
            .unwrap();
        let error = ask(&model, named("sol")).await.unwrap_err();
        assert_eq!(error.code, AMBIGUOUS_ROUTE_CODE);
    }

    #[tokio::test]
    async fn an_overridden_route_does_not_escalate() {
        let routes = Routes::new(vec![ScriptedResponse::error(unavailable())]);
        let model = routes.builder().build().unwrap();
        let mut request = user("hello");
        RequestOptions::new().with_model("fast").apply_to_request(&mut request);

        let error = ask(&model, request).await.unwrap_err();

        assert_eq!(error.code, "model.test.unavailable");
        assert_eq!(routes.served(), [1, 0, 0]);
    }

    #[tokio::test]
    async fn the_decision_runs_in_the_scope_and_every_attempt_is_metered() {
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new()));
        let scope = ModelCallScope::new().with_budget(tracker.clone());
        let routes = Routes::new(vec![ScriptedResponse::error(unavailable())]);
        let decisions = StubDecisions::new(answered(vec![0.8, 0.1, 0.1], 0.8));
        let model =
            routes.builder().router(DecisionRouter::new(decisions.clone())).build().unwrap();

        let mut responses = scope.generate(&model, user("hello"), false).await.unwrap();
        while responses.next().await.is_some() {}

        assert_eq!(*decisions.scoped.lock().unwrap(), vec![true]);
        assert_eq!(routes.served(), [1, 1, 0]);
        assert_eq!(tracker.usage().model_calls, 2);
    }

    #[test]
    fn invalid_routes_are_refused() {
        let routes = Routes::new(vec![]);
        let two_choices = DecisionProfile::new(Readout::Native).with_max_choices(2);
        let cases = [
            RoutedLlm::builder(),
            routes.builder().route(Route::new("fast", routes.deep.clone())),
            routes.builder().route(Route::new(" ", routes.deep.clone())),
            routes.builder().default_route("missing"),
            routes.builder().no_answer_route("missing"),
            // Three routes and a decision model that answers at most two choices.
            routes.builder().router(DecisionRouter::new(StubDecisions::with_profile(
                Reply::Blocked,
                two_choices,
            ))),
        ];
        for builder in cases {
            assert_eq!(builder.build().unwrap_err().code, INVALID_ROUTES_CODE);
        }
    }
}
