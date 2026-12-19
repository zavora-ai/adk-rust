//! # adk-anthropic
//!
//! Dedicated Anthropic API client for ADK-Rust.
//!
//! This crate provides the HTTP client, type system, SSE streaming, error handling,
//! backoff logic, and token pricing for the Anthropic API. It is the client behind
//! `adk_model::anthropic::AnthropicClient`; agents, sessions, and observability live in
//! other ADK crates.
//!
//! ## Quick start
//!
//! ```rust,no_run
//! use adk_anthropic::{Anthropic, KnownModel, MessageCreateParams};
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), adk_anthropic::Error> {
//! let client = Anthropic::new(None)?; // reads ANTHROPIC_API_KEY
//! let params = MessageCreateParams::simple("Name one planet.", KnownModel::ClaudeSonnet46);
//! let response = client.send(params).await?;
//! for block in &response.content {
//!     if let Some(text) = block.as_text() {
//!         println!("{}", text.text);
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Claude 5 models are selected with factories such as [`Model::claude_sonnet_5`].
//!
//! ## Features
//!
//! | Feature | Enables |
//! |---------|---------|
//! | `managed-agents` | The `managed_agents` module: Claude Managed Agents and webhook verification |
//! | `files` | The `files` module: `FilesClient` for the Files API |

mod accumulating_stream;
mod backoff;
mod base_url;
mod cache_control;
mod client;
mod client_logger;
mod error;
mod json_schema;
mod observability;
pub mod pricing;
mod sse;
mod tool_search;
pub mod tools;
mod types;

#[cfg(feature = "managed-agents")]
pub mod managed_agents;

#[cfg(feature = "files")]
pub mod files;

pub use accumulating_stream::AccumulatingStream;
pub use backoff::ExponentialBackoff;
pub use cache_control::{
    MAX_CACHE_BREAKPOINTS, apply_cache_control_to_messages, count_system_cache_controls,
    prune_cache_controls_in_messages,
};
pub use client::{Anthropic, LoggingStream};
pub use client_logger::ClientLogger;
pub use error::{Error, Result};
pub use json_schema::JsonSchema;
pub use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
pub use tool_search::ToolSearchConfig;
pub use types::*;

/// Pushes a message to the messages vector, or merges it with the last message if they have the same role.
pub fn push_or_merge_message(messages: &mut Vec<MessageParam>, to_push: MessageParam) {
    if let Some(last) = messages.last_mut() {
        if last.role != to_push.role {
            messages.push(to_push);
        } else {
            merge_message_content(&mut last.content, to_push.content);
        }
    } else {
        messages.push(to_push);
    }
}

/// Merges new message content into existing message content.
pub fn merge_message_content(existing: &mut MessageParamContent, new: MessageParamContent) {
    match (&mut *existing, new) {
        (MessageParamContent::Array(existing_blocks), MessageParamContent::Array(new_blocks)) => {
            existing_blocks.extend(new_blocks);
        }
        (MessageParamContent::Array(existing_blocks), MessageParamContent::String(new_string)) => {
            existing_blocks.push(ContentBlock::Text(crate::TextBlock::new(new_string)));
        }
        (MessageParamContent::String(existing_string), MessageParamContent::Array(new_blocks)) => {
            let mut combined =
                vec![ContentBlock::Text(crate::TextBlock::new(existing_string.clone()))];
            combined.extend(new_blocks);
            *existing = MessageParamContent::Array(combined);
        }
        (MessageParamContent::String(existing_string), MessageParamContent::String(new_string)) => {
            existing_string.push_str(&new_string);
        }
    }
}
