//! Error types for the adk-anthropic client.
//!
//! This module defines a comprehensive error type system for handling
//! all possible errors that can occur when interacting with the Anthropic API.

use std::error;
use std::fmt;
use std::io;
use std::str::Utf8Error;
use std::sync::Arc;

/// The main error type for the adk-anthropic client.
#[derive(Clone, Debug)]
pub enum Error {
    /// A generic API error occurred.
    Api {
        /// HTTP status code.
        status_code: u16,
        /// Error type string from the API.
        error_type: Option<String>,
        /// Human-readable error message.
        message: String,
        /// Request ID for debugging and support.
        request_id: Option<String>,
        /// Server-suggested retry delay in seconds.
        retry_after: Option<u64>,
    },

    /// Authentication error.
    Authentication {
        /// Human-readable error message.
        message: String,
    },

    /// Authorization/Permission error.
    Permission {
        /// Human-readable error message.
        message: String,
    },

    /// Resource not found.
    NotFound {
        /// Human-readable error message.
        message: String,
        /// Resource type.
        resource_type: Option<String>,
        /// Resource ID.
        resource_id: Option<String>,
    },

    /// Rate limit exceeded.
    RateLimit {
        /// Actual HTTP status, including 529 overload responses.
        status_code: u16,
        /// Human-readable error message.
        message: String,
        /// Time to wait before retrying, in seconds.
        retry_after: Option<u64>,
    },

    /// Bad request due to invalid parameters.
    BadRequest {
        /// Human-readable error message.
        message: String,
        /// Parameter that caused the error.
        param: Option<String>,
    },

    /// API timeout error.
    Timeout {
        /// HTTP status for a server timeout, absent for local transport timeouts.
        status_code: Option<u16>,
        /// Human-readable error message.
        message: String,
        /// Duration of the timeout in seconds.
        duration: Option<f64>,
    },

    /// Request was aborted by the client.
    Abort {
        /// Human-readable error message.
        message: String,
    },

    /// Connection error.
    Connection {
        /// Human-readable error message.
        message: String,
        /// Underlying cause.
        source: Option<Arc<dyn error::Error + Send + Sync>>,
    },

    /// Server returned a 500 internal error.
    InternalServer {
        /// Human-readable error message.
        message: String,
        /// Request ID for debugging and support.
        request_id: Option<String>,
        /// Server-suggested retry delay in seconds.
        retry_after: Option<u64>,
    },

    /// Server is overloaded or unavailable.
    ServiceUnavailable {
        /// Actual HTTP status of the unavailable response.
        status_code: u16,
        /// Human-readable error message.
        message: String,
        /// Time to wait before retrying, in seconds.
        retry_after: Option<u64>,
    },

    /// Error during JSON serialization or deserialization.
    Serialization {
        /// Human-readable error message.
        message: String,
        /// The underlying error.
        source: Option<Arc<dyn error::Error + Send + Sync>>,
    },

    /// I/O error.
    Io {
        /// Human-readable error message.
        message: String,
        /// The underlying error.
        source: Arc<io::Error>,
    },

    /// HTTP client error.
    HttpClient {
        /// Human-readable error message.
        message: String,
        /// The underlying error.
        source: Option<Arc<dyn error::Error + Send + Sync>>,
    },

    /// Error during validation of request parameters.
    Validation {
        /// Human-readable error message.
        message: String,
        /// Parameter that failed validation.
        param: Option<String>,
    },

    /// A URL parsing or manipulation error.
    Url {
        /// Human-readable error message.
        message: String,
        /// The underlying error.
        source: Option<url::ParseError>,
    },

    /// A streaming error occurred.
    Streaming {
        /// Human-readable error message.
        message: String,
        /// The underlying error.
        source: Option<Arc<dyn error::Error + Send + Sync>>,
    },

    /// Encoding/decoding error.
    Encoding {
        /// Human-readable error message.
        message: String,
        /// The underlying error.
        source: Option<Arc<dyn error::Error + Send + Sync>>,
    },

    /// Unknown error.
    Unknown {
        /// Human-readable error message.
        message: String,
    },

    /// Unimplemented functionality.
    ToDo {
        /// Human-readable error message.
        message: String,
    },
}

impl Error {
    /// Creates a new API error.
    pub fn api(
        status_code: u16,
        error_type: Option<String>,
        message: String,
        request_id: Option<String>,
    ) -> Self {
        Error::Api { status_code, error_type, message, request_id, retry_after: None }
    }

    /// Creates a new authentication error.
    pub fn authentication(message: impl Into<String>) -> Self {
        Error::Authentication { message: message.into() }
    }

    /// Creates a new permission error.
    pub fn permission(message: impl Into<String>) -> Self {
        Error::Permission { message: message.into() }
    }

    /// Creates a new not found error.
    pub fn not_found(
        message: impl Into<String>,
        resource_type: Option<String>,
        resource_id: Option<String>,
    ) -> Self {
        Error::NotFound { message: message.into(), resource_type, resource_id }
    }

    /// Creates a new rate limit error.
    pub fn rate_limit(message: impl Into<String>, retry_after: Option<u64>) -> Self {
        Error::RateLimit { status_code: 429, message: message.into(), retry_after }
    }

    /// Creates a new bad request error.
    pub fn bad_request(message: impl Into<String>, param: Option<String>) -> Self {
        Error::BadRequest { message: message.into(), param }
    }

    /// Creates a new timeout error.
    pub fn timeout(message: impl Into<String>, duration: Option<f64>) -> Self {
        Error::Timeout { status_code: None, message: message.into(), duration }
    }

    /// Creates a new abort error.
    pub fn abort(message: impl Into<String>) -> Self {
        Error::Abort { message: message.into() }
    }

    /// Creates a new connection error.
    pub fn connection(
        message: impl Into<String>,
        source: Option<Box<dyn error::Error + Send + Sync>>,
    ) -> Self {
        Error::Connection { message: message.into(), source: source.map(Arc::from) }
    }

    /// Creates a new internal server error.
    pub fn internal_server(message: impl Into<String>, request_id: Option<String>) -> Self {
        Error::InternalServer { message: message.into(), request_id, retry_after: None }
    }

    /// Creates an Anthropic overloaded-service error (HTTP 529).
    pub fn service_unavailable(message: impl Into<String>, retry_after: Option<u64>) -> Self {
        Error::ServiceUnavailable { status_code: 529, message: message.into(), retry_after }
    }

    /// Creates a new serialization error.
    pub fn serialization(
        message: impl Into<String>,
        source: Option<Box<dyn error::Error + Send + Sync>>,
    ) -> Self {
        Error::Serialization { message: message.into(), source: source.map(Arc::from) }
    }

    /// Creates a new I/O error.
    pub fn io(message: impl Into<String>, source: io::Error) -> Self {
        Error::Io { message: message.into(), source: Arc::new(source) }
    }

    /// Creates a new HTTP client error.
    pub fn http_client(
        message: impl Into<String>,
        source: Option<Box<dyn error::Error + Send + Sync>>,
    ) -> Self {
        Error::HttpClient { message: message.into(), source: source.map(Arc::from) }
    }

    /// Creates a new validation error.
    pub fn validation(message: impl Into<String>, param: Option<String>) -> Self {
        Error::Validation { message: message.into(), param }
    }

    /// Creates a new URL error.
    pub fn url(message: impl Into<String>, source: Option<url::ParseError>) -> Self {
        Error::Url { message: message.into(), source }
    }

    /// Creates a new streaming error.
    pub fn streaming(
        message: impl Into<String>,
        source: Option<Box<dyn error::Error + Send + Sync>>,
    ) -> Self {
        Error::Streaming { message: message.into(), source: source.map(Arc::from) }
    }

    /// Creates a new encoding error.
    pub fn encoding(
        message: impl Into<String>,
        source: Option<Box<dyn error::Error + Send + Sync>>,
    ) -> Self {
        Error::Encoding { message: message.into(), source: source.map(Arc::from) }
    }

    /// Creates a new unknown error.
    pub fn unknown(message: impl Into<String>) -> Self {
        Error::Unknown { message: message.into() }
    }

    /// Creates a new ToDo error for unimplemented functionality.
    pub fn todo(message: impl Into<String>) -> Self {
        Error::ToDo { message: message.into() }
    }

    /// Returns true if this error is related to authentication: `Authentication`, or
    /// `Api` with status 401.
    pub fn is_authentication(&self) -> bool {
        matches!(self, Error::Authentication { .. } | Error::Api { status_code: 401, .. })
    }

    /// Returns true if this error is related to permissions: `Permission`, or `Api` with
    /// status 403.
    pub fn is_permission(&self) -> bool {
        matches!(self, Error::Permission { .. } | Error::Api { status_code: 403, .. })
    }

    /// Returns true if this error is a "not found" error: `NotFound`, or `Api` with
    /// status 404.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Error::NotFound { .. } | Error::Api { status_code: 404, .. })
    }

    /// Returns true if this error is related to rate limiting: `RateLimit`, or `Api` with
    /// status 429 or 529.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_anthropic::Error;
    ///
    /// assert!(Error::rate_limit("Busy", None).is_rate_limit());
    /// let detailed = Error::api(429, Some("rate_limit_error".into()), "Busy".into(), None);
    /// assert!(detailed.is_rate_limit());
    /// ```
    pub fn is_rate_limit(&self) -> bool {
        matches!(self, Error::RateLimit { .. } | Error::Api { status_code: 429 | 529, .. })
    }

    /// Returns true if this error is a bad request: `BadRequest`, or `Api` with status 400.
    pub fn is_bad_request(&self) -> bool {
        matches!(self, Error::BadRequest { .. } | Error::Api { status_code: 400, .. })
    }

    /// Returns true if this error is a timeout: `Timeout`, or `Api` with status 408.
    pub fn is_timeout(&self) -> bool {
        matches!(self, Error::Timeout { .. } | Error::Api { status_code: 408, .. })
    }

    /// Returns true if this error is an abort.
    pub fn is_abort(&self) -> bool {
        matches!(self, Error::Abort { .. })
    }

    /// Returns true if this error is a connection error.
    pub fn is_connection(&self) -> bool {
        matches!(self, Error::Connection { .. })
    }

    /// Returns true if this error is a server error: `InternalServer`,
    /// `ServiceUnavailable`, or `Api` with status 500, 502, 503 or 504.
    pub fn is_server_error(&self) -> bool {
        matches!(
            self,
            Error::InternalServer { .. }
                | Error::ServiceUnavailable { .. }
                | Error::Api { status_code: 500 | 502..=504, .. }
        )
    }

    /// Returns true if this error is retryable.
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::Api { status_code, .. } => {
                matches!(status_code, 408 | 409 | 429 | 500..=599)
            }
            Error::Timeout { .. } => true,
            Error::Connection { .. } => true,
            Error::RateLimit { .. } => true,
            Error::ServiceUnavailable { .. } => true,
            Error::InternalServer { .. } => true,
            _ => false,
        }
    }

    /// Returns true if this error is a ToDo error.
    pub fn is_todo(&self) -> bool {
        matches!(self, Error::ToDo { .. })
    }

    /// Returns true if this error is a validation error.
    pub fn is_validation(&self) -> bool {
        matches!(self, Error::Validation { .. })
    }

    /// Returns the request ID associated with this error, if any.
    pub fn request_id(&self) -> Option<&str> {
        match self {
            Error::Api { request_id, .. } => request_id.as_deref(),
            Error::InternalServer { request_id, .. } => request_id.as_deref(),
            _ => None,
        }
    }

    /// Returns the server-suggested retry delay in seconds.
    ///
    /// # Example
    ///
    /// ```
    /// let error = adk_anthropic::Error::rate_limit("Busy", Some(7));
    /// assert_eq!(error.retry_after(), Some(7));
    /// ```
    pub fn retry_after(&self) -> Option<u64> {
        match self {
            Self::Api { retry_after, .. }
            | Self::RateLimit { retry_after, .. }
            | Self::InternalServer { retry_after, .. }
            | Self::ServiceUnavailable { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// Returns the status code associated with this error, if any.
    pub fn status_code(&self) -> Option<u16> {
        match self {
            Error::Api { status_code, .. }
            | Error::RateLimit { status_code, .. }
            | Error::ServiceUnavailable { status_code, .. } => Some(*status_code),
            Error::Timeout { status_code, .. } => *status_code,
            Error::InternalServer { .. } => Some(500),
            Error::Authentication { .. } => Some(401),
            Error::Permission { .. } => Some(403),
            Error::NotFound { .. } => Some(404),
            Error::BadRequest { .. } => Some(400),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api { message, error_type, request_id, .. } => {
                if let Some(error_type) = error_type {
                    if let Some(request_id) = request_id {
                        write!(f, "{error_type}: {message} (Request ID: {request_id})")
                    } else {
                        write!(f, "{error_type}: {message}")
                    }
                } else if let Some(request_id) = request_id {
                    write!(f, "API error: {message} (Request ID: {request_id})")
                } else {
                    write!(f, "API error: {message}")
                }
            }
            Error::Authentication { message } => {
                write!(f, "Authentication error: {message}")
            }
            Error::Permission { message } => {
                write!(f, "Permission error: {message}")
            }
            Error::NotFound { message, resource_type, resource_id } => {
                let prefix = if let Some(resource_type) = resource_type {
                    format!("Resource not found ({resource_type})")
                } else {
                    "Resource not found".to_string()
                };

                let suffix = if let Some(resource_id) = resource_id {
                    format!(" [ID: {resource_id}]")
                } else {
                    "".to_string()
                };

                write!(f, "{prefix}: {message}{suffix}")
            }
            Error::RateLimit { message, retry_after, .. } => {
                if let Some(retry_after) = retry_after {
                    write!(f, "Rate limit exceeded: {message} (retry after {retry_after} seconds)")
                } else {
                    write!(f, "Rate limit exceeded: {message}")
                }
            }
            Error::BadRequest { message, param } => {
                if let Some(param) = param {
                    write!(f, "Bad request: {message} (parameter: {param})")
                } else {
                    write!(f, "Bad request: {message}")
                }
            }
            Error::Timeout { message, duration, .. } => {
                if let Some(duration) = duration {
                    write!(f, "Timeout error: {message} ({duration} seconds)")
                } else {
                    write!(f, "Timeout error: {message}")
                }
            }
            Error::Abort { message } => {
                write!(f, "Request aborted: {message}")
            }
            Error::Connection { message, .. } => {
                write!(f, "Connection error: {message}")
            }
            Error::InternalServer { message, request_id, .. } => {
                if let Some(request_id) = request_id {
                    write!(f, "Internal server error: {message} (Request ID: {request_id})")
                } else {
                    write!(f, "Internal server error: {message}")
                }
            }
            Error::ServiceUnavailable { message, retry_after, .. } => {
                if let Some(retry_after) = retry_after {
                    write!(f, "Service unavailable: {message} (retry after {retry_after} seconds)")
                } else {
                    write!(f, "Service unavailable: {message}")
                }
            }
            Error::Serialization { message, .. } => {
                write!(f, "Serialization error: {message}")
            }
            Error::Io { message, .. } => {
                write!(f, "I/O error: {message}")
            }
            Error::HttpClient { message, .. } => {
                write!(f, "HTTP client error: {message}")
            }
            Error::Validation { message, param } => {
                if let Some(param) = param {
                    write!(f, "Validation error: {message} (parameter: {param})")
                } else {
                    write!(f, "Validation error: {message}")
                }
            }
            Error::Url { message, .. } => {
                write!(f, "URL error: {message}")
            }
            Error::Streaming { message, .. } => {
                write!(f, "Streaming error: {message}")
            }
            Error::Encoding { message, .. } => {
                write!(f, "Encoding error: {message}")
            }
            Error::Unknown { message } => {
                write!(f, "Unknown error: {message}")
            }
            Error::ToDo { message } => {
                write!(f, "Unimplemented: {message}")
            }
        }
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Error::Connection { source, .. } => {
                source.as_ref().map(|e| e.as_ref() as &(dyn error::Error + 'static))
            }
            Error::Serialization { source, .. } => {
                source.as_ref().map(|e| e.as_ref() as &(dyn error::Error + 'static))
            }
            Error::Io { source, .. } => Some(source),
            Error::HttpClient { source, .. } => {
                source.as_ref().map(|e| e.as_ref() as &(dyn error::Error + 'static))
            }
            Error::Url { source, .. } => {
                source.as_ref().map(|e| e as &(dyn error::Error + 'static))
            }
            Error::Streaming { source, .. } => {
                source.as_ref().map(|e| e.as_ref() as &(dyn error::Error + 'static))
            }
            Error::Encoding { source, .. } => {
                source.as_ref().map(|e| e.as_ref() as &(dyn error::Error + 'static))
            }
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Error::io(err.to_string(), err)
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Error::serialization(format!("JSON error: {err}"), Some(Box::new(err)))
    }
}

impl From<url::ParseError> for Error {
    fn from(err: url::ParseError) -> Self {
        Error::url(format!("URL parse error: {err}"), Some(err))
    }
}

impl From<Utf8Error> for Error {
    fn from(err: Utf8Error) -> Self {
        Error::encoding(format!("UTF-8 error: {err}"), Some(Box::new(err)))
    }
}

/// Maps a mid-stream SSE `error` event onto the variant the same failure gets
/// as an HTTP error response, so retry decisions match.
///
/// # Example
///
/// ```
/// use adk_anthropic::{ApiError, Error};
///
/// let error = Error::from(ApiError {
///     error_type: "overloaded_error".to_string(),
///     message: "Overloaded".to_string(),
/// });
/// assert!(error.is_retryable());
/// ```
impl From<crate::types::ApiError> for Error {
    fn from(err: crate::types::ApiError) -> Self {
        let crate::types::ApiError { error_type, message } = err;
        match error_type.as_str() {
            "overloaded_error" => Error::service_unavailable(message, None),
            "rate_limit_error" => Error::rate_limit(message, None),
            "api_error" => Error::internal_server(message, None),
            "timeout_error" => Error::timeout(message, None),
            "authentication_error" => Error::authentication(message),
            "permission_error" => Error::permission(message),
            "not_found_error" => Error::not_found(message, None, None),
            "invalid_request_error" => Error::bad_request(message, None),
            "billing_error" => Error::api(402, Some(error_type), message, None),
            "request_too_large" => Error::api(413, Some(error_type), message, None),
            _ => Error::streaming(format!("{error_type}: {message}"), None),
        }
    }
}

/// A specialized Result type for adk-anthropic operations.
pub type Result<T> = std::result::Result<T, Error>;
