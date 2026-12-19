//! Decision backends for System One servers, vLLM, and any OpenAI-compatible chat endpoint that
//! returns log probabilities.
//!
//! | Backend | Endpoint | Readout | Confidence |
//! |---|---|---|---|
//! | [`SystemOneDecisionModel::new`] | `POST {base}/systemone`: `state`, positional base64 `images`, questions keyed by name | `Native` unless set | [`ConfidenceKind::NormalizedEntropy`] |
//! | [`SystemOneDecisionModel::vllm_decisions`] | vLLM's `POST {base}/decisions` in the OpenAI Decisions shape, text only, 1–64 questions | `LogprobReadout` unless set | [`ConfidenceKind::NormalizedEntropy`] |
//! | [`LogprobDecisionModel`] | `POST {base}/chat/completions` with `logprobs` and `top_logprobs`, one call per question | `LogprobReadout` | [`ConfidenceKind::ProviderDefined`]: the top label's share times the label mass |
//!
//! How [`SystemOneDecisionModel`] maps a [`DecisionRequest`]:
//!
//! | Neutral | System One | vLLM `/v1/decisions` |
//! |---|---|---|
//! | `QuestionKind::Binary` | `noul`, with `criteria {"true", "false"}` when described | `predicate`; the descriptions are appended to its `instructions` |
//! | `QuestionKind::Choice` | `choice`, `criteria {option: description or null}`; text options only | `choice`, `choices [{value, description}]` |
//! | `QuestionKind::Score` | `score`, `criteria [description, or label]`, lowest first | `score`, `levels [{label, description}]` |
//! | `QuestionKind::Extension` for `systemone` | its body under the question's name, `instructions` added when absent; answered with `Answer::Extension` | not sent; `Unavailable` |
//! | State text | `state` | `input` |
//! | State images | `images`, base64, in order, when the profile accepts images | refused |
//! | `DecisionRequest::instructions` | prefixed to every question's `instructions` | the same |
//! | `DecisionOptions::extensions["systemone"]` or `["vllm"]` | top-level request fields, such as `keep_alive` | the same |
//! | HTTP 501 | every question `Unavailable` | the same |
//! | A question the response does not answer | `Unavailable` | the same |
//! | A `refusal` answer | `Unavailable`, since System One signals refusal by omission and the profile declares none, unless [`with_profile`](SystemOneDecisionModel::with_profile) declares per-question refusal | `Refused` |
//! | Choice probabilities | keyed by option | `[{value, probability}]` |
//! | Score probabilities | keyed by zero-based level index, `"0"` lowest | `[{label, value, probability}]`, `value` the zero-based level index |
//! | A successful response with no `answers` object or list, or not JSON | `model.systemone.response`, the call committed and its receipt attached | the same |
//!
//! A choice or score answer gives every option or level one probability, summing to 1 within
//! 0.01; one with a missing, unknown or repeated entry, or a sum further off, is `Unavailable`,
//! never renormalised, so a one-based server's scores are refused, not shifted.
//!
//! A binary, choice or score confidence is `1 - H(p) / ln(N)` over the answer's normalised
//! probabilities ([`ConfidenceKind::NormalizedEntropy`]), the System One definition, so the two
//! endpoints report the same measure. An extension answer keeps its `confidence`, else 0, as
//! [`ConfidenceKind::ProviderDefined`]; 0 means the server reported none. Neither endpoint
//! caches, takes an end-user identifier or offers priority processing, so
//! `DecisionOptions::cache_key`, `end_user` and `priority` are not sent. Each attempt is bounded
//! from sending to the last byte of the reply, 60 seconds unless `with_request_timeout` sets
//! another, and an HTTP error whose `code` or `type` is `misalignment_policy_violation` or
//! `cyber_policy` is a policy stop ([`AdkError::is_policy_stop`]).
//!
//! # Example
//!
//! ```rust,no_run
//! use adk_core::{DecisionModel, DecisionRequest, NamedQuestion, Part, QuestionKind};
//! use adk_model::SystemOneDecisionModel;
//!
//! # async fn demo() -> adk_core::Result<()> {
//! let model = SystemOneDecisionModel::new("http://localhost:8000/v1", "jev-1.16")?;
//! let request = DecisionRequest::new("")
//!     .with_state(Part::text_part("The export button does nothing since the update."))
//!     .with_question(NamedQuestion::new(
//!         "team",
//!         "Which team should answer the ticket?",
//!         QuestionKind::choice(["billing", "support"]),
//!     ));
//! let response = model.decide(request).await?;
//! assert_eq!(response.answers[0].name, "team");
//! # Ok(())
//! # }
//! ```

mod logprob;

pub use logprob::{LOGPROB_LABEL_TOKENS_CODE, LabelStyle, LogprobDecisionModel};

use std::fmt;
use std::time::Duration;

use adk_core::{
    AdkError, Answer, AnswerStatus, ChoiceKey, Confidence, ConfidenceKind, DECISION_PROFILE_CODE,
    DecisionModel, DecisionOutcome, DecisionProfile, DecisionRequest, DecisionResponse,
    ErrorCategory, ErrorComponent, MeteredUsage, ModalityUsage, NamedAnswer, NamedQuestion, Part,
    QuestionKind, Readout, Receipt, Result, UsageCall, UsageUnit, UsageVector,
};
use async_trait::async_trait;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::decision_answers::{ReportedProbabilities, with_receipt};
use crate::http_timeouts::DECISION_REQUEST_TIMEOUT;
use crate::retry::{
    POLICY_STOP_CODES, RetryConfig, category_for_status_code, execute_with_retry,
    is_retryable_model_error, parse_retry_after, with_retry_after,
};

/// Provider key of System One extension questions and request fields.
const SYSTEM_ONE: &str = "systemone";

/// The wire protocol a [`SystemOneDecisionModel`] speaks.
///
/// # Example
///
/// ```rust
/// use adk_model::SystemOneEndpoint;
///
/// assert_eq!(SystemOneEndpoint::SystemOne.provider(), "systemone");
/// assert_eq!(SystemOneEndpoint::VllmDecisions.provider(), "vllm");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SystemOneEndpoint {
    /// `POST /v1/systemone`: shared `state`, positional base64 `images`, and questions and answers
    /// keyed by name. Served by TypeSafe, Ollama, OpenRouter, Cloudflare, vLLM and other System
    /// One servers.
    SystemOne,
    /// vLLM's `POST /v1/decisions`: the OpenAI Decisions shape, text only, 1–64 questions. vLLM
    /// needs `--logprobs-mode raw_logprobs` or `processed_logprobs`.
    VllmDecisions,
}

impl SystemOneEndpoint {
    /// The provider name receipts, errors and spend keys carry: `systemone` or `vllm`. It is
    /// also the key of the request's `DecisionOptions::extensions` entry.
    pub fn provider(self) -> &'static str {
        match self {
            Self::SystemOne => SYSTEM_ONE,
            Self::VllmDecisions => "vllm",
        }
    }
}

/// A [`DecisionModel`] over a System One server (`POST /v1/systemone`) or vLLM's
/// `POST /v1/decisions`.
///
/// The model given at construction answers requests whose `model` is empty. The profile
/// defaults to 64 questions, 255 options and 10 score levels, text state only;
/// [`with_profile`](Self::with_profile) sets the limits and readout of a particular server.
/// The [module documentation](self) lists how each part of a request is sent.
///
/// # Example
///
/// ```rust
/// use adk_core::{DecisionModel, DecisionProfile, Readout};
/// use adk_model::SystemOneDecisionModel;
///
/// let clef = SystemOneDecisionModel::new("https://decisions.example.com/v1", "clef")?
///     .with_api_key("secret")
///     .with_profile(DecisionProfile::new(Readout::Native).with_max_questions(128).with_image_state(true));
/// assert_eq!(clef.profile().max_questions, 128);
///
/// let vllm = SystemOneDecisionModel::vllm_decisions("http://localhost:8000/v1", "Qwen/Qwen3.5-9B")?;
/// assert_eq!(vllm.name(), "vllm-decisions");
/// assert_eq!(vllm.profile().readout, Readout::LogprobReadout);
/// # Ok::<(), adk_core::AdkError>(())
/// ```
pub struct SystemOneDecisionModel {
    client: reqwest::Client,
    endpoint: SystemOneEndpoint,
    url: String,
    model: String,
    api_key: Option<String>,
    profile: DecisionProfile,
    retry_config: RetryConfig,
    request_timeout: Duration,
}

impl fmt::Debug for SystemOneDecisionModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SystemOneDecisionModel")
            .field("endpoint", &self.endpoint)
            .field("url", &self.url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("profile", &self.profile)
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

impl SystemOneDecisionModel {
    /// A backend for the System One server at `base_url`, such as `http://localhost:8000/v1`,
    /// that posts to `{base_url}/systemone` and answers with `model` by default.
    ///
    /// The readout is [`Readout::Native`]: a decision model's own probabilities. Set
    /// [`Readout::LogprobReadout`] with [`with_profile`](Self::with_profile) for a generation
    /// model a vLLM server reads through label tokens.
    ///
    /// # Errors
    ///
    /// `Internal` with code `model.systemone.client` when the HTTP client cannot be built.
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Result<Self> {
        Self::build(SystemOneEndpoint::SystemOne, &base_url.into(), model.into())
    }

    /// A backend for vLLM's text-only decisions endpoint at `base_url`, such as
    /// `http://localhost:8000/v1`, that posts to `{base_url}/decisions` and answers with `model`
    /// by default.
    ///
    /// The readout is [`Readout::LogprobReadout`], vLLM's label-token softmax over a generation
    /// model, and the profile declares per-question refusal, since the wire shape carries
    /// `refusal` answers.
    ///
    /// # Errors
    ///
    /// `Internal` with code `model.systemone.client` when the HTTP client cannot be built.
    pub fn vllm_decisions(base_url: impl Into<String>, model: impl Into<String>) -> Result<Self> {
        Self::build(SystemOneEndpoint::VllmDecisions, &base_url.into(), model.into())
    }

    fn build(endpoint: SystemOneEndpoint, base_url: &str, model: String) -> Result<Self> {
        let timeouts = crate::HttpTimeouts::default();
        let client = reqwest::Client::builder()
            .connect_timeout(timeouts.connect)
            .read_timeout(timeouts.idle)
            .build()
            .map_err(|error| {
                AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::Internal,
                    "model.systemone.client",
                    format!("failed to build the HTTP client of the decision backend: {error}"),
                )
                .with_provider(endpoint.provider())
            })?;
        let limits = |readout| {
            DecisionProfile::new(readout)
                .with_max_questions(64)
                .with_max_choices(255)
                .with_max_score_levels(10)
        };
        let (path, profile) = match endpoint {
            SystemOneEndpoint::SystemOne => ("systemone", limits(Readout::Native)),
            SystemOneEndpoint::VllmDecisions => {
                ("decisions", limits(Readout::LogprobReadout).with_per_question_refusal(true))
            }
        };
        Ok(Self {
            client,
            endpoint,
            url: format!("{}/{path}", base_url.trim_end_matches('/')),
            model,
            api_key: None,
            profile,
            retry_config: RetryConfig::default(),
            request_timeout: DECISION_REQUEST_TIMEOUT,
        })
    }

    /// Sends `key` as a bearer token on every request.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Posts to `url` instead of `{base_url}/systemone` or `{base_url}/decisions`, for a gateway
    /// that serves the protocol at another path.
    pub fn with_endpoint_url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();
        self
    }

    /// Replaces the profile: the server's limits, whether it takes images, and the readout its
    /// model produces.
    pub fn with_profile(mut self, profile: DecisionProfile) -> Self {
        self.profile = profile;
        self
    }

    /// Replaces the retry policy for transient HTTP failures.
    pub fn with_retry_config(mut self, retry_config: RetryConfig) -> Self {
        self.retry_config = retry_config;
        self
    }

    /// Bounds each attempt, from sending the request to reading the last byte of the reply;
    /// 60 seconds by default. An attempt that runs out fails with [`ErrorCategory::Timeout`]
    /// and is retried under the retry policy.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::time::Duration;
    ///
    /// use adk_model::SystemOneDecisionModel;
    ///
    /// let model = SystemOneDecisionModel::new("http://localhost:8000/v1", "jev-1.16")?
    ///     .with_request_timeout(Duration::from_secs(5));
    /// # Ok::<(), adk_core::AdkError>(())
    /// ```
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }
}

#[async_trait]
impl DecisionModel for SystemOneDecisionModel {
    fn name(&self) -> &str {
        match self.endpoint {
            SystemOneEndpoint::SystemOne => SYSTEM_ONE,
            SystemOneEndpoint::VllmDecisions => "vllm-decisions",
        }
    }

    fn profile(&self) -> DecisionProfile {
        self.profile.clone()
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        self.profile.check(&request)?;
        let provider = self.endpoint.provider();
        let model =
            if request.model.is_empty() { self.model.clone() } else { request.model.clone() };
        let (shared, _) = split_parts(&request.instructions, provider, false)?;
        let takes_images = self.endpoint == SystemOneEndpoint::SystemOne;
        let (state, images) = split_parts(&request.state, provider, takes_images)?;
        let (mut body, skipped) = match self.endpoint {
            SystemOneEndpoint::SystemOne => {
                system_one_body(&request, &model, &shared, state, images)?
            }
            SystemOneEndpoint::VllmDecisions => decisions_body(&request, &model, &shared, state),
        };
        if let Some(fields) = request.options.extensions.get(provider) {
            let Some(fields) = fields.as_object() else {
                return Err(extension_error(
                    provider,
                    format!(
                        "the `{provider}` extension of the decision options is not a JSON \
                         object; give its request fields as an object"
                    ),
                ));
            };
            for (key, value) in fields {
                if body.contains_key(key) {
                    return Err(extension_error(
                        provider,
                        format!(
                            "the `{provider}` extension sets `{key}`, which the decision backend \
                         builds from the request; set it through the request instead"
                        ),
                    ));
                }
                body.insert(key.clone(), value.clone());
            }
        }
        let options = &request.options;
        if options.cache_key.is_some() || options.end_user.is_some() || options.priority {
            tracing::debug!(
                decision.provider = provider,
                "cache key, end user and priority have no field on this endpoint and are not sent"
            );
        }
        let digest = request.input_digest();
        if skipped.iter().all(Option::is_some) {
            let answers = request
                .questions
                .iter()
                .zip(skipped)
                .map(|(question, reason)| {
                    NamedAnswer::new(
                        question.name.clone(),
                        AnswerStatus::unavailable(reason.unwrap_or_default()),
                    )
                })
                .collect();
            let receipt = Receipt::new(&model, digest).with_provider(provider);
            return Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt));
        }
        let request_id_header = match self.endpoint {
            SystemOneEndpoint::SystemOne => "x-inference-id",
            SystemOneEndpoint::VllmDecisions => "x-request-id",
        };
        let body = Value::Object(body);
        let call = UsageCall::new(provider, model.clone());
        let metered = |receipt: &Receipt| {
            let units = UsageVector::new()
                .with(UsageUnit::InputTokens, receipt.usage.input_text)
                .with(UsageUnit::OutputTokens, receipt.usage.output_text);
            let usage = MeteredUsage::new(units).with_receipt(receipt.clone());
            match receipt.cost_micro_usd {
                Some(cost) => usage.with_cost_micro_usd(cost),
                None => usage,
            }
        };
        adk_core::meter_usage(call, async {
            let posted = execute_with_retry(&self.retry_config, is_retryable_model_error, || {
                post_json(
                    &self.client,
                    &self.url,
                    self.api_key.as_deref(),
                    &body,
                    provider,
                    request_id_header,
                    self.request_timeout,
                )
            })
            .await;
            let mut receipt = Receipt::new(&model, digest).with_provider(provider);
            let answers = match posted {
                // The server answered, so the call may be billed: a reply that cannot be read is
                // committed with its receipt, not released.
                Ok(Posted { body: Err(error), request_id }) => {
                    if let Some(id) = request_id {
                        receipt = receipt.with_request_id(id);
                    }
                    return Ok((Err(with_receipt(error, &receipt)), metered(&receipt)));
                }
                Ok(Posted { body: Ok(text), request_id }) => {
                    if let Some(id) = request_id {
                        receipt = receipt.with_request_id(id);
                    }
                    let response = match serde_json::from_str::<WireResponse>(&text) {
                        Ok(response) => response,
                        Err(error) => {
                            let error =
                                response_error(provider, adk_core::json_error_summary(&error));
                            return Ok((Err(with_receipt(error, &receipt)), metered(&receipt)));
                        }
                    };
                    let mut usage = ModalityUsage::default();
                    if let Some(wire) = &response.usage {
                        usage.input_text = wire.input_tokens.unwrap_or(0);
                        usage.output_text = wire.output_tokens.unwrap_or(0);
                        usage.cache_read = wire
                            .input_tokens_details
                            .as_ref()
                            .and_then(|details| details.cached_tokens)
                            .unwrap_or(0);
                    }
                    receipt = receipt.with_usage(usage);
                    if let Some(served) = response.model.filter(|served| !served.is_empty()) {
                        receipt = receipt.with_served_model(served);
                    }
                    if !(response.answers.is_object() || response.answers.is_array()) {
                        let error = response_error(
                            provider,
                            "it has no `answers` object or list; the server may have answered \
                             an error with a success status",
                        );
                        return Ok((Err(with_receipt(error, &receipt)), metered(&receipt)));
                    }
                    read_answers(&request, &skipped, &response.answers, &self.profile)
                }
                // vLLM answers 501 for a model it cannot read decisions from; nothing ran.
                Err(error) if error.details.upstream_status_code == Some(501) => {
                    receipt = receipt.with_cost_micro_usd(0);
                    let reason =
                        format!("the server does not answer decisions for this model: {error}");
                    request
                        .questions
                        .iter()
                        .map(|question| {
                            NamedAnswer::new(
                                question.name.clone(),
                                AnswerStatus::unavailable(reason.clone()),
                            )
                        })
                        .collect()
                }
                Err(error) => return Err(error),
            };
            let usage = metered(&receipt);
            Ok((Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt)), usage))
        })
        .await?
    }
}

/// A request body and, per question, why it was not sent (`None` when it was).
type BodyAndSkips = (Map<String, Value>, Vec<Option<String>>);

/// A System One request: `state`, `images` when any, and questions keyed by name. Returns the
/// body and, per question, why it was not sent (`None` when it was).
fn system_one_body(
    request: &DecisionRequest,
    model: &str,
    shared: &str,
    state: String,
    images: Vec<String>,
) -> Result<BodyAndSkips> {
    let mut questions = Map::new();
    let mut skipped = Vec::with_capacity(request.questions.len());
    for question in &request.questions {
        let name = &question.name;
        let instructions = with_shared(shared, &question.text);
        let wire = match &question.kind {
            QuestionKind::Binary { true_description, false_description, .. } => {
                let mut criteria = Map::new();
                if let Some(text) = true_description {
                    criteria.insert("true".to_string(), json!(text));
                }
                if let Some(text) = false_description {
                    criteria.insert("false".to_string(), json!(text));
                }
                let mut wire = json!({ "type": "noul", "instructions": instructions });
                if !criteria.is_empty() {
                    wire["criteria"] = Value::Object(criteria);
                }
                Ok(wire)
            }
            QuestionKind::Choice { options, descriptions, .. } => {
                let mut criteria = Map::new();
                for (index, option) in options.iter().enumerate() {
                    let ChoiceKey::Text(key) = option else {
                        return Err(AdkError::new(
                            ErrorComponent::Model,
                            ErrorCategory::InvalidInput,
                            DECISION_PROFILE_CODE,
                            format!(
                                "question `{name}` offers the boolean option `{option}` and System \
                                 One takes text option keys only; use text options such as `yes` \
                                 and `no`"
                            ),
                        ));
                    };
                    let description = descriptions
                        .get(index)
                        .and_then(Option::as_deref)
                        .filter(|description| !description.is_empty());
                    criteria.insert(key.clone(), description.map_or(Value::Null, |d| json!(d)));
                }
                Ok(json!({ "type": "choice", "instructions": instructions, "criteria": criteria }))
            }
            QuestionKind::Score { levels, .. } => {
                let criteria: Vec<&str> = levels
                    .iter()
                    .map(|level| {
                        level
                            .description
                            .as_deref()
                            .filter(|description| !description.is_empty())
                            .unwrap_or(&level.label)
                    })
                    .collect();
                Ok(json!({ "type": "score", "instructions": instructions, "criteria": criteria }))
            }
            QuestionKind::Extension { provider, body, .. } if provider.as_str() == SYSTEM_ONE => {
                let mut wire = body.clone();
                if let Some(object) = wire.as_object_mut() {
                    object.entry("instructions").or_insert_with(|| json!(instructions));
                }
                Ok(wire)
            }
            QuestionKind::Extension { provider, .. } => Err(format!(
                "question `{name}` is an extension question for `{provider}`; System One takes \
                 extension questions for `{SYSTEM_ONE}` only"
            )),
            _ => Err(format!("question `{name}` is of a kind System One does not take")),
        };
        match wire {
            Ok(wire) => {
                questions.insert(name.clone(), wire);
                skipped.push(None);
            }
            Err(reason) => skipped.push(Some(reason)),
        }
    }
    let mut body = Map::new();
    body.insert("model".to_string(), json!(model));
    body.insert("state".to_string(), json!(state));
    if !images.is_empty() {
        body.insert("images".to_string(), json!(images));
    }
    body.insert("questions".to_string(), Value::Object(questions));
    Ok((body, skipped))
}

/// A vLLM decisions request in the OpenAI Decisions shape: `input` and a question array. Returns
/// the body and, per question, why it was not sent (`None` when it was).
fn decisions_body(
    request: &DecisionRequest,
    model: &str,
    shared: &str,
    input: String,
) -> (Map<String, Value>, Vec<Option<String>>) {
    let mut questions = Vec::with_capacity(request.questions.len());
    let mut skipped = Vec::with_capacity(request.questions.len());
    for question in &request.questions {
        let name = &question.name;
        let mut instructions = with_shared(shared, &question.text);
        let wire = match &question.kind {
            QuestionKind::Binary { true_description, false_description, .. } => {
                // The predicate takes no criteria, so the descriptions travel in the instructions.
                if let Some(text) = true_description {
                    instructions.push_str(&format!("\nTrue means: {text}"));
                }
                if let Some(text) = false_description {
                    instructions.push_str(&format!("\nFalse means: {text}"));
                }
                Some(json!({ "type": "predicate", "name": name, "instructions": instructions }))
            }
            QuestionKind::Choice { options, descriptions, .. } => {
                let choices: Vec<Value> = options
                    .iter()
                    .enumerate()
                    .map(|(index, option)| {
                        let mut choice = json!({ "value": option });
                        if let Some(description) = descriptions
                            .get(index)
                            .and_then(Option::as_deref)
                            .filter(|description| !description.is_empty())
                        {
                            choice["description"] = json!(description);
                        }
                        choice
                    })
                    .collect();
                Some(json!({
                    "type": "choice",
                    "name": name,
                    "instructions": instructions,
                    "choices": choices,
                }))
            }
            QuestionKind::Score { levels, .. } => {
                let levels: Vec<Value> = levels
                    .iter()
                    .map(|level| {
                        let mut wire = json!({ "label": level.label });
                        if let Some(description) = level
                            .description
                            .as_deref()
                            .filter(|description| !description.is_empty())
                        {
                            wire["description"] = json!(description);
                        }
                        wire
                    })
                    .collect();
                Some(json!({
                    "type": "score",
                    "name": name,
                    "instructions": instructions,
                    "levels": levels,
                }))
            }
            _ => None,
        };
        match wire {
            Some(wire) => {
                questions.push(wire);
                skipped.push(None);
            }
            None => skipped.push(Some(format!(
                "question `{name}` is of a kind vLLM's decisions endpoint does not take; it takes \
                 binary, choice and score questions"
            ))),
        }
    }
    let mut body = Map::new();
    body.insert("model".to_string(), json!(model));
    body.insert("input".to_string(), json!(input));
    body.insert("questions".to_string(), Value::Array(questions));
    (body, skipped)
}

/// One answer per question, in request order, from a response's answers: an object keyed by
/// name (System One) or an array of answers carrying `name` (vLLM decisions).
fn read_answers(
    request: &DecisionRequest,
    skipped: &[Option<String>],
    answers: &Value,
    profile: &DecisionProfile,
) -> Vec<NamedAnswer> {
    request
        .questions
        .iter()
        .zip(skipped)
        .map(|(question, skipped)| {
            let name = question.name.as_str();
            let answer = match answers {
                Value::Object(answers) => answers.get(name),
                Value::Array(answers) => answers
                    .iter()
                    .find(|answer| answer.get("name").and_then(Value::as_str) == Some(name)),
                _ => None,
            };
            let status = match (skipped, answer) {
                (Some(reason), _) => AnswerStatus::unavailable(reason.clone()),
                (None, None) => {
                    AnswerStatus::unavailable(format!("the server returned no answer to `{name}`"))
                }
                (None, Some(answer)) => read_answer(question, answer, profile),
            };
            NamedAnswer::new(name, status)
        })
        .collect()
}

/// Reads one answer by its question's kind. An answer whose probabilities leave out an option or
/// level, name one the question does not have, or do not sum to 1 is `Unavailable`.
fn read_answer(
    question: &NamedQuestion,
    answer: &Value,
    profile: &DecisionProfile,
) -> AnswerStatus {
    let readout = profile.readout;
    if answer.get("type").and_then(Value::as_str) == Some("refusal") {
        // A refusal is only an answer status the profile declares; otherwise it is no answer.
        return if profile.per_question_refusal {
            AnswerStatus::refused("the model declined to answer this question")
        } else {
            AnswerStatus::unavailable(
                "the server refused this question, and the backend's profile declares no \
                 per-question refusal",
            )
        };
    }
    let probabilities = answer.get("probabilities");
    let read = match &question.kind {
        QuestionKind::Binary { .. } => answer
            .get("noul")
            .or_else(|| answer.get("probability"))
            .and_then(Value::as_f64)
            .ok_or_else(|| "the answer carries no probability".to_string())
            .and_then(|p_true| Answer::binary(p_true).map_err(|error| error.message)),
        QuestionKind::Choice { options, .. } => {
            // Each entry goes to the option its key (System One) or `value` (vLLM) names.
            let index_of = |key: &Value| {
                options
                    .iter()
                    .position(|option| {
                        serde_json::to_value(option).is_ok_and(|value| &value == key)
                            || key.as_str() == Some(option.to_string().as_str())
                    })
                    .unwrap_or(options.len())
            };
            reported(probabilities, options.len(), |key, entry| match entry {
                Some(entry) => index_of(entry.get("value").unwrap_or(&Value::Null)),
                None => index_of(&Value::String(key.to_string())),
            })
            .and_then(|weights| Answer::choice(weights).map_err(|error| error.message))
        }
        QuestionKind::Score { levels, .. } => {
            // Each entry goes to the level its zero-based index key (System One), or its `value`
            // index, else its `label` (vLLM), names.
            reported(probabilities, levels.len(), |key, entry| {
                let index = match entry {
                    Some(entry) => match entry.get("value").and_then(Value::as_u64) {
                        Some(value) => usize::try_from(value).ok(),
                        None => entry
                            .get("label")
                            .and_then(Value::as_str)
                            .and_then(|label| levels.iter().position(|level| level.label == label)),
                    },
                    None => key.parse().ok(),
                };
                index.unwrap_or(levels.len())
            })
            .and_then(|weights| Answer::score(weights).map_err(|error| error.message))
        }
        QuestionKind::Extension { .. } => {
            let value = answer.get("confidence").and_then(Value::as_f64).unwrap_or(0.0);
            let confidence = Confidence::new(value, ConfidenceKind::ProviderDefined);
            return AnswerStatus::answered(Answer::extension(answer.clone()), confidence, readout);
        }
        _ => Err("the question is of a kind this backend does not read".to_string()),
    };
    match read {
        Ok(read) => {
            let confidence = match &read {
                Answer::Binary { p_true, .. } => normalized_entropy(&[*p_true, 1.0 - *p_true]),
                Answer::Choice { probabilities, .. } | Answer::Score { probabilities, .. } => {
                    normalized_entropy(probabilities)
                }
                _ => 0.0,
            };
            let confidence = Confidence::new(confidence, ConfidenceKind::NormalizedEntropy);
            AnswerStatus::answered(read, confidence, readout)
        }
        Err(reason) => {
            tracing::warn!(
                decision.question = %question.name,
                reason = %reason,
                "decision answer could not be read"
            );
            AnswerStatus::unavailable(format!(
                "the answer to `{}` could not be read: {reason}",
                question.name
            ))
        }
    }
}

/// The probabilities of a question with `len` options or levels, from a map keyed by option or
/// level (System One) or a list of entries (vLLM). `index` places a map key, or a list entry,
/// at its option or level; `len` for one the question does not have.
fn reported(
    probabilities: Option<&Value>,
    len: usize,
    index: impl Fn(&str, Option<&Value>) -> usize,
) -> std::result::Result<Vec<f64>, String> {
    let probability = |value: Option<&Value>, key: &str| {
        value.and_then(Value::as_f64).ok_or_else(|| format!("`{key}` has no numeric probability"))
    };
    let mut weights = ReportedProbabilities::new(len);
    match probabilities {
        Some(Value::Object(map)) => {
            for (key, value) in map {
                weights.set(index(key, None), probability(Some(value), key)?, key)?;
            }
        }
        Some(Value::Array(entries)) => {
            for entry in entries {
                let key = entry.to_string();
                weights.set(
                    index(&key, Some(entry)),
                    probability(entry.get("probability"), &key)?,
                    &key,
                )?;
            }
        }
        _ => return Err("the answer carries no probabilities".to_string()),
    }
    weights.finish()
}

/// `1 - H(p) / ln(N)`: 1 when one outcome holds all the probability, 0 when it is spread evenly.
fn normalized_entropy(probabilities: &[f64]) -> f64 {
    if probabilities.len() < 2 {
        return 1.0;
    }
    let entropy: f64 = probabilities
        .iter()
        .filter(|probability| **probability > 0.0)
        .map(|probability| -probability * probability.ln())
        .sum();
    1.0 - entropy / (probabilities.len() as f64).ln()
}

/// `text`, after the request's shared instructions when there are any.
fn with_shared(shared: &str, text: &str) -> String {
    if shared.is_empty() { text.to_string() } else { format!("{shared}\n\n{text}") }
}

/// The text of `parts` joined by blank lines, and the base64 of their inline images when
/// `images` is set. Any other part is refused before sending.
fn split_parts(parts: &[Part], provider: &str, images: bool) -> Result<(String, Vec<String>)> {
    let mut texts = Vec::new();
    let mut encoded = Vec::new();
    for part in parts {
        let refused = match part {
            Part::Text { text } => {
                texts.push(text.as_str());
                continue;
            }
            Part::InlineData { mime_type, data, .. }
                if images
                    && mime_type
                        .get(..6)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("image/")) =>
            {
                encoded.push(base64::engine::general_purpose::STANDARD.encode(data));
                continue;
            }
            Part::InlineData { mime_type, .. } => format!("inline `{mime_type}` data"),
            Part::FileData { mime_type, .. } => format!("a `{mime_type}` file reference"),
            Part::Thinking { .. } => "a thinking part".to_string(),
            Part::FunctionCall { .. } | Part::FunctionResponse { .. } => {
                "a function call or response".to_string()
            }
            Part::ServerToolCall { .. } | Part::ServerToolResponse { .. } => {
                "a server tool call or response".to_string()
            }
            Part::EmbeddedResource { .. } => "an embedded resource".to_string(),
        };
        let accepted = if images { "text and inline images" } else { "text" };
        return Err(AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::InvalidInput,
            DECISION_PROFILE_CODE,
            format!(
                "the {provider} decision backend takes {accepted} as state and instructions, and \
                 the request carries {refused}; describe it in text"
            ),
        )
        .with_provider(provider));
    }
    Ok((texts.join("\n\n"), encoded))
}

/// The body of a successful response, or why it could not be read, and the request id the
/// server reported in a header.
struct Posted {
    body: Result<String>,
    request_id: Option<String>,
}

/// Posts `body` as JSON to `url`, bounding the attempt by `timeout`.
///
/// A status other than success is an error with the upstream status, the request id and any
/// `Retry-After` delay, categorised for the retry policy; a safety stop is a policy stop.
async fn post_json(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
    body: &Value,
    provider: &str,
    request_id_header: &str,
    timeout: Duration,
) -> Result<Posted> {
    let mut builder = client.post(url).timeout(timeout).json(body);
    if let Some(key) = api_key {
        builder = builder.bearer_auth(key);
    }
    let response = builder.send().await.map_err(|error| {
        let category =
            if error.is_timeout() { ErrorCategory::Timeout } else { ErrorCategory::Unavailable };
        AdkError::new(
            ErrorComponent::Model,
            category,
            "model.systemone.request",
            format!("the {provider} decision request failed: {error}"),
        )
        .with_provider(provider)
    })?;
    let status = response.status();
    let request_id = response
        .headers()
        .get(request_id_header)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    if !status.is_success() {
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_retry_after);
        let text = response.text().await.unwrap_or_default();
        let status_code = status.as_u16();
        let parsed = serde_json::from_str::<Value>(&text).ok();
        // A safety stop (`misalignment_policy_violation`, `cyber_policy`) is final: never
        // retried, never failed over.
        if let Some(policy) = ["/error/code", "/error/type"]
            .into_iter()
            .filter_map(|pointer| parsed.as_ref()?.pointer(pointer)?.as_str())
            .find(|code| POLICY_STOP_CODES.contains(code))
        {
            let error = AdkError::policy_stop(
                provider,
                policy,
                format!(
                    "the {provider} decision endpoint stopped the request under its {policy} \
                     safety policy; a policy stop is final, so review the request with an \
                     operator before sending it again"
                ),
            )
            .with_upstream_status(status_code);
            return Err(match request_id {
                Some(id) => error.with_request_id(id),
                None => error,
            });
        }
        let mut error = AdkError::new(
            ErrorComponent::Model,
            category_for_status_code(status_code),
            "model.systemone.api_error",
            format!(
                "the {provider} decision endpoint answered HTTP {status}: {}",
                adk_core::upstream_excerpt(&text)
            ),
        )
        .with_upstream_status(status_code)
        .with_provider(provider);
        if let Some(id) = request_id {
            error = error.with_request_id(id);
        }
        return Err(with_retry_after(error, retry_after));
    }
    let body = response.text().await.map_err(|error| response_error(provider, error));
    Ok(Posted { body, request_id })
}

/// A response that could not be read.
fn response_error(provider: &str, detail: impl fmt::Display) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Internal,
        "model.systemone.response",
        format!("the {provider} decision response could not be read: {detail}"),
    )
    .with_provider(provider)
}

fn extension_error(provider: &str, message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::InvalidInput,
        "model.systemone.extension_conflict",
        message,
    )
    .with_provider(provider)
}

#[derive(Deserialize)]
struct WireResponse {
    model: Option<String>,
    #[serde(default)]
    answers: Value,
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    input_tokens_details: Option<InputTokensDetails>,
}

#[derive(Deserialize)]
struct InputTokensDetails {
    cached_tokens: Option<u64>,
}

#[cfg(test)]
mod tests {
    use adk_core::ScoreLevel;

    use super::*;

    #[test]
    fn normalized_entropy_runs_from_spread_to_certain() {
        assert_eq!(normalized_entropy(&[1.0, 0.0, 0.0]), 1.0);
        assert!(normalized_entropy(&[0.25, 0.25, 0.25, 0.25]).abs() < 1e-12);
        assert!(normalized_entropy(&[0.5, 0.5]).abs() < 1e-12);
        let skewed = normalized_entropy(&[0.9, 0.1]);
        assert!(skewed > 0.5 && skewed < 1.0, "{skewed}");
    }

    #[test]
    fn parts_other_than_text_and_accepted_images_are_refused() {
        let image = Part::inline_data("image/png", vec![1, 2, 3]);
        let (text, images) =
            split_parts(&[Part::text_part("a"), image.clone(), Part::text_part("b")], "x", true)
                .unwrap();
        assert_eq!((text.as_str(), images), ("a\n\nb", vec!["AQID".to_string()]));

        for refused in [
            image,
            Part::inline_data("audio/wav", vec![1]),
            Part::FileData {
                mime_type: "image/png".to_string(),
                file_uri: "https://example.com/a.png".to_string(),
                annotations: None,
            },
        ] {
            let error = split_parts(&[refused], "systemone", false).unwrap_err();
            assert_eq!(
                (error.code, error.category),
                (DECISION_PROFILE_CODE, ErrorCategory::InvalidInput)
            );
        }
    }

    #[test]
    fn boolean_options_are_refused_by_system_one() {
        let request = DecisionRequest::new("jev-1.16").with_question(NamedQuestion::new(
            "ok",
            "Is it fine?",
            QuestionKind::choice([true, false]),
        ));
        let error =
            system_one_body(&request, "jev-1.16", "", String::new(), Vec::new()).unwrap_err();
        assert_eq!(error.code, DECISION_PROFILE_CODE);
        let (body, skipped) = decisions_body(&request, "m", "", String::new());
        assert_eq!(skipped, vec![None]);
        assert_eq!(body["questions"][0]["choices"], json!([{ "value": true }, { "value": false }]));
    }

    #[test]
    fn answers_read_from_either_shape_in_request_order() {
        let question = NamedQuestion::new(
            "urgency",
            "How urgent?",
            QuestionKind::score([ScoreLevel::new("low"), "medium".into(), "high".into()]),
        );
        let keyed = json!({ "type": "score", "probabilities": { "2": 0.5, "0": 0.4, "1": 0.1 } });
        let listed = json!({
            "type": "score",
            "probabilities": [
                { "label": "high", "value": 2, "probability": 0.5 },
                { "label": "medium", "probability": 0.1 },
                { "label": "low", "value": 0, "probability": 0.4 }
            ]
        });
        let expected = Answer::score(vec![0.4, 0.1, 0.5]).unwrap();
        let profile = DecisionProfile::new(Readout::Native);
        for answer in [keyed, listed] {
            let status = read_answer(&question, &answer, &profile);
            assert_eq!(status.answer(), Some(&expected));
            assert_eq!(
                status.confidence().map(|c| c.kind),
                Some(ConfidenceKind::NormalizedEntropy)
            );
        }
        let empty = read_answer(&question, &json!({ "type": "score" }), &profile);
        assert!(matches!(empty, AnswerStatus::Unavailable { .. }), "{empty:?}");
    }

    #[test]
    fn missing_unknown_and_shifted_keys_are_unavailable() {
        let profile = DecisionProfile::new(Readout::Native);
        let choice =
            NamedQuestion::new("team", "Which team?", QuestionKind::choice(["billing", "support"]));
        let score =
            NamedQuestion::new("urgency", "How urgent?", QuestionKind::score(["a", "b", "c"]));
        for (question, probabilities) in [
            (&choice, json!({ "billing": 0.3 })),
            (&choice, json!({ "billing": 0.1, "support": 0.1, "refund": 0.8 })),
            (
                &choice,
                json!([{ "value": "billing", "probability": 0.5 }, { "value": "billing", "probability": 0.5 }]),
            ),
            (&score, json!({ "0": 0.5, "2": 0.5 })),
            // A one-based server: level 3 does not exist and level 0 is missing.
            (&score, json!({ "1": 0.2, "2": 0.3, "3": 0.5 })),
        ] {
            let status = read_answer(
                question,
                &json!({ "type": "choice", "probabilities": probabilities }),
                &profile,
            );
            assert!(
                matches!(status, AnswerStatus::Unavailable { .. }),
                "{probabilities} {status:?}"
            );
        }
    }

    #[test]
    fn a_refusal_is_refused_only_where_the_profile_declares_it() {
        let question = NamedQuestion::new("ok", "Is it fine?", QuestionKind::binary());
        let refusal = json!({ "type": "refusal", "name": "ok" });
        let status = read_answer(&question, &refusal, &DecisionProfile::new(Readout::Native));
        assert!(matches!(status, AnswerStatus::Unavailable { .. }), "{status:?}");
        let status = read_answer(
            &question,
            &refusal,
            &DecisionProfile::new(Readout::LogprobReadout).with_per_question_refusal(true),
        );
        assert!(matches!(status, AnswerStatus::Refused { .. }), "{status:?}");
    }
}
