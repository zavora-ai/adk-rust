//! Wire types for the Gemini Decisions API.
//!
//! The types map to the body of `POST /v1beta/decisions` on AI Studio and of
//! `POST /{v1,v1beta1}/projects/{project}/locations/{location}/decisions` on Google Cloud.
//! Field names are `snake_case` on the wire.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use snafu::ResultExt;

use crate::client::{DeserializeSnafu, Error};
use crate::interactions::{Content, Usage};

// ══════════════════════════════════════════════════════════════════════
// Request
// ══════════════════════════════════════════════════════════════════════

/// The request body of a decision call: a model, a shared input and keyed questions.
///
/// Build one with [`CreateDecisionRequest::builder`], which validates the documented limits.
///
/// # Example
///
/// ```
/// use adk_gemini::decisions::{CreateDecisionRequest, DecisionQuestion};
///
/// let request = CreateDecisionRequest::builder()
///     .state_text("Customer message: I was charged twice this morning.")
///     .question(
///         "needs_refund",
///         DecisionQuestion::noul("Is the customer asking for a refund?"),
///     )
///     .build()?;
/// assert_eq!(request.model, "gemini-decision-2");
/// # Ok::<(), adk_gemini::ClientError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CreateDecisionRequest {
    /// The bare model id, such as `gemini-decision-2`.
    pub model: String,
    /// The shared input, evaluated once for every question.
    pub input: DecisionInput,
    /// Questions keyed by caller-chosen ids, in the caller's order. The model never sees a
    /// key, so each question's instructions carry the full question.
    #[serde(with = "ordered_map")]
    pub questions: Vec<(String, DecisionQuestion)>,
}

impl CreateDecisionRequest {
    /// Starts a request builder with the model set to
    /// [`DEFAULT_MODEL`](crate::decisions::DEFAULT_MODEL).
    pub fn builder() -> crate::decisions::CreateDecisionRequestBuilder {
        crate::decisions::CreateDecisionRequestBuilder::default()
    }
}

/// The shared `input` of a decision request.
///
/// The API takes a string, one content block, or a list of content blocks; adjacent text
/// blocks are joined with no separator. JSON, conversation turns and tool calls are sent as
/// text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum DecisionInput {
    /// Plain text.
    Text(String),
    /// One content block.
    Block(Content),
    /// Content blocks in order.
    Blocks(Vec<Content>),
}

impl DecisionInput {
    pub(crate) fn content_blocks(&self) -> &[Content] {
        match self {
            Self::Text(_) => &[],
            Self::Block(block) => std::slice::from_ref(block),
            Self::Blocks(blocks) => blocks,
        }
    }
}

/// The `instructions` of a question: text only, as a string, one text block or a list of
/// text blocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum DecisionInstructions {
    /// Plain text.
    Text(String),
    /// One text block.
    Block(Content),
    /// Text blocks in order.
    Blocks(Vec<Content>),
}

impl From<&str> for DecisionInstructions {
    fn from(text: &str) -> Self {
        Self::Text(text.to_string())
    }
}

impl From<String> for DecisionInstructions {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

/// What `true` and `false` mean for a [`DecisionQuestion::Noul`] question.
///
/// # Example
///
/// ```
/// use adk_gemini::decisions::{DecisionQuestion, NoulCriteria};
///
/// let question = DecisionQuestion::noul_with_criteria(
///     "Determine whether the customer is requesting a billing refund.",
///     NoulCriteria::new()
///         .with_true_description("The customer asks for a refund or reversal of a charge.")
///         .with_false_description("The customer asks a general or non-billing question."),
/// );
/// # let _ = question;
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct NoulCriteria {
    /// When the answer is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub true_description: Option<String>,
    /// When the answer is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub false_description: Option<String>,
}

impl NoulCriteria {
    /// Creates criteria with neither description set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the description of a `true` answer.
    pub fn with_true_description(mut self, description: impl Into<String>) -> Self {
        self.true_description = Some(description.into());
        self
    }

    /// Sets the description of a `false` answer.
    pub fn with_false_description(mut self, description: impl Into<String>) -> Self {
        self.false_description = Some(description.into());
        self
    }
}

/// One question of a decision request, tagged on `type`.
///
/// # Example
///
/// ```
/// use adk_gemini::decisions::DecisionQuestion;
///
/// let category = DecisionQuestion::choice(
///     "Which expense category fits this invoice?",
///     [("travel", "Flights, hotels, meals, or ground transport."), ("other", "")],
/// );
/// let urgency = DecisionQuestion::score(
///     "How urgent is the ticket?",
///     ["Routine inquiry.", "Same-day follow-up.", "Immediate escalation."],
/// );
/// # let _ = (category, urgency);
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DecisionQuestion {
    /// A calibrated yes-or-no question; the answer is the probability of `true`.
    #[non_exhaustive]
    Noul {
        /// The full question.
        instructions: DecisionInstructions,
        /// Optional descriptions of `true` and `false`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        criteria: Option<NoulCriteria>,
    },
    /// A closed-world choice among 2 to 255 options.
    #[non_exhaustive]
    Choice {
        /// The full question.
        instructions: DecisionInstructions,
        /// Option id to description, in the caller's order. The model sees the ids, which the
        /// API evaluates in UTF-8 byte order; a description may be empty when the id says
        /// enough.
        #[serde(with = "ordered_map")]
        criteria: Vec<(String, String)>,
    },
    /// A score over 2 to 255 levels; level `i` is the `i`-th description, low to high.
    #[non_exhaustive]
    Score {
        /// The full question.
        instructions: DecisionInstructions,
        /// The level descriptions, low to high.
        criteria: Vec<String>,
    },
}

impl DecisionQuestion {
    /// A yes-or-no question without criteria.
    pub fn noul(instructions: impl Into<DecisionInstructions>) -> Self {
        Self::Noul { instructions: instructions.into(), criteria: None }
    }

    /// A yes-or-no question with descriptions of `true` and `false`.
    pub fn noul_with_criteria(
        instructions: impl Into<DecisionInstructions>,
        criteria: NoulCriteria,
    ) -> Self {
        Self::Noul { instructions: instructions.into(), criteria: Some(criteria) }
    }

    /// A choice among `(option id, description)` pairs.
    pub fn choice<K: Into<String>, V: Into<String>>(
        instructions: impl Into<DecisionInstructions>,
        options: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Self::Choice {
            instructions: instructions.into(),
            criteria: options.into_iter().map(|(id, text)| (id.into(), text.into())).collect(),
        }
    }

    /// A score over level descriptions, low to high.
    pub fn score<L: Into<String>>(
        instructions: impl Into<DecisionInstructions>,
        levels: impl IntoIterator<Item = L>,
    ) -> Self {
        Self::Score {
            instructions: instructions.into(),
            criteria: levels.into_iter().map(Into::into).collect(),
        }
    }

    /// The question's instructions.
    pub fn instructions(&self) -> &DecisionInstructions {
        match self {
            Self::Noul { instructions, .. }
            | Self::Choice { instructions, .. }
            | Self::Score { instructions, .. } => instructions,
        }
    }
}

// ══════════════════════════════════════════════════════════════════════
// Call options
// ══════════════════════════════════════════════════════════════════════

/// Per-call options sent as headers or in the URL, never in the request body.
///
/// Every option is Google Cloud only; the AI Studio backend refuses a call that sets one.
///
/// # Example
///
/// ```
/// use adk_gemini::decisions::{DecisionApiVersion, DecisionOptions};
///
/// let options = DecisionOptions::new()
///     .with_priority(true)
///     .with_user_project("billing-project")
///     .with_api_version(DecisionApiVersion::V1Beta1);
/// assert!(options.priority);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DecisionOptions {
    /// Priority PayGo, sent as `X-Vertex-AI-LLM-Shared-Request-Type: priority`.
    pub priority: bool,
    /// The project billed for the call, sent as `X-Goog-User-Project`. User credentials need
    /// it; without it Google Cloud answers 403 `USER_PROJECT_MISSING`.
    pub user_project: Option<String>,
    /// The API version in the URL; `v1` when unset.
    pub api_version: Option<DecisionApiVersion>,
}

impl DecisionOptions {
    /// Creates options with nothing set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets Priority PayGo.
    pub fn with_priority(mut self, priority: bool) -> Self {
        self.priority = priority;
        self
    }

    /// Sets the `X-Goog-User-Project` header.
    pub fn with_user_project(mut self, project: impl Into<String>) -> Self {
        self.user_project = Some(project.into());
        self
    }

    /// Sets the API version.
    pub fn with_api_version(mut self, api_version: DecisionApiVersion) -> Self {
        self.api_version = Some(api_version);
        self
    }
}

/// The Google Cloud API version of a decision call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DecisionApiVersion {
    /// `v1`.
    #[default]
    V1,
    /// `v1beta1`.
    V1Beta1,
}

impl DecisionApiVersion {
    /// The version as it appears in the URL.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V1 => "v1",
            Self::V1Beta1 => "v1beta1",
        }
    }
}

// ══════════════════════════════════════════════════════════════════════
// Response
// ══════════════════════════════════════════════════════════════════════

/// The response of a decision call.
///
/// A blocked request has no answers and a [`block`](Self::block). Google Cloud reports a
/// block with HTTP 200 and `prompt_feedback`; AI Studio answers HTTP 400 with a string
/// `error.code`, which the client returns as this response with `prompt_feedback` carrying
/// that code, so both surfaces read the same.
///
/// # Example
///
/// ```
/// use adk_gemini::decisions::{DecisionAnswer, DecisionResponse};
///
/// let response: DecisionResponse = serde_json::from_value(serde_json::json!({
///     "answers": {
///         "needs_billing_refund": { "type": "noul", "confidence": 0.97, "noul": 0.97 }
///     },
///     "usage": { "total_input_tokens": 152, "total_output_tokens": 0, "total_tokens": 152 }
/// }))?;
/// assert!(response.block().is_none());
/// assert!(matches!(
///     response.answers.get("needs_billing_refund"),
///     Some(DecisionAnswer::Noul { noul, .. }) if *noul == 0.97
/// ));
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DecisionResponse {
    /// Answers keyed by question id; empty when the request is blocked.
    #[serde(default, deserialize_with = "null_as_default")]
    pub answers: BTreeMap<String, DecisionAnswer>,
    /// Token usage. Output tokens are zero; the by-modality entries sum to the input total.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Why the request was blocked, when it was.
    #[serde(default, alias = "promptFeedback", skip_serializing_if = "Option::is_none")]
    pub prompt_feedback: Option<DecisionPromptFeedback>,
}

impl DecisionResponse {
    /// Returns the block when the request was blocked as a whole.
    ///
    /// The API has no per-question refusal: a block applies to every question.
    pub fn block(&self) -> Option<DecisionBlock> {
        let feedback = self.prompt_feedback.as_ref()?;
        let reason = feedback.block_reason.as_deref()?;
        Some(DecisionBlock {
            reason: DecisionBlockReason::from_code(reason),
            message: feedback.block_reason_message.clone(),
        })
    }
}

/// One answer, tagged on `type` like its question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DecisionAnswer {
    /// The answer to a yes-or-no question.
    #[non_exhaustive]
    Noul {
        /// The calibrated probability of `true`. Decision 1 clamps it to 0.01–0.99;
        /// Decision 2 uses the full range.
        noul: f64,
        /// `max(noul, 1 - noul)`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    /// The answer to a choice question.
    #[non_exhaustive]
    Choice {
        /// The most probable option id; ties go to the alphabetically first id.
        choice: String,
        /// The probability of each option id, summing to 1.
        #[serde(default, deserialize_with = "null_as_default")]
        probabilities: BTreeMap<String, f64>,
        /// The highest option probability.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    /// The answer to a score question.
    #[non_exhaustive]
    Score {
        /// The probability-weighted mean of the level indices, not rounded.
        score: f64,
        /// Each non-empty level description, keyed by its index as a string.
        #[serde(default, deserialize_with = "null_as_default")]
        legend: BTreeMap<String, String>,
        /// The probability of each level, keyed by its index as a string (`"0"`, `"1"`, …).
        #[serde(default, deserialize_with = "null_as_default")]
        probabilities: BTreeMap<String, f64>,
        /// Decision 1: the highest level probability. Decision 2: spread-aware, higher when
        /// the probability clusters around `score`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    /// An answer type this version does not model, kept as sent.
    #[serde(untagged)]
    Other(serde_json::Value),
}

impl DecisionAnswer {
    /// The answer's confidence, when it reports one.
    pub fn confidence(&self) -> Option<f64> {
        match self {
            Self::Noul { confidence, .. }
            | Self::Choice { confidence, .. }
            | Self::Score { confidence, .. } => *confidence,
            Self::Other(value) => value.get("confidence").and_then(serde_json::Value::as_f64),
        }
    }
}

/// The `prompt_feedback` object of a blocked request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DecisionPromptFeedback {
    /// The block code as sent, such as `safety`.
    #[serde(default, alias = "blockReason", skip_serializing_if = "Option::is_none")]
    pub block_reason: Option<String>,
    /// A human-readable explanation.
    #[serde(default, alias = "blockReasonMessage", skip_serializing_if = "Option::is_none")]
    pub block_reason_message: Option<String>,
}

/// A whole-request block, read from [`DecisionResponse::block`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DecisionBlock {
    /// Why the request was blocked.
    pub reason: DecisionBlockReason,
    /// The explanation the API sent, if any.
    pub message: Option<String>,
}

/// Why a decision request was blocked.
///
/// # Example
///
/// ```
/// use adk_gemini::decisions::DecisionBlockReason;
///
/// assert_eq!(DecisionBlockReason::from_code("image_safety"), DecisionBlockReason::ImageSafety);
/// assert_eq!(DecisionBlockReason::from_code("other").as_str(), "other");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DecisionBlockReason {
    /// `safety`.
    Safety,
    /// `prohibited_content`.
    ProhibitedContent,
    /// `blocklist`.
    Blocklist,
    /// `image_safety`.
    ImageSafety,
    /// `content_blocked`.
    ContentBlocked,
    /// `jailbreak`.
    Jailbreak,
    /// `model_armor`.
    ModelArmor,
    /// A code this version does not name, such as Google Cloud's `other`, kept as sent.
    Other(String),
}

impl DecisionBlockReason {
    /// Reads a block code, ignoring ASCII case.
    pub fn from_code(code: &str) -> Self {
        match code.to_ascii_lowercase().as_str() {
            "safety" => Self::Safety,
            "prohibited_content" => Self::ProhibitedContent,
            "blocklist" => Self::Blocklist,
            "image_safety" => Self::ImageSafety,
            "content_blocked" => Self::ContentBlocked,
            "jailbreak" => Self::Jailbreak,
            "model_armor" => Self::ModelArmor,
            _ => Self::Other(code.to_string()),
        }
    }

    /// The block code.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Safety => "safety",
            Self::ProhibitedContent => "prohibited_content",
            Self::Blocklist => "blocklist",
            Self::ImageSafety => "image_safety",
            Self::ContentBlocked => "content_blocked",
            Self::Jailbreak => "jailbreak",
            Self::ModelArmor => "model_armor",
            Self::Other(code) => code,
        }
    }
}

// ══════════════════════════════════════════════════════════════════════
// Decoding
// ══════════════════════════════════════════════════════════════════════

/// Decodes a successful (2xx) response body. An `error` object in it is a block when its
/// `code` is one of the named block codes, and an [`Error::ErrorInResponse`] otherwise: no
/// documented block arrives this way, so an unnamed code is not read as one.
pub(crate) fn decode_decision_body(body: &str) -> Result<DecisionResponse, Error> {
    let value: serde_json::Value = serde_json::from_str(body).context(DeserializeSnafu)?;
    if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
        return blocked_response(error, true)
            .ok_or_else(|| crate::backend::error_in_response(error, body));
    }
    serde_json::from_value(value).context(DeserializeSnafu)
}

/// Turns an HTTP 400 whose `error.code` is a string into a blocked response, a code this
/// version does not name as [`DecisionBlockReason::Other`]; every other failure is returned
/// unchanged.
pub(crate) fn recover_block(error: Error) -> Result<DecisionResponse, Error> {
    if let Error::BadResponse { code: 400, description: Some(body), .. } = &error
        && let Some(blocked) = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|value| value.get("error").and_then(|error| blocked_response(error, false)))
    {
        return Ok(blocked);
    }
    Err(error)
}

// A Decisions block carries a string `code`; Google RPC errors carry a number.
fn blocked_response(error: &serde_json::Value, named_only: bool) -> Option<DecisionResponse> {
    let code = error.get("code")?.as_str().filter(|code| !code.trim().is_empty())?;
    if named_only && matches!(DecisionBlockReason::from_code(code), DecisionBlockReason::Other(_)) {
        return None;
    }
    Some(DecisionResponse {
        answers: BTreeMap::new(),
        usage: None,
        prompt_feedback: Some(DecisionPromptFeedback {
            block_reason: Some(code.to_string()),
            block_reason_message: error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
        }),
    })
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// (De)serializes `Vec<(String, T)>` as a JSON object, keeping the entries in order.
mod ordered_map {
    use std::fmt;
    use std::marker::PhantomData;

    use serde::de::{MapAccess, Visitor};
    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S, T>(entries: &[(String, T)], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        T: Serialize,
    {
        let mut map = serializer.serialize_map(Some(entries.len()))?;
        for (key, value) in entries {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }

    pub(super) fn deserialize<'de, D, T>(deserializer: D) -> Result<Vec<(String, T)>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        struct EntriesVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for EntriesVisitor<T> {
            type Value = Vec<(String, T)>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some(entry) = map.next_entry::<String, T>()? {
                    entries.push(entry);
                }
                Ok(entries)
            }
        }

        deserializer.deserialize_map(EntriesVisitor(PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_block_codes_become_blocked_responses() {
        let body = r#"{"error":{"code":"safety","message":"Request blocked due to safety violations (harmful content). Please modify your input and retry."}}"#;
        let error =
            Error::BadResponse { code: 400, description: Some(body.into()), retry_after: None };
        let response = recover_block(error).expect("a block code is a response");
        assert_eq!(
            response.block(),
            Some(DecisionBlock {
                reason: DecisionBlockReason::Safety,
                message: Some(
                    "Request blocked due to safety violations (harmful content). Please modify your input and retry."
                        .into()
                ),
            })
        );
        assert!(response.answers.is_empty());
    }

    #[test]
    fn an_unnamed_string_code_on_a_400_is_a_block() {
        let body = r#"{"error":{"code":"other","message":"blocked"}}"#;
        let error =
            Error::BadResponse { code: 400, description: Some(body.into()), retry_after: None };
        let response = recover_block(error).expect("a string code is a block");
        assert_eq!(
            response.block(),
            Some(DecisionBlock {
                reason: DecisionBlockReason::Other("other".into()),
                message: Some("blocked".into()),
            })
        );
    }

    #[test]
    fn numeric_and_empty_codes_stay_errors() {
        for body in [
            r#"{"error":{"code":400,"message":"bad key","status":"INVALID_ARGUMENT"}}"#,
            r#"{"error":{"code":" ","message":"?"}}"#,
            "not json",
        ] {
            let error =
                Error::BadResponse { code: 400, description: Some(body.into()), retry_after: None };
            assert!(
                matches!(recover_block(error), Err(Error::BadResponse { code: 400, .. })),
                "{body}"
            );
        }
        let error = Error::BadResponse {
            code: 403,
            description: Some(r#"{"error":{"code":"safety"}}"#.into()),
            retry_after: None,
        };
        assert!(matches!(recover_block(error), Err(Error::BadResponse { code: 403, .. })));
    }

    #[test]
    fn an_error_object_in_a_success_body_is_an_error_unless_it_is_a_block() {
        let blocked = decode_decision_body(r#"{"error":{"code":"blocklist"}}"#).unwrap();
        assert_eq!(blocked.block().map(|block| block.reason), Some(DecisionBlockReason::Blocklist));

        let error = decode_decision_body(
            r#"{"error":{"code":503,"message":"overloaded","status":"UNAVAILABLE"}}"#,
        )
        .expect_err("a numeric code is an error");
        assert!(matches!(error, Error::ErrorInResponse { code: Some(503), .. }));

        let error = decode_decision_body(r#"{"error":{"code":"internal","message":"?"}}"#)
            .expect_err("an unnamed code in a success body is an error");
        assert!(matches!(error, Error::ErrorInResponse { .. }), "{error:?}");
    }

    #[test]
    fn ordered_maps_keep_the_callers_order() {
        let question = DecisionQuestion::choice("Pick one.", [("zeta", ""), ("alpha", "first")]);
        let text = serde_json::to_string(&question).unwrap();
        assert_eq!(
            text,
            r#"{"type":"choice","instructions":"Pick one.","criteria":{"zeta":"","alpha":"first"}}"#
        );
        let back: DecisionQuestion = serde_json::from_str(&text).unwrap();
        assert_eq!(back, question);
    }

    #[test]
    fn unknown_answer_types_are_kept() {
        let answer: DecisionAnswer =
            serde_json::from_str(r#"{"type":"region","box":[1,2,3,4],"confidence":0.4}"#).unwrap();
        assert_eq!(answer.confidence(), Some(0.4));
        assert!(matches!(answer, DecisionAnswer::Other(_)));
    }
}
