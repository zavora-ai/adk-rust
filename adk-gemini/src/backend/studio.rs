//! AI Studio REST backend for the Gemini API.
//!
//! This backend communicates with `generativelanguage.googleapis.com` using
//! API-key authentication and standard REST/SSE endpoints.

use super::{BackendStream, GeminiBackend};
use crate::{
    batch::model::{
        BatchGenerateContentRequest, BatchGenerateContentResponse, ListBatchesResponse,
    },
    cache::model::{
        CacheExpirationRequest, CachedContent, CreateCachedContentRequest,
        ListCachedContentsResponse,
    },
    client::{
        BadResponseSnafu, ConstructUrlSnafu, DecodeResponseSnafu, Error, InvalidApiKeySnafu,
        MissingResponseHeaderSnafu, Model, PerformRequestNewSnafu, UrlParseSnafu,
    },
    embedding::{
        BatchContentEmbeddingResponse, BatchEmbedContentsRequest, ContentEmbeddingResponse,
        EmbedContentRequest,
    },
    files::model::{File, ListFilesResponse},
    generation::{GenerateContentRequest, GenerationResponse},
};
use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::TryStreamExt;
use mime::Mime;
use reqwest::{
    Client, Response,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::json;
use snafu::{OptionExt, ResultExt};
use std::sync::LazyLock;
use std::time::Duration;
use url::Url;

/// How long the Studio client waits to establish a connection, TLS included.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the Studio client waits for response data: the headers, then each gap between
/// body chunks. A stream that keeps sending data is never cut off.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(600);

/// A `reqwest` client builder with [`DEFAULT_CONNECT_TIMEOUT`] and [`DEFAULT_READ_TIMEOUT`],
/// so a stalled call fails instead of holding its caller.
///
/// # Example
///
/// ```
/// use adk_gemini::backend::studio::default_client_builder;
///
/// let client = default_client_builder().build().unwrap();
/// # let _ = client;
/// ```
pub fn default_client_builder() -> reqwest::ClientBuilder {
    Client::builder().connect_timeout(DEFAULT_CONNECT_TIMEOUT).read_timeout(DEFAULT_READ_TIMEOUT)
}

static DEFAULT_BASE_URL: LazyLock<Url> = LazyLock::new(|| {
    Url::parse("https://generativelanguage.googleapis.com/v1beta/")
        .expect("unreachable error: failed to parse default base URL")
});

static V1_BASE_URL: LazyLock<Url> = LazyLock::new(|| {
    Url::parse("https://generativelanguage.googleapis.com/v1/")
        .expect("unreachable error: failed to parse v1 base URL")
});

/// Returns the default (v1beta) base URL.
pub fn default_base_url() -> &'static Url {
    &DEFAULT_BASE_URL
}

/// Returns the v1 (stable) base URL.
pub fn v1_base_url() -> &'static Url {
    &V1_BASE_URL
}

/// AI Studio REST backend.
#[derive(Debug)]
pub struct StudioBackend {
    pub(crate) http_client: Client,
    pub(crate) base_url: Url,
    pub(crate) model: Model,
    /// Whether the base URL points to Vertex AI (`aiplatform.googleapis.com`).
    /// When true, `includeServerSideToolInvocations` is stripped from requests
    /// because Vertex AI rejects it with `INVALID_ARGUMENT`.
    pub(crate) is_vertex_url: bool,
}

impl StudioBackend {
    /// Create a new Studio backend with the given API key, model, and base URL, over a
    /// client with [`DEFAULT_CONNECT_TIMEOUT`] and [`DEFAULT_READ_TIMEOUT`].
    pub fn new(api_key: &str, model: Model, base_url: Url) -> Result<Self, Error> {
        let headers = HeaderMap::from_iter([(
            HeaderName::from_static("x-goog-api-key"),
            HeaderValue::from_str(api_key).context(InvalidApiKeySnafu)?,
        )]);

        let http_client = default_client_builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("all parameters must be valid");

        let is_vertex_url = Self::detect_vertex_url(&base_url);
        Ok(Self { http_client, base_url, model, is_vertex_url })
    }

    /// Create with a custom `reqwest::Client` (e.g. for proxy support).
    pub fn with_client(http_client: Client, model: Model, base_url: Url) -> Self {
        let is_vertex_url = Self::detect_vertex_url(&base_url);
        Self { http_client, base_url, model, is_vertex_url }
    }

    /// Returns `true` if the URL points to a Vertex AI endpoint, including the
    /// `aiplatform.{us,eu}.rep.googleapis.com` multi-region hosts.
    fn detect_vertex_url(url: &Url) -> bool {
        url.host_str().is_some_and(|h| {
            h.ends_with("aiplatform.googleapis.com")
                || (h.starts_with("aiplatform.") && h.ends_with(".rep.googleapis.com"))
        })
    }

    // ── URL helpers ─────────────────────────────────────────────────────

    fn build_url_with_suffix(&self, suffix: &str) -> Result<Url, Error> {
        self.base_url.join(suffix).context(ConstructUrlSnafu { suffix: suffix.to_string() })
    }

    fn build_url(&self, endpoint: &str) -> Result<Url, Error> {
        let suffix = format!("{}:{endpoint}", self.model);
        self.build_url_with_suffix(&suffix)
    }

    fn build_batch_url(&self, name: &str, action: Option<&str>) -> Result<Url, Error> {
        let suffix = action.map(|a| format!("{name}:{a}")).unwrap_or_else(|| name.to_string());
        self.build_url_with_suffix(&suffix)
    }

    fn build_files_url(&self, name: Option<&str>) -> Result<Url, Error> {
        let suffix = name
            .map(|n| format!("files/{}", n.strip_prefix("files/").unwrap_or(n)))
            .unwrap_or_else(|| "files".to_string());
        self.build_url_with_suffix(&suffix)
    }

    fn build_cache_url(&self, name: Option<&str>) -> Result<Url, Error> {
        let suffix = name
            .map(|n| {
                if n.starts_with("cachedContents/") {
                    n.to_string()
                } else {
                    format!("cachedContents/{n}")
                }
            })
            .unwrap_or_else(|| "cachedContents".to_string());
        self.build_url_with_suffix(&suffix)
    }

    // ── Request helpers ─────────────────────────────────────────────────

    async fn check_response(response: Response) -> Result<Response, Error> {
        let status = response.status();
        if !status.is_success() {
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let description = response.text().await.ok();
            BadResponseSnafu { code: status.as_u16(), description, retry_after }.fail()
        } else {
            Ok(response)
        }
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: Url) -> Result<T, Error> {
        let response = self.http_client.get(url).send().await.context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.json().await.context(DecodeResponseSnafu)
    }

    async fn post_json<Req: serde::Serialize, Res: serde::de::DeserializeOwned>(
        &self,
        url: Url,
        body: &Req,
    ) -> Result<Res, Error> {
        let response =
            self.http_client.post(url).json(body).send().await.context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.json().await.context(DecodeResponseSnafu)
    }

    async fn create_upload(
        &self,
        bytes: usize,
        display_name: Option<String>,
        mime_type: Mime,
    ) -> Result<Url, Error> {
        let url = self
            .base_url
            .join("/upload/v1beta/files")
            .context(ConstructUrlSnafu { suffix: "/upload/v1beta/files".to_string() })?;

        let response = self
            .http_client
            .post(url)
            .header("X-Goog-Upload-Protocol", "resumable")
            .header("X-Goog-Upload-Command", "start")
            .header("X-Goog-Upload-Content-Length", bytes.to_string())
            .header("X-Goog-Upload-Header-Content-Type", mime_type.to_string())
            .json(&json!({"file": {"displayName": display_name}}))
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;

        response
            .headers()
            .get("X-Goog-Upload-URL")
            .context(MissingResponseHeaderSnafu { header: "X-Goog-Upload-URL" })
            .and_then(|v| {
                v.to_str().map(str::to_string).map_err(|_| Error::BadResponse {
                    code: 500,
                    description: Some("Missing upload URL in response".to_string()),
                    retry_after: None,
                })
            })
            .and_then(|url| Url::parse(&url).context(UrlParseSnafu))
    }
}

#[async_trait]
impl GeminiBackend for StudioBackend {
    fn endpoint(&self) -> Option<&str> {
        Some(self.base_url.as_str())
    }

    // ── Core ────────────────────────────────────────────────────────────

    async fn generate_content(
        &self,
        mut request: GenerateContentRequest,
    ) -> Result<GenerationResponse, Error> {
        if self.is_vertex_url {
            request.strip_vertex_unsupported_fields();
        }
        let url = self.build_url("generateContent")?;
        let response = self
            .http_client
            .post(url)
            .json(&request)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let body =
            Self::check_response(response).await?.text().await.context(DecodeResponseSnafu)?;
        super::decode_generation_response(&body)
    }

    async fn generate_content_stream(
        &self,
        mut request: GenerateContentRequest,
    ) -> Result<BackendStream<GenerationResponse>, Error> {
        if self.is_vertex_url {
            request.strip_vertex_unsupported_fields();
        }
        let mut url = self.build_url("streamGenerateContent")?;
        url.query_pairs_mut().append_pair("alt", "sse");

        let response = self
            .http_client
            .post(url)
            .json(&request)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;

        let stream = response
            .bytes_stream()
            .eventsource()
            .map_err(|e| Error::BadPart { source: e })
            .and_then(|event| async move { super::decode_generation_response(&event.data) });

        Ok(Box::pin(stream))
    }

    async fn embed_content(
        &self,
        request: EmbedContentRequest,
    ) -> Result<ContentEmbeddingResponse, Error> {
        let url = self.build_url("embedContent")?;
        self.post_json(url, &request).await
    }

    // ── Batch embeddings ────────────────────────────────────────────────

    async fn batch_embed_contents(
        &self,
        request: BatchEmbedContentsRequest,
    ) -> Result<BatchContentEmbeddingResponse, Error> {
        let url = self.build_url("batchEmbedContents")?;
        self.post_json(url, &request).await
    }

    // ── Batch generation ────────────────────────────────────────────────

    async fn batch_generate_content(
        &self,
        request: BatchGenerateContentRequest,
    ) -> Result<BatchGenerateContentResponse, Error> {
        let url = self.build_url("batchGenerateContent")?;
        self.post_json(url, &request).await
    }

    async fn get_batch_operation(&self, name: &str) -> Result<serde_json::Value, Error> {
        let url = self.build_batch_url(name, None)?;
        self.get_json(url).await
    }

    async fn list_batch_operations(
        &self,
        page_size: Option<u32>,
        page_token: Option<String>,
    ) -> Result<ListBatchesResponse, Error> {
        let mut url = self.build_batch_url("batches", None)?;
        if let Some(size) = page_size {
            url.query_pairs_mut().append_pair("pageSize", &size.to_string());
        }
        if let Some(token) = page_token {
            url.query_pairs_mut().append_pair("pageToken", &token);
        }
        self.get_json(url).await
    }

    async fn cancel_batch_operation(&self, name: &str) -> Result<(), Error> {
        let url = self.build_batch_url(name, Some("cancel"))?;
        let response = self
            .http_client
            .post(url)
            .json(&json!({}))
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        Self::check_response(response).await?;
        Ok(())
    }

    async fn delete_batch_operation(&self, name: &str) -> Result<(), Error> {
        let url = self.build_batch_url(name, None)?;
        let response = self.http_client.delete(url).send().await.context(PerformRequestNewSnafu)?;
        Self::check_response(response).await?;
        Ok(())
    }

    // ── Files ───────────────────────────────────────────────────────────

    async fn upload_file(
        &self,
        display_name: Option<String>,
        file_bytes: Vec<u8>,
        mime_type: Mime,
    ) -> Result<File, Error> {
        let upload_url = self.create_upload(file_bytes.len(), display_name, mime_type).await?;

        #[derive(serde::Deserialize)]
        struct UploadResponse {
            file: File,
        }

        let response = self
            .http_client
            .post(upload_url)
            .header("X-Goog-Upload-Command", "upload, finalize")
            .header("X-Goog-Upload-Offset", "0")
            .body(file_bytes)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        let upload: UploadResponse = response.json().await.context(DecodeResponseSnafu)?;
        Ok(upload.file)
    }

    async fn get_file(&self, name: &str) -> Result<File, Error> {
        let url = self.build_files_url(Some(name))?;
        self.get_json(url).await
    }

    async fn download_file(&self, name: &str) -> Result<Vec<u8>, Error> {
        let mut url = self
            .base_url
            .join(&format!("/download/v1beta/{name}:download"))
            .context(ConstructUrlSnafu { suffix: format!("/download/v1beta/{name}:download") })?;
        url.query_pairs_mut().append_pair("alt", "media");

        let response = self.http_client.get(url).send().await.context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.bytes().await.context(DecodeResponseSnafu).map(|b| b.to_vec())
    }

    async fn list_files(
        &self,
        page_size: Option<u32>,
        page_token: Option<String>,
    ) -> Result<ListFilesResponse, Error> {
        let mut url = self.build_files_url(None)?;
        if let Some(size) = page_size {
            url.query_pairs_mut().append_pair("pageSize", &size.to_string());
        }
        if let Some(token) = page_token {
            url.query_pairs_mut().append_pair("pageToken", &token);
        }
        self.get_json(url).await
    }

    async fn delete_file(&self, name: &str) -> Result<(), Error> {
        let url = self.build_files_url(Some(name))?;
        let response = self.http_client.delete(url).send().await.context(PerformRequestNewSnafu)?;
        Self::check_response(response).await?;
        Ok(())
    }

    // ── Cache ───────────────────────────────────────────────────────────

    async fn create_cached_content(
        &self,
        request: CreateCachedContentRequest,
    ) -> Result<CachedContent, Error> {
        let url = self.build_cache_url(None)?;
        self.post_json(url, &request).await
    }

    async fn get_cached_content(&self, name: &str) -> Result<CachedContent, Error> {
        let url = self.build_cache_url(Some(name))?;
        self.get_json(url).await
    }

    async fn list_cached_contents(
        &self,
        page_size: Option<i32>,
        page_token: Option<String>,
    ) -> Result<ListCachedContentsResponse, Error> {
        let mut url = self.build_cache_url(None)?;
        if let Some(size) = page_size {
            url.query_pairs_mut().append_pair("pageSize", &size.to_string());
        }
        if let Some(token) = page_token {
            url.query_pairs_mut().append_pair("pageToken", &token);
        }
        self.get_json(url).await
    }

    async fn update_cached_content(
        &self,
        name: &str,
        expiration: CacheExpirationRequest,
    ) -> Result<CachedContent, Error> {
        let url = self.build_cache_url(Some(name))?;
        let update_payload = match expiration {
            CacheExpirationRequest::Ttl { ttl } => json!({ "ttl": ttl }),
            CacheExpirationRequest::ExpireTime { expire_time } => {
                json!({ "expireTime": expire_time.format(&time::format_description::well_known::Rfc3339).unwrap() })
            }
        };
        let response = self
            .http_client
            .patch(url)
            .json(&update_payload)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.json().await.context(DecodeResponseSnafu)
    }

    async fn delete_cached_content(&self, name: &str) -> Result<(), Error> {
        let url = self.build_cache_url(Some(name))?;
        let response = self.http_client.delete(url).send().await.context(PerformRequestNewSnafu)?;
        Self::check_response(response).await?;
        Ok(())
    }

    async fn list_models(
        &self,
        page_size: Option<u32>,
        page_token: Option<String>,
    ) -> Result<crate::model_info::ListModelsResponse, Error> {
        let mut url = self.build_url_with_suffix("models")?;
        if let Some(size) = page_size {
            url.query_pairs_mut().append_pair("pageSize", &size.to_string());
        }
        if let Some(token) = page_token {
            url.query_pairs_mut().append_pair("pageToken", &token);
        }
        self.get_json(url).await
    }

    async fn get_model(&self, name: &str) -> Result<crate::model_info::ModelInfo, Error> {
        let qualified =
            if name.starts_with("models/") { name.to_string() } else { format!("models/{name}") };
        let url = self.build_url_with_suffix(&qualified)?;
        self.get_json(url).await
    }

    // ── Interactions API (Beta) ─────────────────────────────────────────

    #[cfg(feature = "interactions")]
    async fn create_interaction(
        &self,
        request: crate::interactions::CreateInteractionRequest,
    ) -> Result<crate::interactions::Interaction, Error> {
        let url = self.build_url_with_suffix("interactions")?;
        let response = self
            .http_client
            .post(url)
            .header("Api-Revision", crate::interactions::API_REVISION)
            .json(&request)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.json().await.context(DecodeResponseSnafu)
    }

    #[cfg(feature = "interactions")]
    async fn create_interaction_stream(
        &self,
        mut request: crate::interactions::CreateInteractionRequest,
    ) -> Result<BackendStream<crate::interactions::InteractionSseEvent>, Error> {
        request.stream = Some(true);
        let url = self.build_url_with_suffix("interactions")?;
        let response = self
            .http_client
            .post(url)
            .header("Api-Revision", crate::interactions::API_REVISION)
            .json(&request)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;

        // The stream ends with `event: done` and `data: [DONE]`, which is no event to parse
        // (https://aistudio.google.com/docs/streaming).
        let stream = response
            .bytes_stream()
            .eventsource()
            .map_err(|e| Error::BadPart { source: e })
            .try_filter(|event| futures::future::ready(event.data.trim() != "[DONE]"))
            .and_then(|event| async move {
                serde_json::from_str::<crate::interactions::InteractionSseEvent>(&event.data)
                    .context(crate::client::DeserializeSnafu)
            });

        Ok(Box::pin(stream))
    }

    #[cfg(feature = "interactions")]
    async fn get_interaction(
        &self,
        id: &str,
        include_input: bool,
    ) -> Result<crate::interactions::Interaction, Error> {
        let mut url = self.build_url_with_suffix(&format!("interactions/{id}"))?;
        if include_input {
            url.query_pairs_mut().append_pair("include_input", "true");
        }
        let response = self
            .http_client
            .get(url)
            .header("Api-Revision", crate::interactions::API_REVISION)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.json().await.context(DecodeResponseSnafu)
    }

    #[cfg(feature = "interactions")]
    async fn delete_interaction(&self, id: &str) -> Result<(), Error> {
        let url = self.build_url_with_suffix(&format!("interactions/{id}"))?;
        let response = self
            .http_client
            .delete(url)
            .header("Api-Revision", crate::interactions::API_REVISION)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        Self::check_response(response).await?;
        Ok(())
    }

    #[cfg(feature = "interactions")]
    async fn cancel_interaction(
        &self,
        id: &str,
    ) -> Result<crate::interactions::Interaction, Error> {
        let url = self.build_url_with_suffix(&format!("interactions/{id}:cancel"))?;
        let response = self
            .http_client
            .post(url)
            .header("Api-Revision", crate::interactions::API_REVISION)
            .json(&serde_json::json!({}))
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.json().await.context(DecodeResponseSnafu)
    }

    // ── Managed Agents ──────────────────────────────────────────────────

    #[cfg(feature = "interactions")]
    async fn create_agent(
        &self,
        request: crate::interactions::managed_agent::CreateAgentRequest,
    ) -> Result<crate::interactions::managed_agent::SavedAgent, Error> {
        let url = self.build_url_with_suffix("agents")?;
        let response = self
            .http_client
            .post(url)
            .header("Api-Revision", crate::interactions::API_REVISION)
            .json(&request)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.json().await.context(DecodeResponseSnafu)
    }

    #[cfg(feature = "interactions")]
    async fn list_agents(
        &self,
        page_size: Option<u32>,
        page_token: Option<String>,
    ) -> Result<crate::interactions::managed_agent::ListAgentsResponse, Error> {
        let mut url = self.build_url_with_suffix("agents")?;
        if let Some(size) = page_size {
            url.query_pairs_mut().append_pair("pageSize", &size.to_string());
        }
        if let Some(ref token) = page_token {
            url.query_pairs_mut().append_pair("pageToken", token);
        }
        let response = self
            .http_client
            .get(url)
            .header("Api-Revision", crate::interactions::API_REVISION)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.json().await.context(DecodeResponseSnafu)
    }

    #[cfg(feature = "interactions")]
    async fn get_agent(
        &self,
        id: &str,
    ) -> Result<crate::interactions::managed_agent::SavedAgent, Error> {
        let url = self.build_url_with_suffix(&format!("agents/{id}"))?;
        let response = self
            .http_client
            .get(url)
            .header("Api-Revision", crate::interactions::API_REVISION)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.json().await.context(DecodeResponseSnafu)
    }

    #[cfg(feature = "interactions")]
    async fn delete_agent(&self, id: &str) -> Result<(), Error> {
        let url = self.build_url_with_suffix(&format!("agents/{id}"))?;
        let response = self
            .http_client
            .delete(url)
            .header("Api-Revision", crate::interactions::API_REVISION)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        Self::check_response(response).await?;
        Ok(())
    }

    #[cfg(feature = "interactions")]
    async fn download_environment(&self, env_id: &str) -> Result<Vec<u8>, Error> {
        let suffix = format!("/download/v1beta/files/environment-{env_id}:download");
        let mut url =
            self.base_url.join(&suffix).context(ConstructUrlSnafu { suffix: suffix.clone() })?;
        url.query_pairs_mut().append_pair("alt", "media");

        let response = self
            .http_client
            .get(url)
            .header("Api-Revision", crate::interactions::API_REVISION)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = Self::check_response(response).await?;
        response.bytes().await.context(DecodeResponseSnafu).map(|b| b.to_vec())
    }

    // ── Decisions API ───────────────────────────────────────────────────

    #[cfg(feature = "decisions")]
    async fn create_decision(
        &self,
        request: crate::decisions::CreateDecisionRequest,
        options: crate::decisions::DecisionOptions,
    ) -> Result<crate::decisions::DecisionResponse, Error> {
        crate::decisions::validate::validate_for_studio(
            &request,
            &options,
            &self.base_url,
            self.is_vertex_url,
        )?;
        let url = self.build_url_with_suffix("decisions")?;
        let response = self
            .http_client
            .post(url)
            .json(&request)
            .send()
            .await
            .context(PerformRequestNewSnafu)?;
        let response = match Self::check_response(response).await {
            Ok(response) => response,
            // A blocked request answers HTTP 400 with a string `error.code`.
            Err(error) => return crate::decisions::model::recover_block(error),
        };
        let body = response.text().await.context(DecodeResponseSnafu)?;
        crate::decisions::model::decode_decision_body(&body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn preserves_raw_retry_after() {
        for header in [Some("7"), Some("Wed, 21 Oct 2037 07:28:00 GMT"), Some("invalid"), None] {
            let server = wiremock::MockServer::start().await;
            let mut response = wiremock::ResponseTemplate::new(503).set_body_string("fixture");
            if let Some(value) = header {
                response = response.insert_header("retry-after", value);
            }
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .respond_with(response)
                .expect(1)
                .mount(&server)
                .await;
            let response = reqwest::get(server.uri()).await.unwrap();
            let error = StudioBackend::check_response(response).await.unwrap_err();
            match error {
                Error::BadResponse { code, description, retry_after } => {
                    assert_eq!(code, 503);
                    assert_eq!(description.as_deref(), Some("fixture"));
                    assert_eq!(retry_after.as_deref(), header);
                }
                other => panic!("expected an HTTP failure, got {other:?}"),
            }
        }
    }

    /// The documented stream of <https://aistudio.google.com/docs/streaming> ends with
    /// `event: done` and `data: [DONE]`, which ends the stream instead of failing it. The
    /// page's `...` line, which elides deltas, is left out.
    #[cfg(feature = "interactions")]
    #[tokio::test]
    async fn interaction_stream_ends_on_the_done_sentinel() {
        use futures::StreamExt;

        const BODY: &str = r#"event: interaction.created
data: {"interaction":{"id":"v1_...","status":"in_progress","object":"interaction","model":"gemini-4-hydrogen"},"event_type":"interaction.created"}

event: interaction.status_update
data: {"interaction_id":"v1_...","status":"in_progress","event_type":"interaction.status_update"}

event: step.start
data: {"index":0,"step":{"type":"thought"},"event_type":"step.start"}

event: step.delta
data: {"index":0,"delta":{"signature":"...","type":"thought_signature"},"event_type":"step.delta"}

event: step.stop
data: {"index":0,"event_type":"step.stop"}

event: step.start
data: {"index":1,"step":{"type":"model_output"},"event_type":"step.start"}

event: step.delta
data: {"index":1,"delta":{"text":"1, 2, 3, 4, 5, 6, ","type":"text"},"event_type":"step.delta"}

event: step.delta
data: {"index":1,"delta":{"text":"7, 8, 9, 10, 11, 12, 13,","type":"text"},"event_type":"step.delta"}

event: step.stop
data: {"index":1,"event_type":"step.stop"}

event: interaction.completed
data: {"interaction":{"id":"v1_...","status":"completed","usage":{"total_tokens":346,"total_input_tokens":11,"input_tokens_by_modality":[{"modality":"text","tokens":11}],"total_cached_tokens":0,"total_output_tokens":90,"total_tool_use_tokens":0,"total_thought_tokens":245},"created":"2026-05-12T18:44:51Z","updated":"2026-05-12T18:44:51Z","service_tier":"standard","object":"interaction","model":"gemini-4-hydrogen"},"event_type":"interaction.completed"}

event: done
data: [DONE]

"#;
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_raw(BODY, "text/event-stream"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let backend = StudioBackend::new(
            "test-key",
            Model::default(),
            Url::parse(&format!("{}/v1beta/", server.uri())).unwrap(),
        )
        .unwrap();
        let request = crate::interactions::CreateInteractionRequest {
            model: Some("gemini-4-hydrogen".to_string()),
            input: crate::interactions::Input::Text("Count from 1 to 25.".to_string()),
            ..Default::default()
        };

        let events = backend
            .create_interaction_stream(request)
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .expect("every event parses and the sentinel ends the stream");
        assert_eq!(events.len(), 10);
        assert!(matches!(
            events.last(),
            Some(crate::interactions::InteractionSseEvent::InteractionCompleted { .. })
        ));
    }

    #[test]
    fn detect_vertex_url_regional() {
        let url = Url::parse("https://us-central1-aiplatform.googleapis.com/v1/publishers/google/")
            .unwrap();
        assert!(StudioBackend::detect_vertex_url(&url));
    }

    #[test]
    fn detect_vertex_url_global() {
        let url = Url::parse(
            "https://aiplatform.googleapis.com/v1/publishers/google/models/gemini-3-flash-preview",
        )
        .unwrap();
        assert!(StudioBackend::detect_vertex_url(&url));
    }

    #[test]
    fn detect_vertex_url_with_project() {
        let url = Url::parse(
            "https://us-central1-aiplatform.googleapis.com/v1/projects/my-project/locations/us-central1/publishers/google/"
        ).unwrap();
        assert!(StudioBackend::detect_vertex_url(&url));
    }

    #[test]
    fn detect_vertex_url_multi_region_rep_hosts() {
        for host in ["aiplatform.us.rep.googleapis.com", "aiplatform.eu.rep.googleapis.com"] {
            let url = Url::parse(&format!("https://{host}/v1/projects/p/locations/us/")).unwrap();
            assert!(StudioBackend::detect_vertex_url(&url), "{host}");
        }
    }

    #[test]
    fn detect_studio_url() {
        let url = Url::parse("https://generativelanguage.googleapis.com/v1beta/").unwrap();
        assert!(!StudioBackend::detect_vertex_url(&url));
    }

    #[test]
    fn detect_studio_v1_url() {
        let url = Url::parse("https://generativelanguage.googleapis.com/v1/").unwrap();
        assert!(!StudioBackend::detect_vertex_url(&url));
    }

    #[test]
    fn detect_custom_url() {
        let url = Url::parse("https://my-proxy.example.com/gemini/").unwrap();
        assert!(!StudioBackend::detect_vertex_url(&url));
    }

    #[tokio::test]
    async fn vertex_rag_store_is_rejected_before_dispatch() {
        let backend = StudioBackend::new(
            "test-key",
            Model::default(),
            Url::parse("https://generativelanguage.googleapis.com/v1beta/").unwrap(),
        )
        .unwrap();
        let request = GenerateContentRequest {
            contents: Vec::new(),
            generation_config: None,
            safety_settings: None,
            tools: None,
            tool_config: None,
            system_instruction: None,
            cached_content: None,
        };
        let store = crate::tools::model::VertexRagStore::corpus(
            "projects/p/locations/us-central1/ragCorpora/123",
        );

        let error = backend
            .generate_content_with_vertex_rag(request, store)
            .await
            .expect_err("the studio backend must reject vertexRagStore retrieval");
        assert!(
            matches!(&error, Error::Validation { message } if message.contains("Vertex AI backend")),
            "expected a validation error naming the Vertex AI backend, got {error:?}"
        );
    }
}
