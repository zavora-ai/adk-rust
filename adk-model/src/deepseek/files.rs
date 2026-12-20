//! DeepSeek Files API: upload, list, retrieve and delete the files Chat Completions references
//! by `file_id` (`/files`).
//!
//! Documents (PDF, DOC(X), PPT(X)) are parsed on upload and billed per page; images are read
//! by `deepseek-flash` only. Neither originals nor parsed output can be downloaded. Limits:
//! 25 GiB and 10,000 files per user.

use std::time::Duration;

use adk_core::{AdkError, ErrorCategory, ErrorComponent};
use reqwest::Client;
use serde::Deserialize;

use super::config::{DEEPSEEK_API_BASE, DeepSeekConfig};

/// Total time an upload may take, parsing included.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// Total time a list, retrieve or delete call may take.
const METADATA_TIMEOUT: Duration = Duration::from_secs(60);

/// The file lifetimes DeepSeek accepts, in seconds: one hour to thirty days.
const EXPIRY_SECONDS: std::ops::RangeInclusive<u64> = 3_600..=2_592_000;

/// What DeepSeek does with an uploaded file.
///
/// # Example
///
/// ```
/// use adk_model::deepseek::DeepSeekFilePurpose;
///
/// assert_eq!(DeepSeekFilePurpose::RichLayoutRecognition.as_str(), "rich_layout_recognition");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DeepSeekFilePurpose {
    /// Images and documents a conversation reads (`user_data`).
    UserData,
    /// Documents parsed to plain text (`text_recognition`).
    TextRecognition,
    /// Documents parsed with their layout (`rich_layout_recognition`).
    RichLayoutRecognition,
}

impl DeepSeekFilePurpose {
    /// The wire value of the `purpose` field.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserData => "user_data",
            Self::TextRecognition => "text_recognition",
            Self::RichLayoutRecognition => "rich_layout_recognition",
        }
    }
}

/// One stored file. Fields the API leaves out read as `None`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct DeepSeekFile {
    /// The file ID a `Part::FileData` carries as its `file_uri`.
    pub id: String,
    /// The stored file name.
    #[serde(default)]
    pub filename: Option<String>,
    /// Size in bytes.
    #[serde(default)]
    pub bytes: Option<u64>,
    /// The upload purpose.
    #[serde(default)]
    pub purpose: Option<String>,
    /// Unix creation time, in seconds.
    #[serde(default)]
    pub created_at: Option<u64>,
    /// Unix expiry time, in seconds, for a file uploaded with a lifetime.
    #[serde(default)]
    pub expires_at: Option<u64>,
}

#[derive(Deserialize)]
struct FileList {
    #[serde(default)]
    data: Vec<DeepSeekFile>,
}

/// Client for DeepSeek's Files API.
///
/// A stored file reaches a conversation as `Part::FileData` with the file's ID as its
/// `file_uri`: an image as `{"type": "file", "file": {"file_id": …}}`, any other file as
/// `{"type": "file", "file_id": …}`.
///
/// # Example
///
/// ```rust,no_run
/// use std::time::Duration;
///
/// use adk_core::Content;
/// use adk_model::deepseek::{DeepSeekConfig, DeepSeekFilePurpose, DeepSeekFiles};
///
/// # async fn run(pdf: Vec<u8>) -> adk_core::Result<()> {
/// let files = DeepSeekFiles::new(DeepSeekConfig::v4_flash("sk-key"))?;
/// let stored = files
///     .upload(
///         pdf,
///         "report.pdf",
///         "application/pdf",
///         DeepSeekFilePurpose::UserData,
///         Some(Duration::from_secs(86_400)),
///     )
///     .await?;
/// let question = Content::new("user")
///     .with_text("Summarise the report.")
///     .with_file_uri("application/pdf", stored.id);
/// # let _ = question;
/// # Ok(())
/// # }
/// ```
pub struct DeepSeekFiles {
    client: Client,
    config: DeepSeekConfig,
}

impl DeepSeekFiles {
    /// Create a Files client for the config's key and base URL.
    ///
    /// # Errors
    ///
    /// Returns `model.deepseek.client_build` when the HTTP client cannot be built.
    pub fn new(config: DeepSeekConfig) -> Result<Self, AdkError> {
        let client = crate::HttpTimeouts::default()
            .apply(Client::builder())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::Internal,
                    "model.deepseek.client_build",
                    format!("failed to build the DeepSeek files HTTP client: {error}"),
                )
                .with_provider("deepseek")
            })?;
        Ok(Self { client, config })
    }

    /// Upload a file, sending `purpose` and the optional lifetime before the file as DeepSeek
    /// requires.
    ///
    /// # Errors
    ///
    /// Returns `model.deepseek.invalid_file_expiry` before sending when `expires_after` is
    /// outside one hour to thirty days, and the API error on rejection.
    pub async fn upload(
        &self,
        bytes: Vec<u8>,
        filename: impl Into<String>,
        content_type: &str,
        purpose: DeepSeekFilePurpose,
        expires_after: Option<Duration>,
    ) -> Result<DeepSeekFile, AdkError> {
        let mut form = reqwest::multipart::Form::new().text("purpose", purpose.as_str());
        if let Some(lifetime) = expires_after {
            let seconds = lifetime.as_secs();
            if !EXPIRY_SECONDS.contains(&seconds) {
                return Err(invalid(
                    "model.deepseek.invalid_file_expiry",
                    format!(
                        "DeepSeek keeps a file for 3600 to 2592000 seconds, not {seconds}; \
                         choose a lifetime from one hour to thirty days"
                    ),
                ));
            }
            form = form
                .text("expires_after[anchor]", "created_at")
                .text("expires_after[seconds]", seconds.to_string());
        }
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(filename.into())
            .mime_str(content_type)
            .map_err(|error| {
                invalid(
                    "model.deepseek.invalid_content_type",
                    format!("`{content_type}` is not a MIME type: {error}"),
                )
            })?;
        let request = self
            .client
            .post(self.url("files"))
            .bearer_auth(&self.config.api_key)
            .timeout(UPLOAD_TIMEOUT)
            .multipart(form.part("file", part));
        read_json(request).await
    }

    /// List the stored files.
    ///
    /// # Errors
    ///
    /// Returns the API error on rejection.
    pub async fn list(&self) -> Result<Vec<DeepSeekFile>, AdkError> {
        let request = self
            .client
            .get(self.url("files"))
            .bearer_auth(&self.config.api_key)
            .timeout(METADATA_TIMEOUT);
        let list: FileList = read_json(request).await?;
        Ok(list.data)
    }

    /// Retrieve one file's metadata.
    ///
    /// # Errors
    ///
    /// Returns `model.deepseek.invalid_file_id` before sending for an ID that is not a
    /// DeepSeek file ID, and the API error on rejection.
    pub async fn get(&self, file_id: &str) -> Result<DeepSeekFile, AdkError> {
        let request = self
            .client
            .get(self.url(&file_path(file_id)?))
            .bearer_auth(&self.config.api_key)
            .timeout(METADATA_TIMEOUT);
        read_json(request).await
    }

    /// Delete a stored file.
    ///
    /// # Errors
    ///
    /// Returns `model.deepseek.invalid_file_id` before sending for an ID that is not a
    /// DeepSeek file ID, and the API error on rejection.
    pub async fn delete(&self, file_id: &str) -> Result<(), AdkError> {
        let request = self
            .client
            .delete(self.url(&file_path(file_id)?))
            .bearer_auth(&self.config.api_key)
            .timeout(METADATA_TIMEOUT);
        let _: serde_json::Value = read_json(request).await?;
        Ok(())
    }

    /// The account endpoint `path`: the Files API is served at `/files` only, never under
    /// the `/beta` base that `beta` and `strict_tools` select for chat.
    fn url(&self, path: &str) -> String {
        let base = self.config.base_url.as_deref().unwrap_or(DEEPSEEK_API_BASE);
        format!("{}/{path}", base.trim_end_matches('/'))
    }
}

/// `files/{id}`, for an ID made of ASCII letters, digits, `-` and `_` only.
fn file_path(file_id: &str) -> Result<String, AdkError> {
    if file_id.is_empty()
        || !file_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(invalid(
            "model.deepseek.invalid_file_id",
            format!("`{file_id}` is not a DeepSeek file ID; use the `id` an upload returned"),
        ));
    }
    Ok(format!("files/{file_id}"))
}

fn invalid(code: &'static str, message: String) -> AdkError {
    AdkError::new(ErrorComponent::Model, ErrorCategory::InvalidInput, code, message)
        .with_provider("deepseek")
}

/// The largest JSON answer [`read_json`] reads; a file list of 10,000 files fits well within.
const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;

/// Sends `request` and reads its JSON answer, at most [`MAX_JSON_BYTES`] of it.
pub(super) async fn read_json<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<T, AdkError> {
    let mut response = request.send().await.map_err(|error| {
        AdkError::new(
            ErrorComponent::Model,
            crate::http_timeouts::transport_category(&error),
            "model.deepseek.request",
            format!("DeepSeek API request failed: {error}"),
        )
        .with_provider("deepseek")
    })?;
    let status = response.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        AdkError::new(
            ErrorComponent::Model,
            crate::http_timeouts::transport_category(&error),
            "model.deepseek.request",
            format!("failed to read the DeepSeek response: {error}"),
        )
        .with_provider("deepseek")
    })? {
        if bytes.len() + chunk.len() > MAX_JSON_BYTES {
            return Err(AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::Internal,
                "model.deepseek.response_too_large",
                format!(
                    "the DeepSeek answer exceeds {MAX_JSON_BYTES} bytes; check the base URL \
                     points at the DeepSeek API"
                ),
            )
            .with_provider("deepseek"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes);
    if !status.is_success() {
        let status_code = status.as_u16();
        let error = AdkError::new(
            ErrorComponent::Model,
            crate::retry::category_for_status_code(status_code),
            "model.deepseek.api_error",
            format!("DeepSeek API error (HTTP {status}): {}", adk_core::upstream_excerpt(&text)),
        )
        .with_upstream_status(status_code)
        .with_provider("deepseek");
        return Err(crate::error_metadata::from_body(error, &text));
    }
    // An empty answer, such as a delete's, reads as `null`.
    let body = if text.trim().is_empty() { "null" } else { &*text };
    serde_json::from_str(body).map_err(|error| {
        AdkError::new(
            ErrorComponent::Model,
            ErrorCategory::Internal,
            "model.deepseek.invalid_response",
            format!(
                "DeepSeek returned a body this client cannot read: {}",
                adk_core::json_error_summary(&error)
            ),
        )
        .with_provider("deepseek")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_api_stays_off_the_beta_base() {
        let files = DeepSeekFiles::new(DeepSeekConfig::v4_flash("sk-key").with_strict_tools())
            .expect("client builds");
        assert_eq!(files.url("files"), "https://api.deepseek.com/files");
        let beta = DeepSeekFiles::new(DeepSeekConfig::v4_flash("sk-key").with_beta())
            .expect("client builds");
        assert_eq!(beta.url("files/file-1"), "https://api.deepseek.com/files/file-1");
    }
}
