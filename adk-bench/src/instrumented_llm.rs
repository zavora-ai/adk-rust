//! Instrumented LLM wrapper for capturing per-call timing metrics.
//!
//! Wraps any `Llm` implementation and forces deterministic configuration
//! (temperature=0, top_p=1.0, seed=42) while recording precise timing
//! for each `generate_content` call. With a provider named, a sampling parameter the
//! model's capability row refuses or ignores is left out, so the request stays valid.
//!
//! # Example
//!
//! ```rust,ignore
//! use std::sync::Arc;
//! use adk_bench::InstrumentedLlm;
//!
//! let inner: Arc<dyn Llm> = /* your model */;
//! let instrumented = InstrumentedLlm::new(inner).with_provider("gemini");
//! // Use instrumented as any Llm implementation
//! let records = instrumented.records().await;
//! ```

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use adk_core::{GenerateContentConfig, Llm, LlmRequest, LlmResponseStream};
use adk_model::catalog::{RequestParameter, capabilities};
use async_trait::async_trait;
use futures::StreamExt;
use tokio::sync::Mutex;

/// Per-call timing record captured by the instrumented LLM.
#[derive(Debug, Clone)]
pub struct LlmCallRecord {
    /// Monotonic timestamp when the request was sent.
    pub request_sent: Instant,
    /// Monotonic timestamp when the last part of the response was received.
    pub response_complete: Instant,
    /// Time spent waiting for the provider: for the response to start and for each streamed
    /// chunk. The time the caller takes between two chunks is not included.
    pub round_trip: Duration,
    /// Model name used for the call.
    pub model: String,
    /// Prompt token count (if reported by provider).
    pub prompt_tokens: Option<u64>,
    /// Completion token count (if reported by provider).
    pub completion_tokens: Option<u64>,
}

/// Configuration forced on all LLM calls for deterministic output.
///
/// Ensures reproducible benchmarking by overriding sampling parameters
/// on every request sent through the [`InstrumentedLlm`] wrapper.
#[derive(Debug, Clone)]
pub struct DeterministicConfig {
    /// Sampling temperature (0.0 = fully deterministic).
    pub temperature: f32,
    /// Nucleus sampling threshold.
    pub top_p: f32,
    /// Random seed for reproducible generation.
    pub seed: Option<i64>,
}

impl Default for DeterministicConfig {
    fn default() -> Self {
        Self { temperature: 0.0, top_p: 1.0, seed: Some(42) }
    }
}

/// A call's record, which its response stream keeps updating as chunks arrive.
type SharedRecord = Arc<std::sync::Mutex<LlmCallRecord>>;

/// An LLM wrapper that captures per-call timing metrics.
///
/// Wraps any [`Llm`] implementation, forwarding calls while recording
/// precise timestamps for framework overhead calculation. Forces
/// deterministic configuration on every request to ensure reproducible
/// benchmark results, except for the sampling parameters the model's capability row
/// refuses or ignores ([`with_provider`](Self::with_provider)).
pub struct InstrumentedLlm {
    inner: Arc<dyn Llm>,
    records: Arc<Mutex<Vec<SharedRecord>>>,
    deterministic_config: DeterministicConfig,
    provider: Option<String>,
}

impl InstrumentedLlm {
    /// Creates a new `InstrumentedLlm` wrapping the given LLM with default
    /// deterministic config (temperature=0.0, top_p=1.0, seed=42).
    pub fn new(inner: Arc<dyn Llm>) -> Self {
        Self {
            inner,
            records: Arc::new(Mutex::new(Vec::new())),
            deterministic_config: DeterministicConfig::default(),
            provider: None,
        }
    }

    /// Names the provider of the wrapped model, so its capability row
    /// ([`adk_model::catalog::capabilities`]) decides which sampling parameters are sent.
    ///
    /// `temperature` and `top_p` are left out for a model whose row lists them as refused or
    /// ignored, such as `gemini-helium`; the seed is always sent. Without a provider, or for a
    /// model without a row, both are sent.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_bench::InstrumentedLlm;
    ///
    /// let instrumented = InstrumentedLlm::new(gemini_model).with_provider("gemini");
    /// ```
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }

    /// Sets a custom deterministic configuration, consuming and returning self.
    pub fn with_config(mut self, config: DeterministicConfig) -> Self {
        self.deterministic_config = config;
        self
    }

    /// Returns all recorded call timings. A call whose stream is still being read is timed up
    /// to its latest chunk.
    pub async fn records(&self) -> Vec<LlmCallRecord> {
        let records = self.records.lock().await;
        records
            .iter()
            .map(|record| record.lock().unwrap_or_else(PoisonError::into_inner).clone())
            .collect()
    }

    /// Clears all recorded call timings.
    pub async fn reset(&self) {
        self.records.lock().await.clear();
    }
}

#[async_trait]
impl Llm for InstrumentedLlm {
    fn max_cost_micro_usd(&self, request: &LlmRequest) -> Option<u64> {
        self.inner.max_cost_micro_usd(request)
    }

    fn context_window(&self) -> Option<u64> {
        self.inner.context_window()
    }

    fn native_compaction(&self) -> Option<adk_core::NativeCompaction> {
        self.inner.native_compaction()
    }

    fn native_web_search(&self) -> Option<adk_core::NativeWebSearch> {
        self.inner.native_web_search()
    }

    fn uses_interactions_api(&self) -> bool {
        self.inner.uses_interactions_api()
    }

    async fn prewarm(&self) -> adk_core::Result<()> {
        self.inner.prewarm().await
    }

    fn data_locality(&self) -> adk_core::DataLocality {
        self.inner.data_locality()
    }

    fn data_destinations(&self) -> Vec<adk_core::DataDestination> {
        self.inner.data_destinations()
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn generate_content(
        &self,
        mut req: LlmRequest,
        stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        // Force deterministic config on the request, leaving out what the model refuses
        // or ignores: a refused parameter would fail every call of the run.
        let row =
            self.provider.as_deref().and_then(|provider| capabilities(provider, self.inner.name()));
        let sent = |parameter: RequestParameter| {
            row.is_none_or(|row| {
                !row.rejects.contains(&parameter) && !row.ignores.contains(&parameter)
            })
        };
        let config = req.config.get_or_insert_with(GenerateContentConfig::default);
        if sent(RequestParameter::Temperature) {
            config.temperature = Some(self.deterministic_config.temperature);
        }
        if sent(RequestParameter::TopP) {
            config.top_p = Some(self.deterministic_config.top_p);
        }
        if let Some(seed) = self.deterministic_config.seed {
            config.seed = Some(seed);
        }

        // Record start timestamp
        let request_sent = Instant::now();

        // Forward to inner LLM
        let result = self.inner.generate_content(req, stream).await;

        // A streaming provider returns once the response starts; the stream below adds the
        // wait for each chunk.
        let response_complete = Instant::now();
        let record = Arc::new(std::sync::Mutex::new(LlmCallRecord {
            request_sent,
            response_complete,
            round_trip: response_complete.duration_since(request_sent),
            model: self.inner.name().to_string(),
            prompt_tokens: None,
            completion_tokens: None,
        }));
        self.records.lock().await.push(record.clone());

        let timed = futures::stream::unfold((result?, record), |(mut chunks, record)| async move {
            let waiting_since = Instant::now();
            let chunk = chunks.next().await;
            let received = Instant::now();
            {
                let mut record = record.lock().unwrap_or_else(PoisonError::into_inner);
                record.response_complete = received;
                record.round_trip += received.duration_since(waiting_since);
            }
            chunk.map(|chunk| (chunk, (chunks, record)))
        });
        Ok(Box::pin(timed))
    }

    fn schema_adapter(&self) -> &dyn adk_core::schema_adapter::SchemaAdapter {
        self.inner.schema_adapter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records each request it is sent and answers with an empty stream.
    struct Recorder {
        model: &'static str,
        sent: Arc<Mutex<Vec<LlmRequest>>>,
    }

    #[async_trait]
    impl Llm for Recorder {
        fn name(&self) -> &str {
            self.model
        }

        async fn generate_content(
            &self,
            req: LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<LlmResponseStream> {
            self.sent.lock().await.push(req);
            Ok(Box::pin(futures::stream::empty()))
        }
    }

    /// The `temperature`, `top_p` and seed of the request the wrapped model receives.
    async fn sent_sampling(
        model: &'static str,
        provider: Option<&str>,
    ) -> (Option<f32>, Option<f32>, Option<i64>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let mut llm = InstrumentedLlm::new(Arc::new(Recorder { model, sent: sent.clone() }));
        if let Some(provider) = provider {
            llm = llm.with_provider(provider);
        }
        drop(llm.generate_content(LlmRequest::new(model, Vec::new()), false).await.unwrap());
        let config = sent.lock().await.remove(0).config.unwrap();
        (config.temperature, config.top_p, config.seed)
    }

    /// Returns its stream at once and takes `CHUNK_WAIT` over each of two chunks.
    struct SlowStream;

    const CHUNK_WAIT: Duration = Duration::from_millis(60);

    #[async_trait]
    impl Llm for SlowStream {
        fn name(&self) -> &str {
            "slow"
        }

        async fn generate_content(
            &self,
            _req: LlmRequest,
            _stream: bool,
        ) -> adk_core::Result<LlmResponseStream> {
            Ok(Box::pin(futures::stream::iter(0..2).then(|_| async {
                tokio::time::sleep(CHUNK_WAIT).await;
                Ok(adk_core::LlmResponse::default())
            })))
        }
    }

    #[tokio::test]
    async fn the_time_a_streamed_response_takes_to_arrive_is_model_time() {
        let llm = InstrumentedLlm::new(Arc::new(SlowStream));
        let mut chunks =
            llm.generate_content(LlmRequest::new("slow", Vec::new()), true).await.unwrap();
        let caller_work = Duration::from_millis(120);
        let started = Instant::now();
        while chunks.next().await.is_some() {
            std::thread::sleep(caller_work / 2);
        }
        let turn = started.elapsed();

        let record = llm.records().await.remove(0);
        assert!(record.round_trip >= 2 * CHUNK_WAIT, "round trip {:?}", record.round_trip);
        assert!(
            turn - record.round_trip >= caller_work,
            "the caller's own work is not model time: turn {turn:?}, {:?}",
            record.round_trip
        );
        assert!(record.response_complete.duration_since(record.request_sent) >= 2 * CHUNK_WAIT);
    }

    #[tokio::test]
    async fn the_default_gemini_model_is_sent_no_sampling_parameter() {
        // `cargo adk bench` runs `GEMINI_DEFAULT`, whose row ignores both and whose client
        // refuses a request that carries either.
        let sampling = sent_sampling(adk_model::catalog::GEMINI_DEFAULT, Some("gemini")).await;
        assert_eq!(sampling, (None, None, Some(42)));
    }

    #[tokio::test]
    async fn a_model_that_refuses_sampling_is_sent_none() {
        assert_eq!(sent_sampling("gemini-3.8-flash", Some("gemini")).await, (None, None, Some(42)));
    }

    #[tokio::test]
    async fn a_model_that_takes_sampling_is_sent_both() {
        let sampling = sent_sampling("gemini-3.5-flash-lite", Some("gemini")).await;
        assert_eq!(sampling, (Some(0.0), Some(1.0), Some(42)));
    }

    #[tokio::test]
    async fn without_a_provider_or_a_row_both_are_sent() {
        let both = (Some(0.0), Some(1.0), Some(42));
        assert_eq!(sent_sampling("gemini-helium", None).await, both);
        assert_eq!(sent_sampling("my-fine-tune", Some("openai")).await, both);
    }
}
