//! OpenAI embedding provider using the OpenAI embeddings API.
//!
//! This module is only available when the `openai` feature is enabled.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tracing::{debug, error};

use crate::embedding::EmbeddingProvider;
use crate::error::{RagError, Result};

/// The default OpenAI embeddings API endpoint.
const OPENAI_EMBEDDINGS_URL: &str = "https://api.openai.com/v1/embeddings";

/// The default model for OpenAI embeddings.
const DEFAULT_MODEL: &str = "text-embedding-3-small";

/// The default dimensionality for `text-embedding-3-small`.
const DEFAULT_DIMENSIONS: usize = 1536;

/// Most inputs one embeddings request takes.
const MAX_INPUTS: usize = 2048;

/// Most tokens one embeddings request takes, summed over its inputs. A token is at least one
/// byte, so inputs of at most this many bytes are within it whatever the text.
const MAX_TOTAL_TOKENS: usize = 300_000;

/// Splits `texts` into requests within the API's limits, keeping their order. A text that is
/// over the size limit alone is sent alone, for the API to answer.
fn requests<'a, 'b>(mut texts: &'a [&'b str]) -> Vec<&'a [&'b str]> {
    let mut requests = Vec::new();
    while !texts.is_empty() {
        let mut bytes = 0;
        let fitting = texts
            .iter()
            .take(MAX_INPUTS)
            .take_while(|text| {
                bytes += text.len();
                bytes <= MAX_TOTAL_TOKENS
            })
            .count();
        let (request, rest) = texts.split_at(fitting.max(1));
        requests.push(request);
        texts = rest;
    }
    requests
}

/// An [`EmbeddingProvider`] backed by the OpenAI embeddings API.
///
/// Uses `reqwest` to call the `/v1/embeddings` endpoint directly. A batch over the API's
/// limits, 2,048 inputs or 300,000 tokens in one request, is sent as several requests, one
/// after another.
///
/// # Configuration
///
/// - `model` – defaults to `text-embedding-3-small`.
/// - `dimensions` – optional Matryoshka dimension override.
/// - `api_key` – from the constructor or the `OPENAI_API_KEY` environment variable.
///
/// # Example
///
/// ```rust,ignore
/// use adk_rag::openai::OpenAIEmbeddingProvider;
///
/// let provider = OpenAIEmbeddingProvider::new("sk-...")?;
/// let embedding = provider.embed("hello world").await?;
/// ```
pub struct OpenAIEmbeddingProvider {
    client: reqwest::Client,
    url: String,
    api_key: String,
    model: String,
    dimensions: usize,
    /// If set, passed to the API for Matryoshka dimension truncation.
    request_dimensions: Option<usize>,
}

impl OpenAIEmbeddingProvider {
    /// Create a new provider with the given API key.
    ///
    /// Uses the default model (`text-embedding-3-small`) and dimensions (1536).
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        let api_key = api_key.into();
        if api_key.is_empty() {
            return Err(RagError::EmbeddingError {
                provider: "OpenAI".into(),
                message: "API key must not be empty".into(),
            });
        }

        Ok(Self {
            client: reqwest::Client::new(),
            url: OPENAI_EMBEDDINGS_URL.into(),
            api_key,
            model: DEFAULT_MODEL.into(),
            dimensions: DEFAULT_DIMENSIONS,
            request_dimensions: None,
        })
    }

    /// Create a new provider using the `OPENAI_API_KEY` environment variable.
    pub fn from_env() -> Result<Self> {
        let api_key = std::env::var("OPENAI_API_KEY").map_err(|_| RagError::EmbeddingError {
            provider: "OpenAI".into(),
            message: "OPENAI_API_KEY environment variable not set".into(),
        })?;
        Self::new(api_key)
    }

    /// Set the model name (e.g. `text-embedding-3-large`).
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Set the output dimensions (Matryoshka support).
    ///
    /// When set, the API returns embeddings truncated to this size.
    /// This also updates the value returned by [`dimensions()`](EmbeddingProvider::dimensions).
    pub fn with_dimensions(mut self, dims: usize) -> Self {
        self.dimensions = dims;
        self.request_dimensions = Some(dims);
        self
    }

    /// Embeds `texts`, which fit in one request.
    async fn request(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let request_body = EmbeddingRequest {
            model: &self.model,
            input: texts.to_vec(),
            dimensions: self.request_dimensions,
        };

        let response = self
            .client
            .post(&self.url)
            .bearer_auth(&self.api_key)
            .json(&request_body)
            .send()
            .await
            .map_err(|e| {
                error!(provider = "OpenAI", error = %e, "request failed");
                RagError::EmbeddingError {
                    provider: "OpenAI".into(),
                    message: format!("request failed: {e}"),
                }
            })?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            let detail = serde_json::from_str::<ErrorResponse>(&body)
                .map(|e| e.error.message)
                .unwrap_or(body);

            error!(provider = "OpenAI", %status, "API error");
            return Err(RagError::EmbeddingError {
                provider: "OpenAI".into(),
                message: format!("API returned {status}: {detail}"),
            });
        }

        let embedding_response: EmbeddingResponse = response.json().await.map_err(|e| {
            error!(provider = "OpenAI", error = %e, "failed to parse response");
            RagError::EmbeddingError {
                provider: "OpenAI".into(),
                message: format!("failed to parse response: {e}"),
            }
        })?;

        let mut data = embedding_response.data;
        // A short answer would pair the texts of later requests with the wrong vectors.
        if data.len() != texts.len() {
            return Err(RagError::EmbeddingError {
                provider: "OpenAI".into(),
                message: format!(
                    "API returned {} embeddings for {} inputs",
                    data.len(),
                    texts.len()
                ),
            });
        }
        data.sort_by_key(|item| item.index);
        Ok(data.into_iter().map(|item| item.embedding).collect())
    }
}

// ── OpenAI API request/response types ──────────────────────────────

#[derive(Serialize)]
struct EmbeddingRequest<'a> {
    model: &'a str,
    input: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<usize>,
}

#[derive(Deserialize)]
struct EmbeddingResponse {
    data: Vec<EmbeddingData>,
}

#[derive(Deserialize)]
struct EmbeddingData {
    #[serde(default)]
    index: usize,
    embedding: Vec<f32>,
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: ErrorDetail,
}

#[derive(Deserialize)]
struct ErrorDetail {
    message: String,
}

// ── EmbeddingProvider implementation ───────────────────────────────

#[async_trait]
impl EmbeddingProvider for OpenAIEmbeddingProvider {
    async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        debug!(provider = "OpenAI", text_len = text.len(), "embedding single text");

        let results = self.embed_batch(&[text]).await?;
        results.into_iter().next().ok_or_else(|| RagError::EmbeddingError {
            provider: "OpenAI".into(),
            message: "API returned empty response".into(),
        })
    }

    async fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        debug!(
            provider = "OpenAI",
            batch_size = texts.len(),
            model = %self.model,
            "embedding batch"
        );

        let mut embeddings = Vec::with_capacity(texts.len());
        for request in requests(texts) {
            embeddings.extend(self.request(request).await?);
        }
        Ok(embeddings)
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Json;
    use axum::http::StatusCode;
    use serde_json::{Value, json};

    #[test]
    fn a_batch_is_split_by_input_count_and_by_size() {
        let sizes = |texts: &[&str]| requests(texts).iter().map(|r| r.len()).collect::<Vec<_>>();
        assert_eq!(sizes(&vec!["a"; 2 * MAX_INPUTS + 1]), [MAX_INPUTS, MAX_INPUTS, 1]);

        let half = "x".repeat(MAX_TOTAL_TOKENS / 2);
        let oversized = "x".repeat(MAX_TOTAL_TOKENS + 1);
        assert_eq!(sizes(&[&half, &half, &half]), [2, 1]);
        assert_eq!(sizes(&["a", &oversized, "b", "c"]), [1, 1, 2]);
        assert_eq!(sizes(&[]), Vec::<usize>::new());
    }

    /// Answers each input with its own number, out of order, and refuses what the API refuses.
    fn embed(body: &Value) -> (StatusCode, Json<Value>) {
        let inputs = body["input"].as_array().unwrap();
        if inputs.len() > MAX_INPUTS {
            let refusal = json!({ "error": { "message": "too many inputs" } });
            return (StatusCode::BAD_REQUEST, Json(refusal));
        }
        let data: Vec<Value> = inputs
            .iter()
            .enumerate()
            .rev()
            .map(|(index, text)| {
                let number: f32 = text.as_str().unwrap().parse().unwrap();
                json!({ "index": index, "embedding": [number] })
            })
            .collect();
        (StatusCode::OK, Json(json!({ "data": data })))
    }

    #[tokio::test]
    async fn a_long_document_is_embedded_in_order_over_several_requests() {
        let received = Arc::new(AtomicUsize::new(0));
        let counted = received.clone();
        let app = axum::Router::new().fallback(move |Json(body): Json<Value>| {
            counted.fetch_add(1, Ordering::SeqCst);
            std::future::ready(embed(&body))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = OpenAIEmbeddingProvider::new("test-key").unwrap();
        provider.url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let texts: Vec<String> = (0..5_000).map(|n| n.to_string()).collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let embeddings = provider.embed_batch(&texts).await.unwrap();
        let expected: Vec<Vec<f32>> = (0..5_000).map(|n| vec![n as f32]).collect();
        assert_eq!(embeddings, expected);
        assert_eq!(received.load(Ordering::SeqCst), 3);
    }
}
