use crate::{
    backend,
    batch::{BatchBuilder, BatchHandle},
    cache::{CacheBuilder, CachedContentHandle},
    embedding::{
        BatchContentEmbeddingResponse, BatchEmbedContentsRequest, ContentEmbeddingResponse,
        EmbedBuilder, EmbedContentRequest,
    },
    files::{
        handle::FileHandle,
        model::{File, ListFilesResponse},
    },
    generation::{ContentBuilder, GenerateContentRequest, GenerationConfig, GenerationResponse},
};
use eventsource_stream::EventStreamError;
use futures::Stream;
#[cfg(feature = "vertex")]
use google_cloud_aiplatform_v1::client::PredictionService;
#[cfg(feature = "vertex")]
use google_cloud_auth::credentials::{self, Credentials};
use mime::Mime;
use reqwest::{
    ClientBuilder,
    header::{HeaderMap, HeaderValue, InvalidHeaderValue},
};
use serde::{Deserialize, Serialize};
use snafu::{ResultExt, Snafu};
use std::{
    fmt::{self, Formatter},
    sync::{Arc, LazyLock},
};
use tracing::{Span, instrument};
use url::Url;

use crate::batch::model::*;
use crate::cache::model::*;

static DEFAULT_BASE_URL: LazyLock<Url> = LazyLock::new(|| {
    Url::parse("https://generativelanguage.googleapis.com/v1beta/")
        .expect("unreachable error: failed to parse default base URL")
});
static V1_BASE_URL: LazyLock<Url> = LazyLock::new(|| {
    Url::parse("https://generativelanguage.googleapis.com/v1/")
        .expect("unreachable error: failed to parse v1 base URL")
});

// ══════════════════════════════════════════════════════════════════════
// Model enum
// ══════════════════════════════════════════════════════════════════════

/// Available Gemini model identifiers.
///
/// Each variant maps to a specific model version on the Gemini API.
/// Use [`Model::Custom`] for model IDs not yet represented as variants.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub enum Model {
    // ── Gemini 3.5 ──────────────────────────────────────────────
    /// Gemini 3.5 Flash (deprecated; the Gemini API routes it to Gemini 3.6 Flash).
    #[serde(rename = "models/gemini-3.5-flash")]
    Gemini35Flash,

    // ── Gemini 3.1 ────────────────────────────────────────────────
    /// Gemini 3.1 Pro preview — strongest reasoning.
    #[serde(rename = "models/gemini-3.1-pro-preview")]
    Gemini31ProPreview,
    /// Gemini 3.1 Flash Lite (deprecated, shuts down 2027-05-07). Use
    /// [`Model::gemini_3_5_flash_lite`] instead.
    #[serde(rename = "models/gemini-3.1-flash-lite")]
    Gemini31FlashLite,
    /// Gemini 3.1 Flash Image (Nano Banana 2), deprecated in favour of
    /// `gemini-nano-banana-2.1`.
    #[serde(rename = "models/gemini-3.1-flash-image")]
    Gemini31FlashImage,

    // ── Gemini 3 ─────────────────────────────────────────────────
    /// Gemini 3 Pro preview (retired).
    #[deprecated(note = "Retired. Use Model::Gemini31ProPreview instead.")]
    #[serde(rename = "models/gemini-3-pro-preview")]
    Gemini3ProPreview,
    /// Gemini 3 Pro Image (Nano Banana Pro) — GA multimodal output.
    #[serde(rename = "models/gemini-3-pro-image")]
    Gemini3ProImage,
    /// Gemini 3 Pro Image preview (deprecated).
    #[deprecated(note = "Shut down June 25, 2026. Use Model::Gemini3ProImage instead.")]
    #[serde(rename = "models/gemini-3-pro-image-preview")]
    Gemini3ProImagePreview,
    /// Gemini 3 Flash preview (deprecated). Use [`Model::gemini_3_6_flash`] or the default
    /// [`Model::gemini_helium`] instead.
    #[serde(rename = "models/gemini-3-flash-preview")]
    Gemini3FlashPreview,

    // ── Gemini 2.5 ───────────────────────────────────────────────
    /// Gemini 2.5 Pro — advanced reasoning.
    #[serde(rename = "models/gemini-2.5-pro")]
    Gemini25Pro,
    /// Gemini 2.5 Pro preview with TTS support.
    #[serde(rename = "models/gemini-2.5-pro-preview-tts")]
    Gemini25ProPreviewTts,
    /// Gemini 2.5 Flash.
    #[serde(rename = "models/gemini-2.5-flash")]
    Gemini25Flash,
    /// Gemini 2.5 Flash preview (September 2025).
    #[serde(rename = "models/gemini-2.5-flash-preview-09-2025")]
    Gemini25FlashPreview092025,
    /// Gemini 2.5 Flash with image generation.
    #[serde(rename = "models/gemini-2.5-flash-image")]
    Gemini25FlashImage,
    /// Deprecated: use `Gemini25FlashImage` instead.
    #[deprecated(note = "Use Model::Gemini25FlashImage instead")]
    #[serde(rename = "models/gemini-2.5-flash-image-preview")]
    Gemini25FlashImagePreview,
    /// Gemini 2.5 Flash native audio preview (December 2025).
    #[serde(rename = "models/gemini-2.5-flash-native-audio-preview-12-2025")]
    Gemini25FlashLive122025,
    /// Gemini 2.5 Flash native audio preview (September 2025).
    #[serde(rename = "models/gemini-2.5-flash-native-audio-preview-09-2025")]
    Gemini25FlashLive092025,
    /// Gemini 2.5 Flash preview with TTS support.
    #[serde(rename = "models/gemini-2.5-flash-preview-tts")]
    Gemini25FlashPreviewTts,
    /// Gemini 2.5 Flash Lite — cost-efficient.
    #[serde(rename = "models/gemini-2.5-flash-lite")]
    Gemini25FlashLite,
    /// Gemini 2.5 Flash Lite preview (September 2025).
    #[serde(rename = "models/gemini-2.5-flash-lite-preview-09-2025")]
    Gemini25FlashLitePreview092025,

    // ── Embedding models ─────────────────────────────────────────
    /// Gemini Embedding 2 — GA multimodal embeddings (text, image, video, audio, PDF).
    #[serde(rename = "models/gemini-embedding-2")]
    GeminiEmbedding2,
    /// Gemini Embedding 001 (3072 dimensions). Replaces text-embedding-004.
    #[serde(rename = "models/gemini-embedding-001")]
    GeminiEmbedding001,

    // ── Custom ───────────────────────────────────────────────────
    /// A custom model identifier string (e.g. `"models/my-tuned-model"`).
    #[serde(untagged)]
    Custom(String),
}

impl Default for Model {
    fn default() -> Self {
        Self::gemini_helium()
    }
}

impl Model {
    /// Return Gemini Helium, the Gemini default, which Google says succeeds Gemini 4 Hydrogen.
    ///
    /// Helium takes every thinking level from `minimal` to `xhigh` and thinks at `high` unless
    /// a request sets a level; it takes no sampling parameters or explicit context caching,
    /// and returns text only. This factory avoids adding a new enum variant whenever Google
    /// releases a model while preserving exhaustive matches for existing callers.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_gemini::Model;
    ///
    /// assert_eq!(Model::gemini_helium(), Model::default());
    /// assert_eq!(Model::gemini_helium().as_str(), "models/gemini-helium");
    /// ```
    pub fn gemini_helium() -> Self {
        Self::Custom("models/gemini-helium".to_string())
    }

    /// Return Gemini 4 Hydrogen, for coding and agentic work.
    ///
    /// The Gemini 4 models take no `minimal` thinking level, sampling parameters or explicit
    /// context caching, and Hydrogen thinks at `high` unless a request sets a level.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_gemini::Model;
    ///
    /// assert_eq!(Model::gemini_4_hydrogen().as_str(), "models/gemini-4-hydrogen");
    /// ```
    pub fn gemini_4_hydrogen() -> Self {
        Self::Custom("models/gemini-4-hydrogen".to_string())
    }

    /// Return Gemini 3.8 Flash, the previous-generation Flash model and the default before
    /// [`Model::gemini_helium`].
    ///
    /// It supports explicit context caching, which the Gemini 4 models and Gemini Helium
    /// refuse.
    pub fn gemini_3_8_flash() -> Self {
        Self::Custom("models/gemini-3.8-flash".to_string())
    }

    /// Return Gemini 3.7 Flash.
    ///
    /// Deprecated by Google: the Gemini API routes it to Gemini 3.8 Flash, and Vertex AI
    /// retires it on 2027-01-28. Use [`Model::gemini_3_8_flash`].
    pub fn gemini_3_7_flash() -> Self {
        Self::Custom("models/gemini-3.7-flash".to_string())
    }

    /// Return Gemini 3.6 Flash.
    pub fn gemini_3_6_flash() -> Self {
        Self::Custom("models/gemini-3.6-flash".to_string())
    }

    /// Return Gemini 3.5 Flash-Lite, the most cost-efficient GA model.
    pub fn gemini_3_5_flash_lite() -> Self {
        Self::Custom("models/gemini-3.5-flash-lite".to_string())
    }

    /// Returns the model identifier as a string slice.
    pub fn as_str(&self) -> &str {
        #[allow(deprecated)]
        match self {
            Model::Gemini35Flash => "models/gemini-3.5-flash",
            Model::Gemini31ProPreview => "models/gemini-3.1-pro-preview",
            Model::Gemini31FlashLite => "models/gemini-3.1-flash-lite",
            Model::Gemini31FlashImage => "models/gemini-3.1-flash-image",
            Model::Gemini3ProPreview => "models/gemini-3-pro-preview",
            Model::Gemini3ProImage => "models/gemini-3-pro-image",
            Model::Gemini3ProImagePreview => "models/gemini-3-pro-image-preview",
            Model::Gemini3FlashPreview => "models/gemini-3-flash-preview",
            Model::Gemini25Pro => "models/gemini-2.5-pro",
            Model::Gemini25ProPreviewTts => "models/gemini-2.5-pro-preview-tts",
            Model::Gemini25Flash => "models/gemini-2.5-flash",
            Model::Gemini25FlashPreview092025 => "models/gemini-2.5-flash-preview-09-2025",
            Model::Gemini25FlashImage => "models/gemini-2.5-flash-image",
            Model::Gemini25FlashImagePreview => "models/gemini-2.5-flash-image-preview",
            Model::Gemini25FlashLive122025 => {
                "models/gemini-2.5-flash-native-audio-preview-12-2025"
            }
            Model::Gemini25FlashLive092025 => {
                "models/gemini-2.5-flash-native-audio-preview-09-2025"
            }
            Model::Gemini25FlashPreviewTts => "models/gemini-2.5-flash-preview-tts",
            Model::Gemini25FlashLite => "models/gemini-2.5-flash-lite",
            Model::Gemini25FlashLitePreview092025 => "models/gemini-2.5-flash-lite-preview-09-2025",
            Model::GeminiEmbedding2 => "models/gemini-embedding-2",
            Model::GeminiEmbedding001 => "models/gemini-embedding-001",
            Model::Custom(model) => model,
        }
    }

    /// Returns the Vertex AI model resource path for this model.
    pub fn vertex_model_path(&self, project_id: &str, location: &str) -> String {
        #[allow(deprecated)]
        let model_id = match self {
            Model::Gemini35Flash => "gemini-3.5-flash",
            Model::Gemini31ProPreview => "gemini-3.1-pro-preview",
            Model::Gemini31FlashLite => "gemini-3.1-flash-lite",
            Model::Gemini31FlashImage => "gemini-3.1-flash-image",
            Model::Gemini3ProPreview => "gemini-3-pro-preview",
            Model::Gemini3ProImage => "gemini-3-pro-image",
            Model::Gemini3ProImagePreview => "gemini-3-pro-image-preview",
            Model::Gemini3FlashPreview => "gemini-3-flash-preview",
            Model::Gemini25Pro => "gemini-2.5-pro",
            Model::Gemini25ProPreviewTts => "gemini-2.5-pro-preview-tts",
            Model::Gemini25Flash => "gemini-2.5-flash",
            Model::Gemini25FlashPreview092025 => "gemini-2.5-flash-preview-09-2025",
            Model::Gemini25FlashImage => "gemini-2.5-flash-image",
            Model::Gemini25FlashImagePreview => "gemini-2.5-flash-image-preview",
            Model::Gemini25FlashLive122025 => "gemini-2.5-flash-native-audio-preview-12-2025",
            Model::Gemini25FlashLive092025 => "gemini-2.5-flash-native-audio-preview-09-2025",
            Model::Gemini25FlashPreviewTts => "gemini-2.5-flash-preview-tts",
            Model::Gemini25FlashLite => "gemini-2.5-flash-lite",
            Model::Gemini25FlashLitePreview092025 => "gemini-2.5-flash-lite-preview-09-2025",
            Model::GeminiEmbedding2 => "gemini-embedding-2",
            Model::GeminiEmbedding001 => "gemini-embedding-001",
            Model::Custom(model) => {
                if model.starts_with("projects/") {
                    return model.clone();
                }
                if model.starts_with("publishers/") {
                    return format!("projects/{project_id}/locations/{location}/{model}");
                }
                model.strip_prefix("models/").unwrap_or(model)
            }
        };
        format!("projects/{project_id}/locations/{location}/publishers/google/models/{model_id}")
    }
}

impl From<String> for Model {
    #[allow(deprecated)]
    fn from(model: String) -> Self {
        // Match known model names (with or without "models/" prefix) to proper variants.
        let bare = model.strip_prefix("models/").unwrap_or(&model);
        match bare {
            // Gemini 3.5 models (latest generation)
            "gemini-3.5-flash" => Self::Gemini35Flash,
            // Gemini 3.1 models
            "gemini-3.1-pro-preview" => Self::Gemini31ProPreview,
            "gemini-3.1-flash-lite" => Self::Gemini31FlashLite,
            "gemini-3.1-flash-image" => Self::Gemini31FlashImage,
            // Gemini 3 models
            "gemini-3-pro-preview" => Self::Gemini3ProPreview,
            "gemini-3-pro-image" => Self::Gemini3ProImage,
            "gemini-3-pro-image-preview" => Self::Gemini3ProImagePreview,
            "gemini-3-flash-preview" => Self::Gemini3FlashPreview,
            // Gemini 2.5 models
            "gemini-2.5-pro" => Self::Gemini25Pro,
            "gemini-2.5-pro-preview-tts" => Self::Gemini25ProPreviewTts,
            "gemini-2.5-flash" => Self::Gemini25Flash,
            "gemini-2.5-flash-preview-09-2025" => Self::Gemini25FlashPreview092025,
            "gemini-2.5-flash-image" => Self::Gemini25FlashImage,
            "gemini-2.5-flash-image-preview" => Self::Gemini25FlashImagePreview,
            "gemini-2.5-flash-native-audio-preview-12-2025" => Self::Gemini25FlashLive122025,
            "gemini-2.5-flash-native-audio-preview-09-2025" => Self::Gemini25FlashLive092025,
            "gemini-2.5-flash-preview-tts" => Self::Gemini25FlashPreviewTts,
            "gemini-2.5-flash-lite" => Self::Gemini25FlashLite,
            "gemini-2.5-flash-lite-preview-09-2025" => Self::Gemini25FlashLitePreview092025,
            // Embedding models
            "gemini-embedding-2" => Self::GeminiEmbedding2,
            "gemini-embedding-001" => Self::GeminiEmbedding001,
            _ => Self::Custom(model),
        }
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        #[allow(deprecated)]
        match self {
            Model::Custom(model) => {
                // Ensure custom models always have the "models/" prefix for API URLs
                if model.starts_with("models/")
                    || model.starts_with("projects/")
                    || model.starts_with("publishers/")
                {
                    write!(f, "{model}")
                } else {
                    write!(f, "models/{model}")
                }
            }
            other => write!(f, "{}", other.as_str()),
        }
    }
}

// ══════════════════════════════════════════════════════════════════════
// Error enum
// ══════════════════════════════════════════════════════════════════════

/// Errors that can occur when interacting with the Gemini API.
#[derive(Debug, Snafu)]
#[snafu(visibility(pub))]
pub enum Error {
    /// The provided API key is not a valid HTTP header value.
    #[snafu(display("failed to parse API key"))]
    InvalidApiKey {
        /// The underlying header value error.
        source: InvalidHeaderValue,
    },

    /// Failed to construct a request URL (likely an incorrect model name).
    #[snafu(display("failed to construct URL (probably incorrect model name): {suffix}"))]
    ConstructUrl {
        /// The underlying URL parse error.
        source: url::ParseError,
        /// The URL suffix that failed to parse.
        suffix: String,
    },

    /// An HTTP request failed before reaching the server.
    #[snafu(display("failed to perform request: {source}"))]
    PerformRequestNew {
        /// The underlying reqwest error.
        source: reqwest::Error,
    },

    /// An HTTP request to a specific URL failed.
    #[snafu(display("failed to perform request to '{url}'"))]
    PerformRequest {
        /// The underlying reqwest error.
        source: reqwest::Error,
        /// The URL that was being requested.
        url: Url,
    },

    /// The server returned a non-success HTTP status code.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_gemini::ClientError;
    ///
    /// let error = ClientError::BadResponse {
    ///     code: 503,
    ///     description: None,
    ///     retry_after: Some("7".into()),
    /// };
    /// assert!(matches!(error, ClientError::BadResponse { retry_after: Some(_), .. }));
    /// ```
    #[snafu(display("bad response from server; code {code}; description: {}", description.as_deref().unwrap_or("none")))]
    BadResponse {
        /// The HTTP status code.
        code: u16,
        /// An optional error description from the server.
        description: Option<String>,
        /// The unparsed Retry-After header, for the caller's retry policy.
        retry_after: Option<String>,
    },

    /// A successful (2xx) response, or one event of a response stream, carried a
    /// top-level `error` object instead of generated content.
    ///
    /// The transport status was a success, so `code` is the status the error object
    /// reports, not an HTTP status of the response.
    #[snafu(display(
        "server reported an error inside a successful response; status {}; message: {}",
        status.as_deref().unwrap_or("none"),
        message.as_deref().unwrap_or("none")
    ))]
    ErrorInResponse {
        /// The error object's numeric `code`, an HTTP-style status such as 503.
        code: Option<u16>,
        /// The error object's `status`, a Google RPC status name such as `UNAVAILABLE`, or
        /// its string `code`, such as a Decisions block's `safety`, when it has no `status`.
        status: Option<String>,
        /// The error object's `message`.
        message: Option<String>,
        /// The response body or event data that carried the error object.
        description: String,
    },

    /// A required response header was missing.
    MissingResponseHeader {
        /// The name of the missing header.
        header: String,
    },

    /// Failed to read a Server-Sent Events (SSE) part from the stream.
    #[snafu(display("failed to obtain stream SSE part"))]
    BadPart {
        /// The underlying event stream error.
        source: EventStreamError<reqwest::Error>,
    },

    /// Failed to deserialize a JSON response body.
    #[snafu(display("failed to deserialize JSON response"))]
    Deserialize {
        /// The underlying serde_json error.
        source: serde_json::Error,
    },

    /// Failed to decode the response body.
    #[snafu(display("failed to generate content"))]
    DecodeResponse {
        /// The underlying reqwest error.
        source: reqwest::Error,
    },

    /// Failed to parse a URL string.
    #[snafu(display("failed to parse URL"))]
    UrlParse {
        /// The underlying URL parse error.
        source: url::ParseError,
    },

    /// Failed to build Google Cloud credentials.
    #[snafu(display("failed to build google cloud credentials"))]
    #[cfg(feature = "vertex")]
    GoogleCloudAuth {
        /// The underlying credentials build error.
        source: google_cloud_auth::build_errors::Error,
    },

    /// Failed to obtain Google Cloud auth headers.
    #[snafu(display("failed to obtain google cloud auth headers"))]
    #[cfg(feature = "vertex")]
    GoogleCloudCredentialHeaders {
        /// The underlying credentials error.
        source: google_cloud_auth::errors::CredentialsError,
    },

    /// Google Cloud credentials returned NotModified without cached headers.
    #[snafu(display("google cloud credentials returned NotModified without cached headers"))]
    GoogleCloudCredentialHeadersUnavailable,

    /// Failed to parse Google Cloud credentials JSON.
    #[snafu(display("failed to parse google cloud credentials JSON"))]
    GoogleCloudCredentialParse {
        /// The underlying JSON parse error.
        source: serde_json::Error,
    },

    /// Failed to build the Google Cloud Vertex AI client.
    #[snafu(display("failed to build google cloud vertex client"))]
    #[cfg(feature = "vertex")]
    GoogleCloudClientBuild {
        /// The underlying client builder error.
        source: google_cloud_gax::client_builder::Error,
    },

    /// Failed to send a request via the Google Cloud Vertex AI client.
    #[snafu(display("failed to send google cloud vertex request"))]
    #[cfg(feature = "vertex")]
    GoogleCloudRequest {
        /// The underlying Vertex AI error.
        source: google_cloud_aiplatform_v1::Error,
    },

    /// Failed to serialize a Google Cloud request payload.
    #[snafu(display("failed to serialize google cloud request"))]
    GoogleCloudRequestSerialize {
        /// The underlying serialization error.
        source: serde_json::Error,
    },

    /// Failed to deserialize a Google Cloud request payload.
    #[snafu(display("failed to deserialize google cloud request"))]
    GoogleCloudRequestDeserialize {
        /// The underlying deserialization error.
        source: serde_json::Error,
    },

    /// Failed to serialize a Google Cloud response.
    #[snafu(display("failed to serialize google cloud response"))]
    GoogleCloudResponseSerialize {
        /// The underlying serialization error.
        source: serde_json::Error,
    },

    /// Failed to deserialize a Google Cloud response.
    #[snafu(display("failed to deserialize google cloud response"))]
    GoogleCloudResponseDeserialize {
        /// The underlying deserialization error.
        source: serde_json::Error,
    },

    /// The Google Cloud request payload is not a JSON object.
    #[snafu(display("google cloud request payload is not an object"))]
    GoogleCloudRequestNotObject,

    /// Google Cloud configuration is required for this authentication mode.
    #[snafu(display("google cloud configuration is required for this authentication mode"))]
    MissingGoogleCloudConfig,

    /// Google Cloud authentication is required for this configuration.
    #[snafu(display("google cloud authentication is required for this configuration"))]
    MissingGoogleCloudAuth,

    /// The service account JSON is missing the `project_id` field.
    #[snafu(display("service account JSON is missing required field 'project_id'"))]
    MissingGoogleCloudProjectId,

    /// An API key is required for this configuration.
    #[snafu(display("api key is required for this configuration"))]
    MissingApiKey,

    /// The requested operation is not supported by the Vertex AI backend.
    #[snafu(display(
        "operation '{operation}' is not supported with the google cloud vertex backend (files, batch, and interactions APIs are Studio-only)"
    ))]
    GoogleCloudUnsupported {
        /// The unsupported operation name.
        operation: &'static str,
    },

    /// Failed to create a tokio runtime for the Google Cloud client.
    #[snafu(display("failed to create tokio runtime for google cloud client"))]
    TokioRuntime {
        /// The underlying I/O error.
        source: std::io::Error,
    },

    /// The Google Cloud client initialization thread panicked.
    #[snafu(display("google cloud client initialization thread panicked"))]
    GoogleCloudInitThreadPanicked,

    /// An I/O error occurred during file operations.
    #[snafu(display("I/O error during file operations"))]
    Io {
        /// The underlying I/O error.
        source: std::io::Error,
    },

    /// The generation config is invalid.
    #[snafu(display("invalid generation config: {message}"))]
    InvalidGenerationConfig {
        /// Description of the validation failure.
        message: String,
    },

    /// A request failed client-side validation before dispatch.
    #[snafu(display("validation error: {message}"))]
    Validation {
        /// Description of the validation failure.
        message: String,
    },
}

impl Error {
    /// Returns the underlying HTTP transport failure, when present.
    ///
    /// API responses, JSON errors and SSE framing errors return `None`. This
    /// preserves `reqwest::Error::is_timeout` through the SSE transport wrapper.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_gemini::ClientError;
    ///
    /// let error = ClientError::Validation { message: "invalid request".into() };
    /// assert!(error.request_error().is_none());
    /// ```
    pub fn request_error(&self) -> Option<&reqwest::Error> {
        match self {
            Self::PerformRequestNew { source }
            | Self::PerformRequest { source, .. }
            | Self::BadPart { source: EventStreamError::Transport(source) } => Some(source),
            Self::DecodeResponse { source } if source.is_timeout() => Some(source),
            _ => None,
        }
    }
}

/// Logs a failed call by its kind and status.
///
/// A response body or error message can echo the request — prompts, tool arguments, file
/// contents — so neither is logged; the caller receives them in the returned error.
fn log_failure(error: &Error) {
    let kind = match error {
        Error::InvalidApiKey { .. } => "invalid_api_key",
        Error::ConstructUrl { .. } => "construct_url",
        Error::PerformRequestNew { .. } | Error::PerformRequest { .. } => "perform_request",
        Error::BadResponse { .. } => "bad_response",
        Error::ErrorInResponse { .. } => "error_in_response",
        Error::MissingResponseHeader { .. } => "missing_response_header",
        Error::BadPart { .. } => "bad_part",
        Error::Deserialize { .. } => "deserialize",
        Error::DecodeResponse { .. } => "decode_response",
        Error::UrlParse { .. } => "url_parse",
        #[cfg(feature = "vertex")]
        Error::GoogleCloudAuth { .. } => "google_cloud_auth",
        #[cfg(feature = "vertex")]
        Error::GoogleCloudCredentialHeaders { .. } => "google_cloud_credential_headers",
        Error::GoogleCloudCredentialHeadersUnavailable => {
            "google_cloud_credential_headers_unavailable"
        }
        Error::GoogleCloudCredentialParse { .. } => "google_cloud_credential_parse",
        #[cfg(feature = "vertex")]
        Error::GoogleCloudClientBuild { .. } => "google_cloud_client_build",
        #[cfg(feature = "vertex")]
        Error::GoogleCloudRequest { .. } => "google_cloud_request",
        Error::GoogleCloudRequestSerialize { .. } => "google_cloud_request_serialize",
        Error::GoogleCloudRequestDeserialize { .. } => "google_cloud_request_deserialize",
        Error::GoogleCloudResponseSerialize { .. } => "google_cloud_response_serialize",
        Error::GoogleCloudResponseDeserialize { .. } => "google_cloud_response_deserialize",
        Error::GoogleCloudRequestNotObject => "google_cloud_request_not_object",
        Error::MissingGoogleCloudConfig => "missing_google_cloud_config",
        Error::MissingGoogleCloudAuth => "missing_google_cloud_auth",
        Error::MissingGoogleCloudProjectId => "missing_google_cloud_project_id",
        Error::MissingApiKey => "missing_api_key",
        Error::GoogleCloudUnsupported { .. } => "google_cloud_unsupported",
        Error::TokioRuntime { .. } => "tokio_runtime",
        Error::GoogleCloudInitThreadPanicked => "google_cloud_init_thread_panicked",
        Error::Io { .. } => "io",
        Error::InvalidGenerationConfig { .. } => "invalid_generation_config",
        Error::Validation { .. } => "validation",
    };
    let status = match error {
        Error::BadResponse { code, .. } => Some(*code),
        Error::ErrorInResponse { code, .. } => *code,
        _ => None,
    };
    tracing::error!(error.kind = kind, http.status = status, "gemini request failed");
}

// ══════════════════════════════════════════════════════════════════════
// GeminiClient — thin facade over a backend trait object
// ══════════════════════════════════════════════════════════════════════

/// Internal client for making requests to the Gemini API.
///
/// Delegates all operations to a [`GeminiBackend`](backend::GeminiBackend)
/// trait object (AI Studio REST or Vertex AI).
pub struct GeminiClient {
    /// The model this client is configured to use.
    pub model: Model,
    backend: Box<dyn backend::GeminiBackend>,
}

pub(crate) fn validate_generation_config_for_model(
    model: &Model,
    config: &GenerationConfig,
) -> Result<(), Error> {
    config.validate().map_err(|message| Error::InvalidGenerationConfig { message })?;

    let model = model.to_string();
    let model = model.rsplit('/').next().unwrap_or(&model);
    let gemini_4 = is_gemini_4(model);
    let helium = model == GEMINI_HELIUM;
    if !gemini_4
        && !helium
        && !matches!(model, "gemini-3.6-flash" | "gemini-3.7-flash" | "gemini-3.8-flash")
    {
        return Ok(());
    }

    if config.temperature.is_some() || config.top_p.is_some() || config.top_k.is_some() {
        return Err(Error::InvalidGenerationConfig {
            message: format!(
                "{model} does not accept temperature, top_p, or top_k; remove explicit sampling parameters"
            ),
        });
    }
    // Gemini Helium takes every thinking level from minimal to xhigh
    // (https://aistudio.google.com/docs/models/gemini-helium).
    if helium {
        return Ok(());
    }
    if config.candidate_count.is_some() {
        return Err(Error::InvalidGenerationConfig {
            message: format!(
                "{model} does not accept candidate_count; remove it and request one candidate"
            ),
        });
    }
    // Gemini 4 maps a token budget to the nearest level with a warning, so only its levels
    // are checked.
    if gemini_4 {
        return validate_gemini_4_thinking_level(
            model,
            config.thinking_config.as_ref().and_then(|thinking| thinking.thinking_level),
        );
    }
    if config.thinking_config.as_ref().is_some_and(|thinking| thinking.thinking_budget.is_some()) {
        return Err(Error::InvalidGenerationConfig {
            message: format!(
                "{model} uses thinking levels instead of token budgets; set thinking_level and clear thinking_budget"
            ),
        });
    }

    Ok(())
}

#[cfg(feature = "interactions")]
pub(crate) fn validate_interaction_generation_config_for_model(
    model: Option<&str>,
    config: &crate::interactions::GenerationConfig,
) -> Result<(), Error> {
    config.validate().map_err(|message| Error::InvalidGenerationConfig { message })?;

    let Some(model) = model.map(|model| model.rsplit('/').next().unwrap_or(model)) else {
        return Ok(());
    };
    let gemini_4 = is_gemini_4(model);
    if (gemini_4
        || model == GEMINI_HELIUM
        || matches!(model, "gemini-3.6-flash" | "gemini-3.7-flash" | "gemini-3.8-flash"))
        && (config.temperature.is_some() || config.top_p.is_some())
    {
        return Err(Error::InvalidGenerationConfig {
            message: format!(
                "{model} does not accept temperature or top_p; remove explicit sampling parameters"
            ),
        });
    }
    if gemini_4 {
        return validate_gemini_4_thinking_level(model, config.thinking_level);
    }

    Ok(())
}

/// The bare model id of Gemini Helium.
const GEMINI_HELIUM: &str = "gemini-helium";

/// Whether `model`, a bare model id, is one of the Gemini 4 models.
fn is_gemini_4(model: &str) -> bool {
    matches!(model, "gemini-4-carbon" | "gemini-4-argon" | "gemini-4-neon" | "gemini-4-hydrogen")
}

/// Rejects a thinking level a Gemini 4 model refuses: `minimal` on all four, and `xhigh` on
/// Carbon and Argon (<https://aistudio.google.com/docs/thinking#thinking-levels>).
fn validate_gemini_4_thinking_level(
    model: &str,
    level: Option<crate::generation::model::ThinkingLevel>,
) -> Result<(), Error> {
    use crate::generation::model::ThinkingLevel;
    match level {
        Some(ThinkingLevel::Minimal) => Err(Error::InvalidGenerationConfig {
            message: format!(
                "{model} does not accept thinking level minimal; set low, medium or high, or use \
                 gemini-helium for minimal"
            ),
        }),
        Some(ThinkingLevel::XHigh) if matches!(model, "gemini-4-carbon" | "gemini-4-argon") => {
            Err(Error::InvalidGenerationConfig {
                message: format!(
                    "{model} does not accept thinking level xhigh; set low, medium or high, or use \
                     gemini-4-neon, gemini-4-hydrogen or gemini-helium for xhigh"
                ),
            })
        }
        Some(
            ThinkingLevel::Low | ThinkingLevel::Medium | ThinkingLevel::High | ThinkingLevel::XHigh,
        )
        | None => Ok(()),
    }
}

impl std::fmt::Debug for GeminiClient {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiClient")
            .field("model", &self.model)
            .field("backend", &self.backend)
            .finish()
    }
}

impl GeminiClient {
    /// Create a client backed by AI Studio REST.
    fn with_studio(model: Model, studio: backend::studio::StudioBackend) -> Self {
        Self { model, backend: Box::new(studio) }
    }

    /// Create a client backed by Vertex AI.
    #[cfg(feature = "vertex")]
    fn with_vertex(model: Model, vertex: backend::vertex::VertexBackend) -> Self {
        Self { model, backend: Box::new(vertex) }
    }

    fn validate_generation_config(&self, config: &GenerationConfig) -> Result<(), Error> {
        validate_generation_config_for_model(&self.model, config)
    }

    // ── Delegating methods ──────────────────────────────────────────────

    #[instrument(skip_all, fields(
        model,
        messages.parts.count = request.contents.len(),
        tools.present = request.tools.is_some(),
        system.instruction.present = request.system_instruction.is_some(),
        cached.content.present = request.cached_content.is_some(),
        vertex.rag_store.present = vertex_rag_store.is_some(),
        usage.prompt_tokens,
        usage.candidates_tokens,
        usage.thoughts_tokens,
        usage.cached_content_tokens,
        usage.total_tokens,
    ))]
    pub(crate) async fn generate_content_raw(
        &self,
        request: GenerateContentRequest,
        vertex_rag_store: Option<crate::tools::model::VertexRagStore>,
    ) -> Result<GenerationResponse, Error> {
        if let Some(ref gc) = request.generation_config {
            self.validate_generation_config(gc).inspect_err(log_failure)?;
        }

        let response = match vertex_rag_store {
            Some(store) => self.backend.generate_content_with_vertex_rag(request, store).await,
            None => self.backend.generate_content(request).await,
        }
        .inspect_err(log_failure)?;

        if let Some(usage) = &response.usage_metadata {
            #[rustfmt::skip]
            Span::current()
                .record("usage.prompt_tokens", usage.prompt_token_count)
                .record("usage.candidates_tokens", usage.candidates_token_count)
                .record("usage.thoughts_tokens", usage.thoughts_token_count)
                .record("usage.cached_content_tokens", usage.cached_content_token_count)
                .record("usage.total_tokens", usage.total_token_count);
            tracing::debug!("generation usage evaluated");
        }

        Ok(response)
    }

    #[instrument(skip_all, fields(
        model,
        messages.parts.count = request.contents.len(),
        tools.present = request.tools.is_some(),
        system.instruction.present = request.system_instruction.is_some(),
        cached.content.present = request.cached_content.is_some(),
        vertex.rag_store.present = vertex_rag_store.is_some(),
    ))]
    pub(crate) async fn generate_content_stream(
        &self,
        request: GenerateContentRequest,
        vertex_rag_store: Option<crate::tools::model::VertexRagStore>,
    ) -> Result<backend::BackendStream<GenerationResponse>, Error> {
        if let Some(ref gc) = request.generation_config {
            self.validate_generation_config(gc).inspect_err(log_failure)?;
        }

        match vertex_rag_store {
            Some(store) => {
                self.backend.generate_content_stream_with_vertex_rag(request, store).await
            }
            None => self.backend.generate_content_stream(request).await,
        }
        .inspect_err(log_failure)
    }

    #[instrument(skip_all, fields(
        model,
        task.type = request.task_type.as_ref().map(|t| format!("{:?}", t)),
        task.title = request.title,
        task.output.dimensionality = request.output_dimensionality,
    ))]
    pub(crate) async fn embed_content(
        &self,
        request: EmbedContentRequest,
    ) -> Result<ContentEmbeddingResponse, Error> {
        self.backend.embed_content(request).await
    }

    #[instrument(skip_all, fields(batch.size = request.requests.len()))]
    pub(crate) async fn embed_content_batch(
        &self,
        request: BatchEmbedContentsRequest,
    ) -> Result<BatchContentEmbeddingResponse, Error> {
        self.backend.batch_embed_contents(request).await
    }

    #[instrument(skip_all, fields(
        batch.display_name = request.batch.display_name,
        batch.size = request.batch.input_config.batch_size(),
    ))]
    pub(crate) async fn batch_generate_content(
        &self,
        request: BatchGenerateContentRequest,
    ) -> Result<BatchGenerateContentResponse, Error> {
        self.backend.batch_generate_content(request).await
    }

    #[instrument(skip_all, fields(operation.name = name))]
    pub(crate) async fn get_batch_operation<T: serde::de::DeserializeOwned>(
        &self,
        name: &str,
    ) -> Result<T, Error> {
        let value = self.backend.get_batch_operation(name).await?;
        serde_json::from_value(value).context(DeserializeSnafu)
    }

    #[instrument(skip_all, fields(page.size = page_size, page.token.present = page_token.is_some()))]
    pub(crate) async fn list_batch_operations(
        &self,
        page_size: Option<u32>,
        page_token: Option<String>,
    ) -> Result<ListBatchesResponse, Error> {
        self.backend.list_batch_operations(page_size, page_token).await
    }

    #[instrument(skip_all, fields(page.size = page_size, page.token.present = page_token.is_some()))]
    pub(crate) async fn list_files(
        &self,
        page_size: Option<u32>,
        page_token: Option<String>,
    ) -> Result<ListFilesResponse, Error> {
        self.backend.list_files(page_size, page_token).await
    }

    #[instrument(skip_all, fields(operation.name = name))]
    pub(crate) async fn cancel_batch_operation(&self, name: &str) -> Result<(), Error> {
        self.backend.cancel_batch_operation(name).await
    }

    #[instrument(skip_all, fields(operation.name = name))]
    pub(crate) async fn delete_batch_operation(&self, name: &str) -> Result<(), Error> {
        self.backend.delete_batch_operation(name).await
    }

    #[instrument(skip_all, fields(
        file.size = file_bytes.len(),
        mime.type = mime_type.to_string(),
        file.display_name = display_name.as_deref(),
    ))]
    pub(crate) async fn upload_file(
        &self,
        display_name: Option<String>,
        file_bytes: Vec<u8>,
        mime_type: Mime,
    ) -> Result<File, Error> {
        self.backend.upload_file(display_name, file_bytes, mime_type).await
    }

    #[instrument(skip_all, fields(file.name = name))]
    pub(crate) async fn get_file(&self, name: &str) -> Result<File, Error> {
        self.backend.get_file(name).await
    }

    #[instrument(skip_all, fields(file.name = name))]
    pub(crate) async fn delete_file(&self, name: &str) -> Result<(), Error> {
        self.backend.delete_file(name).await
    }

    #[instrument(skip_all, fields(file.name = name))]
    pub(crate) async fn download_file(&self, name: &str) -> Result<Vec<u8>, Error> {
        self.backend.download_file(name).await
    }

    pub(crate) async fn create_cached_content(
        &self,
        cached_content: CreateCachedContentRequest,
    ) -> Result<CachedContent, Error> {
        self.backend.create_cached_content(cached_content).await
    }

    pub(crate) async fn get_cached_content(&self, name: &str) -> Result<CachedContent, Error> {
        self.backend.get_cached_content(name).await
    }

    pub(crate) async fn update_cached_content(
        &self,
        name: &str,
        expiration: CacheExpirationRequest,
    ) -> Result<CachedContent, Error> {
        self.backend.update_cached_content(name, expiration).await
    }

    pub(crate) async fn delete_cached_content(&self, name: &str) -> Result<(), Error> {
        self.backend.delete_cached_content(name).await
    }

    pub(crate) async fn list_cached_contents(
        &self,
        page_size: Option<i32>,
        page_token: Option<String>,
    ) -> Result<ListCachedContentsResponse, Error> {
        self.backend.list_cached_contents(page_size, page_token).await
    }

    // ── Model discovery ─────────────────────────────────────────────────

    #[instrument(skip_all, fields(page.size = page_size, page.token.present = page_token.is_some()))]
    pub(crate) async fn list_models(
        &self,
        page_size: Option<u32>,
        page_token: Option<String>,
    ) -> Result<crate::model_info::ListModelsResponse, Error> {
        self.backend.list_models(page_size, page_token).await
    }

    #[instrument(skip_all, fields(model.name = name))]
    pub(crate) async fn get_model(
        &self,
        name: &str,
    ) -> Result<crate::model_info::ModelInfo, Error> {
        self.backend.get_model(name).await
    }

    // ── Decisions API ───────────────────────────────────────────────────

    #[cfg(feature = "decisions")]
    #[instrument(skip_all, fields(
        model = request.model.as_str(),
        questions.count = request.questions.len(),
        input.blocks.count = request.input.content_blocks().len(),
        decision.priority = options.priority,
        decision.blocked,
    ))]
    pub(crate) async fn create_decision(
        &self,
        request: crate::decisions::CreateDecisionRequest,
        options: crate::decisions::DecisionOptions,
    ) -> Result<crate::decisions::DecisionResponse, Error> {
        crate::decisions::validate::validate_decision_request(&request).inspect_err(log_failure)?;
        let response =
            self.backend.create_decision(request, options).await.inspect_err(log_failure)?;
        let blocked = response.block().is_some();
        Span::current().record("decision.blocked", blocked);
        tracing::debug!(answers.count = response.answers.len(), "decision completed");
        Ok(response)
    }

    // ── Interactions API (Beta) ─────────────────────────────────────────

    #[cfg(feature = "interactions")]
    #[instrument(skip_all, fields(
        model = request.model.as_deref(),
        agent = request.agent.as_deref(),
        tools.count = request.tools.len(),
        background = request.background,
        previous.interaction.present = request.previous_interaction_id.is_some(),
    ))]
    pub(crate) async fn create_interaction(
        &self,
        request: crate::interactions::CreateInteractionRequest,
    ) -> Result<crate::interactions::Interaction, Error> {
        if let Some(ref gc) = request.generation_config {
            validate_interaction_generation_config_for_model(request.model.as_deref(), gc)
                .inspect_err(log_failure)?;
        }
        self.backend.create_interaction(request).await.inspect_err(log_failure)
    }

    #[cfg(feature = "interactions")]
    #[instrument(skip_all, fields(
        model = request.model.as_deref(),
        agent = request.agent.as_deref(),
    ))]
    pub(crate) async fn create_interaction_stream(
        &self,
        request: crate::interactions::CreateInteractionRequest,
    ) -> Result<backend::BackendStream<crate::interactions::InteractionSseEvent>, Error> {
        if let Some(ref gc) = request.generation_config {
            validate_interaction_generation_config_for_model(request.model.as_deref(), gc)
                .inspect_err(log_failure)?;
        }
        self.backend.create_interaction_stream(request).await.inspect_err(log_failure)
    }

    #[cfg(feature = "interactions")]
    #[instrument(skip_all, fields(interaction.id = id, include.input = include_input))]
    pub(crate) async fn get_interaction(
        &self,
        id: &str,
        include_input: bool,
    ) -> Result<crate::interactions::Interaction, Error> {
        self.backend.get_interaction(id, include_input).await
    }

    #[cfg(feature = "interactions")]
    #[instrument(skip_all, fields(interaction.id = id))]
    pub(crate) async fn delete_interaction(&self, id: &str) -> Result<(), Error> {
        self.backend.delete_interaction(id).await
    }

    #[cfg(feature = "interactions")]
    #[instrument(skip_all, fields(interaction.id = id))]
    pub(crate) async fn cancel_interaction(
        &self,
        id: &str,
    ) -> Result<crate::interactions::Interaction, Error> {
        self.backend.cancel_interaction(id).await
    }

    #[cfg(feature = "interactions")]
    #[instrument(skip_all, fields(agent.id = request.id))]
    pub(crate) async fn create_agent(
        &self,
        request: crate::interactions::managed_agent::CreateAgentRequest,
    ) -> Result<crate::interactions::managed_agent::SavedAgent, Error> {
        self.backend.create_agent(request).await
    }
}

// ══════════════════════════════════════════════════════════════════════
// Auth helpers & builder infrastructure
// ══════════════════════════════════════════════════════════════════════

#[cfg(feature = "vertex")]
#[derive(Debug, Clone)]
enum GoogleCloudAuth {
    ApiKey(String),
    Credentials(Credentials),
}

#[cfg(feature = "vertex")]
impl GoogleCloudAuth {
    fn credentials(&self) -> Result<Credentials, Error> {
        match self {
            GoogleCloudAuth::ApiKey(api_key) => {
                Ok(credentials::api_key_credentials::Builder::new(api_key).build())
            }
            GoogleCloudAuth::Credentials(credentials) => Ok(credentials.clone()),
        }
    }
}

#[cfg(feature = "vertex")]
#[derive(Debug, Clone)]
struct GoogleCloudConfig {
    project_id: String,
    location: String,
}

#[cfg(feature = "vertex")]
impl GoogleCloudConfig {
    // The `us` and `eu` multi-regions are served only by the `.rep` hosts; their
    // `{location}-aiplatform` form answers 404 or 501.
    fn endpoint(&self) -> String {
        match self.location.as_str() {
            "global" => "https://aiplatform.googleapis.com".to_string(),
            "us" => "https://aiplatform.us.rep.googleapis.com".to_string(),
            "eu" => "https://aiplatform.eu.rep.googleapis.com".to_string(),
            location => format!("https://{location}-aiplatform.googleapis.com"),
        }
    }
}

#[cfg(feature = "vertex")]
fn extract_service_account_project_id(service_account_json: &str) -> Result<String, Error> {
    let value: serde_json::Value =
        serde_json::from_str(service_account_json).context(GoogleCloudCredentialParseSnafu)?;

    let project_id = value
        .get("project_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(Error::MissingGoogleCloudProjectId)?;

    Ok(project_id.to_string())
}

#[cfg(feature = "vertex")]
fn build_vertex_prediction_service(
    endpoint: String,
    credentials: Credentials,
) -> Result<PredictionService, Error> {
    let build_in_runtime =
        |endpoint: String, credentials: Credentials| -> Result<PredictionService, Error> {
            let runtime = tokio::runtime::Runtime::new().context(TokioRuntimeSnafu)?;
            runtime
                .block_on(
                    PredictionService::builder()
                        .with_endpoint(endpoint)
                        .with_retry_policy(google_cloud_gax::retry_policy::NeverRetry)
                        .with_credentials(credentials)
                        .build(),
                )
                .context(GoogleCloudClientBuildSnafu)
        };

    if tokio::runtime::Handle::try_current().is_ok() {
        let worker = std::thread::Builder::new()
            .name("adk-gemini-vertex-init".to_string())
            .spawn(move || build_in_runtime(endpoint, credentials))
            .map_err(|source| Error::TokioRuntime { source })?;

        return worker.join().map_err(|_| Error::GoogleCloudInitThreadPanicked)?;
    }

    build_in_runtime(endpoint, credentials)
}

// ══════════════════════════════════════════════════════════════════════
// GeminiBuilder
// ══════════════════════════════════════════════════════════════════════

/// A builder for the `Gemini` client.
///
/// # Examples
///
/// ## Basic usage
///
/// ```no_run
/// use adk_gemini::{GeminiBuilder, Model};
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let gemini = GeminiBuilder::new("YOUR_API_KEY")
///     .with_model(Model::Gemini25Pro)
///     .build()?;
/// # Ok(())
/// # }
/// ```
pub struct GeminiBuilder {
    model: Model,
    client_builder: ClientBuilder,
    base_url: Url,
    #[cfg(feature = "vertex")]
    google_cloud: Option<GoogleCloudConfig>,
    #[cfg(feature = "vertex")]
    google_cloud_endpoint: Option<String>,
    api_key: Option<String>,
    #[cfg(feature = "vertex")]
    google_cloud_auth: Option<GoogleCloudAuth>,
}

impl GeminiBuilder {
    /// Create a new builder with the given API key.
    pub fn new<K: Into<String>>(key: K) -> Self {
        Self {
            model: Model::default(),
            client_builder: backend::studio::default_client_builder(),
            base_url: DEFAULT_BASE_URL.clone(),
            #[cfg(feature = "vertex")]
            google_cloud: None,
            #[cfg(feature = "vertex")]
            google_cloud_endpoint: None,
            api_key: Some(key.into()),
            #[cfg(feature = "vertex")]
            google_cloud_auth: None,
        }
    }

    /// Set the model to use.
    pub fn with_model<M: Into<Model>>(mut self, model: M) -> Self {
        self.model = model.into();
        self
    }

    /// Set a custom HTTP client builder for the AI Studio backend.
    ///
    /// Settings such as proxies, timeouts and default headers apply to every Studio
    /// request. The redirect policy is always replaced with
    /// [`reqwest::redirect::Policy::none`] so the API key is never re-sent to another host.
    /// Without this call the builder is
    /// [`default_client_builder`](crate::backend::studio::default_client_builder), with its
    /// connect and read timeouts; a builder set here keeps only the timeouts it sets.
    pub fn with_http_client(mut self, client_builder: ClientBuilder) -> Self {
        self.client_builder = client_builder;
        self
    }

    /// Set a custom base URL (overrides Google Cloud config).
    pub fn with_base_url(mut self, base_url: Url) -> Self {
        self.base_url = base_url;
        #[cfg(feature = "vertex")]
        {
            self.google_cloud = None;
            self.google_cloud_auth = None;
        }
        self
    }

    /// Authenticate with a service account JSON key (Vertex AI).
    #[cfg(feature = "vertex")]
    pub fn with_service_account_json(mut self, service_account_json: &str) -> Result<Self, Error> {
        let value =
            serde_json::from_str(service_account_json).context(GoogleCloudCredentialParseSnafu)?;
        let credentials = google_cloud_auth::credentials::service_account::Builder::new(value)
            .build()
            .context(GoogleCloudAuthSnafu)?;
        self.google_cloud_auth = Some(GoogleCloudAuth::Credentials(credentials));
        Ok(self)
    }

    /// Set the Google Cloud project and location for Vertex AI. The location is trimmed and
    /// lowercased, so `" US "` selects the `us` multi-region host.
    #[cfg(feature = "vertex")]
    pub fn with_google_cloud<P: Into<String>, L: Into<String>>(
        mut self,
        project_id: P,
        location: L,
    ) -> Self {
        let location = location.into().trim().to_ascii_lowercase();
        self.google_cloud = Some(GoogleCloudConfig { project_id: project_id.into(), location });
        self
    }

    /// Override the Vertex API endpoint without switching to the Studio backend.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_gemini::GeminiBuilder;
    ///
    /// let builder = GeminiBuilder::new("api-key")
    ///     .with_google_cloud("my-project", "us-central1")
    ///     .with_google_cloud_endpoint("https://us-central1-aiplatform.googleapis.com");
    /// ```
    #[cfg(feature = "vertex")]
    pub fn with_google_cloud_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.google_cloud_endpoint = Some(endpoint.into());
        self
    }

    /// Use Application Default Credentials (ADC) for Vertex AI authentication.
    #[cfg(feature = "vertex")]
    pub fn with_google_cloud_adc(mut self) -> Result<Self, Error> {
        let credentials = google_cloud_auth::credentials::Builder::default()
            .build()
            .context(GoogleCloudAuthSnafu)?;
        self.google_cloud_auth = Some(GoogleCloudAuth::Credentials(credentials));
        Ok(self)
    }

    /// Use Workload Identity Federation JSON for Vertex AI authentication.
    #[cfg(feature = "vertex")]
    pub fn with_google_cloud_wif_json(mut self, wif_json: &str) -> Result<Self, Error> {
        let value = serde_json::from_str(wif_json).context(GoogleCloudCredentialParseSnafu)?;
        let credentials = google_cloud_auth::credentials::external_account::Builder::new(value)
            .build()
            .context(GoogleCloudAuthSnafu)?;
        self.google_cloud_auth = Some(GoogleCloudAuth::Credentials(credentials));
        Ok(self)
    }

    /// Builds the `Gemini` client.
    pub fn build(self) -> Result<Gemini, Error> {
        #[cfg(feature = "vertex")]
        {
            if self.google_cloud.is_none() && self.google_cloud_auth.is_some() {
                return MissingGoogleCloudConfigSnafu.fail();
            }

            // ── Vertex AI path ──────────────────────────────────────────────
            if let Some(config) = &self.google_cloud {
                let model = Model::Custom(
                    self.model.vertex_model_path(&config.project_id, &config.location),
                );
                let google_cloud_auth = match self.google_cloud_auth {
                    Some(auth) => auth,
                    None => match self.api_key {
                        Some(api_key) if !api_key.is_empty() => GoogleCloudAuth::ApiKey(api_key),
                        _ => return MissingGoogleCloudAuthSnafu.fail(),
                    },
                };
                let credentials = google_cloud_auth.credentials()?;
                let endpoint = self.google_cloud_endpoint.unwrap_or_else(|| config.endpoint());
                let prediction =
                    build_vertex_prediction_service(endpoint.clone(), credentials.clone())?;

                let vertex = backend::vertex::VertexBackend::new(
                    model.clone(),
                    prediction,
                    credentials,
                    endpoint,
                );

                return Ok(Gemini { client: Arc::new(GeminiClient::with_vertex(model, vertex)) });
            }
        }

        // ── AI Studio REST path ─────────────────────────────────────────
        let api_key = self.api_key.ok_or(Error::MissingApiKey)?;
        if api_key.is_empty() {
            return MissingApiKeySnafu.fail();
        }

        let mut key = HeaderValue::from_str(&api_key).context(InvalidApiKeySnafu)?;
        key.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert("x-goog-api-key", key);
        // A redirect would re-send `x-goog-api-key` to the target host, so the Studio
        // client never follows one, whatever the configured builder says.
        let client = self
            .client_builder
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context(PerformRequestNewSnafu)?;
        let studio =
            backend::studio::StudioBackend::with_client(client, self.model.clone(), self.base_url);

        Ok(Gemini { client: Arc::new(GeminiClient::with_studio(self.model, studio)) })
    }
}

// ══════════════════════════════════════════════════════════════════════
// Gemini — the main public-facing client
// ══════════════════════════════════════════════════════════════════════

/// The main public-facing Gemini API client.
///
/// Provides methods for content generation, embeddings, batch processing,
/// file management, caching, and model discovery.
pub struct Gemini {
    client: Arc<GeminiClient>,
}

impl Gemini {
    /// Create a new client with the specified API key on the default model,
    /// [`Model::gemini_helium`].
    pub fn new<K: AsRef<str>>(api_key: K) -> Result<Self, Error> {
        Self::with_model(api_key, Model::default())
    }

    /// Create a new client for the Gemini 3.1 Pro model
    pub fn pro<K: AsRef<str>>(api_key: K) -> Result<Self, Error> {
        Self::with_model(api_key, Model::Gemini31ProPreview)
    }

    /// Create a new client with the specified API key and model
    pub fn with_model<K: AsRef<str>, M: Into<Model>>(api_key: K, model: M) -> Result<Self, Error> {
        Self::with_model_and_base_url(api_key, model, DEFAULT_BASE_URL.clone())
    }

    /// Create a new client with the specified API key using the v1 (stable) API.
    pub fn with_v1<K: AsRef<str>>(api_key: K) -> Result<Self, Error> {
        Self::with_model_and_base_url(api_key, Model::default(), V1_BASE_URL.clone())
    }

    /// Create a new client with the specified API key and model using the v1 (stable) API.
    pub fn with_model_v1<K: AsRef<str>, M: Into<Model>>(
        api_key: K,
        model: M,
    ) -> Result<Self, Error> {
        Self::with_model_and_base_url(api_key, model, V1_BASE_URL.clone())
    }

    /// Create a new client with custom base URL
    pub fn with_base_url<K: AsRef<str>>(api_key: K, base_url: Url) -> Result<Self, Error> {
        Self::with_model_and_base_url(api_key, Model::default(), base_url)
    }

    /// Create a new client using Vertex AI (Google Cloud) endpoints.
    #[cfg(feature = "vertex")]
    pub fn with_google_cloud<K: AsRef<str>, P: AsRef<str>, L: AsRef<str>>(
        api_key: K,
        project_id: P,
        location: L,
    ) -> Result<Self, Error> {
        Self::with_google_cloud_model(api_key, project_id, location, Model::default())
    }

    /// Create a new client using Vertex AI (Google Cloud) endpoints and a specific model.
    #[cfg(feature = "vertex")]
    pub fn with_google_cloud_model<K: AsRef<str>, P: AsRef<str>, L: AsRef<str>, M: Into<Model>>(
        api_key: K,
        project_id: P,
        location: L,
        model: M,
    ) -> Result<Self, Error> {
        GeminiBuilder::new(api_key.as_ref())
            .with_model(model)
            .with_google_cloud(project_id.as_ref(), location.as_ref())
            .build()
    }

    /// Create a new client using Vertex AI (Google Cloud) endpoints with Application Default Credentials (ADC).
    #[cfg(feature = "vertex")]
    pub fn with_google_cloud_adc<P: AsRef<str>, L: AsRef<str>>(
        project_id: P,
        location: L,
    ) -> Result<Self, Error> {
        Self::with_google_cloud_adc_model(project_id, location, Model::default())
    }

    /// Create a new client using Vertex AI (Google Cloud) endpoints and a specific model with ADC.
    #[cfg(feature = "vertex")]
    pub fn with_google_cloud_adc_model<P: AsRef<str>, L: AsRef<str>, M: Into<Model>>(
        project_id: P,
        location: L,
        model: M,
    ) -> Result<Self, Error> {
        GeminiBuilder::new("")
            .with_model(model)
            .with_google_cloud(project_id.as_ref(), location.as_ref())
            .with_google_cloud_adc()?
            .build()
    }

    /// Create a new client using Vertex AI (Google Cloud) endpoints and Workload Identity Federation JSON.
    #[cfg(feature = "vertex")]
    pub fn with_google_cloud_wif_json<P: AsRef<str>, L: AsRef<str>, M: Into<Model>>(
        wif_json: &str,
        project_id: P,
        location: L,
        model: M,
    ) -> Result<Self, Error> {
        GeminiBuilder::new("")
            .with_model(model)
            .with_google_cloud(project_id.as_ref(), location.as_ref())
            .with_google_cloud_wif_json(wif_json)?
            .build()
    }

    /// Create a new client using a service account JSON key.
    #[cfg(feature = "vertex")]
    pub fn with_service_account_json(service_account_json: &str) -> Result<Self, Error> {
        Self::with_service_account_json_model(service_account_json, Model::default())
    }

    /// Create a new client using a service account JSON key and a specific model.
    #[cfg(feature = "vertex")]
    pub fn with_service_account_json_model<M: Into<Model>>(
        service_account_json: &str,
        model: M,
    ) -> Result<Self, Error> {
        let project_id = extract_service_account_project_id(service_account_json)?;
        GeminiBuilder::new("")
            .with_model(model)
            .with_service_account_json(service_account_json)?
            .with_google_cloud(project_id, "us-central1")
            .build()
    }

    /// Create a new client using Vertex AI (Google Cloud) endpoints and a service account JSON key.
    #[cfg(feature = "vertex")]
    pub fn with_google_cloud_service_account_json<M: Into<Model>>(
        service_account_json: &str,
        project_id: &str,
        location: &str,
        model: M,
    ) -> Result<Self, Error> {
        GeminiBuilder::new("")
            .with_model(model)
            .with_service_account_json(service_account_json)?
            .with_google_cloud(project_id, location)
            .build()
    }

    /// Create a new client with the specified API key, model, and base URL
    pub fn with_model_and_base_url<K: AsRef<str>, M: Into<Model>>(
        api_key: K,
        model: M,
        base_url: Url,
    ) -> Result<Self, Error> {
        let model = model.into();
        let studio =
            backend::studio::StudioBackend::new(api_key.as_ref(), model.clone(), base_url)?;
        Ok(Self { client: Arc::new(GeminiClient::with_studio(model, studio)) })
    }

    /// The base URL requests go to: AI Studio's, the one the client was built with, or the
    /// Vertex AI endpoint of its location.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_gemini::Gemini;
    ///
    /// let client = Gemini::new("api-key")?;
    /// assert!(client.endpoint().unwrap().starts_with("https://generativelanguage.googleapis.com/"));
    /// # Ok::<(), adk_gemini::ClientError>(())
    /// ```
    pub fn endpoint(&self) -> Option<&str> {
        self.client.backend.endpoint()
    }

    /// The Google Cloud location of a client built with `with_google_cloud`, lowercase, such
    /// as `global`, `us` or `us-central1`; `None` for an AI Studio client.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_gemini::Gemini;
    ///
    /// let client = Gemini::new("api-key")?;
    /// assert_eq!(client.google_cloud_location(), None);
    /// # Ok::<(), adk_gemini::ClientError>(())
    /// ```
    pub fn google_cloud_location(&self) -> Option<String> {
        self.client.backend.google_cloud_location()
    }

    /// Start building a content generation request
    pub fn generate_content(&self) -> ContentBuilder {
        ContentBuilder::new(self.client.clone())
    }

    /// Start building a content embedding request
    pub fn embed_content(&self) -> EmbedBuilder {
        EmbedBuilder::new(self.client.clone())
    }

    /// Start building a batch content generation request
    pub fn batch_generate_content(&self) -> BatchBuilder {
        BatchBuilder::new(self.client.clone())
    }

    /// Get a handle to a batch operation by its name.
    pub fn get_batch(&self, name: &str) -> BatchHandle {
        BatchHandle::new(name.to_string(), self.client.clone())
    }

    /// Lists batch operations.
    pub fn list_batches(
        &self,
        page_size: impl Into<Option<u32>>,
    ) -> impl Stream<Item = Result<BatchOperation, Error>> + Send {
        let client = self.client.clone();
        let page_size = page_size.into();
        async_stream::try_stream! {
            let mut page_token: Option<String> = None;
            loop {
                let response = client
                    .list_batch_operations(page_size, page_token.clone())
                    .await?;

                for operation in response.operations {
                    yield operation;
                }

                if let Some(next_page_token) = response.next_page_token {
                    page_token = Some(next_page_token);
                } else {
                    break;
                }
            }
        }
    }

    /// Create cached content with a fluent API.
    pub fn create_cache(&self) -> CacheBuilder {
        CacheBuilder::new(self.client.clone())
    }

    /// Get a handle to cached content by its name.
    pub fn get_cached_content(&self, name: &str) -> CachedContentHandle {
        CachedContentHandle::new(name.to_string(), self.client.clone())
    }

    /// Lists cached contents.
    pub fn list_cached_contents(
        &self,
        page_size: impl Into<Option<i32>>,
    ) -> impl Stream<Item = Result<CachedContentSummary, Error>> + Send {
        let client = self.client.clone();
        let page_size = page_size.into();
        async_stream::try_stream! {
            let mut page_token: Option<String> = None;
            loop {
                let response = client
                    .list_cached_contents(page_size, page_token.clone())
                    .await?;

                for cached_content in response.cached_contents {
                    yield cached_content;
                }

                if let Some(next_page_token) = response.next_page_token {
                    page_token = Some(next_page_token);
                } else {
                    break;
                }
            }
        }
    }

    /// Start building a file resource
    pub fn create_file<B: Into<Vec<u8>>>(&self, bytes: B) -> crate::files::builder::FileBuilder {
        crate::files::builder::FileBuilder::new(self.client.clone(), bytes)
    }

    /// Get a handle to a file by its name.
    pub async fn get_file(&self, name: &str) -> Result<FileHandle, Error> {
        let file = self.client.get_file(name).await?;
        Ok(FileHandle::new(self.client.clone(), file))
    }

    /// Lists files.
    pub fn list_files(
        &self,
        page_size: impl Into<Option<u32>>,
    ) -> impl Stream<Item = Result<FileHandle, Error>> + Send {
        let client = self.client.clone();
        let page_size = page_size.into();
        async_stream::try_stream! {
            let mut page_token: Option<String> = None;
            loop {
                let response = client
                    .list_files(page_size, page_token.clone())
                    .await?;

                for file in response.files {
                    yield FileHandle::new(client.clone(), file);
                }

                if let Some(next_page_token) = response.next_page_token {
                    page_token = Some(next_page_token);
                } else {
                    break;
                }
            }
        }
    }

    // ── Model discovery ─────────────────────────────────────────────────

    /// Lists available Gemini models with pagination.
    ///
    /// Returns a stream of [`ModelInfo`](crate::model_info::ModelInfo) items.
    /// This is useful for discovering which models are available and their
    /// capabilities (token limits, supported methods, etc.).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use futures::StreamExt;
    ///
    /// let gemini = Gemini::new("YOUR_API_KEY")?;
    /// let mut models = gemini.list_models(None);
    /// while let Some(model) = models.next().await {
    ///     let model = model?;
    ///     println!("{}: {}", model.name, model.display_name);
    /// }
    /// ```
    pub fn list_models(
        &self,
        page_size: impl Into<Option<u32>>,
    ) -> impl Stream<Item = Result<crate::model_info::ModelInfo, Error>> + Send {
        let client = self.client.clone();
        let page_size = page_size.into();
        async_stream::try_stream! {
            let mut page_token: Option<String> = None;
            loop {
                let response = client
                    .list_models(page_size, page_token.clone())
                    .await?;

                for model in response.models {
                    yield model;
                }

                if let Some(next_page_token) = response.next_page_token {
                    page_token = Some(next_page_token);
                } else {
                    break;
                }
            }
        }
    }

    /// Get metadata for a specific model by name.
    ///
    /// The name can be provided with or without the `models/` prefix
    /// (e.g. both `"gemini-3.8-flash"` and `"models/gemini-3.8-flash"` work).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let gemini = Gemini::new("YOUR_API_KEY")?;
    /// let info = gemini.get_model("gemini-3.8-flash").await?;
    /// println!("Input limit: {} tokens", info.input_token_limit);
    /// println!("Output limit: {} tokens", info.output_token_limit);
    /// ```
    pub async fn get_model(&self, name: &str) -> Result<crate::model_info::ModelInfo, Error> {
        self.client.get_model(name).await
    }

    // ── Decisions API ───────────────────────────────────────────────────

    /// Asks Gemini Decisions the questions of `request`, on AI Studio or, for a client built
    /// with a Google Cloud configuration, on Google Cloud. See [`crate::decisions`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when the request breaks a documented limit, before
    /// anything is sent, and the transport or HTTP error otherwise. A blocked request is not
    /// an error: it returns a response whose
    /// [`block`](crate::decisions::DecisionResponse::block) is set.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_gemini::Gemini;
    /// use adk_gemini::decisions::{CreateDecisionRequest, DecisionQuestion};
    ///
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// let gemini = Gemini::new(std::env::var("GEMINI_API_KEY")?)?;
    /// let request = CreateDecisionRequest::builder()
    ///     .state_text("Ticket: checkout returns 500 for every customer.")
    ///     .question("is_outage", DecisionQuestion::noul("Is a production service down?"))
    ///     .build()?;
    /// let response = gemini.create_decision(request).await?;
    /// println!("{:?}", response.answers.get("is_outage"));
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "decisions")]
    pub async fn create_decision(
        &self,
        request: crate::decisions::CreateDecisionRequest,
    ) -> Result<crate::decisions::DecisionResponse, Error> {
        self.client.create_decision(request, crate::decisions::DecisionOptions::default()).await
    }

    /// Like [`create_decision`](Self::create_decision), with Google Cloud call options:
    /// Priority PayGo, `X-Goog-User-Project` and the API version.
    ///
    /// # Errors
    ///
    /// As [`create_decision`](Self::create_decision); the AI Studio backend also refuses any
    /// option set in `options` with [`Error::Validation`].
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # #[cfg(feature = "vertex")]
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// use adk_gemini::Gemini;
    /// use adk_gemini::decisions::{CreateDecisionRequest, DecisionOptions, DecisionQuestion};
    ///
    /// let gemini = Gemini::with_google_cloud_adc("my-project", "global")?;
    /// let request = CreateDecisionRequest::builder()
    ///     .state_text("Ticket: checkout returns 500 for every customer.")
    ///     .question("is_outage", DecisionQuestion::noul("Is a production service down?"))
    ///     .build()?;
    /// let options = DecisionOptions::new().with_priority(true).with_user_project("my-project");
    /// let response = gemini.create_decision_with_options(request, options).await?;
    /// # let _ = response;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "decisions")]
    pub async fn create_decision_with_options(
        &self,
        request: crate::decisions::CreateDecisionRequest,
        options: crate::decisions::DecisionOptions,
    ) -> Result<crate::decisions::DecisionResponse, Error> {
        self.client.create_decision(request, options).await
    }

    // ── Interactions API (Beta) ─────────────────────────────────────────

    /// Start building an interaction using the Interactions API (Beta).
    ///
    /// The Interactions API is Google's new direction for the Gemini API. It
    /// provides server-side history, a typed step timeline, and native agentic
    /// workflows. See [`crate::interactions`] for details.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_gemini::{Gemini, Model};
    ///
    /// let gemini = Gemini::new("YOUR_API_KEY")?;
    /// let interaction = gemini
    ///     .create_interaction()
    ///     .model(Model::Gemini35Flash)
    ///     .input_text("Hello!")
    ///     .send()
    ///     .await?;
    /// println!("{}", interaction.output_text().unwrap_or_default());
    /// ```
    #[cfg(feature = "interactions")]
    pub fn create_interaction(&self) -> crate::interactions::InteractionBuilder {
        crate::interactions::InteractionBuilder::new(self.client.clone())
    }

    /// Retrieve a stored interaction by ID.
    ///
    /// Set `include_input` to also return the `user_input` steps.
    #[cfg(feature = "interactions")]
    pub async fn get_interaction(
        &self,
        id: &str,
        include_input: bool,
    ) -> Result<crate::interactions::Interaction, Error> {
        self.client.get_interaction(id, include_input).await
    }

    /// Delete a stored interaction by ID.
    #[cfg(feature = "interactions")]
    pub async fn delete_interaction(&self, id: &str) -> Result<(), Error> {
        self.client.delete_interaction(id).await
    }

    /// Cancel a running background interaction by ID.
    #[cfg(feature = "interactions")]
    pub async fn cancel_interaction(
        &self,
        id: &str,
    ) -> Result<crate::interactions::Interaction, Error> {
        self.client.cancel_interaction(id).await
    }

    /// Send a pre-built [`CreateInteractionRequest`](crate::interactions::CreateInteractionRequest)
    /// (non-streaming).
    ///
    /// The fluent [`create_interaction`](Self::create_interaction) builder is
    /// the ergonomic entry point for most callers. This method exists for
    /// callers that assemble a [`CreateInteractionRequest`](crate::interactions::CreateInteractionRequest)
    /// directly (e.g. a conversion layer that maps another request type onto the
    /// Interactions wire format) and need to dispatch it without rebuilding it
    /// field-by-field through the builder.
    #[cfg(feature = "interactions")]
    pub async fn send_interaction(
        &self,
        request: crate::interactions::CreateInteractionRequest,
    ) -> Result<crate::interactions::Interaction, Error> {
        self.client.create_interaction(request).await
    }

    /// Send a pre-built [`CreateInteractionRequest`](crate::interactions::CreateInteractionRequest)
    /// as an SSE stream.
    ///
    /// Forces `stream = true` on the request before dispatching, mirroring the
    /// builder's [`stream`](crate::interactions::InteractionBuilder::stream)
    /// entry point. Like [`send_interaction`](Self::send_interaction), this is
    /// for callers that assemble the request directly rather than through the
    /// fluent builder.
    #[cfg(feature = "interactions")]
    pub async fn send_interaction_stream(
        &self,
        mut request: crate::interactions::CreateInteractionRequest,
    ) -> Result<backend::BackendStream<crate::interactions::InteractionSseEvent>, Error> {
        request.stream = Some(true);
        self.client.create_interaction_stream(request).await
    }

    // ── Managed Agents ──────────────────────────────────────────────────

    /// Create a managed-agent configuration on the server.
    ///
    /// Returns a [`ManagedAgentBuilder`](crate::interactions::managed_agent::ManagedAgentBuilder)
    /// that accumulates configuration and saves the agent when
    /// [`build_and_save()`](crate::interactions::managed_agent::ManagedAgentBuilder::build_and_save)
    /// is called.
    ///
    /// This is a direct-client capability and is not wired into the
    /// `adk-runner` `Agent` trait.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_gemini::Gemini;
    ///
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// let gemini = Gemini::new("YOUR_API_KEY")?;
    ///
    /// let agent = gemini.create_agent()
    ///     .id("my-coding-agent")
    ///     .base_agent("antigravity-preview-09-2026")
    ///     .system_instruction("You are a Rust expert.")
    ///     .build_and_save()
    ///     .await?;
    ///
    /// println!("Created agent: {:?}", agent.id);
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "interactions")]
    #[instrument(skip_all)]
    pub fn create_agent(&self) -> crate::interactions::managed_agent::ManagedAgentBuilder {
        crate::interactions::managed_agent::ManagedAgentBuilder::new(self.client.clone())
    }

    /// List saved managed-agent configurations.
    ///
    /// Returns a [`ListAgentsResponse`](crate::interactions::managed_agent::ListAgentsResponse)
    /// containing the first page of saved agents. Use the `next_page_token`
    /// field to fetch subsequent pages by calling the backend directly.
    ///
    /// This is a direct-client capability and is not wired into the
    /// `adk-runner` `Agent` trait.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_gemini::Gemini;
    ///
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// let gemini = Gemini::new("YOUR_API_KEY")?;
    ///
    /// let response = gemini.list_agents().await?;
    /// for agent in &response.agents {
    ///     println!("Agent: {:?}", agent.id);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "interactions")]
    #[instrument(skip_all)]
    pub async fn list_agents(
        &self,
    ) -> Result<crate::interactions::managed_agent::ListAgentsResponse, Error> {
        self.client.backend.list_agents(None, None).await
    }

    /// Get a saved managed-agent configuration by ID.
    ///
    /// Returns the [`SavedAgent`](crate::interactions::managed_agent::SavedAgent)
    /// with the given identifier.
    ///
    /// This is a direct-client capability and is not wired into the
    /// `adk-runner` `Agent` trait.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_gemini::Gemini;
    ///
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// let gemini = Gemini::new("YOUR_API_KEY")?;
    ///
    /// let agent = gemini.get_agent("my-coding-agent").await?;
    /// println!("Base agent: {:?}", agent.base_agent);
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "interactions")]
    #[instrument(skip_all)]
    pub async fn get_agent(
        &self,
        id: &str,
    ) -> Result<crate::interactions::managed_agent::SavedAgent, Error> {
        self.client.backend.get_agent(id).await
    }

    /// Delete a saved managed-agent configuration by ID.
    ///
    /// Removes the agent from the server. This operation is irreversible.
    ///
    /// This is a direct-client capability and is not wired into the
    /// `adk-runner` `Agent` trait.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_gemini::Gemini;
    ///
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// let gemini = Gemini::new("YOUR_API_KEY")?;
    ///
    /// gemini.delete_agent("my-coding-agent").await?;
    /// println!("Agent deleted.");
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "interactions")]
    #[instrument(skip_all)]
    pub async fn delete_agent(&self, id: &str) -> Result<(), Error> {
        self.client.backend.delete_agent(id).await
    }

    /// Download an environment snapshot as a tar archive.
    ///
    /// Given an environment ID (returned as `environment_id` on an
    /// [`Interaction`](crate::interactions::Interaction) response), downloads
    /// the full workspace snapshot as raw bytes.
    ///
    /// This is a direct-client capability and is not wired into the
    /// `adk-runner` `Agent` trait.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_gemini::Gemini;
    ///
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// let gemini = Gemini::new("YOUR_API_KEY")?;
    ///
    /// let snapshot = gemini.download_environment("env_abc123").await?;
    /// std::fs::write("workspace.tar", &snapshot)?;
    /// println!("Downloaded {} bytes", snapshot.len());
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "interactions")]
    #[instrument(skip_all)]
    pub async fn download_environment(&self, env_id: &str) -> Result<Vec<u8>, Error> {
        self.client.backend.download_environment(env_id).await
    }
}

// ══════════════════════════════════════════════════════════════════════
// Tests
// ══════════════════════════════════════════════════════════════════════

#[cfg(test)]
#[cfg(feature = "vertex")]
mod client_tests {
    use super::{Error, GoogleCloudConfig, extract_service_account_project_id};
    use crate::backend::vertex::VertexBackend;

    #[test]
    fn extract_service_account_project_id_reads_project_id() {
        let json = r#"{
            "type": "service_account",
            "project_id": "test-project-123",
            "private_key_id": "key-id"
        }"#;

        let project_id = extract_service_account_project_id(json).expect("project id should parse");
        assert_eq!(project_id, "test-project-123");
    }

    #[test]
    fn extract_service_account_project_id_missing_field_errors() {
        let json = r#"{
            "type": "service_account",
            "private_key_id": "key-id"
        }"#;

        let err =
            extract_service_account_project_id(json).expect_err("missing project_id should fail");
        assert!(matches!(err, Error::MissingGoogleCloudProjectId));
    }

    #[test]
    fn extract_service_account_project_id_invalid_json_errors() {
        let err =
            extract_service_account_project_id("not-json").expect_err("invalid json should fail");
        assert!(matches!(err, Error::GoogleCloudCredentialParse { .. }));
    }

    #[test]
    fn vertex_transport_error_detection_matches_http2_failure() {
        assert!(VertexBackend::is_transport_error(
            "the transport reports an error: client error (SendRequest): http2 error"
        ));
        assert!(!VertexBackend::is_transport_error("permission denied"));
    }

    #[test]
    fn vertex_regional_endpoint_uses_location_prefix() {
        let config = GoogleCloudConfig {
            project_id: "my-project".to_string(),
            location: "us-central1".to_string(),
        };
        assert_eq!(config.endpoint(), "https://us-central1-aiplatform.googleapis.com");
    }

    #[test]
    fn vertex_global_endpoint_omits_location_prefix() {
        let config = GoogleCloudConfig {
            project_id: "my-project".to_string(),
            location: "global".to_string(),
        };
        assert_eq!(config.endpoint(), "https://aiplatform.googleapis.com");
    }

    #[test]
    fn vertex_other_regional_endpoint_formats_correctly() {
        let config = GoogleCloudConfig {
            project_id: "my-project".to_string(),
            location: "europe-west4".to_string(),
        };
        assert_eq!(config.endpoint(), "https://europe-west4-aiplatform.googleapis.com");
    }

    #[test]
    fn vertex_endpoint_table_maps_each_location_to_its_host() {
        let table = [
            ("global", "https://aiplatform.googleapis.com"),
            ("us", "https://aiplatform.us.rep.googleapis.com"),
            ("eu", "https://aiplatform.eu.rep.googleapis.com"),
            ("us-central1", "https://us-central1-aiplatform.googleapis.com"),
            ("europe-west4", "https://europe-west4-aiplatform.googleapis.com"),
            ("us-east5", "https://us-east5-aiplatform.googleapis.com"),
        ];
        let resolved: Vec<(&str, String)> = table
            .iter()
            .map(|(location, _)| {
                let config = GoogleCloudConfig {
                    project_id: "my-project".to_string(),
                    location: (*location).to_string(),
                };
                (*location, config.endpoint())
            })
            .collect();
        let expected: Vec<(&str, String)> =
            table.iter().map(|(location, host)| (*location, (*host).to_string())).collect();
        assert_eq!(resolved, expected);
    }

    #[test]
    fn vertex_multi_region_never_reaches_a_location_prefixed_host() {
        for location in ["us", "eu"] {
            let config = GoogleCloudConfig {
                project_id: "my-project".to_string(),
                location: location.to_string(),
            };
            let endpoint = config.endpoint();
            assert_eq!(endpoint, format!("https://aiplatform.{location}.rep.googleapis.com"));
            assert!(!endpoint.contains(&format!("{location}-aiplatform")));
        }
    }

    #[test]
    fn a_google_cloud_location_is_trimmed_and_lowercased() {
        for (location, endpoint) in [
            (" US ", "https://aiplatform.us.rep.googleapis.com"),
            ("Eu", "https://aiplatform.eu.rep.googleapis.com"),
            ("US-Central1", "https://us-central1-aiplatform.googleapis.com"),
        ] {
            let config = super::GeminiBuilder::new("api-key")
                .with_google_cloud("my-project", location)
                .google_cloud
                .unwrap();
            assert_eq!(config.endpoint(), endpoint, "{location:?}");
        }
    }
}

#[cfg(test)]
mod builder_tests {
    use super::GeminiBuilder;
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn studio_builder_does_not_follow_redirects() {
        let target = MockServer::start().await;
        Mock::given(any()).respond_with(ResponseTemplate::new(200)).expect(0).mount(&target).await;
        let origin = MockServer::start().await;
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{}/landing", target.uri())),
            )
            .expect(1)
            .mount(&origin)
            .await;
        let client = GeminiBuilder::new("test-key")
            .with_base_url(format!("{}/v1beta/", origin.uri()).parse().unwrap())
            .with_http_client(reqwest::ClientBuilder::new())
            .build()
            .unwrap();

        let result = client.generate_content().with_user_message("hello").execute().await;

        assert!(result.is_err());
        assert_eq!(target.received_requests().await.unwrap().len(), 0);
    }
}
