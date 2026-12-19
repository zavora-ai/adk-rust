//! [`LogprobDecisionModel`]: a decision backend over any OpenAI-compatible chat endpoint that
//! returns `top_logprobs`.

use std::fmt;

use adk_core::{
    AdkError, Answer, AnswerStatus, Confidence, ConfidenceKind, DecisionModel, DecisionOutcome,
    DecisionProfile, DecisionRequest, DecisionResponse, ErrorCategory, ErrorComponent,
    MeteredUsage, ModalityUsage, NamedAnswer, NamedQuestion, QuestionKind, Readout, Receipt,
    Result, UsageCall, UsageUnit, UsageVector,
};
use async_trait::async_trait;
use futures::StreamExt as _;
use serde::Deserialize;
use serde_json::json;

use super::{post_json, response_error, split_parts};
use crate::retry::{RetryConfig, execute_with_retry, is_retryable_model_error};

/// The error code of a question whose answer labels cannot be told apart by their first token,
/// such as `none` and `no`, or a label of several words.
pub const LOGPROB_LABEL_TOKENS_CODE: &str = "model.logprob.label_tokens";

/// The labels a [`LogprobDecisionModel`] asks the model to answer with.
///
/// A binary question is always answered `yes` or `no`.
///
/// # Example
///
/// ```rust
/// use adk_model::LabelStyle;
///
/// assert_eq!(LabelStyle::default(), LabelStyle::Letters);
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LabelStyle {
    /// Options are labelled `A` to `Z` and score levels `0` to `9`: single tokens in every
    /// common tokenizer. Limits a choice to 26 options and a score to 10 levels.
    #[default]
    Letters,
    /// Options and levels are labelled by their own keys and labels. Each label is one word,
    /// and no two labels of a question start with the same character, so their first tokens
    /// differ in any tokenizer.
    Names,
}

/// A [`DecisionModel`] that reads each answer from the log probabilities of the first token
/// a generative model would write, over any OpenAI-compatible chat endpoint that returns
/// `top_logprobs`.
///
/// Each question is one `POST {base_url}/chat/completions` call with `max_tokens: 1`,
/// `logprobs: true` and `top_logprobs`, asking for one label. The probability of a label is the
/// sum of `exp(logprob)` over the returned tokens that begin it, normalised over the labels:
///
/// | Question | Labels | Answer |
/// |---|---|---|
/// | Binary | `yes`, `no` | `p_true = P(yes) / (P(yes) + P(no))` |
/// | Choice | `A`, `B`, … or the option keys | one probability per option |
/// | Score | `0`, `1`, … or the level labels | one probability per level |
/// | Extension | — | `Unavailable`, not sent |
///
/// The confidence is [`ConfidenceKind::MaxProbability`]: the most likely label's share times
/// the label mass, the total probability the model put on any label, so an answer the model
/// would rather not give in labels reports a low confidence. A label that is not among the top
/// log probabilities counts as 0; a call that returns no label at all leaves its question
/// `Unavailable`. A request whose labels cannot be told apart by their first token fails with
/// [`LOGPROB_LABEL_TOKENS_CODE`] before anything is sent.
///
/// Reasoning models spend their one token on thinking and return no label; use a model that
/// answers directly.
///
/// # Example
///
/// ```rust,no_run
/// use adk_core::{DecisionModel, DecisionRequest, NamedQuestion, Part, QuestionKind};
/// use adk_model::{LabelStyle, LogprobDecisionModel};
///
/// # async fn demo() -> adk_core::Result<()> {
/// let model = LogprobDecisionModel::new("http://localhost:8000/v1", "Qwen/Qwen3.5-9B")?
///     .with_label_style(LabelStyle::Names)
///     .with_concurrency(8);
/// let request = DecisionRequest::new("")
///     .with_state(Part::text_part("Card declined twice, customer asks for a refund."))
///     .with_question(NamedQuestion::new("refund", "Does the customer ask for a refund?", QuestionKind::binary()))
///     .with_question(NamedQuestion::new(
///         "team",
///         "Which team should answer?",
///         QuestionKind::choice(["billing", "support"]),
///     ));
/// let response = model.decide(request).await?;
/// assert_eq!(response.answers.len(), 2);
/// # Ok(())
/// # }
/// ```
pub struct LogprobDecisionModel {
    client: reqwest::Client,
    url: String,
    model: String,
    api_key: Option<String>,
    provider: Option<String>,
    label_style: LabelStyle,
    top_logprobs: u8,
    concurrency: usize,
    retry_config: RetryConfig,
}

impl fmt::Debug for LogprobDecisionModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogprobDecisionModel")
            .field("url", &self.url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("provider", &self.provider)
            .field("label_style", &self.label_style)
            .field("top_logprobs", &self.top_logprobs)
            .field("concurrency", &self.concurrency)
            .finish_non_exhaustive()
    }
}

impl LogprobDecisionModel {
    /// A backend for the OpenAI-compatible endpoint at `base_url`, such as
    /// `http://localhost:8000/v1`, that posts to `{base_url}/chat/completions` and answers with
    /// `model` by default, with [`LabelStyle::Letters`], 20 top log probabilities and four calls
    /// at a time.
    ///
    /// # Errors
    ///
    /// `Internal` with code `model.systemone.client` when the HTTP client cannot be built.
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Result<Self> {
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
            })?;
        let base_url = base_url.into();
        Ok(Self {
            client,
            url: format!("{}/chat/completions", base_url.trim_end_matches('/')),
            model: model.into(),
            api_key: None,
            provider: None,
            label_style: LabelStyle::Letters,
            top_logprobs: 20,
            concurrency: 4,
            retry_config: RetryConfig::default(),
        })
    }

    /// Sends `key` as a bearer token on every request.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Names the provider in receipts and spend keys, such as `vllm` or `fireworks`. Unset, it
    /// is the vendor of the model id ([`adk_core::vendor_for_model`]).
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }

    /// Sets the labels the model answers with.
    pub fn with_label_style(mut self, style: LabelStyle) -> Self {
        self.label_style = style;
        self
    }

    /// Asks for `count` top log probabilities per call, from 1 to 20, the range OpenAI-compatible
    /// endpoints accept; values outside it are clamped.
    pub fn with_top_logprobs(mut self, count: u8) -> Self {
        self.top_logprobs = count.clamp(1, 20);
        self
    }

    /// Runs at most `calls` question calls at a time; at least one.
    pub fn with_concurrency(mut self, calls: usize) -> Self {
        self.concurrency = calls.max(1);
        self
    }

    /// Replaces the retry policy for transient HTTP failures.
    pub fn with_retry_config(mut self, retry_config: RetryConfig) -> Self {
        self.retry_config = retry_config;
        self
    }

    /// The labels of `question`, checked to differ in their first token; `None` for a kind this
    /// backend does not ask.
    fn labels(&self, question: &NamedQuestion) -> Result<Option<Vec<String>>> {
        const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let labels: Vec<String> = match (&question.kind, self.label_style) {
            (QuestionKind::Binary { .. }, _) => vec!["yes".to_string(), "no".to_string()],
            (QuestionKind::Choice { options, .. }, LabelStyle::Letters) => {
                LETTERS.chars().take(options.len()).map(String::from).collect()
            }
            (QuestionKind::Choice { options, .. }, LabelStyle::Names) => {
                options.iter().map(ToString::to_string).collect()
            }
            (QuestionKind::Score { levels, .. }, LabelStyle::Letters) => {
                (0..levels.len()).map(|level| level.to_string()).collect()
            }
            (QuestionKind::Score { levels, .. }, LabelStyle::Names) => {
                levels.iter().map(|level| level.label.clone()).collect()
            }
            _ => return Ok(None),
        };
        let name = &question.name;
        let refuse = |message: String| {
            AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::InvalidInput,
                LOGPROB_LABEL_TOKENS_CODE,
                format!(
                    "{message}; the logprob decision backend reads an answer from the first token \
                     of each label. Use LabelStyle::Letters, or labels of one word with distinct \
                     first characters"
                ),
            )
        };
        let mut firsts: Vec<(char, &str)> = Vec::with_capacity(labels.len());
        for label in &labels {
            let trimmed = label.trim();
            let Some(first) = trimmed.chars().next() else {
                return Err(refuse(format!("question `{name}` has an empty label")));
            };
            if trimmed.chars().any(char::is_whitespace) {
                return Err(refuse(format!(
                    "question `{name}` has the label `{trimmed}`, which is not a single token"
                )));
            }
            let first = first.to_lowercase().next().unwrap_or(first);
            if let Some((_, other)) = firsts.iter().find(|(seen, _)| *seen == first) {
                return Err(refuse(format!(
                    "question `{name}` has the labels `{other}` and `{trimmed}`, which share a \
                     first token"
                )));
            }
            firsts.push((first, trimmed));
        }
        Ok(Some(labels))
    }

    /// The one user message that asks `question` and names its labels: each label, the option
    /// key or level label it stands for when lettered, and its description.
    fn prompt(
        &self,
        shared: &str,
        state: &str,
        question: &NamedQuestion,
        labels: &[String],
    ) -> String {
        let lettered = self.label_style == LabelStyle::Letters;
        let line = |label: &str, key: Option<String>, meaning: Option<&str>| {
            let mut line = label.to_string();
            if let Some(key) = key {
                line = format!("{line}. {key}");
            }
            match meaning.filter(|meaning| !meaning.is_empty()) {
                Some(meaning) => format!("{line}: {meaning}"),
                None => line,
            }
        };
        let (heading, lines): (&str, Vec<String>) = match &question.kind {
            QuestionKind::Binary { true_description, false_description, .. } => (
                "Options:",
                vec![
                    line("yes", None, true_description.as_deref()),
                    line("no", None, false_description.as_deref()),
                ],
            ),
            QuestionKind::Choice { options, descriptions, .. } => (
                "Options:",
                labels
                    .iter()
                    .zip(options)
                    .enumerate()
                    .map(|(index, (label, option))| {
                        let description = descriptions.get(index).and_then(Option::as_deref);
                        line(label, lettered.then(|| option.to_string()), description)
                    })
                    .collect(),
            ),
            QuestionKind::Score { levels, .. } => (
                "Levels, lowest first:",
                labels
                    .iter()
                    .zip(levels)
                    .map(|(label, level)| {
                        let key = lettered.then(|| level.label.clone());
                        line(label, key, level.description.as_deref())
                    })
                    .collect(),
            ),
            _ => ("Options:", Vec::new()),
        };
        let mut sections = Vec::new();
        if !shared.is_empty() {
            sections.push(shared.to_string());
        }
        if !state.is_empty() {
            sections.push(format!("State:\n{state}"));
        }
        sections.push(format!("Question: {}\n{heading}\n{}", question.text, lines.join("\n")));
        sections.push(format!("Answer with one label only: {}.", labels.join(", ")));
        sections.join("\n\n")
    }

    /// One call for one question: the readout and the call's usage, id and served model.
    async fn ask(&self, model: &str, prompt: String, labels: &[String]) -> Result<Called> {
        let body = json!({
            "model": model,
            "messages": [{ "role": "user", "content": prompt }],
            "max_tokens": 1,
            "logprobs": true,
            "top_logprobs": self.top_logprobs,
        });
        let posted = execute_with_retry(&self.retry_config, is_retryable_model_error, || {
            post_json(
                &self.client,
                &self.url,
                self.api_key.as_deref(),
                &body,
                LOGPROB,
                "x-request-id",
            )
        })
        .await?;
        let response: ChatResponse = serde_json::from_str(&posted.text)
            .map_err(|error| response_error(LOGPROB, adk_core::json_error_summary(&error)))?;
        let first = response
            .choices
            .first()
            .and_then(|choice| choice.logprobs.as_ref())
            .and_then(|logprobs| logprobs.content.as_ref())
            .and_then(|content| content.first());
        let readout = match first {
            Some(first) => label_weights(first, labels),
            None => Err("the endpoint returned no log probabilities; it must support `logprobs` \
                         and `top_logprobs` on chat completions"
                .to_string()),
        };
        let usage = response.usage.unwrap_or_default();
        Ok(Called {
            readout,
            input_tokens: usage.prompt_tokens.unwrap_or(0),
            output_tokens: usage.completion_tokens.unwrap_or(0),
            id: response.id.or(posted.request_id),
            model: response.model,
        })
    }
}

/// The name of the backend, and the provider of its transport errors.
const LOGPROB: &str = "logprob";

/// The probability mass on each label, from the first generated token and its alternatives.
fn label_weights(first: &TokenLogprob, labels: &[String]) -> std::result::Result<Vec<f64>, String> {
    let labels: Vec<String> = labels.iter().map(|label| label.trim().to_lowercase()).collect();
    let mut seen: Vec<&str> = Vec::new();
    let mut weights = vec![0.0; labels.len()];
    let candidates = std::iter::once((first.token.as_str(), first.logprob))
        .chain(first.top_logprobs.iter().map(|top| (top.token.as_str(), top.logprob)));
    for (token, logprob) in candidates {
        if seen.contains(&token) {
            continue;
        }
        seen.push(token);
        let text = token.trim_start().to_lowercase();
        if text.is_empty() {
            continue;
        }
        let matched = labels.iter().position(|label| {
            label.starts_with(&text)
                || text
                    .strip_prefix(label.as_str())
                    .and_then(|rest| rest.chars().next())
                    .is_some_and(|next| !next.is_alphanumeric())
        });
        if let Some(index) = matched {
            weights[index] += logprob.exp();
        }
    }
    if weights.iter().all(|weight| *weight <= 0.0) {
        return Err(format!(
            "no answer label is among the model's most likely first tokens (`{}`)",
            first.token
        ));
    }
    Ok(weights)
}

/// The outcome of one question call.
struct Called {
    readout: std::result::Result<Vec<f64>, String>,
    input_tokens: u64,
    output_tokens: u64,
    id: Option<String>,
    model: Option<String>,
}

#[async_trait]
impl DecisionModel for LogprobDecisionModel {
    fn name(&self) -> &str {
        LOGPROB
    }

    fn profile(&self) -> DecisionProfile {
        let profile = DecisionProfile::new(Readout::LogprobReadout);
        match self.label_style {
            LabelStyle::Letters => profile.with_max_choices(26).with_max_score_levels(10),
            LabelStyle::Names => profile,
        }
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        self.profile().check(&request)?;
        let model =
            if request.model.is_empty() { self.model.clone() } else { request.model.clone() };
        let (shared, _) = split_parts(&request.instructions, LOGPROB, false)?;
        let (state, _) = split_parts(&request.state, LOGPROB, false)?;
        let mut asked = Vec::with_capacity(request.questions.len());
        for question in &request.questions {
            asked.push(
                self.labels(question)?
                    .map(|labels| (self.prompt(&shared, &state, question, &labels), labels)),
            );
        }
        let provider =
            self.provider.clone().unwrap_or_else(|| adk_core::vendor_for_model(&model).to_string());
        let digest = request.input_digest();
        let unasked = |question: &NamedQuestion| {
            AnswerStatus::unavailable(format!(
                "question `{}` is of a kind the logprob decision backend does not ask; it asks \
                 binary, choice and score questions",
                question.name
            ))
        };
        if asked.iter().all(Option::is_none) {
            let answers = request
                .questions
                .iter()
                .map(|question| NamedAnswer::new(question.name.clone(), unasked(question)))
                .collect();
            let receipt = Receipt::new(&model, digest).with_provider(provider);
            return Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt));
        }
        let call = UsageCall::new(provider.clone(), model.clone());
        adk_core::meter_usage(call, async {
            let calls: Vec<Option<Result<Called>>> = futures::stream::iter(asked)
                .map(|asked| {
                    let model = model.as_str();
                    async move {
                        match asked {
                            Some((prompt, labels)) => Some(self.ask(model, prompt, &labels).await),
                            None => None,
                        }
                    }
                })
                .buffered(self.concurrency)
                .collect()
                .await;
            if calls.iter().flatten().all(Result::is_err) {
                if let Some(Some(Err(error))) = calls.into_iter().find(Option::is_some) {
                    return Err(error);
                }
                return Err(response_error(LOGPROB, "no question was asked"));
            }
            let mut usage = ModalityUsage::default();
            let mut ids = Vec::new();
            let mut served = None;
            let mut answers = Vec::with_capacity(request.questions.len());
            for (question, call) in request.questions.iter().zip(calls) {
                let status = match call {
                    None => unasked(question),
                    Some(Err(error)) => AnswerStatus::unavailable(format!(
                        "the call for question `{}` failed: {error}",
                        question.name
                    )),
                    Some(Ok(called)) => {
                        usage.input_text += called.input_tokens;
                        usage.output_text += called.output_tokens;
                        ids.extend(called.id);
                        if served.is_none() {
                            served = called.model.filter(|model| !model.is_empty());
                        }
                        read(question, called.readout)
                    }
                };
                answers.push(NamedAnswer::new(question.name.clone(), status));
            }
            let mut receipt =
                Receipt::new(&model, digest).with_provider(provider).with_usage(usage);
            if let Some(served) = served {
                receipt = receipt.with_served_model(served);
            }
            if !ids.is_empty() {
                receipt = receipt.with_request_id(ids.join(","));
            }
            let units = UsageVector::new()
                .with(UsageUnit::InputTokens, receipt.usage.input_text)
                .with(UsageUnit::OutputTokens, receipt.usage.output_text);
            let metered = MeteredUsage::new(units).with_receipt(receipt.clone());
            Ok((DecisionResponse::new(DecisionOutcome::Answered, answers, receipt), metered))
        })
        .await
    }
}

/// The answer of `question` from its label weights.
fn read(question: &NamedQuestion, readout: std::result::Result<Vec<f64>, String>) -> AnswerStatus {
    let answer = readout.and_then(|weights| {
        let mass: f64 = weights.iter().sum();
        let answer = match &question.kind {
            QuestionKind::Binary { .. } => Answer::binary(weights[0] / mass),
            QuestionKind::Choice { .. } => Answer::choice(weights),
            _ => Answer::score(weights),
        };
        answer.map(|answer| (answer, mass)).map_err(|error| error.message)
    });
    match answer {
        Ok((answer, mass)) => {
            let share = answer.max_probability().unwrap_or(0.0);
            let confidence = Confidence::new(share * mass, ConfidenceKind::MaxProbability);
            AnswerStatus::answered(answer, confidence, Readout::LogprobReadout)
        }
        Err(reason) => {
            tracing::warn!(
                decision.question = %question.name,
                reason = %reason,
                "logprob decision readout failed"
            );
            AnswerStatus::unavailable(format!(
                "question `{}` could not be read: {reason}",
                question.name
            ))
        }
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    id: Option<String>,
    model: Option<String>,
    #[serde(default)]
    choices: Vec<ChatChoice>,
    usage: Option<ChatUsage>,
}

#[derive(Deserialize)]
struct ChatChoice {
    logprobs: Option<ChatLogprobs>,
}

#[derive(Deserialize)]
struct ChatLogprobs {
    content: Option<Vec<TokenLogprob>>,
}

#[derive(Deserialize)]
struct TokenLogprob {
    token: String,
    logprob: f64,
    #[serde(default)]
    top_logprobs: Vec<TopLogprob>,
}

#[derive(Deserialize)]
struct TopLogprob {
    token: String,
    logprob: f64,
}

#[derive(Default, Deserialize)]
struct ChatUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(token: &str, logprob: f64, top: &[(&str, f64)]) -> TokenLogprob {
        TokenLogprob {
            token: token.to_string(),
            logprob,
            top_logprobs: top
                .iter()
                .map(|(token, logprob)| TopLogprob { token: token.to_string(), logprob: *logprob })
                .collect(),
        }
    }

    #[test]
    fn label_tokens_sum_by_prefix_and_ignore_other_words() {
        let labels = ["billing".to_string(), "support".to_string()];
        let first = token(
            "bill",
            0.6_f64.ln(),
            &[
                ("bill", 0.6_f64.ln()),
                (" Support", 0.2_f64.ln()),
                ("sup", 0.1_f64.ln()),
                ("so", 0.05_f64.ln()),
            ],
        );
        let weights = label_weights(&first, &labels).unwrap();
        assert!((weights[0] - 0.6).abs() < 1e-9 && (weights[1] - 0.3).abs() < 1e-9, "{weights:?}");

        let labels = ["yes".to_string(), "no".to_string()];
        let first =
            token("Yes", 0.5_f64.ln(), &[("yesterday", 0.3_f64.ln()), ("No.", 0.1_f64.ln())]);
        let weights = label_weights(&first, &labels).unwrap();
        assert!((weights[0] - 0.5).abs() < 1e-9 && (weights[1] - 0.1).abs() < 1e-9, "{weights:?}");

        let none = token("The", -0.1, &[("A", -3.0)]);
        assert!(label_weights(&none, &labels).is_err());
    }

    #[test]
    fn confidence_is_the_top_share_times_the_label_mass() {
        let question = NamedQuestion::new("rain", "Is it raining?", QuestionKind::binary());
        // Half the mass is on labels; three quarters of that on `yes`.
        let status = read(&question, Ok(vec![0.375, 0.125]));
        let expected = Answer::binary(0.75).unwrap();
        assert_eq!(status.answer(), Some(&expected));
        let confidence = status.confidence().unwrap();
        assert_eq!(confidence.kind, ConfidenceKind::MaxProbability);
        assert_eq!(confidence.value, 0.375);
    }
}
