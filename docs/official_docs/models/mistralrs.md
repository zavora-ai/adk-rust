# mistral.rs Integration

Run LLMs locally with native Rust inference - no external servers, no API keys.

> **Note:** `adk-mistralrs` is **Beta** ([STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md)): no CI job runs real-model
> inference, so its API may change in a minor release.

---

## What is mistral.rs?

[mistral.rs](https://github.com/EricLBuehler/mistral.rs) is a Rust inference engine that runs LLMs on your own hardware. ADK-Rust integrates it through the `adk-mistralrs` crate, which depends on `mistralrs` 0.8.

| Capability | Types |
|------------|-------|
| Text models as an `Llm`, with tool calling, streamed or not | `MistralRsModel` |
| GGUF files, from the Hugging Face Hub or disk | `MistralRsModel::from_hf_gguf`, `from_gguf` |
| MCP servers as governed toolsets | `McpClientConfig::connect` (feature `mcp`) |
| In-situ quantization (ISQ) and PagedAttention | `MistralRsConfig::builder().isq(...)`, `.paged_attention(true)` |
| LoRA and X-LoRA adapters, swapped at runtime | `MistralRsAdapterModel`, `AdapterConfig` |
| Vision models | `MistralRsVisionModel` |
| Several models behind one `Llm` | `MistralRsMultiModel` |
| Speech generation, image generation, embeddings | `MistralRsSpeechModel`, `MistralRsDiffusionModel`, `MistralRsEmbeddingModel` |
| CPU, CUDA, and Metal, and layer ranges split across GPUs | `DeviceConfig`; CPU by default, `cuda` and `metal` features |

---

## Step 1: Add Dependencies

`adk-mistralrs` is published to crates.io:

```toml
[package]
name = "my-local-agent"
version = "0.1.0"
edition = "2024"

[dependencies]
adk-mistralrs = "3.0.0"
adk-agent = "3.0.0"
adk-rust = "3.0.0"
tokio = { version = "1", features = ["full"] }
anyhow = "1.0"
image = "0.25" # only for the vision example
```

For hardware acceleration, add feature flags:

```toml
# macOS with Apple Silicon
adk-mistralrs = { version = "3.0.0", features = ["metal"] }

# NVIDIA GPU (requires CUDA toolkit)
adk-mistralrs = { version = "3.0.0", features = ["cuda"] }
```

For MCP servers as agent tools ([MCP Tools](#mcp-tools)), add the `mcp` feature:

```toml
adk-mistralrs = { version = "3.0.0", features = ["mcp"] }
```

The umbrella crate re-exports the same API as `adk_rust::mistralrs` behind its `mistralrs`
feature, so `adk-rust = { version = "3.0.0", features = ["mistralrs"] }` can replace the
`adk-mistralrs` line when no GPU feature is needed.

---

## Step 2: Basic Example

Load a model from HuggingFace and run it locally:

```rust
use adk_agent::LlmAgentBuilder;
use adk_mistralrs::{Llm, MistralRsConfig, MistralRsModel, ModelSource};
use adk_rust::Launcher;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Load model from HuggingFace (downloads on first run)
    let config = MistralRsConfig::builder()
        .model_source(ModelSource::huggingface("microsoft/Phi-3.5-mini-instruct"))
        .build();

    println!("Loading model (this may take a while on first run)...");
    let model = MistralRsModel::new(config).await?;
    println!("Model loaded: {}", model.name());

    // Create agent
    let agent = LlmAgentBuilder::new("local_assistant")
        .description("Local AI assistant powered by mistral.rs")
        .instruction("You are a helpful assistant running locally. Be concise.")
        .model(Arc::new(model))
        .build()?;

    // Run interactive chat
    Launcher::new(Arc::new(agent)).run().await?;

    Ok(())
}
```

The first run downloads the model from the Hugging Face Hub into the local Hugging Face cache;
later runs load it from the cache.

---

## Step 3: Give the Model Tools

`MistralRsModel`, `MistralRsVisionModel` and `MistralRsAdapterModel` declare the request's tools
to the model and turn the tool calls in its replies into `Part::FunctionCall`s, so an
`LlmAgent` runs tools on a local model as on a hosted one, through the governed tool path:
tool policies, confirmations and the governance kill switch apply.

```rust
use adk_agent::LlmAgentBuilder;
use adk_mistralrs::{MistralRsConfig, MistralRsModel, ModelSource};
use adk_rust::Launcher;
use adk_tool::FunctionTool;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Serialize, JsonSchema)]
struct City {
    city: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = MistralRsConfig::builder()
        .model_source(ModelSource::huggingface_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf"))
        .enable_thinking(false)
        .build();
    let model = MistralRsModel::new(config).await?;

    let weather = FunctionTool::new("get_weather", "Returns today's weather for a city.", |_ctx, args| async move {
        Ok(json!({ "city": args["city"], "forecast": "rainy", "temperature_c": 17 }))
    })
    .with_parameters_schema::<City>();

    let agent = LlmAgentBuilder::new("weather")
        .instruction("Always call get_weather first, then answer with the temperature it returns.")
        .model(Arc::new(model))
        .tool(Arc::new(weather))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

This example also needs `adk-tool = "3.0.0"`, `schemars = "1"`, `serde` and `serde_json`.

| Behaviour | Detail |
|-----------|--------|
| History | Earlier calls go back as the assistant message's `tool_calls`, and results as `tool` messages with the call's ID |
| Replies | Each tool call, parallel calls included, becomes a `Part::FunctionCall` with mistral.rs's call ID |
| Malformed arguments | The call is kept with `adk_core::invalid_tool_arguments`; the agent answers it with an error instead of running the tool |
| Finish | A tool-call turn finishes with `FinishReason::Stop` and `turn_complete: false` |
| Streaming | Partial responses for text and thinking deltas, then one non-partial response with the whole content, the tool calls, the finish reason and the usage |
| Errors | An engine error is an `AdkError` with a `model.mistralrs.*` code; a stream that closes early ends with `model.mistralrs.unfinished_stream` |

The model's chat template must render tools, as Qwen 3's does. `adk-core` has no tool-choice
setting, so the model chooses whether to call a tool.

The request's `GenerateContentConfig` applies: `temperature`, `top_p`, `top_k`,
`max_output_tokens`, `stop_sequences` and the penalties set sampling (the config builder's values
are the defaults). `response_schema` is not sent: the prompt asks for the format and the caller
validates the reply. `seed`, `top_logprobs` and `response_modalities` fail the request with
`model.unsupported_config`.

### MCP Tools

MCP servers reach a local model as `adk-tool` `McpToolset`s on the agent, never through
mistral.rs's own MCP client, which would run tools inside the inference engine where no tool
policy, confirmation or audit sees them. With the `mcp` feature, `McpClientConfig::connect`
connects stdio and Streamable HTTP servers:

```rust
use adk_agent::LlmAgentBuilder;
use adk_mistralrs::{McpClientConfig, McpServerConfig, MistralRsModel};
use std::sync::Arc;

async fn agent(model: MistralRsModel) -> anyhow::Result<adk_agent::LlmAgent> {
    let toolsets = McpClientConfig::with_server(
        McpServerConfig::http("search", "https://mcp.example.com/mcp")
            .with_allowed_tools(vec!["search".to_string()]),
    )
    .connect()
    .await?;

    let mut builder = LlmAgentBuilder::new("researcher").model(Arc::new(model));
    for toolset in toolsets {
        builder = builder.toolset(toolset);
    }
    Ok(builder.build()?)
}
```

Each toolset is named after its server, so its tools report the origin `mcp:<name>` that tool
policies and approvals bind to.

---

## Step 4: Reduce Memory with Quantization

Large models need lots of RAM. Use ISQ (In-Situ Quantization) to reduce memory:

```rust
use adk_agent::LlmAgentBuilder;
use adk_mistralrs::{Llm, MistralRsConfig, MistralRsModel, ModelSource, QuantizationLevel};
use adk_rust::Launcher;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Load model with 4-bit quantization for reduced memory
    let config = MistralRsConfig::builder()
        .model_source(ModelSource::huggingface("microsoft/Phi-3.5-mini-instruct"))
        .isq(QuantizationLevel::Q4_0) // 4-bit quantization
        .paged_attention(true) // Memory-efficient attention
        .build();

    println!("Loading quantized model...");
    let model = MistralRsModel::new(config).await?;
    println!("Model loaded: {}", model.name());

    let agent = LlmAgentBuilder::new("quantized_assistant")
        .instruction("You are a helpful assistant. Be concise.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;

    Ok(())
}
```

`QuantizationLevel` has `Q4_0`, `Q4_1`, `Q5_0`, `Q5_1`, `Q8_0`, `Q8_1`, and the K-quants
`Q2K`, `Q3K`, `Q4K`, `Q5K`, and `Q6K`; fewer bits use less memory at some cost in quality.

---

## Step 5: LoRA Adapters (Fine-Tuned Models)

Load models with LoRA adapters for specialized tasks:

```rust
use adk_agent::LlmAgentBuilder;
use adk_mistralrs::{AdapterConfig, Llm, MistralRsAdapterModel, MistralRsConfig, ModelSource};
use adk_rust::Launcher;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Load base model with LoRA adapter
    let config = MistralRsConfig::builder()
        .model_source(ModelSource::huggingface("meta-llama/Llama-3.2-3B-Instruct"))
        .adapter(AdapterConfig::lora("username/my-lora-adapter"))
        .build();

    println!("Loading model with LoRA adapter...");
    let model = MistralRsAdapterModel::new(config).await?;
    println!("Model loaded: {}", model.name());
    println!("Available adapters: {:?}", model.available_adapters());

    let agent = LlmAgentBuilder::new("lora_assistant")
        .instruction("You are a helpful assistant with specialized knowledge.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;

    Ok(())
}
```

Swap the active adapter at runtime without reloading the base model:

```rust
use adk_mistralrs::MistralRsAdapterModel;

async fn swap(model: &MistralRsAdapterModel) -> anyhow::Result<()> {
    model.swap_adapter("another-adapter").await?;
    Ok(())
}
```

---

## Step 6: Vision Models (Image Understanding)

Process images with vision-language models:

```rust
use adk_mistralrs::{Llm, MistralRsConfig, MistralRsVisionModel, ModelSource};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = MistralRsConfig::builder()
        .model_source(ModelSource::huggingface("microsoft/Phi-3.5-vision-instruct"))
        .build();

    println!("Loading vision model...");
    let model = MistralRsVisionModel::new(config).await?;
    println!("Model loaded: {}", model.name());

    // Analyze an image
    let image = image::open("photo.jpg")?;
    let description = model.generate_with_image("Describe this image.", vec![image]).await?;
    println!("{description}");

    Ok(())
}
```

For regions in source pixels, verified weights and the governed vision tools, use the model as
an `adk-vision` describer: see [Local Describer](../vision/local-describer.md).

---

## Step 7: Multi-Model Serving

Serve multiple models from a single instance:

```rust
use adk_mistralrs::{MistralRsConfig, MistralRsMultiModel, ModelSource};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let multi = MistralRsMultiModel::new();

    // Add models
    let phi_config = MistralRsConfig::builder()
        .model_source(ModelSource::huggingface("microsoft/Phi-3.5-mini-instruct"))
        .build();
    multi.add_model("phi", phi_config).await?;

    let gemma_config = MistralRsConfig::builder()
        .model_source(ModelSource::huggingface("google/gemma-2-2b-it"))
        .build();
    multi.add_model("gemma", gemma_config).await?;

    // Set default and route requests
    multi.set_default("phi").await?;
    println!("Available models: {:?}", multi.model_names().await);

    // `multi.generate_with_model(Some("gemma"), request, false)` routes one request;
    // as an `Llm`, the multi-model serves the default.

    Ok(())
}
```

---

## Model Sources

```rust
use adk_mistralrs::ModelSource;

fn sources() -> [ModelSource; 5] {
    [
        // Hugging Face Hub (downloaded on first use)
        ModelSource::huggingface("microsoft/Phi-3.5-mini-instruct"),
        // A local model directory
        ModelSource::local("/path/to/model"),
        // A GGUF file in a Hugging Face repository
        ModelSource::huggingface_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf"),
        // A local GGUF file
        ModelSource::gguf("/path/to/model.Q4_K_M.gguf"),
        // A UQFF file
        ModelSource::uqff("/path/to/model.uqff"),
    ]
}
```

A GGUF source loads through mistral.rs's GGUF loader, with the tokenizer and chat template from
the file's metadata; ISQ does not apply to it.

---

## Devices and Layer Splitting

| `DeviceConfig` | Placement |
|----------------|-----------|
| `Device::Auto` (default) | The build's best device, layers placed by free memory |
| `Device::Cpu` | Every layer on the CPU, also in a GPU build |
| `Device::Cuda(0)` | Every layer on CUDA device 0; needs `cuda` |
| `Device::Metal` | Every layer on the Metal device; needs `metal` |
| `DeviceConfig::multi_gpu(ranges)` | Each range's layers on its device, in order from layer 0; layers after the last GPU range run on the CPU |

```rust
use adk_mistralrs::{Device, DeviceConfig, LayerDeviceRange, MistralRsConfig, ModelSource};

fn split() -> MistralRsConfig {
    MistralRsConfig::builder()
        .model_source(ModelSource::huggingface("meta-llama/Llama-3.1-8B-Instruct"))
        .device(DeviceConfig::multi_gpu(vec![
            LayerDeviceRange::new(0, 16, Device::Cuda(0)),
            LayerDeviceRange::new(16, 32, Device::Cuda(1)),
        ]))
        .build()
}
```

Loading fails with an error naming the broken rule when ranges are empty, overlap, leave a gap,
start after layer 0, mix CUDA and Metal, put a GPU range after a CPU range, or end past the
model's last layer, which is read from its `config.json` or GGUF metadata. It also fails for a
device the build lacks, and for `Device::Cuda(n)` with `n > 0` as the only device, because
mistral.rs 0.8.1 loads a single-GPU model on CUDA 0: select the GPU with
`CUDA_VISIBLE_DEVICES`. `num_ctx` sets the sequence length `Device::Auto` plans memory for and
the PagedAttention KV-cache size; mistral.rs 0.8.1 has no setting that caps a model's context.

---

## Models

Any model ID the mistral.rs 0.8 engine supports can be loaded. The examples on this page use:

| Model | Use |
|-------|-----|
| `microsoft/Phi-3.5-mini-instruct` | Text |
| `microsoft/Phi-3.5-vision-instruct` | Vision and text |
| `google/gemma-2-2b-it` | Text |
| `meta-llama/Llama-3.2-3B-Instruct` | Text, base for LoRA adapters |

Every mistral.rs model runs in this process, so its `Llm::data_locality()` is `InProcess`: a
guardrail that gates what leaves the machine passes its requests through. See
[Data locality](providers.md#data-locality).

---

## Hardware Acceleration

### macOS (Apple Silicon)

```toml
adk-mistralrs = { version = "3.0.0", features = ["metal"] }
```

`metal` builds mistral.rs with Metal support for Apple Silicon.

### NVIDIA GPU

```toml
adk-mistralrs = { version = "3.0.0", features = ["cuda"] }
```

`cuda` needs the CUDA toolkit installed. `flash-attn`, `cudnn`, `nccl`, `mkl`, and
`accelerate` are also available.

### CPU Only

No features needed - CPU is the default.

---

## Validate the Crate

```bash
cargo build -p adk-mistralrs
cargo build -p adk-mistralrs --features metal

# Real inference on Qwen/Qwen3-0.6B-GGUF (downloads 640 MB): replies, streaming, tool calls
# through an LlmAgent, and an MCP tool on the governed path
cargo nextest run -p adk-mistralrs --features mcp --test inference_tests --run-ignored all --no-capture
```

---

## Troubleshooting

| Symptom | Fix |
|---------|-----|
| Out of memory | Quantize with `.isq(QuantizationLevel::Q4_0)` and enable `.paged_attention(true)` on the config builder |
| Slow first load | The first run downloads the model; later runs load it from the cache |
| Model not found | Check the Hugging Face model ID, and the network connection for the first download |

---

## Related

- [Model Providers](providers.md) - Cloud LLM providers
- [Ollama](ollama.md) - Alternative local model server
- [LlmAgent](../agents/llm-agent.md) - Using models with agents

---

**Previous**: [← Ollama (Local)](ollama.md) | **Next**: [Function Tools →](../tools/function-tools.md)
