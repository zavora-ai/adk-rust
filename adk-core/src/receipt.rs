//! Receipts: one record of what a metered model call asked for, what it was served, what it
//! used and what it cost.
//!
//! Every call a [`ModelCallScope`](crate::ModelCallScope) meters produces one [`Receipt`]:
//!
//! | Field | Taken from |
//! |-------|------------|
//! | `requested_model` | `LlmRequest::model`, or the model's name when the request names none |
//! | `served_model` | the provider's echo ([`ProviderEcho::model`]), otherwise `LlmResponse::model` |
//! | `tier_served` | the provider's echo ([`ProviderEcho::service_tier`]); never the tier requested |
//! | `provider` | `LlmResponse::provider` |
//! | `usage` | the provider's echo ([`ProviderEcho::usage`]), otherwise [`ModalityUsage::from`] the response's `UsageMetadata` |
//! | `cost_micro_usd` | `UsageMetadata::cost`, in micro-USD; `None` when the response reports none |
//! | `request_id` | the provider's echo ([`ProviderEcho::request_id`]) |
//! | `cache_diagnostics` | the provider's echo ([`ProviderEcho::cache_diagnostics`]), when the request asked for them ([`CachePolicy::diagnostics`](crate::CachePolicy::diagnostics)) and the provider reported them |
//! | `input_digest` | [`Receipt::digest_request`], computed before the request is sent when the scope has a [`ReceiptSink`] or a [`DecisionTurn`](crate::DecisionTurn) reads the receipt; empty otherwise |
//! | `acting_agent` | the agent the call was made for ([`ModelCallScope::for_run`](crate::ModelCallScope::for_run)) |
//!
//! The scope builds the receipt from the call's last response that reports each value, then
//!
//! - attaches it to the turn-complete response at `provider_metadata["adk"]["receipt"]`
//!   ([`Receipt::attach`]), so it travels in the run's event stream, and
//! - stores it in every [`ReceiptSink`] of the scope: those of the run's
//!   [`InvocationHooks::receipt_sink`](crate::InvocationHooks::receipt_sink), installed with
//!   [`RunConfig::add_receipt_sink`](crate::RunConfig::add_receipt_sink) or
//!   `Runner::builder().receipt_sink(..)`, and any added with
//!   [`ModelCallScope::with_receipt_sink`](crate::ModelCallScope::with_receipt_sink).
//!
//! A response the provider billed and the client rejected, such as one that ends in an
//! unfinished tool call, reports its usage on the error
//! ([`AdkError::usage_metadata`](crate::AdkError::usage_metadata)) and its provider in
//! `ErrorDetails::provider`; the scope takes them from there and stores the receipt before the
//! caller sees the error.
//!
//! A call billed in units ([`ModelCallScope::meter`](crate::ModelCallScope::meter)) stores the
//! receipt its client attached to the [`MeteredUsage`](crate::MeteredUsage), or one the scope
//! builds from the call, in the same sinks.
//!
//! # Input digest
//!
//! An input digest identifies what a call was asked: receipts carry it, and a
//! [`TurnJournal`](crate::TurnJournal) keeps it to recognise a turn's input after a restart.
//! It reads the whole request, so a scope with only a budget or a spend ledger computes none.
//!
//! A digest is [`Receipt::DIGEST_PREFIX`] (`v1:sha256:`) and 64 lowercase hex digits. `v1` names
//! the format below, which does not change: another format takes another prefix, so digests of
//! both can be stored side by side and never compare equal by accident.
//!
//! The hash is SHA-256 over lines of canonical JSON in UTF-8, each ended by one `\n`:
//!
//! 1. The head: `config` when the request has one, `model`, and `tools` when it declares any —
//!    an array of `{"declaration":…,"name":…}` in declaration order.
//! 2. One line per content, in order: `{"parts":[…],"role":…}`.
//! 3. `{"previousResponseId":…}`, only when the request has one.
//!
//! | Element | Canonical form |
//! |---------|----------------|
//! | Object | Members sorted by key in code point order, no whitespace |
//! | Field of a request, config, content or part | Its serialized name; left out while unset — `None`, an empty `stop_sequences`, `extensions`, `inline_data` or `file_data`, or `null` in an optional JSON field |
//! | Inline bytes (`data` of inline data and of a blob resource) | The string `sha256:<hex>` of the bytes |
//! | String | `"` and `\` escaped with `\`; U+0008, U+0009, U+000A, U+000C and U+000D as `\b`, `\t`, `\n`, `\f`, `\r`; other characters below U+0020 as `\u00xx` in lowercase hex; everything else as it is |
//! | Number with an integral value from -2^63 to 2^64 - 1 | The integer in decimal: `1`, `1.0` and `1e0` are one number |
//! | Any other number | `0x` and the 16 lowercase hex digits of its IEEE 754 double; a number that is not finite is `null` |
//!
//! [`Receipt::digest_json`] hashes one such line. The digest of the two lines
//!
//! ```text
//! {"model":"gemini-4-hydrogen"}
//! {"parts":[{"text":"hello"}],"role":"user"}
//! ```
//!
//! is the one below, and `shasum -a 256` of a file holding them gives the same hex:
//!
//! ```
//! use adk_core::{Content, LlmRequest, Receipt};
//!
//! let request = LlmRequest::new("gemini-4-hydrogen", vec![Content::new("user").with_text("hello")]);
//! assert_eq!(
//!     Receipt::digest_request(&request),
//!     "v1:sha256:7c6c1d6b59e56c63e7a40b0a7ca3ac1b868b8fa75e088cff98d1f2d6e806f86e",
//! );
//! ```
//!
//! # Example
//!
//! ```
//! use std::sync::Arc;
//!
//! use adk_core::{
//!     Content, InMemoryReceiptSink, Llm, LlmRequest, LlmResponse, LlmResponseStream,
//!     ModelCallScope, Receipt, Result, UsageMetadata, async_trait,
//! };
//! use futures::StreamExt;
//!
//! struct Fixed;
//!
//! #[async_trait]
//! impl Llm for Fixed {
//!     fn name(&self) -> &str {
//!         "gemini-4-hydrogen"
//!     }
//!
//!     async fn generate_content(&self, _req: LlmRequest, _stream: bool) -> Result<LlmResponseStream> {
//!         let response = LlmResponse {
//!             content: Some(Content::new("model").with_text("hi")),
//!             usage_metadata: Some(UsageMetadata {
//!                 prompt_token_count: 120,
//!                 candidates_token_count: 8,
//!                 total_token_count: 128,
//!                 cost: Some(0.000_24),
//!                 ..Default::default()
//!             }),
//!             model: Some("gemini-4-hydrogen-001".to_string()),
//!             turn_complete: true,
//!             ..Default::default()
//!         };
//!         Ok(Box::pin(futures::stream::iter(vec![Ok(response)])))
//!     }
//! }
//!
//! # async fn demo() -> Result<()> {
//! let sink = Arc::new(InMemoryReceiptSink::new());
//! let scope = ModelCallScope::new().with_receipt_sink(sink.clone());
//! let request = LlmRequest::new("gemini-4-hydrogen", vec![Content::new("user").with_text("hello")]);
//! let digest = Receipt::digest_request(&request);
//!
//! let mut responses = scope.generate(&Fixed, request, false).await?;
//! let response = responses.next().await.unwrap()?;
//!
//! let receipt = Receipt::of_response(response.provider_metadata.as_ref()).unwrap();
//! assert_eq!(receipt.requested_model, "gemini-4-hydrogen");
//! assert_eq!(receipt.served_model.as_deref(), Some("gemini-4-hydrogen-001"));
//! assert_eq!(receipt.usage.input_text, 120);
//! assert_eq!(receipt.cost_micro_usd, Some(240));
//! assert_eq!(receipt.input_digest, digest);
//! assert_eq!(sink.receipts().await, vec![receipt]);
//! # Ok(())
//! # }
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(demo()).unwrap();
//! ```

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::{
    AdkError, AgentId, EmbeddedResource, InvocationHooks, LlmRequest, LlmResponse, Part, Result,
    UsageMetadata, input_digest::sha256_digest, usd_to_micro_usd,
};

/// One metered model call: the model asked for and the one served, the tier served, usage by
/// modality, cost, the provider's request id, a digest of the input and the agent it was made
/// for.
///
/// Ordinary model calls, decision-model calls and typed decision turns all record this type.
/// The [module documentation](self) lists where each field comes from.
///
/// # Example
///
/// ```
/// use adk_core::{AgentId, ModalityUsage, Receipt};
///
/// let mut usage = ModalityUsage::default();
/// usage.input_text = 1_200;
/// usage.output_text = 300;
///
/// let receipt = Receipt::new("gpt-6.3-astra", "sha256:00ff")
///     .with_served_model("gpt-6.3-astra-2026-12-11")
///     .with_tier_served("priority")
///     .with_usage(usage)
///     .with_cost_micro_usd(4_100)
///     .with_request_id("req_123")
///     .with_acting_agent(AgentId::new("urn:adk:agent:studio/painter")?);
/// assert!(receipt.id.starts_with("rcpt-"));
///
/// let json = serde_json::to_value(&receipt)?;
/// assert_eq!(json["servedModel"], "gpt-6.3-astra-2026-12-11");
/// assert_eq!(json["usage"]["inputText"], 1_200);
/// assert_eq!(serde_json::from_value::<Receipt>(json)?, receipt);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Receipt {
    /// Unique identifier of this receipt, `rcpt-` followed by a UUID. A sink that stores one
    /// receipt twice keeps it once by this id.
    pub id: String,
    /// The model identifier the call asked for.
    pub requested_model: String,
    /// The model the provider reports serving, such as a dated snapshot. `None` when nothing
    /// reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_model: Option<String>,
    /// The processing tier the provider reports serving, such as `priority` or `flex`. `None`
    /// when the provider reported none; never the tier the request asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_served: Option<String>,
    /// The provider that served the call, such as `openai` or `bedrock`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// What the call used, by modality, with cache reads and writes.
    #[serde(default)]
    pub usage: ModalityUsage,
    /// What the call cost in micro-USD, as its response reported it. `None` means the cost is
    /// unknown, never that the call was free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micro_usd: Option<u64>,
    /// The provider's identifier of the request: a request-id header or a response id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The provider's prompt-cache diagnostics, as it reported them, such as OpenAI's
    /// `prompt_cache_diagnostics` (`cache_hit`, or `cache_miss` with its reason). `None` when
    /// the request asked for none or the provider reported none; a receipt stored without the
    /// field loads with `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_diagnostics: Option<Value>,
    /// The digest of the call's input, media included ([`Receipt::digest_request`]). Empty, and
    /// absent from the serialized receipt, when nothing asked for it: on a call metered for a
    /// budget or spend ledger alone, and on a receipt the scope built for a call billed in
    /// units whose client attached none, since the scope never sees that call's input.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub input_digest: String,
    /// The agent the call was made for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acting_agent: Option<AgentId>,
    /// When the call completed and the receipt was made.
    pub at: DateTime<Utc>,
}

impl Receipt {
    /// Key of the namespace in `LlmResponse::provider_metadata` that holds a receipt and a
    /// provider's echo.
    pub const METADATA_NAMESPACE: &'static str = "adk";

    /// Key of the receipt inside [`METADATA_NAMESPACE`](Self::METADATA_NAMESPACE).
    pub const METADATA_KEY: &'static str = "receipt";

    /// What every input digest starts with: the version of its format, then the hash.
    pub const DIGEST_PREFIX: &'static str = "v1:sha256:";

    /// A receipt for a call to `requested_model` whose input digests to `input_digest`, made
    /// now, with nothing served, used or charged yet.
    pub fn new(requested_model: impl Into<String>, input_digest: impl Into<String>) -> Self {
        Self {
            id: format!("rcpt-{}", uuid::Uuid::new_v4()),
            requested_model: requested_model.into(),
            served_model: None,
            tier_served: None,
            provider: None,
            usage: ModalityUsage::default(),
            cost_micro_usd: None,
            request_id: None,
            cache_diagnostics: None,
            input_digest: input_digest.into(),
            acting_agent: None,
            at: Utc::now(),
        }
    }

    /// Sets the model the provider reports serving.
    pub fn with_served_model(mut self, model: impl Into<String>) -> Self {
        self.served_model = Some(model.into());
        self
    }

    /// Sets the processing tier the provider reports serving.
    pub fn with_tier_served(mut self, tier: impl Into<String>) -> Self {
        self.tier_served = Some(tier.into());
        self
    }

    /// Sets the provider that served the call.
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }

    /// Sets what the call used.
    pub fn with_usage(mut self, usage: ModalityUsage) -> Self {
        self.usage = usage;
        self
    }

    /// Sets what the call cost, in micro-USD.
    pub fn with_cost_micro_usd(mut self, cost_micro_usd: u64) -> Self {
        self.cost_micro_usd = Some(cost_micro_usd);
        self
    }

    /// Sets the provider's identifier of the request.
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    /// Sets the provider's prompt-cache diagnostics.
    pub fn with_cache_diagnostics(mut self, diagnostics: Value) -> Self {
        self.cache_diagnostics = Some(diagnostics);
        self
    }

    /// Sets the agent the call was made for.
    pub fn with_acting_agent(mut self, agent: AgentId) -> Self {
        self.acting_agent = Some(agent);
        self
    }

    /// Sets when the call completed.
    pub fn with_at(mut self, at: DateTime<Utc>) -> Self {
        self.at = at;
        self
    }

    /// Folds in the receipt of one more call made for the same request, such as each question
    /// a prompted decision model asks: usage and cost add up, and what the later call reports
    /// replaces what an earlier one reported.
    pub(crate) fn absorb(&mut self, call: Receipt) {
        self.served_model = call.served_model.or(self.served_model.take());
        self.tier_served = call.tier_served.or(self.tier_served.take());
        self.provider = call.provider.or(self.provider.take());
        self.request_id = call.request_id.or(self.request_id.take());
        self.cache_diagnostics = call.cache_diagnostics.or(self.cache_diagnostics.take());
        self.cost_micro_usd = match (self.cost_micro_usd, call.cost_micro_usd) {
            (None, None) => None,
            (total, cost) => Some(total.unwrap_or(0).saturating_add(cost.unwrap_or(0))),
        };
        // Destructured in full so a modality added later cannot be left out of the sum.
        let ModalityUsage {
            input_text,
            input_image,
            input_audio,
            input_video,
            output_text,
            output_audio,
            reasoning,
            cache_read,
            cache_write_short,
            cache_write_long,
            duration_active_ms,
            duration_standby_ms,
            duration_video_ms,
        } = call.usage;
        let usage = &mut self.usage;
        usage.input_text += input_text;
        usage.input_image += input_image;
        usage.input_audio += input_audio;
        usage.input_video += input_video;
        usage.output_text += output_text;
        usage.output_audio += output_audio;
        usage.reasoning += reasoning;
        usage.cache_read += cache_read;
        usage.cache_write_short += cache_write_short;
        usage.cache_write_long += cache_write_long;
        usage.duration_active_ms += duration_active_ms;
        usage.duration_standby_ms += duration_standby_ms;
        usage.duration_video_ms += duration_video_ms;
    }

    /// The receipt attached to a response's `provider_metadata`, if any.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::Receipt;
    ///
    /// let receipt = Receipt::new("claude-sonnet-5-5", "sha256:ab");
    /// let mut metadata = Some(serde_json::json!({ "response_id": "msg_1" }));
    /// receipt.attach(&mut metadata);
    /// assert_eq!(Receipt::of_response(metadata.as_ref()), Some(receipt));
    /// assert_eq!(Receipt::of_response(None), None);
    /// ```
    pub fn of_response(provider_metadata: Option<&Value>) -> Option<Self> {
        let value =
            provider_metadata?.get(Self::METADATA_NAMESPACE)?.get(Self::METADATA_KEY)?.clone();
        serde_json::from_value(value).ok()
    }

    /// Attaches this receipt to a response's `provider_metadata` at
    /// `["adk"]["receipt"]`, creating the objects when absent and keeping every other key.
    ///
    /// Metadata that is not a JSON object, or whose `adk` entry is not one, is left unchanged.
    pub fn attach(&self, provider_metadata: &mut Option<Value>) {
        if let Ok(value) = serde_json::to_value(self) {
            insert_adk_metadata(provider_metadata, Self::METADATA_KEY, value);
        }
    }

    /// The input digest of `request`, in the [format](crate::receipt#input-digest) the module describes.
    ///
    /// Two requests digest alike exactly when they ask the same model the same thing with the
    /// same media, in every process and on every platform, whatever order their JSON objects
    /// hold their keys in. The request is hashed as it is read; no copy of it is built.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{Content, LlmRequest, Receipt};
    ///
    /// let picture = |bytes: Vec<u8>| {
    ///     LlmRequest::new(
    ///         "gpt-6.3-astra",
    ///         vec![Content::new("user").with_text("paint this").with_inline_data("image/png", bytes)],
    ///     )
    /// };
    /// let digest = Receipt::digest_request(&picture(vec![1, 2, 3]));
    /// assert!(digest.starts_with(Receipt::DIGEST_PREFIX));
    /// assert_eq!(digest, Receipt::digest_request(&picture(vec![1, 2, 3])));
    /// assert_ne!(digest, Receipt::digest_request(&picture(vec![1, 2, 4])));
    /// ```
    pub fn digest_request(request: &LlmRequest) -> String {
        crate::input_digest::digest_request(request)
    }

    /// The input digest of `body`: one line of canonical JSON in the
    /// [format](crate::receipt#input-digest) the module describes.
    ///
    /// Use it, with [`canonical_part`](Self::canonical_part) for any parts, to digest the input
    /// of a call that is not an [`LlmRequest`].
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::Receipt;
    /// use serde_json::json;
    ///
    /// assert_eq!(
    ///     Receipt::digest_json(&json!({ "a": 1, "b": [true, null] })),
    ///     Receipt::digest_json(&json!({ "b": [true, null], "a": 1.0 })),
    /// );
    /// ```
    pub fn digest_json(body: &Value) -> String {
        crate::input_digest::digest_json(body)
    }

    /// The JSON `part` contributes to an input digest: its serialized form without unset
    /// fields, with each inline byte payload — `InlineData`, a function response's inline data,
    /// a blob resource — replaced by `sha256:<hex>` of the bytes.
    ///
    /// The media counts in full while the body stays small.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{Part, Receipt};
    ///
    /// let image = Part::InlineData {
    ///     mime_type: "image/png".to_string(),
    ///     data: vec![0x89, 0x50],
    ///     uri: None,
    ///     annotations: None,
    /// };
    /// let body = Receipt::canonical_part(&image);
    /// assert_eq!(body["mime_type"], "image/png");
    /// assert!(body["data"].as_str().unwrap().starts_with("sha256:"));
    /// ```
    pub fn canonical_part(part: &Part) -> Value {
        match part {
            Part::InlineData { mime_type, data, uri, annotations } => {
                let mut body = to_json(&Part::InlineData {
                    mime_type: mime_type.clone(),
                    data: Vec::new(),
                    uri: uri.clone(),
                    annotations: set(annotations),
                });
                replace_bytes(&mut body, data);
                body
            }
            Part::FunctionResponse { function_response, id, annotations } => {
                let mut body = to_json(&Part::FunctionResponse {
                    function_response: crate::FunctionResponseData {
                        name: function_response.name.clone(),
                        response: function_response.response.clone(),
                        inline_data: Vec::new(),
                        file_data: function_response
                            .file_data
                            .iter()
                            .map(|file| crate::FileDataPart {
                                annotations: set(&file.annotations),
                                ..file.clone()
                            })
                            .collect(),
                    },
                    id: id.clone(),
                    annotations: set(annotations),
                });
                if !function_response.inline_data.is_empty()
                    && let Some(response) =
                        body.get_mut("functionResponse").and_then(Value::as_object_mut)
                {
                    let inline: Vec<Value> = function_response
                        .inline_data
                        .iter()
                        .map(|inline| {
                            let mut item = to_json(&crate::InlineDataPart {
                                mime_type: inline.mime_type.clone(),
                                data: Vec::new(),
                                uri: inline.uri.clone(),
                                annotations: set(&inline.annotations),
                            });
                            replace_bytes(&mut item, &inline.data);
                            item
                        })
                        .collect();
                    response.insert("inline_data".to_string(), Value::Array(inline));
                }
                body
            }
            Part::FileData { mime_type, file_uri, annotations } => to_json(&Part::FileData {
                mime_type: mime_type.clone(),
                file_uri: file_uri.clone(),
                annotations: set(annotations),
            }),
            Part::EmbeddedResource { resource: EmbeddedResource::Blob(blob) } => {
                let mut body = to_json(&Part::EmbeddedResource {
                    resource: EmbeddedResource::Blob(crate::BlobResourceContents {
                        uri: blob.uri.clone(),
                        mime_type: blob.mime_type.clone(),
                        data: Vec::new(),
                    }),
                });
                if let Some(resource) = body.get_mut("resource") {
                    replace_bytes(resource, &blob.data);
                }
                body
            }
            Part::Thinking { .. }
            | Part::Text { .. }
            | Part::FunctionCall { .. }
            | Part::ServerToolCall { .. }
            | Part::ServerToolResponse { .. }
            | Part::EmbeddedResource { resource: EmbeddedResource::Text(_) } => to_json(part),
        }
    }
}

/// An optional JSON field, with `null` read as unset.
fn set(value: &Option<Value>) -> Option<Value> {
    value.clone().filter(|value| !value.is_null())
}

/// Serializes `value`, or `null` with a warning when it does not serialize.
fn to_json<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or_else(|error| {
        tracing::warn!(error = %error, "input digest: a request element did not serialize");
        Value::Null
    })
}

/// Replaces the `data` entry of a serialized media object with the digest of `bytes`.
fn replace_bytes(body: &mut Value, bytes: &[u8]) {
    if let Some(object) = body.as_object_mut() {
        object.insert("data".to_string(), Value::String(sha256_digest(bytes)));
    }
}

/// Inserts `value` at `provider_metadata["adk"][key]`, creating the objects when absent.
fn insert_adk_metadata(provider_metadata: &mut Option<Value>, key: &str, value: Value) {
    let metadata = provider_metadata.get_or_insert_with(|| Value::Object(serde_json::Map::new()));
    let Some(object) = metadata.as_object_mut() else {
        return;
    };
    let namespace = object
        .entry(Receipt::METADATA_NAMESPACE)
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if let Some(namespace) = namespace.as_object_mut() {
        namespace.insert(key.to_string(), value);
    }
}

/// What a model call used, by modality, with its cache reads and writes and its billed
/// session time.
///
/// | Field | Counts |
/// |-------|--------|
/// | `input_text`, `input_image`, `input_audio`, `input_video` | prompt tokens of each modality, cache reads and writes included |
/// | `output_text`, `output_audio` | generated tokens of each modality, reasoning excluded |
/// | `reasoning` | thinking tokens |
/// | `cache_read` | prompt tokens read from a cache, a share of the input counts |
/// | `cache_write_short`, `cache_write_long` | prompt tokens written to a cache with the short TTL (Anthropic 5 minutes, OpenAI 30 minutes) or the long one (Anthropic 1 hour, OpenAI 12 hours), a share of the input counts |
/// | `duration_active_ms`, `duration_standby_ms` | billed session time of a live session, active and on standby |
/// | `duration_video_ms` | time video was shared into a live session, billed on top of its session time |
///
/// # Example
///
/// ```
/// use adk_core::{ModalityUsage, UsageMetadata};
///
/// let usage = ModalityUsage::from(&UsageMetadata {
///     prompt_token_count: 1_000,
///     candidates_token_count: 300,
///     total_token_count: 1_300,
///     thinking_token_count: Some(100),
///     audio_input_token_count: Some(200),
///     cache_read_input_token_count: Some(600),
///     ..Default::default()
/// });
/// assert_eq!((usage.input_text, usage.input_audio), (800, 200));
/// assert_eq!((usage.output_text, usage.reasoning), (200, 100));
/// assert_eq!(usage.cache_read, 600);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct ModalityUsage {
    /// Prompt text tokens, and prompt tokens of a modality the provider does not report apart.
    pub input_text: u64,
    /// Prompt image tokens.
    pub input_image: u64,
    /// Prompt audio tokens.
    pub input_audio: u64,
    /// Prompt video tokens.
    pub input_video: u64,
    /// Generated text tokens, reasoning excluded.
    pub output_text: u64,
    /// Generated audio tokens.
    pub output_audio: u64,
    /// Thinking tokens.
    pub reasoning: u64,
    /// Prompt tokens read from a cache.
    pub cache_read: u64,
    /// Prompt tokens written to a cache with the short TTL.
    pub cache_write_short: u64,
    /// Prompt tokens written to a cache with the long TTL.
    pub cache_write_long: u64,
    /// Billed milliseconds of a live session while active.
    pub duration_active_ms: u64,
    /// Billed milliseconds of a live session on standby.
    pub duration_standby_ms: u64,
    /// Milliseconds video was shared into a live session, measured by the client when the
    /// provider reports none.
    pub duration_video_ms: u64,
}

impl From<&UsageMetadata> for ModalityUsage {
    /// Splits normalized usage by modality.
    ///
    /// `adk-model` clients count cache reads and writes in `prompt_token_count` and thinking in
    /// `candidates_token_count`. Prompt tokens other than audio count as text, since
    /// `UsageMetadata` does not report images and video apart; a client that knows the split
    /// reports it with [`ProviderEcho::usage`]. Cache writes are short unless the provider
    /// reports the long-TTL share in `provider_usage`: `cache_creation_input_tokens_1h`,
    /// Anthropic's `cache_creation.ephemeral_1h_input_tokens`, or OpenAI Responses'
    /// `input_tokens_details.cache_write_tokens_details.ttl_12h_tokens`.
    fn from(usage: &UsageMetadata) -> Self {
        let count = |tokens: i32| u64::try_from(tokens).unwrap_or(0);
        let prompt = count(usage.prompt_token_count);
        let input_audio = usage.audio_input_token_count.map_or(0, count).min(prompt);
        let generated = count(usage.candidates_token_count);
        let reasoning = usage.thinking_token_count.map_or(0, count).min(generated);
        let output_audio =
            usage.audio_output_token_count.map_or(0, count).min(generated - reasoning);
        let cache_write = usage.cache_creation_input_token_count.map_or(0, count);
        let cache_write_long = usage
            .provider_usage
            .as_ref()
            .and_then(|provider| {
                provider
                    .get("cache_creation_input_tokens_1h")
                    .or_else(|| provider.pointer("/cache_creation/ephemeral_1h_input_tokens"))
                    .or_else(|| {
                        provider.pointer(
                            "/input_tokens_details/cache_write_tokens_details/ttl_12h_tokens",
                        )
                    })
            })
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(cache_write);
        Self {
            input_text: prompt - input_audio,
            input_audio,
            output_text: generated - reasoning - output_audio,
            output_audio,
            reasoning,
            cache_read: usage.cache_read_input_token_count.map_or(0, count),
            cache_write_short: cache_write - cache_write_long,
            cache_write_long,
            ..Self::default()
        }
    }
}

/// What a provider reported about a call that [`LlmResponse`] has no field for: the model and
/// tier it served, its request id, usage by modality, and prompt-cache diagnostics.
///
/// A model client records it on a response with [`attach`](Self::attach), at
/// `provider_metadata["adk"]["echo"]`; the metering scope reads it into the call's
/// [`Receipt`]. A field left `None` falls back as the [module documentation](self) describes,
/// and a later response's value replaces an earlier one's.
///
/// # Example
///
/// ```
/// use adk_core::{LlmResponse, ProviderEcho};
///
/// let mut response = LlmResponse::default();
/// ProviderEcho::new()
///     .with_model("gpt-6.3-astra-2026-12-11")
///     .with_service_tier("flex")
///     .with_request_id("req_7f")
///     .attach(&mut response.provider_metadata);
///
/// let echo = ProviderEcho::of_response(response.provider_metadata.as_ref()).unwrap();
/// assert_eq!(echo.service_tier.as_deref(), Some("flex"));
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ProviderEcho {
    /// The model the provider reports serving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The processing tier the provider reports serving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// The provider's identifier of the request: a request-id header or a response id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Usage by modality, when the provider reports it in more detail than `UsageMetadata`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ModalityUsage>,
    /// The provider's prompt-cache diagnostics, as it reported them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_diagnostics: Option<Value>,
}

impl ProviderEcho {
    /// Key of the echo inside the `adk` namespace of `provider_metadata`.
    pub const METADATA_KEY: &'static str = "echo";

    /// An echo that reports nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the model the provider reports serving.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Sets the processing tier the provider reports serving.
    pub fn with_service_tier(mut self, tier: impl Into<String>) -> Self {
        self.service_tier = Some(tier.into());
        self
    }

    /// Sets the provider's identifier of the request.
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    /// Sets usage by modality.
    pub fn with_usage(mut self, usage: ModalityUsage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Sets the provider's prompt-cache diagnostics.
    pub fn with_cache_diagnostics(mut self, diagnostics: Value) -> Self {
        self.cache_diagnostics = Some(diagnostics);
        self
    }

    /// The echo recorded in a response's `provider_metadata`, if any.
    pub fn of_response(provider_metadata: Option<&Value>) -> Option<Self> {
        let value =
            provider_metadata?.get(Receipt::METADATA_NAMESPACE)?.get(Self::METADATA_KEY)?.clone();
        serde_json::from_value(value).ok()
    }

    /// Records this echo in a response's `provider_metadata` at `["adk"]["echo"]`, creating
    /// the objects when absent and keeping every other key.
    ///
    /// Metadata that is not a JSON object, or whose `adk` entry is not one, is left unchanged.
    pub fn attach(&self, provider_metadata: &mut Option<Value>) {
        if let Ok(value) = serde_json::to_value(self) {
            insert_adk_metadata(provider_metadata, Self::METADATA_KEY, value);
        }
    }
}

/// Where receipts are stored.
///
/// A [`ModelCallScope`](crate::ModelCallScope) calls [`record`](Self::record) once for every
/// call it meters, after the call completes. Install one for every run of a runner with
/// `Runner::builder().receipt_sink(..)`, for one run with
/// [`RunConfigBuilder::receipt_sink`](crate::RunConfigBuilder::receipt_sink), or on a scope
/// with [`ModelCallScope::with_receipt_sink`](crate::ModelCallScope::with_receipt_sink).
///
/// # Example
///
/// ```
/// use adk_core::{Receipt, ReceiptSink, Result, async_trait};
///
/// /// Logs every receipt's cost.
/// #[derive(Debug)]
/// struct CostLog;
///
/// #[async_trait]
/// impl ReceiptSink for CostLog {
///     async fn record(&self, receipt: &Receipt) -> Result<()> {
///         tracing::info!(
///             receipt.id = %receipt.id,
///             receipt.cost_micro_usd = ?receipt.cost_micro_usd,
///             "model call receipt"
///         );
///         Ok(())
///     }
/// }
/// ```
#[async_trait]
pub trait ReceiptSink: fmt::Debug + Send + Sync {
    /// Stores `receipt`.
    ///
    /// # Errors
    ///
    /// Returns the store's error. The metering scope logs it at `warn`; the call it describes
    /// has already completed, and its response is delivered unchanged.
    async fn record(&self, receipt: &Receipt) -> Result<()>;
}

/// A [`ReceiptSink`] that keeps every receipt in memory, for tests and short-lived processes.
///
/// # Example
///
/// ```
/// use adk_core::{InMemoryReceiptSink, Receipt, ReceiptSink};
///
/// # async fn demo() -> adk_core::Result<()> {
/// let sink = InMemoryReceiptSink::new();
/// let receipt = Receipt::new("deepseek-flash", "sha256:01");
/// sink.record(&receipt).await?;
/// assert_eq!(sink.receipts().await, vec![receipt]);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Default)]
pub struct InMemoryReceiptSink {
    receipts: RwLock<Vec<Receipt>>,
}

impl InMemoryReceiptSink {
    /// An empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Every receipt recorded so far, in the order they were recorded.
    pub async fn receipts(&self) -> Vec<Receipt> {
        self.receipts.read().await.clone()
    }
}

#[async_trait]
impl ReceiptSink for InMemoryReceiptSink {
    async fn record(&self, receipt: &Receipt) -> Result<()> {
        self.receipts.write().await.push(receipt.clone());
        Ok(())
    }
}

/// The invocation hook [`RunConfig::add_receipt_sink`](crate::RunConfig::add_receipt_sink)
/// installs: it only names its sink.
#[derive(Debug)]
pub(crate) struct ReceiptSinkHook(pub(crate) Arc<dyn ReceiptSink>);

#[async_trait]
impl InvocationHooks for ReceiptSinkHook {
    fn handles_model_errors(&self) -> bool {
        false
    }

    fn receipt_sink(&self) -> Option<Arc<dyn ReceiptSink>> {
        Some(Arc::clone(&self.0))
    }
}

/// Stores `receipt` in every sink, logging a sink's failure.
pub(crate) async fn record_receipt(sinks: &[Arc<dyn ReceiptSink>], receipt: &Receipt) {
    for sink in sinks {
        if let Err(error) = sink.record(receipt).await {
            tracing::warn!(
                error = %error,
                receipt.id = %receipt.id,
                receipt.requested_model = %receipt.requested_model,
                "receipt sink failed to record a model call receipt"
            );
        }
    }
}

/// What a metered model call has reported so far.
#[derive(Default)]
struct Observed {
    usage: Option<UsageMetadata>,
    model: Option<String>,
    provider: Option<String>,
    echo: ProviderEcho,
}

/// The receipt of one model call in flight: built from the responses it observes, and stored
/// when the call completes, or on the runtime when the call's stream is dropped first.
pub(crate) struct ReceiptDraft {
    requested_model: String,
    input_digest: String,
    acting_agent: Option<AgentId>,
    sinks: Vec<Arc<dyn ReceiptSink>>,
    observed: Option<Observed>,
}

impl ReceiptDraft {
    pub(crate) fn new(
        requested_model: String,
        input_digest: String,
        acting_agent: Option<AgentId>,
        sinks: Vec<Arc<dyn ReceiptSink>>,
    ) -> Self {
        Self { requested_model, input_digest, acting_agent, sinks, observed: None }
    }

    /// Records what `response` reports; a later value replaces an earlier one.
    pub(crate) fn observe(&mut self, response: &LlmResponse) {
        let observed = self.observed.get_or_insert_with(Observed::default);
        if let Some(usage) = &response.usage_metadata {
            observed.usage = Some(usage.clone());
        }
        if let Some(model) = &response.model {
            observed.model = Some(model.clone());
        }
        if let Some(provider) = &response.provider {
            observed.provider = Some(provider.clone());
        }
        if let Some(echo) = ProviderEcho::of_response(response.provider_metadata.as_ref()) {
            let current = &mut observed.echo;
            current.model = echo.model.or(current.model.take());
            current.service_tier = echo.service_tier.or(current.service_tier.take());
            current.request_id = echo.request_id.or(current.request_id.take());
            current.usage = echo.usage.or(current.usage.take());
            current.cache_diagnostics = echo.cache_diagnostics.or(current.cache_diagnostics.take());
        }
    }

    /// Records the usage and provider an error reports for a response the provider billed
    /// before the client rejected it ([`AdkError::usage_metadata`]). Returns `true` when the
    /// error reports usage; an error without usage changes nothing.
    pub(crate) fn observe_error(&mut self, error: &AdkError) -> bool {
        let Some(usage) = error.usage_metadata() else {
            return false;
        };
        let observed = self.observed.get_or_insert_with(Observed::default);
        observed.usage = Some(usage);
        if let Some(provider) = &error.details.provider {
            observed.provider = Some(provider.clone());
        }
        true
    }

    /// The call's receipt, or `None` when no response arrived. A draft finishes once.
    pub(crate) fn finish(&mut self) -> Option<Receipt> {
        let Observed { usage, model, provider, echo } = self.observed.take()?;
        let mut receipt = Receipt::new(
            std::mem::take(&mut self.requested_model),
            std::mem::take(&mut self.input_digest),
        );
        receipt.served_model = echo.model.or(model);
        receipt.tier_served = echo.service_tier;
        receipt.provider = provider;
        receipt.request_id = echo.request_id;
        receipt.cache_diagnostics = echo.cache_diagnostics;
        receipt.usage = echo
            .usage
            .unwrap_or_else(|| usage.as_ref().map(ModalityUsage::from).unwrap_or_default());
        receipt.cost_micro_usd = usage.and_then(|usage| usage.cost).and_then(usd_to_micro_usd);
        receipt.acting_agent = self.acting_agent.take();
        Some(receipt)
    }

    /// Stores `receipt` in the draft's sinks.
    pub(crate) async fn record(&self, receipt: &Receipt) {
        record_receipt(&self.sinks, receipt).await;
    }
}

impl Drop for ReceiptDraft {
    fn drop(&mut self) {
        if self.sinks.is_empty() {
            return;
        }
        let Some(receipt) = self.finish() else {
            return;
        };
        let sinks = std::mem::take(&mut self.sinks);
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move { record_receipt(&sinks, &receipt).await });
            }
            Err(_) => tracing::warn!(
                receipt.id = %receipt.id,
                receipt.requested_model = %receipt.requested_model,
                "model call stream dropped outside a tokio runtime; its receipt was not stored"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Content, FunctionResponseData, GenerateContentConfig, InlineDataPart};
    use serde_json::json;

    fn usage(prompt: i32, generated: i32) -> UsageMetadata {
        UsageMetadata {
            prompt_token_count: prompt,
            candidates_token_count: generated,
            total_token_count: prompt + generated,
            ..Default::default()
        }
    }

    #[test]
    fn receipt_serializes_in_camel_case_and_round_trips() {
        let at = DateTime::parse_from_rfc3339("2026-12-18T09:30:00Z").unwrap().with_timezone(&Utc);
        let mut receipt = Receipt::new("gpt-6.3-astra", "sha256:ab")
            .with_served_model("gpt-6.3-astra-2026-12-11")
            .with_tier_served("priority")
            .with_provider("openai")
            .with_cost_micro_usd(4_100)
            .with_request_id("req_1")
            .with_acting_agent(AgentId::new("urn:adk:agent:app/painter").unwrap())
            .with_at(at);
        receipt.id = "rcpt-1".to_string();
        receipt.usage.input_text = 10;
        receipt.usage.cache_write_long = 4;

        let value = serde_json::to_value(&receipt).unwrap();
        assert_eq!(
            value,
            json!({
                "id": "rcpt-1",
                "requestedModel": "gpt-6.3-astra",
                "servedModel": "gpt-6.3-astra-2026-12-11",
                "tierServed": "priority",
                "provider": "openai",
                "usage": {
                    "inputText": 10, "inputImage": 0, "inputAudio": 0, "inputVideo": 0,
                    "outputText": 0, "outputAudio": 0, "reasoning": 0, "cacheRead": 0,
                    "cacheWriteShort": 0, "cacheWriteLong": 4,
                    "durationActiveMs": 0, "durationStandbyMs": 0, "durationVideoMs": 0,
                },
                "costMicroUsd": 4_100,
                "requestId": "req_1",
                "inputDigest": "sha256:ab",
                "actingAgent": "urn:adk:agent:app/painter",
                "at": "2026-12-18T09:30:00Z",
            })
        );
        assert_eq!(serde_json::from_value::<Receipt>(value).unwrap(), receipt);
    }

    #[test]
    fn a_minimal_receipt_omits_unknown_values_and_parses_without_usage() {
        let mut receipt = Receipt::new("m", "sha256:00");
        receipt.id = "rcpt-2".to_string();
        let value = serde_json::to_value(&receipt).unwrap();
        let object = value.as_object().unwrap();
        for absent in [
            "servedModel",
            "tierServed",
            "provider",
            "costMicroUsd",
            "requestId",
            "cacheDiagnostics",
            "actingAgent",
        ] {
            assert!(!object.contains_key(absent), "{absent} should be omitted");
        }

        let mut sparse = value.clone();
        sparse.as_object_mut().unwrap().remove("usage");
        assert_eq!(serde_json::from_value::<Receipt>(sparse).unwrap(), receipt);
    }

    #[test]
    fn each_new_receipt_has_its_own_id() {
        assert_ne!(Receipt::new("m", "d").id, Receipt::new("m", "d").id);
    }

    #[test]
    fn attach_keeps_other_metadata_and_the_echo() {
        let receipt = Receipt::new("m", "sha256:00");
        let mut metadata =
            Some(json!({ "response_id": "r1", "adk": { "echo": { "requestId": "q" } } }));
        receipt.attach(&mut metadata);
        let metadata = metadata.unwrap();
        assert_eq!(metadata["response_id"], "r1");
        assert_eq!(metadata["adk"]["echo"]["requestId"], "q");
        assert_eq!(Receipt::of_response(Some(&metadata)), Some(receipt));
    }

    #[test]
    fn attach_leaves_metadata_that_is_not_an_object_unchanged() {
        let receipt = Receipt::new("m", "sha256:00");
        let mut not_object = Some(json!(["list"]));
        receipt.attach(&mut not_object);
        assert_eq!(not_object, Some(json!(["list"])));

        let mut adk_not_object = Some(json!({ "adk": 1 }));
        receipt.attach(&mut adk_not_object);
        assert_eq!(adk_not_object, Some(json!({ "adk": 1 })));
    }

    #[test]
    fn modality_usage_splits_normalized_usage() {
        let usage = UsageMetadata {
            thinking_token_count: Some(50),
            audio_input_token_count: Some(30),
            audio_output_token_count: Some(20),
            cache_read_input_token_count: Some(400),
            cache_creation_input_token_count: Some(100),
            provider_usage: Some(json!({ "cache_creation": { "ephemeral_1h_input_tokens": 60 } })),
            ..usage(1_000, 200)
        };
        let expected = ModalityUsage {
            input_text: 970,
            input_audio: 30,
            output_text: 130,
            output_audio: 20,
            reasoning: 50,
            cache_read: 400,
            cache_write_short: 40,
            cache_write_long: 60,
            ..ModalityUsage::default()
        };
        assert_eq!(ModalityUsage::from(&usage), expected);
    }

    #[test]
    fn modality_usage_reads_the_openai_cache_write_ttl_split() {
        // OpenAI Responses: `input_tokens` includes cache reads and writes.
        let usage = UsageMetadata {
            cache_read_input_token_count: Some(4_000),
            cache_creation_input_token_count: Some(7_000),
            provider_usage: Some(json!({
                "input_tokens": 12_000,
                "input_tokens_details": {
                    "cached_tokens": 4_000,
                    "cache_write_tokens": 7_000,
                    "cache_write_tokens_details": { "ttl_30m_tokens": 3_000, "ttl_12h_tokens": 4_000 }
                }
            })),
            ..usage(12_000, 10)
        };
        let expected = ModalityUsage {
            input_text: 12_000,
            output_text: 10,
            cache_read: 4_000,
            cache_write_short: 3_000,
            cache_write_long: 4_000,
            ..ModalityUsage::default()
        };
        assert_eq!(ModalityUsage::from(&usage), expected);
    }

    #[test]
    fn modality_usage_never_underflows_on_inconsistent_counts() {
        let usage = UsageMetadata {
            thinking_token_count: Some(500),
            audio_input_token_count: Some(900),
            audio_output_token_count: Some(9),
            cache_creation_input_token_count: Some(5),
            provider_usage: Some(json!({ "cache_creation_input_tokens_1h": 50 })),
            ..usage(-3, 100)
        };
        let expected =
            ModalityUsage { reasoning: 100, cache_write_long: 5, ..ModalityUsage::default() };
        assert_eq!(ModalityUsage::from(&usage), expected);
    }

    #[test]
    fn the_request_digest_is_stable_and_covers_every_input() {
        let base = || {
            let mut request = LlmRequest::new(
                "gemini-4-hydrogen",
                vec![
                    Content::new("user")
                        .with_text("draw")
                        .with_inline_data("image/png", vec![1, 2]),
                ],
            );
            request.config = Some(GenerateContentConfig {
                max_output_tokens: Some(256),
                extensions: serde_json::from_value(json!({ "b": 1, "a": 2 })).unwrap(),
                ..Default::default()
            });
            request.tools.insert("paint".to_string(), json!({ "description": "paints" }));
            request
        };
        let digest = Receipt::digest_request(&base());
        assert!(digest.starts_with(Receipt::DIGEST_PREFIX) && digest.len() == 10 + 64);
        assert_eq!(digest, Receipt::digest_request(&base()));

        let mut reordered = base();
        reordered.config.as_mut().unwrap().extensions =
            serde_json::from_value(json!({ "a": 2, "b": 1 })).unwrap();
        assert_eq!(Receipt::digest_request(&reordered), digest, "key order is not input");

        let mut changes: Vec<LlmRequest> = Vec::new();
        let mut model = base();
        model.model = "gemini-4-neon".to_string();
        changes.push(model);
        let mut media = base();
        media.contents[0].parts[1] = Part::InlineData {
            mime_type: "image/png".to_string(),
            data: vec![1, 3],
            uri: None,
            annotations: None,
        };
        changes.push(media);
        let mut config = base();
        config.config.as_mut().unwrap().max_output_tokens = Some(512);
        changes.push(config);
        let mut tools = base();
        tools.tools.insert("erase".to_string(), json!({}));
        changes.push(tools);
        let mut previous = base();
        previous.previous_response_id = Some("resp_1".to_string());
        changes.push(previous);
        for changed in changes {
            assert_ne!(Receipt::digest_request(&changed), digest);
        }
    }

    #[test]
    fn media_nested_in_function_responses_and_blobs_is_digested() {
        let response = |bytes: Vec<u8>| Part::FunctionResponse {
            function_response: FunctionResponseData {
                name: "screenshot".to_string(),
                response: json!({ "ok": true }),
                inline_data: vec![InlineDataPart {
                    mime_type: "image/png".to_string(),
                    data: bytes,
                    uri: None,
                    annotations: None,
                }],
                file_data: Vec::new(),
            },
            id: Some("call_1".to_string()),
            annotations: None,
        };
        let body = Receipt::canonical_part(&response(vec![9; 1024]));
        let inline = &body["functionResponse"]["inline_data"][0];
        assert_eq!(inline["mime_type"], "image/png");
        assert!(inline["data"].as_str().unwrap().starts_with("sha256:"));
        assert_eq!(body["functionResponse"]["name"], "screenshot");
        assert_ne!(body, Receipt::canonical_part(&response(vec![8; 1024])));

        let blob = |bytes: Vec<u8>| Part::EmbeddedResource {
            resource: EmbeddedResource::Blob(crate::BlobResourceContents {
                uri: "file:///logo.png".to_string(),
                mime_type: Some("image/png".to_string()),
                data: bytes,
            }),
        };
        let body = Receipt::canonical_part(&blob(vec![1]));
        assert_eq!(body["resource"]["uri"], "file:///logo.png");
        assert!(body["resource"]["data"].as_str().unwrap().starts_with("sha256:"));
        assert_ne!(body, Receipt::canonical_part(&blob(vec![2])));

        let text = Part::Text { text: "hello".to_string() };
        assert_eq!(Receipt::canonical_part(&text), serde_json::to_value(&text).unwrap());
    }

    #[test]
    fn a_draft_prefers_the_echo_and_keeps_the_latest_values() {
        let mut draft = ReceiptDraft::new(
            "gpt-6.3-astra".to_string(),
            "sha256:in".to_string(),
            Some(AgentId::new("urn:adk:agent:app/a").unwrap()),
            Vec::new(),
        );
        let mut first = LlmResponse {
            model: Some("gpt-6.3-astra".to_string()),
            provider: Some("openai".to_string()),
            partial: true,
            ..Default::default()
        };
        ProviderEcho::new().with_request_id("req_9").attach(&mut first.provider_metadata);
        draft.observe(&first);

        let mut last = LlmResponse {
            usage_metadata: Some(UsageMetadata { cost: Some(0.0125), ..usage(100, 10) }),
            model: Some("gpt-6.3-astra-2026-12-11".to_string()),
            turn_complete: true,
            ..Default::default()
        };
        ProviderEcho::new().with_service_tier("flex").attach(&mut last.provider_metadata);
        draft.observe(&last);

        let receipt = draft.finish().unwrap();
        let expected = Receipt {
            id: receipt.id.clone(),
            at: receipt.at,
            ..Receipt::new("gpt-6.3-astra", "sha256:in")
                .with_served_model("gpt-6.3-astra-2026-12-11")
                .with_tier_served("flex")
                .with_provider("openai")
                .with_request_id("req_9")
                .with_usage(ModalityUsage::from(&usage(100, 10)))
                .with_cost_micro_usd(12_500)
                .with_acting_agent(AgentId::new("urn:adk:agent:app/a").unwrap())
        };
        assert_eq!(receipt, expected);
        assert!(draft.finish().is_none(), "a draft finishes once");
    }

    #[test]
    fn a_draft_without_a_response_has_no_receipt() {
        let mut draft = ReceiptDraft::new("m".to_string(), String::new(), None, Vec::new());
        assert!(draft.finish().is_none());
    }

    #[test]
    fn an_echoed_usage_replaces_the_derived_split() {
        let split = ModalityUsage { input_text: 40, input_image: 60, ..ModalityUsage::default() };
        let mut response =
            LlmResponse { usage_metadata: Some(usage(100, 5)), ..Default::default() };
        ProviderEcho::new().with_usage(split.clone()).attach(&mut response.provider_metadata);
        let mut draft = ReceiptDraft::new("m".to_string(), String::new(), None, Vec::new());
        draft.observe(&response);
        assert_eq!(draft.finish().unwrap().usage, split);
    }

    /// Wave A review A-CORE-1: the cache diagnostics a request asked for reach its receipt,
    /// and a later response without them keeps the earlier ones.
    #[test]
    fn echoed_cache_diagnostics_reach_the_receipt() {
        let diagnostics = json!({"type": "cache_miss", "reason": "tools_changed"});
        let mut first = LlmResponse { partial: true, ..Default::default() };
        ProviderEcho::new()
            .with_cache_diagnostics(diagnostics.clone())
            .attach(&mut first.provider_metadata);
        let mut last = LlmResponse { usage_metadata: Some(usage(10, 2)), ..Default::default() };
        ProviderEcho::new().with_request_id("resp_2").attach(&mut last.provider_metadata);
        let mut draft = ReceiptDraft::new("m".to_string(), String::new(), None, Vec::new());
        draft.observe(&first);
        draft.observe(&last);
        let receipt = draft.finish().unwrap();
        assert_eq!(
            (receipt.cache_diagnostics, receipt.request_id.as_deref()),
            (Some(diagnostics), Some("resp_2"))
        );
    }

    /// A receipt stored before `cacheDiagnostics` existed still loads, and one with them
    /// round-trips.
    #[test]
    fn a_receipt_stored_without_cache_diagnostics_still_loads() {
        let stored = json!({
            "id": "rcpt-old",
            "requestedModel": "gpt-6.2-sol",
            "inputDigest": "sha256:00",
            "at": "2026-12-18T09:30:00Z",
        });
        let receipt = serde_json::from_value::<Receipt>(stored).unwrap();
        assert_eq!(receipt.cache_diagnostics, None);

        let receipt = receipt.with_cache_diagnostics(json!({"type": "cache_hit"}));
        let value = serde_json::to_value(&receipt).unwrap();
        assert_eq!(value["cacheDiagnostics"], json!({"type": "cache_hit"}));
        assert_eq!(serde_json::from_value::<Receipt>(value).unwrap(), receipt);
    }

    #[tokio::test]
    async fn a_dropped_draft_stores_its_receipt_on_the_runtime() {
        let sink = Arc::new(InMemoryReceiptSink::new());
        let mut draft = ReceiptDraft::new(
            "m".to_string(),
            "sha256:d".to_string(),
            None,
            vec![sink.clone() as Arc<dyn ReceiptSink>],
        );
        draft.observe(&LlmResponse { partial: true, ..Default::default() });
        drop(draft);
        for _ in 0..50 {
            if !sink.receipts().await.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        let receipts = sink.receipts().await;
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].input_digest, "sha256:d");
    }

    #[derive(Debug)]
    struct FailingSink;

    #[async_trait]
    impl ReceiptSink for FailingSink {
        async fn record(&self, _receipt: &Receipt) -> Result<()> {
            Err(crate::AdkError::model("store offline"))
        }
    }

    #[tokio::test]
    async fn a_failing_sink_does_not_stop_the_others() {
        let sink = Arc::new(InMemoryReceiptSink::new());
        let sinks: Vec<Arc<dyn ReceiptSink>> = vec![Arc::new(FailingSink), sink.clone()];
        let receipt = Receipt::new("m", "sha256:00");
        record_receipt(&sinks, &receipt).await;
        assert_eq!(sink.receipts().await, vec![receipt]);
    }
}
