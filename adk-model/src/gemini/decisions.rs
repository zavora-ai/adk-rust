//! Gemini Decisions: [`GeminiDecisionModel`], a [`DecisionModel`] over Google's Decisions API on
//! AI Studio and Google Cloud.
//!
//! Gemini Decisions answers up to 1,000 keyed questions about one shared input — text, images,
//! audio, video or documents — with calibrated probabilities, in one call that bills input tokens
//! only. [`GeminiDecisionModel`] maps the neutral [`DecisionRequest`] onto the `adk-gemini`
//! client ([`adk_gemini::decisions`]) and its answers back:
//!
//! | `adk-core` | Gemini Decisions |
//! |------------|------------------|
//! | `state` | the shared `input`: text alone as a string, else content blocks — inline data by MIME type as `image`, `audio`, `video` or `document`, a `FileData` part by its URI; adjacent text parts are joined with a blank line |
//! | `instructions` | the API takes no request-level instructions, so their text opens every question's `instructions`, followed by a blank line and the question |
//! | question `name` | the question's key; when any name is not 1 to 64 characters of `[A-Za-z0-9_-]`, every question is keyed by position (`q0`, `q1`, …) instead — the model never sees a key |
//! | [`QuestionKind::Binary`] | `noul`, with the true and false descriptions as `criteria` |
//! | [`QuestionKind::Choice`] | `choice`, each text option an id with its description (empty when it has none) |
//! | [`QuestionKind::Score`] | `score`, each level's description, else its label, low to high |
//! | [`QuestionKind::Extension`] for `gemini` or `gemini-decisions` | its body as an [`adk_gemini::decisions::DecisionQuestion`], sent as given: the request instructions do not open it |
//! | `options.priority` | Priority PayGo on Google Cloud; not sent to AI Studio, which has no priority tier |
//! | `options.extensions["gemini"]`, `["gemini-decisions"]` | Google Cloud call options: `user_project` (a string) and `api_version` (`"v1"` or `"v1beta1"`) |
//! | `noul` answer | [`Answer::Binary`], confidence `max(p, 1 - p)` ([`ConfidenceKind::MaxProbability`]) |
//! | `choice` answer | [`Answer::Choice`] in request option order, confidence the top probability ([`ConfidenceKind::MaxProbability`]) |
//! | `score` answer | [`Answer::Score`] in request level order; Decision 1's top probability ([`ConfidenceKind::MaxProbability`]), any later model's spread-aware confidence ([`ConfidenceKind::SpreadAware`]), and [`AnswerStatus::Unavailable`] when a later model reports none |
//! | extension answer | [`Answer::Extension`] as given; its `confidence`, else 0, as [`ConfidenceKind::ProviderDefined`] — 0 means the provider reported none |
//! | AI Studio HTTP 400 with a string `error.code`, Google Cloud HTTP 200 with `prompt_feedback` | [`DecisionOutcome::Blocked`] with the block code as its reason, every question [`AnswerStatus::Refused`]; a block that reports no usage costs 0 |
//! | `usage` | the [`Receipt`]'s usage by modality; its cost comes from the `gemini-decisions` rate card |
//!
//! | Rule | Behaviour |
//! |------|-----------|
//! | Limits | 1,000 questions, 255 options, 255 score levels, image, audio, video and document state; checked before sending, with boolean options, non-text instructions, thinking and tool parts refused under `decision.profile` |
//! | Refusal | the API blocks whole requests only, so the profile declares no per-question refusal |
//! | Batch shape | Decision 2 answers shift when sibling questions change, so the profile is batch-shape sensitive: calibrate thresholds on the batch you send |
//! | Receipt | the API reports neither a served model nor a request id; on Google Cloud a priority call records `priority` as the tier served and a `us` or `eu` call is priced with the regional uplift |
//! | Caching and end users | the API has neither, so `options.cache_key` and `options.end_user` are not sent |
//! | Probabilities | a choice or score answer gives every option or level one probability, summing to 1 within 0.01; one with a missing or unknown key, or a sum further off, is [`AnswerStatus::Unavailable`], never renormalised |
//! | Metering | every call runs under the current [`ModelCallScope`] ([`adk_core::meter_usage`]): the spend hold covers the request's input-token bound, and the call's cost and receipt are committed; a successful HTTP answer whose body cannot be read fails with its receipt attached (`details.metadata["receipts"]`) and commits the hold's bound |
//! | Timeouts | each attempt is bounded from sending to the last byte of the reply, 60 seconds unless [`with_request_timeout`](GeminiDecisionModel::with_request_timeout) sets another |
//! | Google Cloud | [`from_google_cloud_client`](GeminiDecisionModel::from_google_cloud_client) takes the location from the client and refuses an AI Studio client or another location |
//! | Other providers' questions | an extension question for another provider, or a kind this backend does not know, is not sent and is answered [`AnswerStatus::Unavailable`] |
//!
//! # Example
//!
//! ```rust,no_run
//! use adk_core::{Answer, AnswerStatus, DecisionModel, DecisionRequest, NamedQuestion, Part, QuestionKind};
//! use adk_model::GeminiDecisionModel;
//!
//! # async fn demo() -> adk_core::Result<()> {
//! let model = GeminiDecisionModel::new(std::env::var("GEMINI_API_KEY").unwrap_or_default())?;
//! let request = DecisionRequest::new("gemini-decision-2")
//!     .with_state(Part::text_part("Caller: can you move my three o'clock to Friday?"))
//!     .with_question(NamedQuestion::new(
//!         "is_command",
//!         "Is the caller asking the assistant to do something now?",
//!         QuestionKind::binary(),
//!     ))
//!     .with_question(NamedQuestion::new(
//!         "risk",
//!         "How risky is the requested action?",
//!         QuestionKind::score(["none", "low", "high"]),
//!     ));
//! let response = model.decide(request).await?;
//! let risk = response.answer("risk").and_then(AnswerStatus::answer).and_then(Answer::most_likely);
//! println!("risk level {risk:?}, cost {:?} micro-USD", response.receipt.cost_micro_usd);
//! # Ok(())
//! # }
//! ```

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    AdkError, Answer, AnswerStatus, ChoiceKey, Confidence, ConfidenceKind, DECISION_PROFILE_CODE,
    DecisionModel, DecisionOutcome, DecisionProfile, DecisionRequest, DecisionResponse,
    EmbeddedResource, ErrorCategory, ErrorComponent, MeteredUsage, ModalityUsage, ModelCallScope,
    NamedAnswer, NamedQuestion, Part, QuestionKind, Readout, Receipt, Result, ScoreLevel,
    UsageCall, UsageUnit, UsageVector,
};
use adk_gemini::Gemini;
use adk_gemini::decisions::{
    CreateDecisionRequest, DecisionAnswer, DecisionApiVersion, DecisionOptions as WireOptions,
    DecisionQuestion, DecisionResponse as WireResponse, NoulCriteria,
};
use adk_gemini::interactions::{
    AudioContent, Content, DocumentContent, ImageContent, ResponseModality, Usage, VideoContent,
};
use async_trait::async_trait;
use serde_json::Value;

use crate::catalog::GEMINI_DECISION_DEFAULT;
use crate::decision_answers::{ReportedProbabilities, with_receipt};
use crate::http_timeouts::DECISION_REQUEST_TIMEOUT;
use crate::pricing::{
    MEDIA_PART_MIN_TOKENS, PriceContext, PriceTier, PricingCatalog, REQUEST_OVERHEAD_TOKENS,
};
use crate::retry::{RetryConfig, execute_with_retry, is_retryable_model_error};

/// The provider key of Gemini Decisions: the backend's name, and its key in the model catalog,
/// the pricing catalog and receipts.
pub const GEMINI_DECISIONS_PROVIDER: &str = "gemini-decisions";

/// The spend-key vendor, shared with every other Gemini call so one vendor cap covers them all.
const SPEND_VENDOR: &str = "gemini";
const MAX_QUESTIONS: u32 = 1_000;
const MAX_OPTIONS: u32 = 255;
const MAX_QUESTION_KEY_LEN: usize = 64;
/// The `extensions` keys and `Extension` providers this backend reads, in merge order.
const EXTENSION_KEYS: [&str; 2] = ["gemini", GEMINI_DECISIONS_PROVIDER];
const INVALID_EXTENSION_CODE: &str = "model.gemini_decisions.invalid_extension";
/// Google Cloud locations whose calls carry the regional-processing uplift.
const REGIONAL_LOCATIONS: [&str; 2] = ["us", "eu"];

/// A [`DecisionModel`] over Gemini Decisions, on AI Studio (`v1beta/decisions`) or Google Cloud.
///
/// Answers carry [`Readout::Native`]; a blocked request is [`DecisionOutcome::Blocked`] with
/// every question refused; the [`Receipt`] carries usage by modality and the cost from the
/// `gemini-decisions` rate card. The [module documentation](crate::gemini::decisions) lists the
/// mapping.
///
/// # Example
///
/// ```rust
/// use adk_core::{DecisionModel, Readout};
/// use adk_model::GeminiDecisionModel;
/// use adk_model::retry::RetryConfig;
///
/// let model = GeminiDecisionModel::new("api-key")?.with_retry_config(RetryConfig::disabled());
/// assert_eq!(model.model(), "gemini-decision-2");
/// assert_eq!(model.name(), "gemini-decisions");
/// let profile = model.profile();
/// assert_eq!((profile.max_questions, profile.max_choices, profile.max_score_levels), (1_000, 255, 255));
/// assert_eq!(profile.readout, Readout::Native);
/// assert!(profile.batch_shape_sensitive && !profile.per_question_refusal);
/// # Ok::<(), adk_core::AdkError>(())
/// ```
#[derive(Clone)]
pub struct GeminiDecisionModel {
    client: Arc<Gemini>,
    model: String,
    /// The Google Cloud location, `None` on AI Studio.
    cloud_location: Option<String>,
    user_project: Option<String>,
    retry_config: RetryConfig,
    request_timeout: Duration,
}

impl fmt::Debug for GeminiDecisionModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiDecisionModel")
            .field("model", &self.model)
            .field("cloud_location", &self.cloud_location)
            .field("user_project", &self.user_project)
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

impl GeminiDecisionModel {
    /// A client for `gemini-decision-2` on AI Studio, authenticated with `api_key`.
    ///
    /// # Errors
    ///
    /// Returns `model.gemini_decisions.client_init` when the client cannot be built.
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        let client = Gemini::new(api_key.into()).map_err(|error| client_init(&error))?;
        Ok(Self::from_client(client))
    }

    /// A client for AI Studio at `base_url`, such as a gateway's `https://host/v1beta/`. The base
    /// URL includes the API version and ends with a slash.
    ///
    /// # Errors
    ///
    /// Returns `model.gemini_decisions.client_init` when `base_url` is not a URL or the client
    /// cannot be built.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_model::GeminiDecisionModel;
    ///
    /// let model = GeminiDecisionModel::new_with_base_url("api-key", "https://gateway.example.com/v1beta/")?;
    /// assert_eq!(model.google_cloud_location(), None);
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    pub fn new_with_base_url(
        api_key: impl Into<String>,
        base_url: impl AsRef<str>,
    ) -> Result<Self> {
        let base_url = base_url.as_ref();
        let url = base_url.parse().map_err(|error| {
            AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::InvalidInput,
                "model.gemini_decisions.client_init",
                format!("`{base_url}` is not a valid Gemini base URL: {error}"),
            )
            .with_provider(GEMINI_DECISIONS_PROVIDER)
        })?;
        let client =
            Gemini::with_base_url(api_key.into(), url).map_err(|error| client_init(&error))?;
        Ok(Self::from_client(client))
    }

    /// Wraps an AI Studio client built with [`adk_gemini::GeminiBuilder`], for its HTTP client,
    /// timeouts or headers. Use [`from_google_cloud_client`](Self::from_google_cloud_client) for
    /// a Google Cloud client, so priority, the billed project and regional pricing apply.
    pub fn from_client(client: Gemini) -> Self {
        Self {
            client: Arc::new(client),
            model: GEMINI_DECISION_DEFAULT.to_string(),
            cloud_location: None,
            user_project: None,
            retry_config: RetryConfig::default(),
            request_timeout: DECISION_REQUEST_TIMEOUT,
        }
    }

    /// Wraps a Google Cloud client (built with `adk-gemini`'s `vertex` feature) whose location
    /// is `location`. Decisions on Google Cloud is a Preview API and an Experimental surface of
    /// this crate.
    ///
    /// The location is checked against the client's own, so priority and regional pricing
    /// follow the host the calls reach.
    ///
    /// # Errors
    ///
    /// Returns `model.gemini_decisions.location` (`InvalidInput`) for an AI Studio client, for a
    /// `location` other than the client's (compared trimmed and ignoring ASCII case), and for a
    /// location other than `global`, `us` or `eu`, the only ones that serve Decisions.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_gemini::Gemini;
    /// use adk_model::GeminiDecisionModel;
    ///
    /// // An AI Studio client has no Google Cloud location.
    /// let error = GeminiDecisionModel::from_google_cloud_client(Gemini::new("api-key")?, "us")
    ///     .unwrap_err();
    /// assert_eq!(error.code, "model.gemini_decisions.location");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_google_cloud_client(client: Gemini, location: &str) -> Result<Self> {
        let location = cloud_location(client.google_cloud_location().as_deref(), location)?;
        let mut model = Self::from_client(client);
        model.cloud_location = Some(location);
        Ok(model)
    }

    /// Sets the model asked when a request names none; `gemini-decision-2` by default.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Bills Google Cloud calls to `project` (`X-Goog-User-Project`), which user credentials
    /// need. A request's `user_project` extension overrides it; AI Studio calls ignore it.
    pub fn with_user_project(mut self, project: impl Into<String>) -> Self {
        self.user_project = Some(project.into());
        self
    }

    /// Sets how transient failures (rate limits, unavailable servers) are retried. A request
    /// the API answered is never sent again.
    pub fn with_retry_config(mut self, retry_config: RetryConfig) -> Self {
        self.retry_config = retry_config;
        self
    }

    /// Bounds each attempt, from sending the request to reading the last byte of the reply;
    /// 60 seconds by default. An attempt that runs out fails with
    /// [`ErrorCategory::Timeout`] (`model.gemini_decisions.timeout`) and is retried under the
    /// retry configuration.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::time::Duration;
    ///
    /// use adk_model::GeminiDecisionModel;
    ///
    /// let model = GeminiDecisionModel::new("api-key")?.with_request_timeout(Duration::from_secs(5));
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// The model asked when a request names none.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The Google Cloud location, or `None` for an AI Studio client.
    pub fn google_cloud_location(&self) -> Option<&str> {
        self.cloud_location.as_deref()
    }

    /// Sends the request, retrying only failures the API did not answer. A successful HTTP
    /// answer whose body cannot be read is the inner error: it may be billed, so it is settled,
    /// not retried.
    async fn send(
        &self,
        request: &CreateDecisionRequest,
        options: &WireOptions,
    ) -> Result<Result<WireResponse>> {
        execute_with_retry(&self.retry_config, is_retryable_model_error, || async {
            let attempt =
                self.client.create_decision_with_options(request.clone(), options.clone());
            match tokio::time::timeout(self.request_timeout, attempt).await {
                Ok(Ok(reply)) => Ok(Ok(reply)),
                Ok(Err(
                    error @ (adk_gemini::ClientError::Deserialize { .. }
                    | adk_gemini::ClientError::DecodeResponse { .. }),
                )) => Ok(Err(client_error(&error))),
                Ok(Err(error)) => Err(client_error(&error)),
                Err(_) => Err(AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::Timeout,
                    "model.gemini_decisions.timeout",
                    format!(
                        "the Gemini Decisions call did not finish within {:?}; raise the bound \
                         with `with_request_timeout`",
                        self.request_timeout
                    ),
                )
                .with_provider(GEMINI_DECISIONS_PROVIDER)),
            }
        })
        .await
    }

    /// The price context of a call: priority when it was asked on Google Cloud, and the
    /// regional uplift on the `us` and `eu` hosts.
    fn price_context(&self, options: &WireOptions) -> PriceContext {
        let mut context = PriceContext::new();
        if options.priority {
            context = context.with_tier(PriceTier::Priority);
        }
        if self
            .cloud_location
            .as_deref()
            .is_some_and(|location| REGIONAL_LOCATIONS.contains(&location))
        {
            context = context.with_regional_processing();
        }
        context
    }
}

#[async_trait]
impl DecisionModel for GeminiDecisionModel {
    fn name(&self) -> &str {
        GEMINI_DECISIONS_PROVIDER
    }

    fn profile(&self) -> DecisionProfile {
        DecisionProfile::new(Readout::Native)
            .with_max_questions(MAX_QUESTIONS)
            .with_max_choices(MAX_OPTIONS)
            .with_max_score_levels(MAX_OPTIONS)
            .with_image_state(true)
            .with_batch_shape_sensitive(true)
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        self.profile().check(&request)?;
        let model = if request.model.trim().is_empty() {
            self.model.clone()
        } else {
            request.model.clone()
        };
        let plan = WirePlan::build(
            &model,
            &request,
            self.cloud_location.is_some(),
            self.user_project.as_deref(),
        )?;
        let mut receipt =
            Receipt::new(&model, request.input_digest()).with_provider(GEMINI_DECISIONS_PROVIDER);
        if let Some(agent) =
            ModelCallScope::current().and_then(|scope| scope.acting_agent().cloned())
        {
            receipt = receipt.with_acting_agent(agent);
        }
        let Some(wire) = &plan.request else {
            // Nothing is for this provider, so nothing is sent or billed.
            let answers = plan.answers(&request, &BTreeMap::new(), &model);
            let receipt = receipt.with_cost_micro_usd(0);
            return Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt));
        };
        if plan.options.priority {
            receipt = receipt.with_tier_served("priority");
        }
        let context = self.price_context(&plan.options);
        let call = usage_call(&model, plan.prompt_bound, &context);
        let response = adk_core::meter_usage(call, async {
            match self.send(wire, &plan.options).await? {
                Ok(reply) => {
                    let (response, metered) =
                        settle(&request, &plan, &model, reply, receipt, &context);
                    Ok((Ok(response), metered))
                }
                Err(error) => {
                    // The cost is unknown, so the spend hold commits its bound.
                    let metered =
                        MeteredUsage::new(UsageVector::new()).with_receipt(receipt.clone());
                    Ok((Err(with_receipt(error, &receipt)), metered))
                }
            }
        })
        .await??;
        tracing::debug!(
            gen_ai.request.model = %model,
            decision.questions = request.questions.len(),
            decision.sent = plan.keys.iter().flatten().count(),
            decision.blocked = matches!(response.outcome, DecisionOutcome::Blocked { .. }),
            "decision request completed"
        );
        Ok(response)
    }
}

/// The request sent for one decision request, and what it left out.
struct WirePlan {
    /// `None` when no question is for this provider.
    request: Option<CreateDecisionRequest>,
    options: WireOptions,
    /// For each question of the request, in order, its key when it was sent.
    keys: Vec<Option<String>>,
    /// For each question of the request, in order, why it was not sent.
    skipped: Vec<Option<String>>,
    /// Upper bound on the request's input tokens; `None` when media is sent by URI, whose size
    /// is unknown.
    prompt_bound: Option<u64>,
}

impl WirePlan {
    fn build(
        model: &str,
        request: &DecisionRequest,
        on_cloud: bool,
        user_project: Option<&str>,
    ) -> Result<Self> {
        let preamble = instructions_text(&request.instructions)?;
        let positional = !request.questions.iter().all(|question| is_question_key(&question.name));
        let mut builder = CreateDecisionRequest::builder().model(model);
        let mut keys = Vec::with_capacity(request.questions.len());
        let mut skipped = Vec::with_capacity(request.questions.len());
        for (index, question) in request.questions.iter().enumerate() {
            match wire_question(question, preamble.as_deref())? {
                WireQuestion::Sent(wire) => {
                    let key = if positional { format!("q{index}") } else { question.name.clone() };
                    builder = builder.question(key.clone(), wire);
                    keys.push(Some(key));
                    skipped.push(None);
                }
                WireQuestion::Skipped(reason) => {
                    keys.push(None);
                    skipped.push(Some(reason));
                }
            }
        }
        let options = wire_options(request, on_cloud, user_project)?;
        if keys.iter().all(Option::is_none) {
            return Ok(Self { request: None, options, keys, skipped, prompt_bound: Some(0) });
        }
        let mut media = Media::default();
        for content in state_blocks(&request.state, &mut media)? {
            builder = builder.state(content);
        }
        let wire = builder.build().map_err(|error| client_error(&error))?;
        // One token per byte bounds text and JSON; each inline media block counts at least the
        // floor every adk-model bound uses, on top of its base64 bytes.
        let prompt_bound = (!media.linked).then(|| {
            let bytes = serde_json::to_vec(&wire).map_or(u64::MAX / 4, |bytes| bytes.len() as u64);
            REQUEST_OVERHEAD_TOKENS
                .saturating_add(bytes)
                .saturating_add(media.inline.saturating_mul(MEDIA_PART_MIN_TOKENS))
        });
        Ok(Self { request: Some(wire), options, keys, skipped, prompt_bound })
    }

    /// One answer per question of `request`, in order: the provider's answer by key for a
    /// question sent, `Unavailable` for one left out or left unanswered.
    fn answers(
        &self,
        request: &DecisionRequest,
        by_key: &BTreeMap<String, DecisionAnswer>,
        model: &str,
    ) -> Vec<NamedAnswer> {
        request
            .questions
            .iter()
            .zip(self.keys.iter().zip(&self.skipped))
            .map(|(question, (key, skipped))| {
                let status = match (key, skipped) {
                    (Some(key), _) => match by_key.get(key) {
                        Some(answer) => read_answer(question, answer, model),
                        None => AnswerStatus::unavailable(
                            "Gemini Decisions returned no answer for this question",
                        ),
                    },
                    (None, Some(reason)) => AnswerStatus::unavailable(reason.clone()),
                    (None, None) => AnswerStatus::unavailable("the question was not sent"),
                };
                NamedAnswer::new(question.name.clone(), status)
            })
            .collect()
    }
}

/// What the request's media leaves the input-token bound to count.
#[derive(Default)]
struct Media {
    inline: u64,
    /// Media sent by URI, whose size is unknown before the call.
    linked: bool,
}

enum WireQuestion {
    Sent(DecisionQuestion),
    Skipped(String),
}

/// Whether `name` can be sent as a question key: 1 to 64 characters of `[A-Za-z0-9_-]`.
fn is_question_key(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_QUESTION_KEY_LEN
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// The request's instructions as one text, or `None` when it has none.
fn instructions_text(instructions: &[Part]) -> Result<Option<String>> {
    let texts = instructions
        .iter()
        .map(|part| match part {
            Part::Text { text } => Ok(text.as_str()),
            Part::EmbeddedResource { resource: EmbeddedResource::Text(resource) } => {
                Ok(resource.text.as_str())
            }
            Part::InlineData { .. }
            | Part::FileData { .. }
            | Part::EmbeddedResource { resource: EmbeddedResource::Blob(_) }
            | Part::Thinking { .. }
            | Part::FunctionCall { .. }
            | Part::FunctionResponse { .. }
            | Part::ServerToolCall { .. }
            | Part::ServerToolResponse { .. } => Err(unsupported_input(format!(
                "the decision request's instructions carry {} and Gemini Decisions takes text \
                 instructions only; put media in the state",
                part_kind(part)
            ))),
        })
        .collect::<Result<Vec<_>>>()?;
    let text = texts.join("\n\n");
    Ok((!text.trim().is_empty()).then_some(text))
}

fn wire_question(question: &NamedQuestion, preamble: Option<&str>) -> Result<WireQuestion> {
    let name = &question.name;
    let instructions = match preamble {
        Some(preamble) => format!("{preamble}\n\n{}", question.text),
        None => question.text.clone(),
    };
    let wire = match &question.kind {
        QuestionKind::Binary { true_description, false_description, .. } => {
            let when_true = described(true_description.as_deref());
            let when_false = described(false_description.as_deref());
            if when_true.is_none() && when_false.is_none() {
                DecisionQuestion::noul(instructions)
            } else {
                let mut criteria = NoulCriteria::new();
                if let Some(description) = when_true {
                    criteria = criteria.with_true_description(description);
                }
                if let Some(description) = when_false {
                    criteria = criteria.with_false_description(description);
                }
                DecisionQuestion::noul_with_criteria(instructions, criteria)
            }
        }
        QuestionKind::Choice { options, descriptions, .. } => {
            let criteria = options
                .iter()
                .enumerate()
                .map(|(index, option)| match option {
                    ChoiceKey::Text(id) => Ok((
                        id.clone(),
                        descriptions.get(index).cloned().flatten().unwrap_or_default(),
                    )),
                    _ => Err(unsupported_input(format!(
                        "question `{name}` offers the option `{option}`, and Gemini Decisions \
                         takes text option ids only; use text options or a binary question"
                    ))),
                })
                .collect::<Result<Vec<_>>>()?;
            DecisionQuestion::choice(instructions, criteria)
        }
        QuestionKind::Score { levels, .. } => DecisionQuestion::score(
            instructions,
            levels.iter().map(|level| {
                described(level.description.as_deref()).unwrap_or(&level.label).to_string()
            }),
        ),
        QuestionKind::Extension { provider, body, .. } => {
            if !EXTENSION_KEYS.contains(&provider.as_str()) {
                return Ok(WireQuestion::Skipped(format!(
                    "question `{name}` is an extension question for `{provider}`, which Gemini \
                     Decisions does not answer"
                )));
            }
            serde_json::from_value(body.clone()).map_err(|error| {
                invalid_extension(format!(
                    "the extension question `{name}` is not a Gemini Decisions question \
                     (`noul`, `choice` or `score` with `instructions` and `criteria`): {error}"
                ))
            })?
        }
        _ => {
            return Ok(WireQuestion::Skipped(format!(
                "question `{name}` is of a kind Gemini Decisions does not answer"
            )));
        }
    };
    Ok(WireQuestion::Sent(wire))
}

/// `description` unless it is absent or blank.
fn described(description: Option<&str>) -> Option<&str> {
    description.filter(|description| !description.trim().is_empty())
}

/// The call options: priority and the billed project on Google Cloud, and the request's
/// `gemini` and `gemini-decisions` extensions, the second last.
fn wire_options(
    request: &DecisionRequest,
    on_cloud: bool,
    user_project: Option<&str>,
) -> Result<WireOptions> {
    let mut options = WireOptions::new();
    if request.options.priority {
        if on_cloud {
            options = options.with_priority(true);
        } else {
            tracing::debug!("ai studio has no priority tier for decisions; priority is not sent");
        }
    }
    if request.options.cache_key.is_some() {
        tracing::debug!("gemini decisions does not cache prompts; the cache key is not sent");
    }
    if request.options.end_user.is_some() {
        tracing::debug!("gemini decisions takes no end-user identifier; it is not sent");
    }
    if on_cloud && let Some(project) = user_project {
        options = options.with_user_project(project);
    }
    for key in EXTENSION_KEYS {
        let Some(fields) = request.options.extensions.get(key) else {
            continue;
        };
        let Some(fields) = fields.as_object() else {
            return Err(invalid_extension(format!(
                "`options.extensions[\"{key}\"]` is not an object; give the call options as a \
                 JSON object"
            )));
        };
        for (field, value) in fields {
            if !on_cloud {
                return Err(invalid_extension(format!(
                    "`options.extensions[\"{key}\"]` sets `{field}`, a Google Cloud option, and \
                     this model calls AI Studio; build it with \
                     `GeminiDecisionModel::from_google_cloud_client`"
                )));
            }
            options = match (field.as_str(), value.as_str()) {
                ("user_project", Some(project)) => options.with_user_project(project),
                ("api_version", Some("v1")) => options.with_api_version(DecisionApiVersion::V1),
                ("api_version", Some("v1beta1")) => {
                    options.with_api_version(DecisionApiVersion::V1Beta1)
                }
                _ => {
                    return Err(invalid_extension(format!(
                        "`options.extensions[\"{key}\"]` sets `{field}` to {value}; Gemini \
                         Decisions takes `user_project` (a string) and `api_version` (`\"v1\"` \
                         or `\"v1beta1\"`)"
                    )));
                }
            };
        }
    }
    Ok(options)
}

/// The state as content blocks, adjacent text parts joined with a blank line, since the API
/// joins adjacent text blocks with no separator.
fn state_blocks(state: &[Part], media: &mut Media) -> Result<Vec<Content>> {
    let mut blocks: Vec<Content> = Vec::with_capacity(state.len());
    for part in state {
        let block = match part {
            Part::Text { text } => Content::text(text.clone()),
            Part::EmbeddedResource { resource: EmbeddedResource::Text(resource) } => {
                Content::text(resource.text.clone())
            }
            Part::InlineData { mime_type, data, .. } => {
                media.inline += 1;
                inline_content(mime_type, crate::attachment::encode_base64(data))
            }
            Part::FileData { mime_type, file_uri, .. } => {
                media.linked = true;
                uri_content(mime_type, file_uri)
            }
            Part::EmbeddedResource { resource: EmbeddedResource::Blob(_) }
            | Part::Thinking { .. }
            | Part::FunctionCall { .. }
            | Part::FunctionResponse { .. }
            | Part::ServerToolCall { .. }
            | Part::ServerToolResponse { .. } => {
                return Err(unsupported_input(format!(
                    "the decision request's state carries {} and Gemini Decisions takes text, \
                     images, audio, video and documents; describe it in text",
                    part_kind(part)
                )));
            }
        };
        match (blocks.last_mut(), &block) {
            (Some(Content::Text(previous)), Content::Text(next)) => {
                previous.text = format!("{}\n\n{}", previous.text, next.text);
            }
            _ => blocks.push(block),
        }
    }
    Ok(blocks)
}

/// An inline (base64) block, its kind chosen by the MIME type; anything other than image,
/// audio and video is a document (PDF, Office, CSV).
fn inline_content(mime_type: &str, data: String) -> Content {
    let mime = Some(mime_type.to_string());
    match media_kind(mime_type) {
        MediaKind::Image => Content::Image(ImageContent {
            data: Some(data),
            mime_type: mime,
            uri: None,
            resolution: None,
        }),
        MediaKind::Audio => Content::Audio(AudioContent {
            data: Some(data),
            mime_type: mime,
            uri: None,
            sample_rate: None,
            channels: None,
        }),
        MediaKind::Video => Content::Video(VideoContent {
            data: Some(data),
            mime_type: mime,
            uri: None,
            resolution: None,
        }),
        MediaKind::Document => {
            Content::Document(DocumentContent { data: Some(data), mime_type: mime, uri: None })
        }
    }
}

/// A block referencing `uri`, its kind chosen by the MIME type, which Google Cloud requires on
/// every media block.
fn uri_content(mime_type: &str, uri: &str) -> Content {
    let mime = Some(mime_type.to_string());
    let uri = Some(uri.to_string());
    match media_kind(mime_type) {
        MediaKind::Image => {
            Content::Image(ImageContent { data: None, mime_type: mime, uri, resolution: None })
        }
        MediaKind::Audio => Content::Audio(AudioContent {
            data: None,
            mime_type: mime,
            uri,
            sample_rate: None,
            channels: None,
        }),
        MediaKind::Video => {
            Content::Video(VideoContent { data: None, mime_type: mime, uri, resolution: None })
        }
        MediaKind::Document => {
            Content::Document(DocumentContent { data: None, mime_type: mime, uri })
        }
    }
}

enum MediaKind {
    Image,
    Audio,
    Video,
    Document,
}

fn media_kind(mime_type: &str) -> MediaKind {
    let starts = |prefix: &str| {
        mime_type.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if starts("image/") {
        MediaKind::Image
    } else if starts("audio/") {
        MediaKind::Audio
    } else if starts("video/") {
        MediaKind::Video
    } else {
        MediaKind::Document
    }
}

fn part_kind(part: &Part) -> &'static str {
    match part {
        Part::Thinking { .. } => "a thinking trace",
        Part::Text { .. } => "text",
        Part::InlineData { .. } => "inline data",
        Part::FileData { .. } => "a file reference",
        Part::FunctionCall { .. } => "a function call",
        Part::FunctionResponse { .. } => "a function response",
        Part::ServerToolCall { .. } => "a server tool call",
        Part::ServerToolResponse { .. } => "a server tool response",
        Part::EmbeddedResource { .. } => "an embedded binary resource",
    }
}

/// Builds the response and the metered usage from the API's answer to a call.
fn settle(
    request: &DecisionRequest,
    plan: &WirePlan,
    model: &str,
    reply: WireResponse,
    mut receipt: Receipt,
    context: &PriceContext,
) -> (DecisionResponse, MeteredUsage) {
    let usage = reply.usage.as_ref().map(modality_usage);
    let block = reply.block();
    let cost = match &usage {
        Some(usage) => PricingCatalog::standard()
            .rate_card(Some(GEMINI_DECISIONS_PROVIDER), model)
            .and_then(|card| card.cost_usd(usage, &context.priced_at(receipt.at)))
            .and_then(adk_core::usd_to_micro_usd),
        // A block reports no usage: AI Studio's is an HTTP 400 error. It is committed at 0
        // rather than at the hold's bound, which repeated blocks would add up to.
        None if block.is_some() => Some(0),
        // Without usage the cost is unknown, and the spend hold commits its bound.
        None => None,
    };
    if let Some(usage) = usage {
        receipt = receipt.with_usage(usage);
    }
    if let Some(cost) = cost {
        receipt = receipt.with_cost_micro_usd(cost);
    }
    let units = reply.usage.as_ref().map_or_else(UsageVector::new, |usage| {
        UsageVector::new()
            .with(UsageUnit::InputTokens, u64::try_from(usage.total_input_tokens).unwrap_or(0))
            .with(UsageUnit::OutputTokens, u64::try_from(usage.total_output_tokens).unwrap_or(0))
    });
    let mut metered = MeteredUsage::new(units).with_receipt(receipt.clone());
    if let Some(cost) = cost {
        metered = metered.with_cost_micro_usd(cost);
    }
    let response = match block {
        Some(block) => {
            tracing::debug!(
                decision.block_reason = block.reason.as_str(),
                decision.block_message = block.message.as_deref().unwrap_or_default(),
                "gemini decisions blocked the request"
            );
            DecisionResponse::blocked(request, block.reason.as_str(), receipt)
        }
        None => DecisionResponse::new(
            DecisionOutcome::Answered,
            plan.answers(request, &reply.answers, model),
            receipt,
        ),
    };
    (response, metered)
}

/// The response's usage by modality; input the API does not attribute to image, audio or video
/// counts as text.
fn modality_usage(usage: &Usage) -> ModalityUsage {
    let count = |tokens: i64| u64::try_from(tokens).unwrap_or(0);
    let total = count(usage.total_input_tokens);
    let (mut image, mut audio, mut video) = (0_u64, 0_u64, 0_u64);
    for entry in &usage.input_tokens_by_modality {
        let slot = match entry.modality {
            ResponseModality::Image => &mut image,
            ResponseModality::Audio => &mut audio,
            ResponseModality::Video => &mut video,
            ResponseModality::Text | ResponseModality::Document => continue,
        };
        *slot = slot.saturating_add(count(entry.tokens));
    }
    let mut split = ModalityUsage::default();
    split.input_image = image.min(total);
    split.input_audio = audio.min(total - split.input_image);
    split.input_video = video.min(total - split.input_image - split.input_audio);
    split.input_text = total - split.input_image - split.input_audio - split.input_video;
    split.output_text = count(usage.total_output_tokens);
    split.cache_read = count(usage.total_cached_tokens);
    split
}

/// Reads one answer for `question`; an answer that does not fit the question is
/// `Unavailable`, with the reason.
fn read_answer(question: &NamedQuestion, answer: &DecisionAnswer, model: &str) -> AnswerStatus {
    let read = match (&question.kind, answer) {
        (QuestionKind::Extension { .. }, answer) => Ok(read_extension(answer)),
        (QuestionKind::Binary { .. }, DecisionAnswer::Noul { noul, confidence, .. }) => {
            read_noul(*noul, *confidence)
        }
        (
            QuestionKind::Choice { options, .. },
            DecisionAnswer::Choice { probabilities, confidence, .. },
        ) => read_choice(options, probabilities, *confidence),
        (
            QuestionKind::Score { levels, .. },
            DecisionAnswer::Score { probabilities, confidence, .. },
        ) => read_score(levels, probabilities, *confidence, model),
        (_, answer) => Err(format!(
            "Gemini Decisions answered with a `{}` answer, which does not fit the question",
            answer_type(answer)
        )),
    };
    match read {
        Ok((answer, confidence)) => AnswerStatus::answered(answer, confidence, Readout::Native),
        Err(reason) => AnswerStatus::unavailable(reason),
    }
}

type Read = std::result::Result<(Answer, Confidence), String>;

fn answer_type(answer: &DecisionAnswer) -> String {
    match answer {
        DecisionAnswer::Noul { .. } => "noul".to_string(),
        DecisionAnswer::Choice { .. } => "choice".to_string(),
        DecisionAnswer::Score { .. } => "score".to_string(),
        DecisionAnswer::Other(value) => {
            value.get("type").and_then(Value::as_str).unwrap_or("unknown").to_string()
        }
        _ => "unknown".to_string(),
    }
}

fn read_noul(p_true: f64, reported: Option<f64>) -> Read {
    let answer = Answer::binary(p_true).map_err(|error| error.message)?;
    let value = reported.unwrap_or_else(|| answer.max_probability().unwrap_or_default());
    Ok((answer, Confidence::new(value, ConfidenceKind::MaxProbability)))
}

fn read_choice(
    options: &[ChoiceKey],
    probabilities: &BTreeMap<String, f64>,
    reported: Option<f64>,
) -> Read {
    let mut weights = ReportedProbabilities::new(options.len());
    for (id, probability) in probabilities {
        let index = options
            .iter()
            .position(|option| matches!(option, ChoiceKey::Text(text) if text == id))
            .unwrap_or(options.len());
        weights.set(index, *probability, id)?;
    }
    let answer = Answer::choice(weights.finish()?).map_err(|error| error.message)?;
    let value = reported.unwrap_or_else(|| answer.max_probability().unwrap_or_default());
    Ok((answer, Confidence::new(value, ConfidenceKind::MaxProbability)))
}

/// Each probability goes to the level whose zero-based index its key names.
fn read_score(
    levels: &[ScoreLevel],
    probabilities: &BTreeMap<String, f64>,
    reported: Option<f64>,
    model: &str,
) -> Read {
    let mut weights = ReportedProbabilities::new(levels.len());
    for (key, probability) in probabilities {
        let index = key.parse::<usize>().unwrap_or(levels.len());
        weights.set(index, *probability, key)?;
    }
    let answer = Answer::score(weights.finish()?).map_err(|error| error.message)?;
    // Decision 1 reports the top level's probability; later models a spread-aware value, which
    // the probabilities alone cannot give, so its absence leaves the answer unread.
    let decision_1 =
        model.strip_prefix("models/").unwrap_or(model).starts_with("gemini-decision-1");
    let confidence = match reported {
        Some(value) if decision_1 => Confidence::new(value, ConfidenceKind::MaxProbability),
        None if decision_1 => Confidence::new(
            answer.max_probability().unwrap_or_default(),
            ConfidenceKind::MaxProbability,
        ),
        Some(value) => Confidence::new(value, ConfidenceKind::SpreadAware),
        None => {
            return Err("the score answer has no `confidence`, which Decision 2 reports on every \
                        score answer"
                .to_string());
        }
    };
    Ok((answer, confidence))
}

/// An extension answer as the API gave it, with its `confidence`; 0 when it reports none.
fn read_extension(answer: &DecisionAnswer) -> (Answer, Confidence) {
    let value = serde_json::to_value(answer).unwrap_or(Value::Null);
    (
        Answer::extension(value),
        Confidence::new(answer.confidence().unwrap_or_default(), ConfidenceKind::ProviderDefined),
    )
}

/// The spend hold: the request's input-token bound, priced at the rate card's rate for the
/// call's tier and region; output tokens are free on this endpoint. Unpriced when the bound is
/// unknown.
fn usage_call(model: &str, prompt_bound: Option<u64>, context: &PriceContext) -> UsageCall {
    let call = UsageCall::new(SPEND_VENDOR, model);
    let Some(tokens) = prompt_bound else {
        return call;
    };
    let call = call.with_units(UsageVector::new().with(UsageUnit::InputTokens, tokens));
    let bound = PricingCatalog::standard()
        .rate_card(Some(GEMINI_DECISIONS_PROVIDER), model)
        .and_then(|card| card.max_cost_usd(tokens, 0, context))
        .and_then(adk_core::usd_to_micro_usd);
    match bound {
        // One micro-USD over the bound absorbs rounding between the bound and the billed cost.
        Some(micro_usd) => call.with_max_cost_micro_usd(micro_usd.saturating_add(1)),
        None => call,
    }
}

/// A client error as an `AdkError`: a request the client refused before sending is
/// `decision.profile`; every other error keeps the Gemini mapping, under this provider.
fn client_error(error: &adk_gemini::ClientError) -> AdkError {
    match error {
        adk_gemini::ClientError::Validation { message } => unsupported_input(message.clone()),
        _ => crate::gemini::client::gemini_error_to_adk(error)
            .with_provider(GEMINI_DECISIONS_PROVIDER),
    }
}

/// The Google Cloud location to price and send by: the client's, which `location` must name.
fn cloud_location(client_location: Option<&str>, location: &str) -> Result<String> {
    let refuse = |message: String| {
        AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::InvalidInput,
            "model.gemini_decisions.location",
            message,
        )
        .with_provider(GEMINI_DECISIONS_PROVIDER)
    };
    let Some(client_location) = client_location else {
        return Err(refuse(
            "the client is an AI Studio client; build it with `adk-gemini`'s `vertex` feature \
             and `GeminiBuilder::with_google_cloud`, or wrap it with `from_client`"
                .to_string(),
        ));
    };
    if !client_location.trim().eq_ignore_ascii_case(location.trim()) {
        return Err(refuse(format!(
            "the client serves the `{client_location}` location, not `{location}`; pass the \
             client's location"
        )));
    }
    let location = client_location.trim().to_ascii_lowercase();
    adk_gemini::decisions::decisions_endpoint(&location, DecisionApiVersion::V1)
        .map_err(|error| refuse(error.to_string()))?;
    Ok(location)
}

fn client_init(error: &adk_gemini::ClientError) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Internal,
        "model.gemini_decisions.client_init",
        format!("failed to build the Gemini Decisions client: {error}"),
    )
    .with_provider(GEMINI_DECISIONS_PROVIDER)
}

fn invalid_extension(message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::InvalidInput,
        INVALID_EXTENSION_CODE,
        message,
    )
    .with_provider(GEMINI_DECISIONS_PROVIDER)
}

fn unsupported_input(message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::InvalidInput,
        DECISION_PROFILE_CODE,
        message,
    )
    .with_provider(GEMINI_DECISIONS_PROVIDER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn choice(options: &[&str]) -> NamedQuestion {
        NamedQuestion::new("route", "Which queue?", QuestionKind::choice(options.iter().copied()))
    }

    fn decode(answer: Value) -> DecisionAnswer {
        serde_json::from_value(answer).unwrap()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        /// Probabilities keyed by option id land on their options in request order, and sum
        /// to 1 within the tolerance.
        #[test]
        fn choice_probabilities_follow_request_order(
            weights in proptest::collection::vec(0.001f64..1.0, 2..12),
        ) {
            // Ids that sort differently from request order, as the API's keyed map does.
            let options: Vec<String> =
                (0..weights.len()).map(|index| format!("{}-option", weights.len() - index)).collect();
            let names: Vec<&str> = options.iter().map(String::as_str).collect();
            let total: f64 = weights.iter().sum();
            let probabilities: serde_json::Map<String, Value> = options
                .iter()
                .zip(&weights)
                .map(|(id, weight)| (id.clone(), json!(weight / total)))
                .collect();
            let status = read_answer(
                &choice(&names),
                &decode(json!({ "type": "choice", "choice": options[0], "probabilities": probabilities })),
                GEMINI_DECISION_DEFAULT,
            );
            let Some(Answer::Choice { probabilities, .. }) = status.answer() else {
                panic!("expected a choice answer, got {status:?}");
            };
            prop_assert!((probabilities.iter().sum::<f64>() - 1.0).abs() < 1e-6);
            for (probability, weight) in probabilities.iter().zip(&weights) {
                prop_assert!((probability - weight / total).abs() < 1e-6);
            }
        }

        /// A choice answer that leaves an option out is never renormalised into certainty.
        #[test]
        fn a_choice_missing_an_option_is_unavailable(
            weights in proptest::collection::vec(0.001f64..1.0, 3..12),
            dropped in 0usize..12,
        ) {
            let options: Vec<String> =
                (0..weights.len()).map(|index| format!("option-{index}")).collect();
            let names: Vec<&str> = options.iter().map(String::as_str).collect();
            let total: f64 = weights.iter().sum();
            let dropped = dropped % weights.len();
            let probabilities: serde_json::Map<String, Value> = options
                .iter()
                .zip(&weights)
                .enumerate()
                .filter(|(index, _)| *index != dropped)
                .map(|(_, (id, weight))| (id.clone(), json!(weight / total)))
                .collect();
            let status = read_answer(
                &choice(&names),
                &decode(json!({ "type": "choice", "choice": options[0], "probabilities": probabilities })),
                GEMINI_DECISION_DEFAULT,
            );
            prop_assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
        }
    }

    #[test]
    fn a_noul_answer_reads_its_probability() {
        let question = NamedQuestion::new("damaged", "Damaged?", QuestionKind::binary());
        let status = read_answer(
            &question,
            &decode(json!({ "type": "noul", "noul": 0.25 })),
            GEMINI_DECISION_DEFAULT,
        );
        assert_eq!(
            status,
            AnswerStatus::answered(
                Answer::binary(0.25).unwrap(),
                Confidence::new(0.75, ConfidenceKind::MaxProbability),
                Readout::Native,
            )
        );
    }

    #[test]
    fn score_confidence_is_spread_aware_on_decision_2_only() {
        let question =
            NamedQuestion::new("urgency", "How urgent?", QuestionKind::score(["a", "b"]));
        let answer = decode(json!({
            "type": "score", "score": 0.8, "confidence": 0.7,
            "probabilities": { "0": 0.2, "1": 0.8 }
        }));
        let kind = |model| read_answer(&question, &answer, model).confidence().map(|c| c.kind);
        assert_eq!(kind("gemini-decision-2"), Some(ConfidenceKind::SpreadAware));
        assert_eq!(kind("gemini-decision-1"), Some(ConfidenceKind::MaxProbability));
        assert_eq!(kind("models/gemini-decision-1"), Some(ConfidenceKind::MaxProbability));
    }

    #[test]
    fn a_decision_2_score_without_confidence_is_unavailable() {
        let question =
            NamedQuestion::new("urgency", "How urgent?", QuestionKind::score(["a", "b"]));
        let answer = decode(json!({
            "type": "score", "score": 0.8, "probabilities": { "0": 0.2, "1": 0.8 }
        }));
        let status = read_answer(&question, &answer, "gemini-decision-2");
        assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
        // Decision 1's confidence is the top probability, which the answer itself gives.
        assert_eq!(
            read_answer(&question, &answer, "gemini-decision-1").confidence(),
            Some(Confidence::new(0.8, ConfidenceKind::MaxProbability))
        );
    }

    #[test]
    fn partial_and_shifted_score_distributions_are_unavailable() {
        let question =
            NamedQuestion::new("urgency", "How urgent?", QuestionKind::score(["a", "b", "c"]));
        for probabilities in [
            json!({ "0": 0.5 }),
            // A one-based server: level 3 is unknown and level 0 is missing.
            json!({ "1": 0.2, "2": 0.3, "3": 0.5 }),
            json!({ "0": 0.6, "1": 0.6, "2": 0.6 }),
        ] {
            let answer = decode(json!({
                "type": "score", "score": 1.0, "confidence": 0.7, "probabilities": probabilities
            }));
            let status = read_answer(&question, &answer, "gemini-decision-2");
            assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
        }
    }

    #[test]
    fn the_google_cloud_location_is_the_clients() {
        assert_eq!(cloud_location(Some("us"), " US ").unwrap(), "us");
        for (client, asked) in
            [(None, "us"), (Some("global"), "us"), (Some("us-central1"), "us-central1")]
        {
            let error = cloud_location(client, asked).unwrap_err();
            assert_eq!(error.code, "model.gemini_decisions.location", "{client:?} {asked}");
        }
    }

    #[test]
    fn an_answer_of_the_wrong_type_or_option_is_unavailable() {
        for answer in [
            json!({ "type": "noul", "noul": 0.5 }),
            json!({ "type": "choice", "choice": "c", "probabilities": { "c": 1.0 } }),
        ] {
            let status =
                read_answer(&choice(&["a", "b"]), &decode(answer), GEMINI_DECISION_DEFAULT);
            assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
        }
    }

    #[test]
    fn names_that_are_not_keys_are_sent_by_position() {
        let request = DecisionRequest::new("gemini-decision-2")
            .with_state(Part::text_part("state"))
            .with_question(NamedQuestion::new("ok_name", "One?", QuestionKind::binary()))
            .with_question(NamedQuestion::new("not a key", "Two?", QuestionKind::binary()));
        let plan = WirePlan::build("gemini-decision-2", &request, false, None).unwrap();
        assert_eq!(plan.keys, vec![Some("q0".to_string()), Some("q1".to_string())]);
    }

    #[test]
    fn priority_and_cloud_options_follow_the_surface() {
        let request = DecisionRequest::new("gemini-decision-2").with_options(
            adk_core::DecisionOptions::new()
                .with_priority()
                .with_extension("gemini-decisions", json!({ "api_version": "v1beta1" })),
        );
        let cloud = wire_options(&request, true, Some("billing")).unwrap();
        assert_eq!(
            cloud,
            WireOptions::new()
                .with_priority(true)
                .with_user_project("billing")
                .with_api_version(DecisionApiVersion::V1Beta1)
        );
        let error = wire_options(&request, false, None).unwrap_err();
        assert_eq!(error.code, INVALID_EXTENSION_CODE);
        let studio = wire_options(
            &DecisionRequest::new("gemini-decision-2")
                .with_options(adk_core::DecisionOptions::new().with_priority()),
            false,
            Some("billing"),
        )
        .unwrap();
        assert_eq!(studio, WireOptions::new());
    }

    #[test]
    fn usage_splits_by_modality_and_prices_regionally() {
        let usage: Usage = serde_json::from_value(json!({
            "total_input_tokens": 1_000_000,
            "total_output_tokens": 0,
            "total_tokens": 1_000_000,
            "input_tokens_by_modality": [
                { "modality": "text", "tokens": 400_000 },
                { "modality": "image", "tokens": 600_000 }
            ]
        }))
        .unwrap();
        let usage = modality_usage(&usage);
        assert_eq!((usage.input_text, usage.input_image), (400_000, 600_000));
        let card = PricingCatalog::standard()
            .rate_card(Some(GEMINI_DECISIONS_PROVIDER), "gemini-decision-2")
            .unwrap();
        let cost = |context: PriceContext| {
            card.cost_usd(&usage, &context).and_then(adk_core::usd_to_micro_usd)
        };
        assert_eq!(cost(PriceContext::new()), Some(100_000));
        assert_eq!(cost(PriceContext::new().with_regional_processing()), Some(110_000));
        assert_eq!(cost(PriceContext::new().with_tier(PriceTier::Priority)), Some(180_000));
    }
}
