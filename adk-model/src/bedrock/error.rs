//! AWS SDK failures as [`AdkError`]s, in the categories the other clients report.

use std::error::Error;
use std::time::Duration;

use adk_core::{AdkError, ErrorCategory, ErrorComponent, upstream_excerpt};
use aws_sdk_bedrockruntime::config::http::HttpResponse;
use aws_sdk_bedrockruntime::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_bedrockruntime::types::error::ConverseStreamOutputError;

use crate::error_metadata::with_code;
use crate::retry::{category_for_status_code, parse_retry_after, with_retry_after};

/// The category of a failure the service reported, by its exception name, then by its HTTP
/// status. A failure with neither happened while the model was generating, so it is the
/// service's.
fn category(code: Option<&str>, status: Option<u16>) -> ErrorCategory {
    match code {
        Some("ThrottlingException" | "TooManyRequestsException") => ErrorCategory::RateLimited,
        Some("ModelTimeoutException") => ErrorCategory::Timeout,
        // Bedrock answers a model that is still loading with 429, and a failure inside the
        // model with 424; it documents both as worth another attempt.
        Some(
            "ServiceUnavailableException"
            | "InternalServerException"
            | "ModelNotReadyException"
            | "ModelErrorException"
            | "ModelStreamErrorException",
        ) => ErrorCategory::Unavailable,
        Some("ServiceQuotaExceededException") => ErrorCategory::ResourceExhausted,
        Some("ResourceNotFoundException") => ErrorCategory::NotFound,
        Some("ValidationException") => ErrorCategory::InvalidInput,
        Some("AccessDeniedException") => ErrorCategory::Forbidden,
        // AWS answers a missing, malformed or expired credential with 403.
        Some(
            "UnrecognizedClientException"
            | "ExpiredTokenException"
            | "InvalidSignatureException"
            | "IncompleteSignature"
            | "InvalidClientTokenId"
            | "MissingAuthenticationToken"
            | "MissingAuthenticationTokenException",
        ) => ErrorCategory::Unauthorized,
        _ => status.map_or(ErrorCategory::Unavailable, category_for_status_code),
    }
}

/// What a request was about, for the message of an error it failed with.
pub(super) struct Target<'a> {
    pub(super) region: &'a str,
    pub(super) model_id: &'a str,
}

impl Target<'_> {
    fn error(&self, category: ErrorCategory, code: &'static str, detail: &str) -> AdkError {
        AdkError::new(
            ErrorComponent::Model,
            category,
            code,
            format!(
                "Bedrock API error for region={}, model={}: {detail}",
                self.region, self.model_id
            ),
        )
        .with_provider("bedrock")
    }

    fn reported(&self, code: Option<&str>, message: Option<&str>, status: Option<u16>) -> AdkError {
        let detail = match (code, message.map(upstream_excerpt).filter(|text| !text.is_empty())) {
            (Some(code), Some(message)) => format!("{code}: {message}"),
            (Some(code), None) => code.to_string(),
            (None, Some(message)) => message.to_string(),
            (None, None) => "the service reported an error without a message".to_string(),
        };
        let mut error = self.error(category(code, status), "model.bedrock.api_error", &detail);
        if let Some(status) = status {
            error = error.with_upstream_status(status);
        }
        with_code(error, code)
    }

    /// A failure to reach the service or to read its answer.
    fn transport<E, R>(&self, error: &SdkError<E, R>) -> AdkError
    where
        E: Error + 'static,
        R: std::fmt::Debug,
    {
        // The SDK names only the stage that failed; the cause is in the source chain.
        let detail = std::iter::successors(Some(error as &dyn Error), |&error| error.source())
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": ");
        let (category, code) = match error {
            SdkError::TimeoutError(_) => (ErrorCategory::Timeout, "model.bedrock.timeout"),
            SdkError::DispatchFailure(failure) if failure.is_timeout() => {
                (ErrorCategory::Timeout, "model.bedrock.timeout")
            }
            SdkError::DispatchFailure(failure) if failure.is_io() => {
                (ErrorCategory::Unavailable, "model.bedrock.request")
            }
            // The connection broke while the answer was being read.
            SdkError::ResponseError(_) => (ErrorCategory::Unavailable, "model.bedrock.request"),
            // Missing credentials and a malformed request fail the same way each time.
            _ => (ErrorCategory::Internal, "model.bedrock.request"),
        };
        self.error(category, code, &detail)
    }

    /// The error of a call the service did not answer with a success.
    pub(super) fn send_error<E>(&self, error: &SdkError<E, HttpResponse>) -> AdkError
    where
        E: ProvideErrorMetadata + Error + 'static,
    {
        let Some(response) = error.raw_response() else {
            return self.transport(error);
        };
        let status = response.status();
        let mapped = match error.as_service_error() {
            Some(service) => {
                self.reported(service.code(), service.message(), Some(status.as_u16()))
            }
            None if status.is_success() => self.transport(error),
            None => self.reported(None, None, Some(status.as_u16())),
        };
        let header = |name| response.headers().get(name);
        // AWS sends its own header in milliseconds.
        let retry_after = header("x-amz-retry-after")
            .and_then(|value| value.trim().parse().ok().map(Duration::from_millis))
            .or_else(|| header("retry-after").and_then(parse_retry_after));
        with_retry_after(mapped, retry_after)
    }

    /// The stream ended before the message did, so the answer or a call may be cut short.
    pub(super) fn incomplete_stream(&self) -> AdkError {
        self.error(
            ErrorCategory::Unavailable,
            "model.bedrock.incomplete_stream",
            "the stream ended before the message stopped",
        )
    }

    /// The error of a stream that failed after it opened.
    pub(super) fn stream_error<R>(&self, error: &SdkError<ConverseStreamOutputError, R>) -> AdkError
    where
        R: std::fmt::Debug,
    {
        use ConverseStreamOutputError as Reported;
        let Some(reported) = error.as_service_error() else {
            return self.transport(error);
        };
        // An exception inside the stream is named by its event, not by its payload.
        let (code, status) = match reported {
            Reported::InternalServerException(_) => (Some("InternalServerException"), Some(500)),
            Reported::ModelStreamErrorException(_) => {
                (Some("ModelStreamErrorException"), Some(424))
            }
            Reported::ServiceUnavailableException(_) => {
                (Some("ServiceUnavailableException"), Some(503))
            }
            Reported::ThrottlingException(_) => (Some("ThrottlingException"), Some(429)),
            Reported::ValidationException(_) => (Some("ValidationException"), Some(400)),
            other => (other.code(), None),
        };
        self.reported(code, reported.message(), status)
    }
}

/// Whether the model takes tools, but not in a streamed request: some models on Bedrock
/// support tool use in `Converse` only.
pub(super) fn refuses_streamed_tools(error: &AdkError) -> bool {
    let message = error.message.to_lowercase();
    error.category == ErrorCategory::InvalidInput
        && message.contains("tool")
        && message.contains("streaming")
}
