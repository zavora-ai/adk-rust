//! # adk-mistralrs
//!
//! Native [mistral.rs](https://github.com/EricLBuehler/mistral.rs) integration for ADK-Rust:
//! local LLM inference inside the process, without a separate server.
//!
//! ```toml
//! [dependencies]
//! adk-mistralrs = "3.0.0"
//! ```
//!
//! ## Features
//!
//! - **In-process inference**: mistral.rs runs inside the application
//! - **Tool calling** through the ADK [`Llm`] interface: an `LlmAgent` declares its tools to
//!   the model, and runs the calls the model makes on the governed tool path, streamed or not
//! - **MCP tools** (feature `mcp`): `McpClientConfig::connect` turns MCP servers into
//!   `adk-tool` toolsets for the agent, so their calls are governed like any other tool
//! - **GGUF and safetensors models**, from the Hugging Face Hub or local files
//! - **ISQ (in-situ quantization)**: quantize safetensors weights while loading
//! - **Devices**: CPU, CUDA and Metal, and layer ranges split across GPUs ([`DeviceConfig`])
//! - **PagedAttention**: memory-efficient attention for long contexts
//! - **LoRA and X-LoRA adapters** with runtime swapping
//! - **Vision, speech, image generation, and embedding models**
//! - **Multi-model serving** with routing by name
//!
//! ## Quick start
//!
//! ```rust,no_run
//! use adk_core::{Content, Llm, LlmRequest};
//! use adk_mistralrs::MistralRsModel;
//! use futures::StreamExt;
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let model = MistralRsModel::from_hf_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf").await?;
//! let request = LlmRequest::new(
//!     "Qwen/Qwen3-0.6B",
//!     vec![Content::new("user").with_text("Name one planet.")],
//! );
//! let mut responses = model.generate_content(request, false).await?;
//! while let Some(response) = responses.next().await {
//!     if let Some(content) = response?.content {
//!         for part in &content.parts {
//!             if let Some(text) = part.text() {
//!                 print!("{text}");
//!             }
//!         }
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Tools on an agent
//!
//! ```rust,no_run
//! use std::sync::Arc;
//!
//! use adk_agent::LlmAgentBuilder;
//! use adk_mistralrs::MistralRsModel;
//! use adk_tool::FunctionTool;
//! use schemars::JsonSchema;
//! use serde::Serialize;
//! use serde_json::json;
//!
//! #[derive(Serialize, JsonSchema)]
//! struct City {
//!     city: String,
//! }
//!
//! # async fn build() -> Result<(), Box<dyn std::error::Error>> {
//! let model = MistralRsModel::from_hf_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf").await?;
//! let weather = FunctionTool::new("get_weather", "Weather for a city", |_ctx, args| async move {
//!     Ok(json!({ "city": args["city"], "forecast": "sunny" }))
//! })
//! .with_parameters_schema::<City>();
//! let agent = LlmAgentBuilder::new("assistant")
//!     .model(Arc::new(model))
//!     .tool(Arc::new(weather))
//!     .build()?;
//! # let _ = agent;
//! # Ok(())
//! # }
//! ```
//!
//! ## ISQ quantization
//!
//! ```rust,no_run
//! use adk_mistralrs::{MistralRsConfig, MistralRsModel, ModelSource, QuantizationLevel};
//!
//! # #[tokio::main]
//! # async fn main() -> adk_mistralrs::Result<()> {
//! let config = MistralRsConfig::builder()
//!     .model_source(ModelSource::huggingface("Qwen/Qwen3-4B"))
//!     .isq(QuantizationLevel::Q4K)
//!     .paged_attention(true)
//!     .build();
//! let model = MistralRsModel::new(config).await?;
//! # let _ = model;
//! # Ok(())
//! # }
//! ```
//!
//! ## Module overview
//!
//! - [`MistralRsModel`] — text models implementing the ADK [`Llm`] trait
//! - [`MistralRsConfig`], [`ModelSource`], [`QuantizationLevel`] — configuration
//! - [`MistralRsAdapterModel`] — LoRA and X-LoRA adapters
//! - [`MistralRsVisionModel`] — vision models
//! - [`MistralRsEmbeddingModel`] — embedding models
//! - [`MistralRsSpeechModel`] — speech synthesis
//! - [`MistralRsDiffusionModel`] — image generation
//! - [`MistralRsMultiModel`] — multi-model serving
//! - [`McpClientConfig`] — MCP servers to connect as governed toolsets
//! - [`convert`] — conversions between ADK and mistral.rs types
//! - [`MistralRsError`] — errors
//!
//! ## Feature flags
//!
//! The default build runs on the CPU. `metal`, `accelerate`, `cuda`, `cudnn`, `flash-attn`,
//! `nccl`, `mkl`, and `ring` pass through to mistral.rs; `mcp` adds
//! `McpClientConfig::connect`; `reqwest` adds image loading from URLs; `bench-inference`
//! enables the inference benchmarks, which download models.
//!
//! ## Stability
//!
//! Beta — real-model inference runs in the nightly tier (`mistralrs-inference`), not on pull
//! requests. See [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

mod adapter;
mod chat;
mod client;
mod config;
pub mod convert;
mod diffusion;
mod embedding;
mod error;
mod mcp;
mod multimodel;
mod realtime;
mod speech;
pub mod tracing_utils;
mod vision;

pub use adapter::*;
pub use client::*;
pub use config::*;
pub use diffusion::*;
pub use embedding::*;
pub use error::*;
pub use mcp::*;
pub use multimodel::*;
pub use realtime::*;
pub use speech::*;
pub use vision::*;

// Re-export commonly used types
pub use adk_core::{Llm, LlmRequest, LlmResponse, LlmResponseStream};
