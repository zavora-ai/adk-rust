//! Request customization at the Anthropic SDK dispatch boundary.

use adk_anthropic::{Anthropic, HeaderMap, MessageCreateParams};
use adk_core::{AdkError, ErrorCategory, ErrorComponent};

/// Adapts a serialized Anthropic Messages request and its outgoing HTTP headers.
///
/// The closure runs once for each HTTP attempt, retries included, after the model
/// builds the request and the SDK's default and feature-derived beta headers are
/// prepared. It may replace or remove any header, including authentication headers.
///
/// - **Prompt caching**: the body arrives with `cache_control` breakpoints already
///   placed. Edits to `system`, `tools`, or a cached message block change the cached
///   prefix and can miss the prompt cache.
/// - **Body shape**: the modelled part of the body must stay valid
///   [`MessageCreateParams`] with the same `stream` value. A field or tool
///   `MessageCreateParams` does not model is kept: the body is then sent as it stands,
///   through [`Anthropic::send_raw_with_headers`] or
///   [`Anthropic::stream_raw_with_headers`]. A top-level key set to `null` is removed.
/// - **No I/O**: the closure is synchronous. Refresh tokens out of band and read the
///   current value here, for example from an `Arc<std::sync::RwLock<String>>`.
///
/// # Example
///
/// ```rust
/// use adk_anthropic::HeaderValue;
/// use adk_model::anthropic::{AnthropicClient, AnthropicConfig, RequestAdapter};
/// use std::sync::{Arc, RwLock};
///
/// // A background task refreshes the token; the adapter only reads it.
/// let token = Arc::new(RwLock::new(String::from("initial-token")));
/// let current = token.clone();
/// let adapter: RequestAdapter = Arc::new(move |body, headers| {
///     body["metadata"] = serde_json::json!({"user_id": "session-1"});
///     let bearer = format!("Bearer {}", current.read().expect("token lock").as_str());
///     headers.remove("x-api-key");
///     headers.insert(
///         "authorization",
///         HeaderValue::from_str(&bearer).expect("token is a valid header value"),
///     );
///     Ok(())
/// });
/// let client = AnthropicClient::new(AnthropicConfig::new("api-key", "claude-sonnet-4-6"))?
///     .with_request_adapter(adapter);
/// # let _ = client;
/// # Ok::<(), adk_core::AdkError>(())
/// ```
pub type RequestAdapter = std::sync::Arc<
    dyn Fn(&mut serde_json::Value, &mut HeaderMap) -> Result<(), AdkError> + Send + Sync,
>;

/// How a Messages request goes out.
pub(super) enum Outgoing {
    /// The typed parameters as built, through the SDK's default headers.
    Built,
    /// Typed parameters with the headers an adapter left.
    Typed(Box<MessageCreateParams>, HeaderMap),
    /// A body holding fields or tools `MessageCreateParams` does not model, sent as it stands.
    Raw(serde_json::Value, HeaderMap),
}

/// Decides how `params` is sent: unchanged when there is no adapter and no unmodelled tool,
/// otherwise as a body with `unmodelled_tools` appended to `tools` (unless the request
/// continues a thread), adapted, and sent typed when the typed parameters hold all of it.
///
/// # Errors
///
/// Returns `model.anthropic.request_adapter` when the adapter changes `stream` or leaves a
/// body whose modelled part is not valid message parameters, and an adapter's own error
/// unchanged.
pub(super) fn prepare(
    client: &Anthropic,
    params: &MessageCreateParams,
    unmodelled_tools: &[serde_json::Value],
    adapter: Option<&RequestAdapter>,
) -> Result<Outgoing, AdkError> {
    if adapter.is_none() && unmodelled_tools.is_empty() {
        return Ok(Outgoing::Built);
    }
    let streaming = params.stream;
    let mut headers = client.message_headers_for_request(params, streaming).map_err(|error| {
        invalid_request(&format!("Could not build Anthropic request headers: {error}"))
    })?;
    let mut body = serde_json::to_value(params).map_err(|error| {
        invalid_request(&format!("Could not serialize Anthropic message parameters: {error}"))
    })?;
    // A thread continue omits every tool: the thread keeps those it was created with.
    let continues = matches!(params.thread, Some(adk_anthropic::ThreadParam::Continue { .. }));
    if let (false, false, Some(object)) =
        (unmodelled_tools.is_empty(), continues, body.as_object_mut())
    {
        let tools = object.entry("tools").or_insert_with(|| serde_json::Value::Array(Vec::new()));
        if let Some(tools) = tools.as_array_mut() {
            tools.extend_from_slice(unmodelled_tools);
        }
    }
    if let Some(adapter) = adapter {
        adapter(&mut body, &mut headers)?;
    }
    let Some(object) = body.as_object_mut() else {
        return Err(invalid_request("Request adapter left a body that is not a JSON object"));
    };
    // Every optional field is skipped when `None`, so a key set to `null` means absent.
    object.retain(|_, value| !value.is_null());
    if object.get("stream").and_then(serde_json::Value::as_bool).unwrap_or(false) != streaming {
        return Err(invalid_request("Request adapter changed Anthropic response mode"));
    }

    // The modelled part: the body without the tools `ToolUnionParam` cannot hold.
    let mut modelled = body.clone();
    if let Some(tools) = modelled.get_mut("tools").and_then(serde_json::Value::as_array_mut) {
        tools.retain(|tool| {
            serde_json::from_value::<adk_anthropic::ToolUnionParam>(tool.clone()).is_ok()
        });
    }
    let typed: MessageCreateParams = serde_json::from_value(modelled).map_err(|error| {
        invalid_request(&format!(
            "Request adapter produced invalid Anthropic message parameters: {error}"
        ))
    })?;
    typed.validate().map_err(|error| {
        invalid_request(&format!(
            "Request adapter produced invalid Anthropic message parameters: {error}"
        ))
    })?;
    let kept = serde_json::to_value(&typed).map_err(|error| {
        invalid_request(&format!("Could not serialize Anthropic message parameters: {error}"))
    })?;
    if kept == body {
        Ok(Outgoing::Typed(Box::new(typed), headers))
    } else {
        tracing::debug!(
            "the Anthropic request holds fields or tools the typed parameters do not model; \
             it is sent as a raw body"
        );
        Ok(Outgoing::Raw(body, headers))
    }
}

fn invalid_request(message: &str) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::InvalidInput,
        "model.anthropic.request_adapter",
        message,
    )
    .with_provider("anthropic")
}

#[cfg(test)]
mod tests;
