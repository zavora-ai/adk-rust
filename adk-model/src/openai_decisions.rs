//! OpenAI Decisions: [`OpenAIDecisionModel`], a [`DecisionModel`] over `POST /v1/decisions` on
//! `gpt-6-luna`.
//!
//! The Decisions API answers bounded questions about one shared input with probabilities, in a
//! single call that bills input tokens only. [`OpenAIDecisionModel`] maps the neutral
//! [`DecisionRequest`] onto it and its answers back:
//!
//! | `adk-core` | OpenAI Decisions |
//! |------------|------------------|
//! | `instructions` | a `developer` message of `input_text` parts |
//! | `state` | a `user` message of `input_text` and `input_image` parts; text alone, with no instructions, is sent as the `input` string |
//! | [`QuestionKind::Binary`] | `predicate`; the true and false descriptions are appended to `instructions` |
//! | [`QuestionKind::Choice`] | `choice` with `choices` of `{value, description?}`, string or boolean |
//! | [`QuestionKind::Score`] | `score` with `levels` of `{label, description?}`, lowest first |
//! | [`QuestionKind::Extension`] for `openai` or `openai-decisions` | its body as given, with `name` set to the question's name |
//! | `options.cache_key`, `options.end_user` | `prompt_cache_key` (at most 64 characters), `safety_identifier` (at most 128) |
//! | `options.extensions["openai"]`, `["openai-decisions"]` | merged into the request body, the second last; they may not set `model`, `input` or `questions` |
//! | `predicate` answer | [`Answer::Binary`], confidence `max(p, 1 - p)` ([`ConfidenceKind::MaxProbability`]) |
//! | `choice` and `score` answers | [`Answer::Choice`] and [`Answer::Score`] in request order, a choice's matched by `value` and a score's by `label`, else by `value` as the level index; the provider's `confidence` as [`ConfidenceKind::ProviderDefined`], and [`AnswerStatus::Unavailable`] without one |
//! | extension answer | [`Answer::Extension`] as given; its `confidence`, else 0, as [`ConfidenceKind::ProviderDefined`] — 0 means the provider reported none |
//! | `refusal` answer | [`AnswerStatus::Refused`]; the other questions keep their answers |
//! | `model`, `usage`, the `x-request-id` header | the [`Receipt`]'s served model, usage and request id; its cost comes from the `openai-decisions` rate card |
//!
//! | Rule | Behaviour |
//! |------|-----------|
//! | Limits | 400 questions, 255 options, 10 score levels, text and images; checked before sending, with audio, video, documents, files and tool calls refused under `decision.profile` |
//! | Images | inline bytes as a base64 data URL; a `FileData` image by its `http`, `https` or `data` URL; the API takes no file ids |
//! | Priority | the API documents no priority tier, so `options.priority` is not sent |
//! | Probabilities | a choice or score answer gives every option or level one probability, summing to 1 within 0.01; one with a missing, unknown or repeated entry, or a sum further off, is [`AnswerStatus::Unavailable`], never renormalised |
//! | Metering | every call runs under the current [`ModelCallScope`] ([`adk_core::meter_usage`]): the spend hold covers the request's input-token bound at the rate card's highest input rate, and the call's cost and receipt are committed |
//! | Rejected responses | a billed response whose answers cannot be read fails with its usage and its receipt attached ([`AdkError::with_usage_metadata`], `details.metadata["receipts"]`), and its cost is still committed; a successful HTTP answer whose body cannot be read commits the spend hold's bound as its cost |
//! | Policy stops | an HTTP error whose `code` or `type` is `misalignment_policy_violation` or `cyber_policy` is a policy stop ([`AdkError::is_policy_stop`]), never retried and never failed over |
//! | Timeouts | each attempt is bounded from sending to the last byte of the reply, 60 seconds unless [`with_request_timeout`](OpenAIDecisionModel::with_request_timeout) sets another |
//! | Other providers' questions | an extension question for another provider, or a kind this backend does not know, is not sent and is answered [`AnswerStatus::Unavailable`] |
//!
//! # Example
//!
//! ```rust,no_run
//! use adk_core::{Answer, AnswerStatus, DecisionModel, DecisionRequest, NamedQuestion, Part, QuestionKind};
//! use adk_model::OpenAIDecisionModel;
//!
//! # async fn demo() -> adk_core::Result<()> {
//! let model = OpenAIDecisionModel::new(std::env::var("OPENAI_API_KEY").unwrap_or_default())?;
//! let request = DecisionRequest::new("gpt-6-luna")
//!     .with_state(Part::text_part("The package arrived with a broken screen."))
//!     .with_question(NamedQuestion::new(
//!         "damaged",
//!         "Does the customer report a damaged item?",
//!         QuestionKind::binary(),
//!     ))
//!     .with_question(NamedQuestion::new(
//!         "route",
//!         "Which queue should handle the ticket?",
//!         QuestionKind::choice(["billing", "technical", "other"]),
//!     ));
//! let response = model.decide(request).await?;
//! let route = response.answer("route").and_then(AnswerStatus::answer).and_then(Answer::most_likely);
//! println!("route {route:?}, cost {:?} micro-USD", response.receipt.cost_micro_usd);
//! # Ok(())
//! # }
//! ```

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use adk_core::{
    AdkError, Answer, AnswerStatus, ChoiceKey, Confidence, ConfidenceKind, DECISION_PROFILE_CODE,
    DecisionModel, DecisionOutcome, DecisionProfile, DecisionRequest, DecisionResponse,
    EmbeddedResource, ErrorCategory, ErrorComponent, MeteredUsage, ModalityUsage, ModelCallScope,
    NamedAnswer, NamedQuestion, Part, QuestionKind, Readout, Receipt, Result, ScoreLevel,
    UsageCall, UsageMetadata, UsageUnit, UsageVector,
};
use async_trait::async_trait;
use base64::Engine as _;
use reqwest::Client;
use serde_json::{Map, Value, json};

use crate::catalog::OPENAI_DECISION_DEFAULT;
use crate::decision_answers::{ReportedProbabilities, with_receipt};
use crate::http_timeouts::DECISION_REQUEST_TIMEOUT;
use crate::pricing::{
    MEDIA_PART_MIN_TOKENS, PriceContext, PricingCatalog, REQUEST_OVERHEAD_TOKENS,
};
use crate::retry::{
    POLICY_STOP_CODES, RetryConfig, category_for_status_code, execute_with_retry,
    is_retryable_model_error, parse_retry_after, with_retry_after,
};

/// The provider key of OpenAI's Decisions endpoint: the backend's name, and its key in the
/// model catalog, the pricing catalog and receipts.
pub const OPENAI_DECISIONS_PROVIDER: &str = "openai-decisions";

const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
const REQUEST_ID_HEADER: &str = "x-request-id";
/// The spend-key vendor, shared with every other OpenAI call so one vendor cap covers them all.
const SPEND_VENDOR: &str = "openai";
const MAX_QUESTIONS: u32 = 400;
const MAX_CHOICES: u32 = 255;
const MAX_SCORE_LEVELS: u32 = 10;
const MAX_CACHE_KEY_CHARS: usize = 64;
const MAX_SAFETY_IDENTIFIER_CHARS: usize = 128;
/// The `extensions` keys and `Extension` providers this backend sends, in merge order.
const EXTENSION_KEYS: [&str; 2] = ["openai", OPENAI_DECISIONS_PROVIDER];
/// Body fields the decision request itself supplies, which an extension may not replace.
const RESERVED_FIELDS: [&str; 3] = ["model", "input", "questions"];
const REFUSAL_REASON: &str = "OpenAI Decisions refused this question";
const INVALID_EXTENSION_CODE: &str = "model.openai_decisions.invalid_extension";

/// A [`DecisionModel`] over OpenAI's Decisions API (`POST /v1/decisions`), whose only model is
/// `gpt-6-luna`.
///
/// Answers carry [`Readout::Native`]; a refusal of one question is
/// [`AnswerStatus::Refused`]; the [`Receipt`] names the served model, the request id from the
/// `x-request-id` header, usage with cache reads and writes, and the cost from the
/// `openai-decisions` rate card. The [module documentation](crate::openai_decisions) lists the
/// mapping.
///
/// # Example
///
/// ```rust
/// use adk_core::{DecisionModel, Readout};
/// use adk_model::OpenAIDecisionModel;
/// use adk_model::retry::RetryConfig;
///
/// let model = OpenAIDecisionModel::new("sk-...")?
///     .with_base_url("https://gateway.example.com/v1")
///     .with_project("proj_123")
///     .with_retry_config(RetryConfig::disabled());
/// assert_eq!(model.model(), "gpt-6-luna");
/// assert_eq!(model.name(), "openai-decisions");
/// let profile = model.profile();
/// assert_eq!((profile.max_questions, profile.max_choices, profile.max_score_levels), (400, 255, 10));
/// assert_eq!(profile.readout, Readout::Native);
/// # Ok::<(), adk_core::AdkError>(())
/// ```
#[derive(Clone)]
pub struct OpenAIDecisionModel {
    client: Client,
    api_key: String,
    model: String,
    base_url: String,
    organization: Option<String>,
    project: Option<String>,
    retry_config: RetryConfig,
    request_timeout: Duration,
}

impl fmt::Debug for OpenAIDecisionModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAIDecisionModel")
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("organization", &self.organization)
            .field("project", &self.project)
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

impl OpenAIDecisionModel {
    /// A client for `gpt-6-luna` on `https://api.openai.com/v1`, authenticated with `api_key`.
    ///
    /// # Errors
    ///
    /// Returns `model.openai_decisions.http_client_init` when the HTTP client cannot be built.
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        let client =
            crate::HttpTimeouts::default().apply(Client::builder()).build().map_err(|error| {
                AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::Internal,
                    "model.openai_decisions.http_client_init",
                    format!("failed to build the OpenAI Decisions HTTP client: {error}"),
                )
                .with_provider(OPENAI_DECISIONS_PROVIDER)
            })?;
        Ok(Self {
            client,
            api_key: api_key.into(),
            model: OPENAI_DECISION_DEFAULT.to_string(),
            base_url: DEFAULT_BASE_URL.to_string(),
            organization: None,
            project: None,
            retry_config: RetryConfig::default(),
            request_timeout: DECISION_REQUEST_TIMEOUT,
        })
    }

    /// Sets the model asked when a request names none; `gpt-6-luna` by default.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Sends requests to `base_url` (such as a gateway's `https://host/v1`) instead of OpenAI's.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Sends the `OpenAI-Organization` header.
    pub fn with_organization(mut self, organization: impl Into<String>) -> Self {
        self.organization = Some(organization.into());
        self
    }

    /// Sends the `OpenAI-Project` header.
    pub fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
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
    /// [`ErrorCategory::Timeout`] and is retried under the retry configuration.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::time::Duration;
    ///
    /// use adk_model::OpenAIDecisionModel;
    ///
    /// let model = OpenAIDecisionModel::new("sk-...")?.with_request_timeout(Duration::from_secs(5));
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

    /// Sends `body` once, retrying only failures the API did not answer with a decision.
    async fn send(&self, body: &Value) -> Result<Reply> {
        execute_with_retry(&self.retry_config, is_retryable_model_error, || self.post(body)).await
    }

    async fn post(&self, body: &Value) -> Result<Reply> {
        let mut builder = self
            .client
            .post(format!("{}/decisions", self.base_url))
            .timeout(self.request_timeout)
            .bearer_auth(&self.api_key)
            .json(body);
        if let Some(organization) = &self.organization {
            builder = builder.header("OpenAI-Organization", organization);
        }
        if let Some(project) = &self.project {
            builder = builder.header("OpenAI-Project", project);
        }
        let response = builder.send().await.map_err(|error| {
            AdkError::new(
                ErrorComponent::Model,
                crate::http_timeouts::transport_category(&error),
                "model.openai_decisions.request",
                format!("the OpenAI Decisions request failed: {error}"),
            )
            .with_provider(OPENAI_DECISIONS_PROVIDER)
        })?;
        let status = response.status().as_u16();
        let request_id = response
            .headers()
            .get(REQUEST_ID_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if !response.status().is_success() {
            return Err(api_error(response, status, request_id).await);
        }
        // The API answered, so the call may be billed: an unreadable body is settled, not
        // retried.
        let body = match response.text().await {
            Ok(text) => serde_json::from_str(&text).map_err(|error| {
                response_error(
                    format!(
                        "the OpenAI Decisions response is not JSON: {}",
                        adk_core::json_error_summary(&error)
                    ),
                    request_id.as_deref(),
                )
            }),
            Err(error) => Err(response_error(
                format!(
                    "reading the OpenAI Decisions response failed after HTTP {status}: {error}; \
                     the request may have been billed"
                ),
                request_id.as_deref(),
            )),
        };
        Ok(Reply { body, request_id })
    }
}

#[async_trait]
impl DecisionModel for OpenAIDecisionModel {
    fn name(&self) -> &str {
        OPENAI_DECISIONS_PROVIDER
    }

    fn profile(&self) -> DecisionProfile {
        DecisionProfile::new(Readout::Native)
            .with_max_questions(MAX_QUESTIONS)
            .with_max_choices(MAX_CHOICES)
            .with_max_score_levels(MAX_SCORE_LEVELS)
            .with_image_state(true)
            .with_per_question_refusal(true)
            .with_caches(true)
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        self.profile().check(&request)?;
        let model = if request.model.trim().is_empty() {
            self.model.clone()
        } else {
            request.model.clone()
        };
        let plan = WirePlan::build(&model, &request)?;
        let mut receipt =
            Receipt::new(&model, request.input_digest()).with_provider(OPENAI_DECISIONS_PROVIDER);
        if let Some(agent) =
            ModelCallScope::current().and_then(|scope| scope.acting_agent().cloned())
        {
            receipt = receipt.with_acting_agent(agent);
        }
        if plan.sent_names.is_empty() {
            // Nothing is for this provider, so nothing is sent or billed.
            let answers = plan.answers(&request, &HashMap::new());
            let receipt = receipt.with_cost_micro_usd(0);
            return Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt));
        }
        let call = usage_call(&model, plan.prompt_bound);
        let outcome = adk_core::meter_usage(call, async {
            let reply = self.send(&plan.body).await?;
            Ok(settle(&request, &plan, reply, receipt))
        })
        .await?;
        tracing::debug!(
            gen_ai.request.model = %model,
            decision.questions = request.questions.len(),
            decision.sent = plan.sent_names.len(),
            "decision request completed"
        );
        outcome
    }
}

/// The body sent for one decision request, and what it left out.
struct WirePlan {
    body: Value,
    /// For each question of the request, in order, why it was not sent, or `None` when it was.
    skipped: Vec<Option<String>>,
    /// The names of the questions sent, in order.
    sent_names: Vec<String>,
    /// Upper bound on the request's input tokens; `None` when an image is sent by URL, whose
    /// size is unknown.
    prompt_bound: Option<u64>,
}

impl WirePlan {
    fn build(model: &str, request: &DecisionRequest) -> Result<Self> {
        let mut media = Media::default();
        let input = wire_input(request, &mut media)?;
        let mut questions = Vec::with_capacity(request.questions.len());
        let mut skipped = Vec::with_capacity(request.questions.len());
        let mut sent_names = Vec::with_capacity(request.questions.len());
        for question in &request.questions {
            match wire_question(question)? {
                WireQuestion::Sent(value) => {
                    questions.push(value);
                    skipped.push(None);
                    sent_names.push(question.name.clone());
                }
                WireQuestion::Skipped(reason) => skipped.push(Some(reason)),
            }
        }
        let mut body = Map::new();
        body.insert("model".to_string(), json!(model));
        body.insert("input".to_string(), input);
        body.insert("questions".to_string(), Value::Array(questions));
        if let Some(key) = &request.options.cache_key {
            body.insert("prompt_cache_key".to_string(), json!(key));
        }
        if let Some(user) = &request.options.end_user {
            body.insert("safety_identifier".to_string(), json!(user.id));
        }
        if request.options.priority {
            tracing::debug!("openai decisions documents no priority tier; priority is not sent");
        }
        for key in EXTENSION_KEYS {
            let Some(fields) = request.options.extensions.get(key) else {
                continue;
            };
            let Some(fields) = fields.as_object() else {
                return Err(invalid_extension(format!(
                    "`options.extensions[\"{key}\"]` is not an object; give the request fields \
                     to merge as a JSON object"
                )));
            };
            for (field, value) in fields {
                if RESERVED_FIELDS.contains(&field.as_str()) {
                    return Err(invalid_extension(format!(
                        "`options.extensions[\"{key}\"]` sets `{field}`, which the decision \
                         request supplies; set it on the DecisionRequest instead"
                    )));
                }
                body.insert(field.clone(), value.clone());
            }
        }
        check_length(&body, "prompt_cache_key", MAX_CACHE_KEY_CHARS)?;
        check_length(&body, "safety_identifier", MAX_SAFETY_IDENTIFIER_CHARS)?;
        let body = Value::Object(body);
        // One token per byte bounds text and JSON; each inline image counts at least the
        // floor every adk-model bound uses, on top of its base64 bytes.
        let prompt_bound = (!media.linked).then(|| {
            let bytes = serde_json::to_vec(&body).map_or(u64::MAX / 4, |bytes| bytes.len() as u64);
            REQUEST_OVERHEAD_TOKENS
                .saturating_add(bytes)
                .saturating_add(media.inline_images.saturating_mul(MEDIA_PART_MIN_TOKENS))
        });
        Ok(Self { body, skipped, sent_names, prompt_bound })
    }

    /// One answer per question of `request`, in order: the provider's answer by name for a
    /// question sent, `Unavailable` for one left out or left unanswered.
    fn answers(
        &self,
        request: &DecisionRequest,
        by_name: &HashMap<&str, &Value>,
    ) -> Vec<NamedAnswer> {
        request
            .questions
            .iter()
            .zip(&self.skipped)
            .map(|(question, skipped)| {
                let status = match skipped {
                    Some(reason) => AnswerStatus::unavailable(reason.clone()),
                    None => match by_name.get(question.name.as_str()) {
                        Some(answer) => read_answer(question, answer),
                        None => AnswerStatus::unavailable(
                            "OpenAI Decisions returned no answer for this question",
                        ),
                    },
                };
                NamedAnswer::new(question.name.clone(), status)
            })
            .collect()
    }
}

/// What the request's media leaves the input-token bound to count.
#[derive(Default)]
struct Media {
    inline_images: u64,
    /// An image sent by URL, whose size is unknown before the call.
    linked: bool,
}

enum WireQuestion {
    Sent(Value),
    Skipped(String),
}

/// The API's answer to one call: its JSON body, or why a successful HTTP answer could not be
/// read, and the `x-request-id` header.
struct Reply {
    body: Result<Value>,
    request_id: Option<String>,
}

/// The `input`: the `input` string for text alone, else a `developer` message for the
/// instructions followed by a `user` message for the state.
fn wire_input(request: &DecisionRequest, media: &mut Media) -> Result<Value> {
    let instructions =
        request.instructions.iter().map(instruction_part).collect::<Result<Vec<_>>>()?;
    let state =
        request.state.iter().map(|part| state_part(part, media)).collect::<Result<Vec<_>>>()?;
    if instructions.is_empty() && state.iter().all(|part| part["type"] == "input_text") {
        let texts: Vec<&str> = state.iter().filter_map(|part| part["text"].as_str()).collect();
        return Ok(json!(texts.join("\n\n")));
    }
    let mut items = Vec::with_capacity(2);
    if !instructions.is_empty() {
        items.push(json!({ "type": "message", "role": "developer", "content": instructions }));
    }
    if !state.is_empty() {
        items.push(json!({ "type": "message", "role": "user", "content": state }));
    }
    Ok(Value::Array(items))
}

fn input_text(text: &str) -> Value {
    json!({ "type": "input_text", "text": text })
}

fn instruction_part(part: &Part) -> Result<Value> {
    match part {
        Part::Text { text } => Ok(input_text(text)),
        Part::EmbeddedResource { resource: EmbeddedResource::Text(resource) } => {
            Ok(input_text(&resource.text))
        }
        Part::InlineData { mime_type, .. } | Part::FileData { mime_type, .. } => {
            Err(unsupported_input(format!(
                "the decision request's instructions carry `{mime_type}` data and OpenAI \
                 Decisions takes text instructions only; put the media in the state"
            )))
        }
        Part::EmbeddedResource { resource: EmbeddedResource::Blob(_) }
        | Part::Thinking { .. }
        | Part::FunctionCall { .. }
        | Part::FunctionResponse { .. }
        | Part::ServerToolCall { .. }
        | Part::ServerToolResponse { .. } => Err(unsupported_input(format!(
            "the decision request's instructions carry {} and OpenAI Decisions takes text \
             instructions only",
            part_kind(part)
        ))),
    }
}

fn state_part(part: &Part, media: &mut Media) -> Result<Value> {
    match part {
        Part::Text { text } => Ok(input_text(text)),
        Part::EmbeddedResource { resource: EmbeddedResource::Text(resource) } => {
            Ok(input_text(&resource.text))
        }
        Part::InlineData { mime_type, data, .. } => {
            if !is_image(mime_type) {
                return Err(unsupported_media(mime_type));
            }
            media.inline_images += 1;
            let encoded = base64::engine::general_purpose::STANDARD.encode(data);
            let image_url = format!("data:{mime_type};base64,{encoded}");
            Ok(json!({ "type": "input_image", "image_url": image_url }))
        }
        Part::FileData { mime_type, file_uri, .. } => {
            if !is_image(mime_type) {
                return Err(unsupported_media(mime_type));
            }
            if !["https://", "http://", "data:"]
                .iter()
                .any(|scheme| starts_with_ignore_case(file_uri, scheme))
            {
                return Err(unsupported_input(format!(
                    "the image `{file_uri}` is not an http, https or data URL, and OpenAI \
                     Decisions takes no file ids; send the image bytes inline or by public URL"
                )));
            }
            media.linked = true;
            Ok(json!({ "type": "input_image", "image_url": file_uri }))
        }
        Part::EmbeddedResource { resource: EmbeddedResource::Blob(_) }
        | Part::Thinking { .. }
        | Part::FunctionCall { .. }
        | Part::FunctionResponse { .. }
        | Part::ServerToolCall { .. }
        | Part::ServerToolResponse { .. } => Err(unsupported_input(format!(
            "the decision request's state carries {} and OpenAI Decisions takes text and \
             images only; describe it in text",
            part_kind(part)
        ))),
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

fn wire_question(question: &NamedQuestion) -> Result<WireQuestion> {
    let name = &question.name;
    let value = match &question.kind {
        QuestionKind::Binary { true_description, false_description, .. } => json!({
            "type": "predicate",
            "name": name,
            "instructions": predicate_instructions(
                &question.text,
                true_description.as_deref(),
                false_description.as_deref(),
            ),
        }),
        QuestionKind::Choice { options, descriptions, .. } => {
            let choices: Vec<Value> = options
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    let mut choice = Map::new();
                    choice.insert("value".to_string(), choice_value(option));
                    if let Some(description) =
                        described(descriptions.get(index).and_then(Option::as_deref))
                    {
                        choice.insert("description".to_string(), json!(description));
                    }
                    Value::Object(choice)
                })
                .collect();
            json!({
                "type": "choice",
                "name": name,
                "instructions": question.text,
                "choices": choices,
            })
        }
        QuestionKind::Score { levels, .. } => {
            let levels: Vec<Value> = levels
                .iter()
                .map(|level| {
                    let mut wire = Map::new();
                    wire.insert("label".to_string(), json!(level.label));
                    if let Some(description) = described(level.description.as_deref()) {
                        wire.insert("description".to_string(), json!(description));
                    }
                    Value::Object(wire)
                })
                .collect();
            json!({
                "type": "score",
                "name": name,
                "instructions": question.text,
                "levels": levels,
            })
        }
        QuestionKind::Extension { provider, body, .. } => {
            if !EXTENSION_KEYS.contains(&provider.as_str()) {
                return Ok(WireQuestion::Skipped(format!(
                    "question `{name}` is an extension question for `{provider}`, which OpenAI \
                     Decisions does not answer"
                )));
            }
            let Some(fields) = body.as_object() else {
                return Err(invalid_extension(format!(
                    "the extension question `{name}` is not a JSON object; give the question as \
                     OpenAI Decisions takes it"
                )));
            };
            let mut fields = fields.clone();
            fields.insert("name".to_string(), json!(name));
            Value::Object(fields)
        }
        _ => {
            return Ok(WireQuestion::Skipped(format!(
                "question `{name}` is of a kind OpenAI Decisions does not answer"
            )));
        }
    };
    Ok(WireQuestion::Sent(value))
}

/// The predicate's instructions: the question, then what true and false mean when given.
fn predicate_instructions(text: &str, when_true: Option<&str>, when_false: Option<&str>) -> String {
    let mut instructions = text.to_string();
    for (label, description) in [("True", when_true), ("False", when_false)] {
        if let Some(description) = described(description) {
            instructions = format!("{instructions}\n{label} means: {description}");
        }
    }
    instructions
}

/// `description` unless it is absent or blank.
fn described(description: Option<&str>) -> Option<&str> {
    description.filter(|description| !description.trim().is_empty())
}

fn choice_value(option: &ChoiceKey) -> Value {
    match option {
        ChoiceKey::Text(text) => json!(text),
        ChoiceKey::Bool(value) => json!(value),
        _ => json!(option.to_string()),
    }
}

fn matches_choice(option: &ChoiceKey, value: Option<&Value>) -> bool {
    match (option, value) {
        (ChoiceKey::Text(text), Some(Value::String(reported))) => text == reported,
        (ChoiceKey::Bool(expected), Some(Value::Bool(reported))) => expected == reported,
        _ => false,
    }
}

/// Builds the response and the metered usage from the API's answer to a billed call.
fn settle(
    request: &DecisionRequest,
    plan: &WirePlan,
    reply: Reply,
    mut receipt: Receipt,
) -> (Result<DecisionResponse>, MeteredUsage) {
    if let Some(request_id) = &reply.request_id {
        receipt = receipt.with_request_id(request_id.clone());
    }
    let body = match reply.body {
        Ok(body) => body,
        Err(error) => {
            // The cost is unknown, so the spend hold commits its bound.
            let metered = MeteredUsage::new(UsageVector::new()).with_receipt(receipt.clone());
            return (Err(with_receipt(error, &receipt)), metered);
        }
    };
    let usage = usage_metadata(&body);
    if let Some(usage) = &usage {
        receipt = receipt.with_usage(ModalityUsage::from(usage));
    }
    if let Some(model) = body.get("model").and_then(Value::as_str) {
        receipt = receipt.with_served_model(model);
    }
    // Without usage the cost is unknown, and the spend hold commits its bound.
    let cost =
        usage.as_ref().and_then(|_| PricingCatalog::standard().receipt_cost_micro_usd(&receipt));
    if let Some(cost) = cost {
        receipt = receipt.with_cost_micro_usd(cost);
    }
    let units = usage.as_ref().map_or_else(UsageVector::new, |usage| {
        let count = |tokens: i32| u64::try_from(tokens).unwrap_or(0);
        UsageVector::new()
            .with(UsageUnit::InputTokens, count(usage.prompt_token_count))
            .with(UsageUnit::OutputTokens, count(usage.candidates_token_count))
    });
    let mut metered = MeteredUsage::new(units).with_receipt(receipt.clone());
    if let Some(cost) = cost {
        metered = metered.with_cost_micro_usd(cost);
    }
    let decoded = match body.get("answers").and_then(Value::as_array) {
        Some(answers) => {
            let mut by_name = HashMap::with_capacity(answers.len());
            for (index, answer) in answers.iter().enumerate() {
                // Answers come back in question order, so an unnamed one is the sent question
                // at its position.
                let name = answer
                    .get("name")
                    .and_then(Value::as_str)
                    .or_else(|| plan.sent_names.get(index).map(String::as_str));
                if let Some(name) = name {
                    by_name.entry(name).or_insert(answer);
                }
            }
            let answers = plan.answers(request, &by_name);
            Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
        }
        None => {
            let error = with_receipt(
                response_error(
                    "the OpenAI Decisions response has no `answers` list".to_string(),
                    reply.request_id.as_deref(),
                ),
                &receipt,
            );
            Err(match usage {
                Some(mut usage) => {
                    usage.cost = cost.map(|micro_usd| micro_usd as f64 / 1_000_000.0);
                    error.with_usage_metadata(usage)
                }
                None => error,
            })
        }
    };
    (decoded, metered)
}

/// The response's `usage` as `UsageMetadata`, keeping the provider's object for its cache-write
/// TTL split.
fn usage_metadata(body: &Value) -> Option<UsageMetadata> {
    let usage = body.get("usage").filter(|usage| usage.is_object())?;
    let count = |pointer: &str| usage.pointer(pointer).and_then(Value::as_u64).unwrap_or(0);
    let tokens = |value: u64| i32::try_from(value).unwrap_or(i32::MAX);
    let input = count("/input_tokens");
    let output = count("/output_tokens");
    let total = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| input.saturating_add(output));
    Some(UsageMetadata {
        prompt_token_count: tokens(input),
        candidates_token_count: tokens(output),
        total_token_count: tokens(total),
        cache_read_input_token_count: Some(tokens(count("/input_tokens_details/cached_tokens"))),
        cache_creation_input_token_count: Some(tokens(count(
            "/input_tokens_details/cache_write_tokens",
        ))),
        thinking_token_count: Some(tokens(count("/output_tokens_details/reasoning_tokens"))),
        provider_usage: Some(usage.clone()),
        ..UsageMetadata::default()
    })
}

/// Reads one answer for `question`; an answer that does not fit the question is
/// `Unavailable`, with the reason.
fn read_answer(question: &NamedQuestion, answer: &Value) -> AnswerStatus {
    let kind = answer.get("type").and_then(Value::as_str).unwrap_or_default();
    if kind == "refusal" {
        return AnswerStatus::refused(REFUSAL_REASON);
    }
    let read = match (&question.kind, kind) {
        (QuestionKind::Binary { .. }, "predicate") => read_predicate(answer),
        (QuestionKind::Choice { options, .. }, "choice") => read_choice(options, answer),
        (QuestionKind::Score { levels, .. }, "score") => read_score(levels, answer),
        (QuestionKind::Extension { .. }, _) => Ok(read_extension(answer)),
        _ => Err(format!(
            "OpenAI Decisions answered with a `{kind}` answer, which does not fit the question"
        )),
    };
    match read {
        Ok((answer, confidence)) => AnswerStatus::answered(answer, confidence, Readout::Native),
        Err(reason) => AnswerStatus::unavailable(reason),
    }
}

type Read = std::result::Result<(Answer, Confidence), String>;

fn read_predicate(answer: &Value) -> Read {
    let probability = answer
        .get("probability")
        .and_then(Value::as_f64)
        .ok_or_else(|| "the predicate answer has no `probability`".to_string())?;
    let answer = Answer::binary(probability).map_err(|error| error.message)?;
    let confidence = Confidence::new(
        answer.max_probability().unwrap_or_default(),
        ConfidenceKind::MaxProbability,
    );
    Ok((answer, confidence))
}

fn read_choice(options: &[ChoiceKey], answer: &Value) -> Read {
    let mut reported = ReportedProbabilities::new(options.len());
    for entry in reported_probabilities(answer)? {
        let value = entry.get("value");
        let key = value.map_or_else(|| "null".to_string(), Value::to_string);
        let index = options
            .iter()
            .position(|option| matches_choice(option, value))
            .unwrap_or(options.len());
        reported.set(index, probability_of(entry)?, &key)?;
    }
    with_confidence(Answer::choice(reported.finish()?), answer)
}

/// Each probability goes to the level of its `label`, else of its `value`, the level's index.
fn read_score(levels: &[ScoreLevel], answer: &Value) -> Read {
    let mut reported = ReportedProbabilities::new(levels.len());
    for entry in reported_probabilities(answer)? {
        let by_label = entry
            .get("label")
            .and_then(Value::as_str)
            .and_then(|label| levels.iter().position(|level| level.label == label));
        let by_index = || {
            entry
                .get("value")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
                .filter(|index| *index < levels.len())
        };
        let index = by_label.or_else(by_index).unwrap_or(levels.len());
        reported.set(index, probability_of(entry)?, &entry.to_string())?;
    }
    with_confidence(Answer::score(reported.finish()?), answer)
}

/// An extension answer as the API gave it, with its `confidence`; 0 when it reports none.
fn read_extension(answer: &Value) -> (Answer, Confidence) {
    let confidence = answer.get("confidence").and_then(Value::as_f64).unwrap_or_default();
    (
        Answer::extension(answer.clone()),
        Confidence::new(confidence, ConfidenceKind::ProviderDefined),
    )
}

fn reported_probabilities(answer: &Value) -> std::result::Result<&Vec<Value>, String> {
    answer
        .get("probabilities")
        .and_then(Value::as_array)
        .ok_or_else(|| "the answer has no `probabilities` list".to_string())
}

fn probability_of(entry: &Value) -> std::result::Result<f64, String> {
    entry
        .get("probability")
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("the probability entry {entry} has no numeric `probability`"))
}

/// The answer with the provider's `confidence`, which the API documents on every choice and
/// score answer; one kind per question kind, so a threshold never compares two measures.
fn with_confidence(answer: Result<Answer>, reported: &Value) -> Read {
    let answer = answer.map_err(|error| error.message)?;
    let value = reported.get("confidence").and_then(Value::as_f64).ok_or_else(|| {
        "the answer has no numeric `confidence`, which OpenAI Decisions documents on every \
         choice and score answer"
            .to_string()
    })?;
    Ok((answer, Confidence::new(value, ConfidenceKind::ProviderDefined)))
}

/// The spend hold: the request's input-token bound, priced at the rate card's highest input
/// rate; output tokens are free on this endpoint. Unpriced when the bound is unknown.
fn usage_call(model: &str, prompt_bound: Option<u64>) -> UsageCall {
    let call = UsageCall::new(SPEND_VENDOR, model);
    let Some(tokens) = prompt_bound else {
        return call;
    };
    let call = call.with_units(UsageVector::new().with(UsageUnit::InputTokens, tokens));
    let bound = PricingCatalog::standard()
        .rate_card(Some(OPENAI_DECISIONS_PROVIDER), model)
        .and_then(|card| card.max_cost_usd(tokens, 0, &PriceContext::new()))
        .and_then(adk_core::usd_to_micro_usd);
    match bound {
        // One micro-USD over the bound absorbs rounding between the bound and the billed cost.
        Some(micro_usd) => call.with_max_cost_micro_usd(micro_usd.saturating_add(1)),
        None => call,
    }
}

/// An HTTP error answer as an `AdkError`, with the status, the request id, the provider's error
/// code and any `Retry-After`.
async fn api_error(
    response: reqwest::Response,
    status: u16,
    request_id: Option<String>,
) -> AdkError {
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_retry_after);
    let body = response.text().await.unwrap_or_default();
    let parsed = serde_json::from_str::<Value>(&body).ok();
    // A safety stop (`misalignment_policy_violation`, `cyber_policy`) is final: never retried,
    // never failed over.
    if let Some(policy) = ["/error/code", "/error/type"]
        .into_iter()
        .filter_map(|pointer| parsed.as_ref()?.pointer(pointer)?.as_str())
        .find(|code| POLICY_STOP_CODES.contains(code))
    {
        let error = AdkError::policy_stop(
            OPENAI_DECISIONS_PROVIDER,
            policy,
            format!(
                "OpenAI Decisions stopped the request under its {policy} safety policy; a policy \
                 stop is final, so review the request with an operator before sending it again"
            ),
        )
        .with_upstream_status(status);
        let error = match request_id {
            Some(request_id) => error.with_request_id(request_id),
            None => error,
        };
        return crate::error_metadata::with_code(error, Some(policy));
    }
    // OpenAI answers HTTP 429 both for a rate limit and for an account with no credit.
    let quota_exhausted = crate::error_metadata::body_reports_exhausted_quota(&body);
    let message = parsed
        .as_ref()
        .and_then(|body| body.pointer("/error/message").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| adk_core::upstream_excerpt(&body).to_string());
    let mut error = AdkError::new(
        ErrorComponent::Model,
        category_for_status_code(status),
        if quota_exhausted {
            "model.openai_decisions.quota_exhausted"
        } else {
            "model.openai_decisions.api_error"
        },
        format!(
            "OpenAI Decisions API error (HTTP {status}): {}",
            adk_core::upstream_excerpt(&message)
        ),
    )
    .with_upstream_status(status)
    .with_provider(OPENAI_DECISIONS_PROVIDER);
    if let Some(request_id) = request_id {
        error = error.with_request_id(request_id);
    }
    let error = crate::error_metadata::classify_quota(error, quota_exhausted);
    with_retry_after(crate::error_metadata::from_body(error, &body), retry_after)
}

/// A successful HTTP answer whose body cannot be read; never retried, since it may be billed.
fn response_error(message: String, request_id: Option<&str>) -> AdkError {
    let error = AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Internal,
        "model.openai_decisions.parse",
        message,
    )
    .with_provider(OPENAI_DECISIONS_PROVIDER);
    match request_id {
        Some(request_id) => error.with_request_id(request_id),
        None => error,
    }
}

fn invalid_extension(message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::InvalidInput,
        INVALID_EXTENSION_CODE,
        message,
    )
    .with_provider(OPENAI_DECISIONS_PROVIDER)
}

fn unsupported_input(message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::InvalidInput,
        DECISION_PROFILE_CODE,
        message,
    )
    .with_provider(OPENAI_DECISIONS_PROVIDER)
}

fn unsupported_media(mime_type: &str) -> AdkError {
    unsupported_input(format!(
        "the decision request's state carries `{mime_type}` data and OpenAI Decisions takes \
         text and images only; audio, video and documents are not accepted"
    ))
}

fn is_image(mime_type: &str) -> bool {
    starts_with_ignore_case(mime_type, "image/")
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Refuses a string `field` of `body` longer than the API accepts.
fn check_length(body: &Map<String, Value>, field: &str, max_chars: usize) -> Result<()> {
    match body.get(field).and_then(Value::as_str) {
        Some(value) if value.chars().count() > max_chars => Err(unsupported_input(format!(
            "`{field}` is {} characters and OpenAI Decisions accepts at most {max_chars}; \
             shorten it",
            value.chars().count()
        ))),
        Some(_) | None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn choice_question(options: &[&str]) -> NamedQuestion {
        NamedQuestion::new("route", "Which queue?", QuestionKind::choice(options.iter().copied()))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        /// Reported probabilities land on their options in request order, whatever order the
        /// API lists them in, and sum to 1.
        #[test]
        fn choice_probabilities_follow_request_order(
            weights in proptest::collection::vec(0.001f64..1.0, 2..12),
            rotation in 0usize..12,
        ) {
            let options: Vec<String> =
                (0..weights.len()).map(|index| format!("option-{index}")).collect();
            let names: Vec<&str> = options.iter().map(String::as_str).collect();
            let question = choice_question(&names);
            let total: f64 = weights.iter().sum();
            let mut reported: Vec<Value> = options
                .iter()
                .zip(&weights)
                .map(|(value, weight)| json!({ "value": value, "probability": weight / total }))
                .collect();
            reported.rotate_left(rotation % weights.len());
            let status = read_answer(
                &question,
                &json!({
                    "type": "choice",
                    "name": "route",
                    "confidence": 0.5,
                    "probabilities": reported
                }),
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
            let reported: Vec<Value> = options
                .iter()
                .zip(&weights)
                .enumerate()
                .filter(|(index, _)| *index != dropped)
                .map(|(_, (value, weight))| json!({ "value": value, "probability": weight / total }))
                .collect();
            let status = read_answer(
                &choice_question(&names),
                &json!({ "type": "choice", "confidence": 0.9, "probabilities": reported }),
            );
            prop_assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
        }
    }

    #[test]
    fn a_predicate_answer_reads_its_probability() {
        let question = NamedQuestion::new("damaged", "Damaged?", QuestionKind::binary());
        let status = read_answer(
            &question,
            &json!({ "type": "predicate", "name": "damaged", "probability": 0.25 }),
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
    fn an_answer_of_the_wrong_type_is_unavailable() {
        let status = read_answer(
            &choice_question(&["a", "b"]),
            &json!({ "type": "predicate", "name": "route", "probability": 0.5 }),
        );
        assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
    }

    #[test]
    fn a_probability_for_an_unknown_option_is_unavailable() {
        let status = read_answer(
            &choice_question(&["a", "b"]),
            &json!({ "type": "choice", "probabilities": [{ "value": "c", "probability": 1.0 }] }),
        );
        assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
    }

    #[test]
    fn partial_inflated_and_repeated_distributions_are_unavailable() {
        let question = choice_question(&["billing", "technical", "other"]);
        for probabilities in [
            json!([{ "value": "billing", "probability": 0.3 }, { "value": "technical", "probability": 0.2 }]),
            json!([
                { "value": "billing", "probability": 0.6 },
                { "value": "technical", "probability": 0.6 },
                { "value": "other", "probability": 0.6 }
            ]),
            json!([
                { "value": "billing", "probability": 0.5 },
                { "value": "billing", "probability": 0.5 },
                { "value": "other", "probability": 0.0 }
            ]),
        ] {
            let status = read_answer(
                &question,
                &json!({ "type": "choice", "confidence": 0.9, "probabilities": probabilities }),
            );
            assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
        }
    }

    #[test]
    fn a_score_missing_a_level_is_unavailable() {
        let question = NamedQuestion::new(
            "frustration",
            "How frustrated?",
            QuestionKind::score(["calm", "annoyed", "angry"]),
        );
        let status = read_answer(
            &question,
            &json!({
                "type": "score",
                "confidence": 0.6,
                "probabilities": [
                    { "label": "calm", "value": 0, "probability": 0.26 },
                    { "label": "annoyed", "value": 1, "probability": 0.74 }
                ]
            }),
        );
        assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
    }

    #[test]
    fn choice_and_score_confidence_is_always_provider_defined() {
        let question = choice_question(&["a", "b"]);
        let probabilities =
            json!([{ "value": "a", "probability": 0.93 }, { "value": "b", "probability": 0.07 }]);
        let status = read_answer(
            &question,
            &json!({ "type": "choice", "confidence": 0.91, "probabilities": probabilities }),
        );
        assert_eq!(
            status,
            AnswerStatus::answered(
                Answer::choice(vec![0.93, 0.07]).unwrap(),
                Confidence::new(0.91, ConfidenceKind::ProviderDefined),
                Readout::Native,
            )
        );
        // Without the documented `confidence` there is no measure of the same kind to report.
        let status =
            read_answer(&question, &json!({ "type": "choice", "probabilities": probabilities }));
        assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
    }

    #[test]
    fn predicate_instructions_carry_the_described_outcomes() {
        assert_eq!(
            predicate_instructions("Damaged?", Some("the item is broken"), Some(" ")),
            "Damaged?\nTrue means: the item is broken"
        );
    }

    #[test]
    fn usage_reads_cache_reads_and_writes() {
        let usage = usage_metadata(&json!({
            "model": "gpt-6-luna",
            "usage": {
                "input_tokens": 10_000,
                "input_tokens_details": { "cached_tokens": 2_000, "cache_write_tokens": 1_000 },
                "output_tokens": 0,
                "output_tokens_details": { "reasoning_tokens": 0 },
                "total_tokens": 10_000
            }
        }))
        .unwrap();
        assert_eq!(
            (
                usage.prompt_token_count,
                usage.cache_read_input_token_count,
                usage.cache_creation_input_token_count,
                usage.total_token_count,
            ),
            (10_000, Some(2_000), Some(1_000), 10_000)
        );
    }
}
