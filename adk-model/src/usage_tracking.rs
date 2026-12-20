//! Stream wrappers that attribute, price and record token usage.
//!
//! Every provider in this crate passes its response stream through
//! [`with_priced_usage_tracking`] once in `generate_content`, so each response
//! carries [`LlmResponse::provider`] and [`LlmResponse::model`], usage carries
//! a [`UsageMetadata::cost`](adk_core::UsageMetadata::cost) whenever the model is priced, and the active
//! tracing span records standardized `gen_ai.usage.*` fields through
//! [`adk_telemetry::record_llm_usage`]. Each provider-executed built-in tool use
//! on a final response is logged at `info` with its kind and count.

use crate::pricing::{PriceContext, PricingCatalog};
use adk_core::{LlmResponse, LlmResponseStream, ProviderEcho, UsageMetadata};
use futures::StreamExt;
use std::pin::Pin;
use tracing::Span;

/// Keep one verified final response until its usage trailer or protocol end.
/// The absolute grace starts at completion, not at the last heartbeat. Active
/// generation remains governed by the transport's byte-idle timeout.
#[cfg(any(feature = "openai", feature = "deepseek", feature = "gemini"))]
pub(crate) fn with_terminal_usage(mut stream: LlmResponseStream) -> LlmResponseStream {
    Box::pin(async_stream::stream! {
        let mut final_response: Option<LlmResponse> = None;
        let mut deadline = None;
        loop {
            let next = match deadline {
                Some(deadline) => match tokio::time::timeout_at(deadline, stream.next()).await {
                    Ok(next) => next,
                    Err(_) => break,
                },
                None => stream.next().await,
            };
            match next {
                Some(Ok(response)) => {
                    if response.error_code.is_some() || response.error_message.is_some() || response.interrupted {
                        if final_response.is_some() { break; }
                        yield Ok(response);
                        return;
                    }
                    if let Some(pending) = final_response.as_mut() {
                        if response.usage_metadata.is_some() {
                            pending.usage_metadata = response.usage_metadata;
                            yield Ok(final_response.take().expect("pending final response"));
                            return;
                        }
                    } else if !response.partial && response.finish_reason.is_some() {
                        if response.usage_metadata.is_some() {
                            yield Ok(response);
                            return;
                        }
                        final_response = Some(response);
                        deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(5));
                    } else {
                        yield Ok(response);
                    }
                }
                Some(Err(error)) => {
                    // The runner already stops at a completed response. Observing an
                    // optional usage trailer must not turn that answer into a failure.
                    if final_response.is_some() { break; }
                    yield Err(error);
                    return;
                }
                None => break,
            }
        }
        if let Some(response) = final_response {
            yield Ok(response);
        }
    })
}

/// Wrap an `LlmResponseStream` so that the last `UsageMetadata` seen is recorded
/// on the provided tracing span when the stream yields it.
///
/// The span is entered briefly for each item that carries usage metadata,
/// ensuring [`adk_telemetry::record_llm_usage`] writes to the correct span
/// regardless of which span is current when the stream is polled.
///
/// For non-streaming (single-response) calls the usage is recorded immediately.
/// For streaming calls the usage typically arrives on the final chunk, so every
/// chunk with `usage_metadata` overwrites the span fields (last write wins).
///
/// This wrapper neither attributes nor prices responses; providers use
/// [`with_priced_usage_tracking`].
pub fn with_usage_tracking(stream: LlmResponseStream, span: Span) -> LlmResponseStream {
    let tracked = stream.map(move |result| {
        match &result {
            Ok(response) => record_usage_from_response(response, &span),
            Err(error) => record_error(error, &span),
        }
        result
    });
    Box::pin(tracked) as Pin<Box<_>>
}

/// Attributes, prices and records the usage of every response in `stream`.
///
/// For each response:
///
/// 1. `provider` and `model` are set when the response does not already carry
///    them, so a model version reported by the provider wins over the
///    configured identifier.
/// 2. `usage_metadata.cost` is filled from [`PricingCatalog::standard`] when
///    the provider did not report a cost. It stays `None` for unpriced models.
/// 3. The usage is recorded on `span`, as by [`with_usage_tracking`].
/// 4. `provider_metadata` records `provider` and `model` as the response's
///    [`ProviderOrigin`](adk_core::history::ProviderOrigin), the owner of its
///    native items when history is replayed.
///
/// # Example
///
/// ```
/// use adk_core::{LlmResponse, LlmResponseStream, UsageMetadata};
/// use adk_model::usage_tracking::with_priced_usage_tracking;
/// use futures::StreamExt;
///
/// # futures::executor::block_on(async {
/// let response = LlmResponse {
///     usage_metadata: Some(UsageMetadata {
///         prompt_token_count: 1_000_000,
///         total_token_count: 1_000_000,
///         ..Default::default()
///     }),
///     ..Default::default()
/// };
/// let stream: LlmResponseStream = Box::pin(futures::stream::iter(vec![Ok(response)]));
/// let mut priced =
///     with_priced_usage_tracking(stream, tracing::Span::none(), "openai", "gpt-4.1");
/// let response = priced.next().await.unwrap().unwrap();
/// assert_eq!(response.provider.as_deref(), Some("openai"));
/// assert_eq!(response.model.as_deref(), Some("gpt-4.1"));
/// assert_eq!(response.usage_metadata.unwrap().cost, Some(2.0));
/// assert_eq!(
///     adk_core::history::ProviderOrigin::of_response(response.provider_metadata.as_ref()),
///     Some(adk_core::history::ProviderOrigin::new("openai", "gpt-4.1"))
/// );
/// # });
/// ```
pub fn with_priced_usage_tracking(
    stream: LlmResponseStream,
    span: Span,
    provider: impl Into<String>,
    model: impl Into<String>,
) -> LlmResponseStream {
    let provider = provider.into();
    let model = model.into();
    let tracked = stream.map(move |result| {
        result
            .map(|mut response| {
                attribute_and_price(&mut response, &provider, &model);
                record_usage_from_response(&response, &span);
                response
            })
            .inspect_err(|error| record_error(error, &span))
    });
    Box::pin(tracked) as Pin<Box<_>>
}

/// Records what a provider reported about the call as the response's [`ProviderEcho`]: the
/// identifier of its request or response, which the receipt keeps as `request_id`, and the
/// tier it served. A value already echoed is kept when the provider reported none.
#[cfg(any(
    feature = "openai",
    feature = "gemini",
    feature = "anthropic",
    feature = "deepseek",
    feature = "groq",
    feature = "muse"
))]
pub(crate) fn record_echo(
    response: &mut LlmResponse,
    request_id: Option<&str>,
    tier: Option<&str>,
) {
    let request_id = request_id.filter(|id| !id.is_empty());
    let tier = tier.filter(|tier| !tier.is_empty());
    if request_id.is_none() && tier.is_none() {
        return;
    }
    let mut echo =
        ProviderEcho::of_response(response.provider_metadata.as_ref()).unwrap_or_default();
    if let Some(id) = request_id {
        echo = echo.with_request_id(id);
    }
    if let Some(tier) = tier {
        echo = echo.with_service_tier(tier);
    }
    echo.attach(&mut response.provider_metadata);
}

/// Sets `provider`/`model` when absent, records the replay origin, and fills a missing cost
/// from the catalog at the tier the provider reports serving: the [`ProviderEcho`]'s
/// `service_tier`, OpenAI's `service_tier`, or Anthropic's `usage.speed`. A tier the catalog
/// does not price for the model leaves the cost unset, with a warning, since the standard
/// rate would under-count a priority call.
pub(crate) fn attribute_and_price(response: &mut LlmResponse, provider: &str, model: &str) {
    // The client's own family and requested model, which its `retain_replayable` call names:
    // `response.provider` can be rewritten for billing (OpenCode) and `response.model` is the
    // version the provider reports.
    adk_core::history::ProviderOrigin::new(provider, model).record(&mut response.provider_metadata);
    if response.provider.is_none() {
        response.provider = Some(provider.to_string());
    }
    if response.model.is_none() {
        response.model = Some(model.to_string());
    }
    let Some(usage) = response.usage_metadata.as_mut() else {
        return;
    };
    if usage.cost.is_some() {
        return;
    }
    let catalog = PricingCatalog::standard();
    let provider = response.provider.as_deref();
    let metadata = response.provider_metadata.as_ref();
    let served = ProviderEcho::of_response(metadata)
        .and_then(|echo| echo.service_tier)
        .or_else(|| metadata?.pointer("/openai/service_tier")?.as_str().map(str::to_string))
        .or_else(|| usage.provider_usage.as_ref()?.get("speed")?.as_str().map(str::to_string));
    let context = match &served {
        Some(tier) => PriceContext::new().with_served_tier(tier),
        None => PriceContext::new(),
    };
    let priced: &UsageMetadata = usage;
    let price = |model: &str| catalog.cost_usd_with(provider, model, priced, &context);
    let cost = response.model.as_deref().and_then(price).or_else(|| price(model));
    if cost.is_none()
        && let Some(tier) = served.as_deref().filter(|_| !context.is_standard_tier())
        && catalog.cost_usd(provider, model, priced).is_some()
    {
        tracing::warn!(
            gen_ai.request.model = %model,
            service_tier = %tier,
            "the catalog does not price the tier served for this model; cost left unset"
        );
    }
    usage.cost = cost;
}

/// Records the GenAI response attributes of a final response on its inference span: the
/// response model, the finish reason, `error.type`, and under content capture the output
/// messages.
fn record_response(response: &LlmResponse, span: &Span) {
    if response.partial || span.is_disabled() {
        return;
    }
    if let Some(model) = &response.model {
        span.record("gen_ai.response.model", model.as_str());
    }
    if let Some(code) = &response.error_code {
        span.record("error.type", code.as_str());
    }
    if let Some(reason) = response.finish_reason {
        let reason = crate::telemetry::response_finish_reason(reason, response.content.as_ref());
        adk_telemetry::record_str_array(span, "gen_ai.response.finish_reasons", &[reason]);
    }
    let capture = adk_telemetry::config::capture_content();
    if let Some(content) =
        response.content.as_ref().filter(|_| capture.on_spans() || capture.on_events())
    {
        let messages = crate::telemetry::output_messages(content).to_string();
        if capture.on_spans() {
            span.record("gen_ai.output.messages", messages.as_str());
        }
        adk_telemetry::events::ContentEventEmitter::emit_inference_details(
            &adk_telemetry::config::SemconvConfig { capture_content: capture },
            span,
            &adk_telemetry::events::InferenceDetails {
                output_messages: Some(messages),
                ..Default::default()
            },
        );
    }
}

/// Records `error.type` on the inference span of a call that failed.
fn record_error(error: &adk_core::AdkError, span: &Span) {
    if !span.is_disabled() {
        span.record("error.type", error.code);
    }
}

fn record_usage_from_response(response: &LlmResponse, span: &Span) {
    record_response(response, span);
    if let Some(ref usage) = response.usage_metadata {
        let _entered = span.enter();
        record_usage(usage);
        // Partial chunks repeat cumulative usage; the final response reports once.
        if !response.partial {
            for used in &usage.builtin_tool_uses {
                tracing::info!(
                    gen_ai.provider.name = response.provider.as_deref().unwrap_or_default(),
                    gen_ai.response.model = response.model.as_deref().unwrap_or_default(),
                    builtin_tool.kind = %used.kind,
                    builtin_tool.count = used.count,
                    "provider ran built-in tool"
                );
            }
        }
    }
}

fn record_usage(usage: &UsageMetadata) {
    adk_telemetry::record_llm_usage(&adk_telemetry::LlmUsage {
        input_tokens: usage.prompt_token_count,
        output_tokens: usage.candidates_token_count,
        total_tokens: usage.total_token_count,
        cache_read_tokens: usage.cache_read_input_token_count,
        cache_creation_tokens: usage.cache_creation_input_token_count,
        thinking_tokens: usage.thinking_token_count,
        audio_input_tokens: usage.audio_input_token_count,
        audio_output_tokens: usage.audio_output_token_count,
    });
}
