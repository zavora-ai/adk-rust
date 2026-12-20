//! Standalone compaction for the OpenAI Responses API (`POST /v1/responses/compact`).
//!
//! The endpoint takes a history — inline, or as `previous_response_id` — and returns a shorter
//! window: the user messages, then one encrypted `compaction` item. The window replaces the
//! history on the next request; its ID is not a response ID, so no request chains from it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde_json::Value;

use super::responses_client::OpenAIResponsesClient;
use super::responses_convert;
use adk_core::{
    AdkError, Content, ErrorCategory, ErrorComponent, Llm, LlmRequest, LlmResponse, OpaqueItem,
    Part, UsageMetadata,
};

/// The request fields `POST /responses/compact` accepts from a generation request.
const COMPACT_FIELDS: &[&str] = &[
    "model",
    "input",
    "previous_response_id",
    "instructions",
    "reasoning",
    "tools",
    "prompt_cache_key",
    "prompt_cache_retention",
    "safety_identifier",
    "service_tier",
];

/// The window `POST /responses/compact` returns, which replaces the history it compacted.
///
/// # Example
///
/// ```rust,ignore
/// use adk_core::{Content, LlmRequest};
///
/// let history = vec![Content::new("user").with_text("Plan the launch.")];
/// let window = client.compact_history(&LlmRequest::new("gpt-6.3-astra", history)).await?;
/// let mut next = window.contents;
/// next.push(Content::new("user").with_text("Now write the announcement."));
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CompactedHistory {
    /// The compaction's ID. It is not a response ID: a request cannot continue from it with
    /// `previous_response_id`.
    pub id: String,
    /// The window in order: user messages as user turns, developer and system messages as
    /// system turns, and every other item — the encrypted `compaction` item among them — as an
    /// opaque part ([`OpaqueItem`]) of a model turn, which replays as received. Send it,
    /// unpruned, as the history of the next request.
    pub contents: Vec<Content>,
    /// Token use of the compaction pass, which is billed.
    pub usage: Option<UsageMetadata>,
}

impl OpenAIResponsesClient {
    /// Compacts a conversation with `POST /responses/compact` and returns the window that
    /// replaces it.
    ///
    /// The body is built as the generation request for `request` would be — its history,
    /// system text, tools, reasoning, service tier and prompt cache retention, or the
    /// `previous_response_id` of its `openai` extension — keeping only the fields the endpoint
    /// accepts, and leaving out configuration updates and the compaction trigger, which it
    /// refuses. The request adapter does not apply.
    ///
    /// # Errors
    ///
    /// Returns the request-building errors of a generation request;
    /// `model.openai_responses.compaction_not_found` (`NotFound`) when the stored conversation
    /// does not exist; `model.openai_responses.compaction_failed`, with the category of the
    /// HTTP status, when the endpoint refuses the request otherwise;
    /// `model.openai_responses.request` (`Unavailable`) on a network failure; and
    /// `model.openai_responses.parse` (`Internal`) when the body is not a compaction object.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_core::LlmRequest;
    ///
    /// let window = client.compact_history(&LlmRequest::new("gpt-6.3-astra", history)).await?;
    /// // The next request sends `window.contents` and the new turn, without
    /// // `previous_response_id`.
    /// ```
    pub async fn compact_history(
        &self,
        request: &LlmRequest,
    ) -> Result<CompactedHistory, AdkError> {
        let defaults = self.request_defaults();
        let mut body = responses_convert::request_body(self.name(), request, &defaults)?;
        if let Some(fields) = body.as_object_mut() {
            // The endpoint refuses configuration updates and the compaction trigger.
            if let Some(input) = fields.get_mut("input").and_then(Value::as_array_mut) {
                input.retain(|item| {
                    !matches!(
                        item.get("type").and_then(Value::as_str),
                        Some("configuration_update" | "compaction_trigger")
                    )
                });
            }
            // A stored conversation is compacted by `previous_response_id` alone.
            fields.retain(|key, value| {
                COMPACT_FIELDS.contains(&key.as_str())
                    && !(key == "input" && value.as_array().is_some_and(Vec::is_empty))
            });
        }

        let response = self
            .http_client()
            .post(format!("{}/responses/compact", self.base_url()))
            .header("Authorization", format!("Bearer {}", self.api_key()))
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                AdkError::new(
                    ErrorComponent::Model,
                    ErrorCategory::Unavailable,
                    "model.openai_responses.request",
                    format!("OpenAI Responses API network error during compaction: {e}"),
                )
                .with_provider("openai-responses")
            })?;

        let status = response.status();
        let text = response.text().await.map_err(|e| {
            parse_error(format!("failed to read the compaction response body: {e}"))
        })?;
        if !status.is_success() {
            // A safety stop (`misalignment_policy_violation`, `cyber_policy`) is final here too.
            let body = serde_json::from_str::<Value>(&text).ok();
            let error = body.as_ref().and_then(|body| body.get("error"));
            if let Some(policy) = ["code", "type"]
                .into_iter()
                .filter_map(|key| error?.get(key)?.as_str())
                .find(|code| super::responses_client::wire::POLICY_STOP_CODES.contains(code))
            {
                return Err(super::responses_client::wire::policy_stop(policy)
                    .with_upstream_status(status.as_u16()));
            }
            let excerpt = adk_core::upstream_excerpt(&text);
            let code = if status == reqwest::StatusCode::NOT_FOUND {
                "model.openai_responses.compaction_not_found"
            } else {
                "model.openai_responses.compaction_failed"
            };
            return Err(AdkError::new(
                ErrorComponent::Model,
                crate::retry::category_for_status_code(status.as_u16()),
                code,
                format!("OpenAI Responses API compaction failed with status {status}: {excerpt}"),
            )
            .with_provider("openai-responses")
            .with_upstream_status(status.as_u16()));
        }

        let value: Value = serde_json::from_str(&text).map_err(|e| {
            parse_error(format!(
                "failed to parse the compaction response JSON: {}",
                adk_core::json_error_summary(&e)
            ))
        })?;
        let (Some(id), Some(output)) = (
            value.get("id").and_then(Value::as_str),
            value.get("output").and_then(Value::as_array),
        ) else {
            return Err(parse_error(
                "the compaction response has no `id` or `output`; expected a \
                 `response.compaction` object"
                    .to_string(),
            ));
        };
        Ok(CompactedHistory {
            id: id.to_string(),
            contents: window_contents(output, defaults.provider),
            usage: value.get("usage").and_then(responses_convert::convert_usage),
        })
    }

    /// Compacts the conversation stored under `response_id` with `POST /responses/compact`.
    ///
    /// The response's content is the model turn of the window, holding the encrypted
    /// `compaction` item, and the compaction ID is in
    /// `provider_metadata["openai"]["compaction_id"]`. That ID is not a response ID: the next
    /// request sends the window as its history instead of chaining with
    /// `previous_response_id`. [`compact_history`](Self::compact_history) returns the whole
    /// window, user messages included.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`compact_history`](Self::compact_history); an unknown
    /// `response_id` is `model.openai_responses.compaction_not_found`.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let compacted = client.compact_response("resp_abc123").await?;
    /// let compaction_id = compacted.provider_metadata
    ///     .as_ref()
    ///     .and_then(|m| m.get("openai"))
    ///     .and_then(|o| o.get("compaction_id"))
    ///     .and_then(|v| v.as_str());
    /// ```
    pub async fn compact_response(&self, response_id: &str) -> Result<LlmResponse, AdkError> {
        let mut config = adk_core::GenerateContentConfig::default();
        config
            .extensions
            .insert("openai".to_string(), serde_json::json!({"previous_response_id": response_id}));
        let request = LlmRequest::new(self.name(), Vec::new()).with_config(config);
        let window = self.compact_history(&request).await?;
        let parts: Vec<Part> = window
            .contents
            .into_iter()
            .filter(|content| content.role == "model")
            .flat_map(|content| content.parts)
            .collect();
        Ok(LlmResponse {
            content: (!parts.is_empty()).then(|| Content { role: "model".to_string(), parts }),
            usage_metadata: window.usage,
            provider_metadata: Some(serde_json::json!({"openai": {"compaction_id": window.id}})),
            partial: false,
            turn_complete: true,
            ..Default::default()
        })
    }
}

fn parse_error(message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Internal,
        "model.openai_responses.parse",
        message,
    )
    .with_provider("openai-responses")
}

/// Converts a compacted window to history, keeping its order; `provider` owns its opaque items.
fn window_contents(output: &[Value], provider: &str) -> Vec<Content> {
    let mut contents: Vec<Content> = Vec::new();
    for item in output {
        let role = match (
            item.get("type").and_then(Value::as_str),
            item.get("role").and_then(Value::as_str),
        ) {
            (Some("message"), Some("user")) => "user",
            (Some("message"), Some("developer" | "system")) => "system",
            _ => "model",
        };
        if role == "model" {
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("unknown");
            let part = OpaqueItem::new(provider, kind, item.clone()).to_part();
            match contents.last_mut() {
                Some(last) if last.role == "model" => last.parts.push(part),
                _ => contents.push(Content { role: role.to_string(), parts: vec![part] }),
            }
            continue;
        }
        let parts = match item.get("content") {
            Some(Value::String(text)) => vec![Part::Text { text: text.clone() }],
            Some(Value::Array(blocks)) => blocks
                .iter()
                .filter_map(|block| {
                    let kind = block.get("type").and_then(Value::as_str);
                    if let Some("input_text" | "output_text") = kind {
                        let text = block.get("text").and_then(Value::as_str)?;
                        return Some(Part::Text { text: text.to_string() });
                    }
                    // Images and files come back as the data URLs they were sent as.
                    let decoded = block
                        .get("image_url")
                        .or_else(|| block.get("file_data"))
                        .and_then(Value::as_str)
                        .and_then(|url| url.strip_prefix("data:"))
                        .and_then(|url| url.split_once(";base64,"))
                        .and_then(|(mime_type, data)| {
                            let data = BASE64_STANDARD.decode(data).ok()?;
                            Some(Part::InlineData {
                                mime_type: mime_type.to_string(),
                                data,
                                uri: None,
                                annotations: None,
                            })
                        });
                    if decoded.is_none() {
                        tracing::warn!(
                            block.kind = ?kind,
                            "compacted message content left out; it is not text or a data url"
                        );
                    }
                    decoded
                })
                .collect(),
            _ => Vec::new(),
        };
        contents.push(Content { role: role.to_string(), parts });
    }
    contents
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_keeps_its_order_and_roles() {
        let output = serde_json::json!([
            {"id": "msg_0", "type": "message", "role": "developer", "status": "completed",
             "content": [{"type": "input_text", "text": "Be brief."}]},
            {"id": "msg_1", "type": "message", "role": "user", "status": "completed",
             "content": [{"type": "input_text", "text": "Plan the launch."},
                         {"type": "input_image", "image_url": "data:image/png;base64,iVBORw==",
                          "detail": "auto"}]},
            {"id": "cmp_1", "type": "compaction", "encrypted_content": "gAAAA"},
            {"id": "msg_2", "type": "message", "role": "assistant", "status": "completed",
             "phase": "final_answer",
             "content": [{"type": "output_text", "text": "Done.", "annotations": []}]}
        ]);
        let contents = window_contents(output.as_array().unwrap(), "openai");
        assert_eq!(
            contents,
            vec![
                Content {
                    role: "system".to_string(),
                    parts: vec![Part::Text { text: "Be brief.".to_string() }],
                },
                Content {
                    role: "user".to_string(),
                    parts: vec![
                        Part::Text { text: "Plan the launch.".to_string() },
                        Part::InlineData {
                            mime_type: "image/png".to_string(),
                            data: vec![0x89, 0x50, 0x4e, 0x47],
                            uri: None,
                            annotations: None,
                        },
                    ],
                },
                Content {
                    role: "model".to_string(),
                    parts: vec![
                        OpaqueItem::new("openai", "compaction", output[2].clone()).to_part(),
                        OpaqueItem::new("openai", "message", output[3].clone()).to_part(),
                    ],
                },
            ]
        );
    }

    #[test]
    fn the_window_replays_as_received() {
        let output = serde_json::json!([
            {"id": "msg_1", "type": "message", "role": "user", "status": "completed",
             "content": [{"type": "input_text", "text": "Plan the launch."}]},
            {"id": "cmp_1", "type": "compaction", "encrypted_content": "gAAAA",
             "created_by": "server"}
        ]);
        let request =
            LlmRequest::new("gpt-6.3-astra", window_contents(output.as_array().unwrap(), "openai"));
        let defaults =
            responses_convert::RequestDefaults { provider: "openai", ..Default::default() };
        let body = responses_convert::request_body("gpt-6.3-astra", &request, &defaults).unwrap();
        assert_eq!(
            body["input"],
            serde_json::json!([
                {"type": "message", "role": "user", "content": "Plan the launch."},
                output[1],
            ])
        );
    }
}
