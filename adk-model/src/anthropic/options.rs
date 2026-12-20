//! The neutral per-request options ([`RequestOptions`]) on the Anthropic Messages API.
//!
//! | `RequestOptions` | Messages field | Precedence and checks |
//! |------------------|----------------|-----------------------|
//! | `effort` | `output_config.effort` (`low` to `max`) | over `GenerateContentConfig::effort` and `AnthropicConfig::effort`; clamped, or refused under `EffortPolicy::Refuse`, per the model's capability row |
//! | `tool_choice` | `Auto`: nothing (the API's default); `None` and an empty `Only`: `{type: "none"}`; `Required`: `{type: "any"}` | `Required` is refused on the models that return 400 for a forced choice; a non-empty `Only` is refused, since the API has no allowed-tools list |
//! | `service_tier` | `Priority`: `speed: "fast"`; `Standard`: no `speed` | over `AnthropicConfig::fast_mode`; `Priority` is refused on a model without fast mode, and `Batch`, `Flex`, `Ultrafast` and `Scale` always |
//! | `cache.ttl` | `cache_control: {type: "ephemeral", ttl: "5m" or "1h"}`, top level and on every breakpoint | over `AnthropicConfig::prompt_cache_ttl`; turns on automatic caching |
//! | `cache.breakpoints` | `cache_control` on the last block of the message the content became, or on the system prompt | an index past the contents is refused |
//! | `cache.key`, `cache.diagnostics` | — | not sent, with a debug log |
//! | `end_user` | `metadata.user_id` | a request adapter runs later and can replace it |
//! | `compaction`, `model` | — | not sent, with a debug log |

use adk_anthropic::{
    CacheControlEphemeral, ContentBlock, MessageParam, MessageParamContent, SystemPrompt,
    TextBlock, ToolChoice as WireToolChoice,
};
use adk_core::{AdkError, ErrorCategory, ErrorComponent, RequestOptions, ServiceTier, ToolChoice};

use crate::catalog::RequestParameter;

/// A tool choice the model or the API cannot take.
pub(super) const TOOL_CHOICE_UNSUPPORTED: &str = "model.anthropic.tool_choice_unsupported";
/// A service tier the model is not served at on the Messages API.
pub(super) const SERVICE_TIER_UNSUPPORTED: &str = "model.anthropic.service_tier_unsupported";
/// A cache breakpoint past the request's contents.
pub(super) const INVALID_CACHE_BREAKPOINT: &str = "model.anthropic.invalid_cache_breakpoint";
/// A reasoning effort the model does not take, under `EffortPolicy::Refuse`.
pub(super) const EFFORT_UNSUPPORTED: &str = "model.anthropic.effort_unsupported";

pub(super) fn refuse(code: &'static str, message: String) -> AdkError {
    AdkError::new(ErrorComponent::Model, ErrorCategory::InvalidInput, code, message)
        .with_provider("anthropic")
}

/// Whether the capability row of `model` lists `parameter` as refused.
fn row_rejects(model: &str, parameter: RequestParameter) -> bool {
    crate::catalog::capabilities("anthropic", super::client::claude_id(model))
        .is_some_and(|row| row.rejects.contains(&parameter))
}

/// The `tool_choice` the request sends for `choice`; `None` sends no field.
///
/// # Errors
///
/// Returns [`TOOL_CHOICE_UNSUPPORTED`] for `Required` on a model that returns 400 for a forced
/// choice or on a request with no tool, for `None` on a model whose row refuses it, and for a
/// non-empty `Only`.
pub(super) fn tool_choice(
    model: &str,
    choice: Option<&ToolChoice>,
    has_tools: bool,
) -> Result<Option<WireToolChoice>, AdkError> {
    let none = || {
        if row_rejects(model, RequestParameter::ToolChoiceNone) {
            return Err(refuse(
                TOOL_CHOICE_UNSUPPORTED,
                format!("{model} refuses the tool choice `none`; leave the tool choice unset"),
            ));
        }
        // With no tool declared there is nothing to call, and nothing to send.
        Ok(has_tools.then_some(WireToolChoice::None))
    };
    match choice {
        None | Some(ToolChoice::Auto) => Ok(None),
        Some(ToolChoice::None) => none(),
        Some(ToolChoice::Only(names)) if names.is_empty() => none(),
        Some(ToolChoice::Required) => {
            // Fable 5.1 has no capability row; Anthropic documents the same 400 for it.
            let forced_refused = row_rejects(model, RequestParameter::ForcedToolChoice)
                || super::client::claude_id(model).starts_with("claude-fable-5-1");
            if forced_refused {
                return Err(refuse(
                    TOOL_CHOICE_UNSUPPORTED,
                    format!(
                        "{model} returns HTTP 400 for a forced tool choice (`any`); leave the \
                         tool choice unset or set it to ToolChoice::Auto"
                    ),
                ));
            }
            if !has_tools {
                return Err(refuse(
                    TOOL_CHOICE_UNSUPPORTED,
                    "ToolChoice::Required needs a tool, and the request declares none; declare \
                     a tool or leave the tool choice unset"
                        .to_string(),
                ));
            }
            Ok(Some(WireToolChoice::any()))
        }
        Some(ToolChoice::Only(names)) => Err(refuse(
            TOOL_CHOICE_UNSUPPORTED,
            format!(
                "the Messages API has no allowed-tools list, so ToolChoice::Only({names:?}) \
                 cannot be sent; declare only those tools for this call, or leave the tool \
                 choice unset"
            ),
        )),
        Some(other) => Err(refuse(
            TOOL_CHOICE_UNSUPPORTED,
            format!(
                "the Messages API has no tool choice for {other:?}; use auto, none or required"
            ),
        )),
    }
}

/// Whether the request runs in fast mode (`speed: "fast"`): the request's tier wins over
/// `configured`, the client's `AnthropicConfig::fast_mode`.
///
/// # Errors
///
/// Returns [`SERVICE_TIER_UNSUPPORTED`] for `Priority` on a model without fast mode, and for
/// every tier the Messages API does not serve.
pub(super) fn fast_mode(
    model: &str,
    tier: Option<ServiceTier>,
    configured: bool,
) -> Result<bool, AdkError> {
    match tier {
        None | Some(ServiceTier::Auto) => Ok(configured),
        Some(ServiceTier::Standard) => Ok(false),
        Some(ServiceTier::Priority) => {
            let listed = crate::catalog::capabilities("anthropic", super::client::claude_id(model))
                .is_none_or(|row| {
                    row.tiers.is_empty() || row.tiers.contains(&ServiceTier::Priority)
                });
            if listed && super::client::AnthropicClient::supports_fast_mode(model) {
                Ok(true)
            } else {
                Err(refuse(
                    SERVICE_TIER_UNSUPPORTED,
                    format!(
                        "{model} has no fast mode, Anthropic's priority tier; use \
                         claude-opus-5-5 or claude-fable-5-2, or ask for auto or standard"
                    ),
                ))
            }
        }
        Some(ServiceTier::Batch) => Err(refuse(
            SERVICE_TIER_UNSUPPORTED,
            "a Messages request is not served at the batch tier; submit batch work through \
             Message Batches (adk_anthropic::Anthropic::create_batch)"
                .to_string(),
        )),
        Some(other) => Err(refuse(
            SERVICE_TIER_UNSUPPORTED,
            format!(
                "Anthropic has no {other:?} tier; ask for auto, standard or priority (fast mode)"
            ),
        )),
    }
}

/// The `cache_control` TTL of the neutral `ttl`.
pub(super) fn cache_ttl(ttl: adk_core::CacheTtl) -> Option<adk_anthropic::CacheTtl> {
    match ttl {
        adk_core::CacheTtl::Short => Some(adk_anthropic::CacheTtl::five_minutes()),
        adk_core::CacheTtl::Long => Some(adk_anthropic::CacheTtl::one_hour()),
        other => {
            tracing::debug!(cache.ttl = ?other, "anthropic has no such cache ttl; default sent");
            None
        }
    }
}

/// The block of `block` that takes a `cache_control` breakpoint, if it takes one.
fn cache_slot(block: &mut ContentBlock) -> Option<&mut Option<CacheControlEphemeral>> {
    match block {
        ContentBlock::Text(block) => Some(&mut block.cache_control),
        ContentBlock::Image(block) => Some(&mut block.cache_control),
        ContentBlock::ToolUse(block) => Some(&mut block.cache_control),
        ContentBlock::ServerToolUse(block) => Some(&mut block.cache_control),
        ContentBlock::WebSearchToolResult(block) => Some(&mut block.cache_control),
        ContentBlock::WebFetchToolResult(block) => Some(&mut block.cache_control),
        ContentBlock::ToolResult(block) => Some(&mut block.cache_control),
        ContentBlock::Document(block) => Some(&mut block.cache_control),
        ContentBlock::CodeExecutionToolResult(block)
        | ContentBlock::BashCodeExecutionToolResult(block)
        | ContentBlock::TextEditorCodeExecutionToolResult(block) => Some(&mut block.cache_control),
        ContentBlock::Thinking(_)
        | ContentBlock::RedactedThinking(_)
        | ContentBlock::CodeExecutionResult(_)
        | ContentBlock::ProgrammaticToolUse(_)
        | ContentBlock::Compaction(_)
        | ContentBlock::ToolAddition(_)
        | ContentBlock::ToolRemoval(_)
        | ContentBlock::Unknown(_) => None,
    }
}

/// Places `cache_control` on the last block of `message` that takes one; `false` when none
/// does.
pub(super) fn mark_message(
    message: &mut MessageParam,
    cache_control: &CacheControlEphemeral,
) -> bool {
    match &mut message.content {
        MessageParamContent::String(text) => {
            let block =
                TextBlock::new(std::mem::take(text)).with_cache_control(cache_control.clone());
            message.content = MessageParamContent::Array(vec![ContentBlock::Text(block)]);
            true
        }
        MessageParamContent::Array(blocks) => match blocks.iter_mut().rev().find_map(cache_slot) {
            Some(slot) => {
                *slot = Some(cache_control.clone());
                true
            }
            None => false,
        },
    }
}

/// Places `cache_control` on the last block of the system prompt.
pub(super) fn mark_system(
    system: &mut Option<SystemPrompt>,
    cache_control: &CacheControlEphemeral,
) {
    match system {
        Some(SystemPrompt::String(text)) => {
            let block =
                TextBlock::new(std::mem::take(text)).with_cache_control(cache_control.clone());
            *system = Some(SystemPrompt::from_blocks(vec![block]));
        }
        Some(SystemPrompt::Blocks(blocks)) => {
            if let Some(last) = blocks.last_mut() {
                last.block.cache_control = Some(cache_control.clone());
            }
        }
        None => {}
    }
}

/// Logs each option the Messages API has no field for, so none is dropped unseen.
pub(super) fn log_unsent(options: &RequestOptions) {
    if let Some(cache) = &options.cache {
        if cache.key.is_some() {
            tracing::debug!("anthropic takes no prompt cache key; the cache key is not sent");
        }
        if cache.diagnostics {
            tracing::debug!("anthropic cache diagnostics are not asked for; none on the receipt");
        }
    }
    if let Some(compaction) = &options.compaction {
        tracing::debug!(
            compaction = ?compaction,
            "the neutral compaction policy is not sent to anthropic; use \
             AnthropicConfig::with_context_management or native compaction"
        );
    }
    if let Some(model) = &options.model {
        tracing::debug!(model.requested = %model, "a single provider client ignores the request's model");
    }
}

#[cfg(test)]
mod tests;
