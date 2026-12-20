//! What the Images and Videos clients share: media references, request checks, receipts on
//! the error of a billed call, and reading an HTTP answer.

use adk_core::{
    AdkError, DECISION_TURN_RECEIPTS_KEY, EndUser, ErrorCategory, ErrorComponent, MeteredUsage,
    Receipt, RetryHint,
};
use serde_json::{Map, Value};

/// The longest `safety_identifier` Meta accepts, in characters.
const MAX_SAFETY_IDENTIFIER_CHARS: usize = 64;

/// An image, video or audio input the Meta Model API reads: a URL, a Files API ID, or the ID of
/// a video Muse generated.
///
/// | Variant | Image 2 edit input, Video 2 reference image or audio | Video 2 reference video |
/// |---------|-------------------------------------------------------|-------------------------|
/// | `Url` | `{"image_url": …}`, `{"audio_url": …}` | `{"video_url": …}` |
/// | `FileId` | `{"file_id": …}` | `{"file_id": …}` |
/// | `VideoId` | refused before sending | `{"video_id": …}` |
///
/// # Example
///
/// ```
/// use adk_model::muse::MuseMediaReference;
///
/// let uploaded = MuseMediaReference::file_id("file-abc123");
/// let hosted = MuseMediaReference::url("https://example.com/barn.png");
/// let earlier = MuseMediaReference::video_id("video_123");
/// assert_ne!(uploaded, hosted);
/// assert_ne!(hosted, earlier);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MuseMediaReference {
    /// An HTTPS or `data:` URL.
    Url(String),
    /// The ID of a file uploaded through the Files API.
    FileId(String),
    /// The ID of a video Muse generated; a Video 2 reference video only.
    VideoId(String),
}

impl MuseMediaReference {
    /// A reference to media at an HTTPS or `data:` URL.
    pub fn url(url: impl Into<String>) -> Self {
        Self::Url(url.into())
    }

    /// A reference to a file uploaded through the Files API.
    pub fn file_id(file_id: impl Into<String>) -> Self {
        Self::FileId(file_id.into())
    }

    /// A reference to a video Muse generated, for a Video 2 reference video.
    pub fn video_id(video_id: impl Into<String>) -> Self {
        Self::VideoId(video_id.into())
    }

    /// The wire object for a `kind` input (`image`, `video` or `audio`), or `None` for a video
    /// ID outside a reference video.
    pub(super) fn to_wire(&self, kind: &str) -> Option<Value> {
        let (key, value) = match self {
            Self::Url(url) => (format!("{kind}_url"), url),
            Self::FileId(file_id) => ("file_id".to_string(), file_id),
            Self::VideoId(video_id) if kind == "video" => ("video_id".to_string(), video_id),
            Self::VideoId(_) => return None,
        };
        Some(Value::Object(Map::from_iter([(key, Value::from(value.clone()))])))
    }
}

/// An `InvalidInput` error for a Muse media request refused before sending.
pub(super) fn invalid(code: &'static str, message: String) -> AdkError {
    AdkError::new(ErrorComponent::Model, ErrorCategory::InvalidInput, code, message)
        .with_provider("muse")
}

/// The `safety_identifier` for `end_user`, which Meta takes at 1 to 64 characters.
pub(super) fn safety_identifier(end_user: &EndUser) -> Result<Value, AdkError> {
    let length = end_user.id.chars().count();
    if length == 0 || length > MAX_SAFETY_IDENTIFIER_CHARS {
        return Err(invalid(
            "model.muse.invalid_safety_identifier",
            format!(
                "Meta's safety_identifier takes 1 to {MAX_SAFETY_IDENTIFIER_CHARS} characters, \
                 and the end user's identifier has {length}; use EndUser::hashed, which gives 64 \
                 hex characters"
            ),
        ));
    }
    Ok(Value::from(end_user.id.clone()))
}

/// The receipt of a Muse media call to `model` billed as `usage`.
pub(super) fn receipt(model: &str, usage: &MeteredUsage) -> Receipt {
    let receipt = Receipt::new(model, String::new()).with_provider("muse");
    match usage.cost_micro_usd {
        Some(cost) => receipt.with_cost_micro_usd(cost),
        None => receipt,
    }
}

/// `error` carrying `receipt` under `details.metadata["receipts"]`, for an error after a call
/// that was billed.
pub(super) fn with_receipt(mut error: AdkError, receipt: &Receipt) -> AdkError {
    if let Ok(receipt) = serde_json::to_value(receipt) {
        error
            .details
            .metadata
            .insert(DECISION_TURN_RECEIPTS_KEY.to_string(), Value::Array(vec![receipt]));
    }
    error
}

/// The error of a transport failure on a Muse `api` request.
pub(super) fn transport_error(api: &str, error: &reqwest::Error) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        crate::http_timeouts::transport_category(error),
        "model.muse.request",
        format!("Muse {api} request failed: {error}"),
    )
    .with_provider("muse")
}

/// `error`, for a generation that was sent and whose answer was lost: Meta may have accepted
/// and billed it, so it is not retryable, since a second attempt can bill a second one.
fn sent_but_lost(mut error: AdkError) -> AdkError {
    error.message.push_str(
        "; the request was sent, so Meta may have accepted and billed it, and the spend hold was \
         committed — check before sending it again",
    );
    error.retry = RetryHint { should_retry: false, ..RetryHint::default() };
    error
}

/// The answer to a generation POST that reached Meta.
pub(super) enum Posted {
    /// The body of a successful answer.
    Answer(String),
    /// The request was sent and its answer lost (a timeout, a dropped connection, a body that
    /// could not be read): Meta may have billed it. Not retryable.
    Lost(AdkError),
}

/// Reads the outcome of sending a generation POST to the Muse `api`.
///
/// # Errors
///
/// A connection that never opened ([`transport_error`]) and an unsuccessful answer
/// ([`api_error`]), neither of which Meta bills; a caller may send the request again.
pub(super) async fn read_posted(
    sent: Result<reqwest::Response, reqwest::Error>,
    api: &str,
) -> Result<Posted, AdkError> {
    let response = match sent {
        Ok(response) => response,
        Err(error) if error.is_connect() => return Err(transport_error(api, &error)),
        Err(error) => return Ok(Posted::Lost(sent_but_lost(transport_error(api, &error)))),
    };
    if !response.status().is_success() {
        return Err(api_error(response, api).await);
    }
    Ok(match response.text().await {
        Ok(text) => Posted::Answer(text),
        Err(error) => Posted::Lost(sent_but_lost(transport_error(api, &error))),
    })
}

/// The API error of an unsuccessful answer from the Muse `api` (`model.muse.api_error`, with
/// the HTTP status and any `Retry-After`).
pub(super) async fn api_error(response: reqwest::Response, api: &str) -> AdkError {
    let status = response.status();
    let status_code = status.as_u16();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(crate::retry::parse_retry_after);
    let error_text = response.text().await.unwrap_or_default();
    let error = AdkError::new(
        ErrorComponent::Model,
        crate::retry::category_for_status_code(status_code),
        "model.muse.api_error",
        format!(
            "Muse {api} API error (HTTP {status}): {}",
            adk_core::upstream_excerpt(&error_text)
        ),
    )
    .with_upstream_status(status_code)
    .with_provider("muse");
    crate::retry::with_retry_after(error, retry_after)
}

/// The body of a successful answer from the Muse `api`, or the API error ([`api_error`]).
pub(super) async fn read_text(response: reqwest::Response, api: &str) -> Result<String, AdkError> {
    if !response.status().is_success() {
        return Err(api_error(response, api).await);
    }
    response.text().await.map_err(|error| transport_error(api, &error))
}
