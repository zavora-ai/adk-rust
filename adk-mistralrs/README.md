# adk-mistralrs

Native [mistral.rs](https://github.com/EricLBuehler/mistral.rs) integration for ADK-Rust: local
LLM inference inside your process, without a separate server such as Ollama.

[![Crates.io](https://img.shields.io/crates/v/adk-mistralrs.svg)](https://crates.io/crates/adk-mistralrs)
[![Documentation](https://docs.rs/adk-mistralrs/badge.svg)](https://docs.rs/adk-mistralrs)
[![License](https://img.shields.io/crates/l/adk-mistralrs.svg)](../LICENSE)

> **Stability:** Beta — real-model inference runs in the nightly tier (`mistralrs-inference`), not on pull requests. See
> [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

The crate uses mistral.rs 0.8 from crates.io, whose loaders cover Gemma 4, Qwen 3.5, Voxtral,
Llama 4, GPT-OSS, and the other architectures listed under [Supported models](#supported-models).

## Installation

```toml
[dependencies]
adk-mistralrs = "3.1.0"
```

> **Note:** On Rust 1.95 to 1.99, a project on edition 2021 or earlier resolves a pre-release of
> `smallvec` that needs Rust 1.100. Use edition 2024, or pin the earlier one:
> `cargo update -p smallvec@2.0.0-rc.2 --precise 2.0.0-beta.4`.

The `adk-rust` umbrella re-exports the crate as `adk_rust::mistralrs` under its `mistralrs`
feature, which no tier enables because of the build weight:

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["mistralrs"] }
```

### Feature flags

No feature is enabled by default, so the default build runs on the CPU.

| Feature | Enables |
|---------|---------|
| `metal` | Apple Metal acceleration |
| `accelerate` | Apple Accelerate framework |
| `cuda` | NVIDIA CUDA acceleration |
| `cudnn` | cuDNN acceleration |
| `flash-attn` | Flash Attention (implies `cuda`) |
| `nccl` | Multi-GPU through NCCL (implies `cuda`) |
| `mkl` | Intel MKL acceleration |
| `ring` | Ring distributed backend |
| `mcp` | `McpClientConfig::connect`: MCP servers as governed `adk-tool` toolsets |
| `reqwest` | Image loading from URLs (`image_from_url`, `image_from_url_async`) |
| `bench-inference` | Inference benchmarks that download models |

```toml
# macOS with Metal
adk-mistralrs = { version = "3.1.0", features = ["metal"] }

# NVIDIA GPU with CUDA
adk-mistralrs = { version = "3.1.0", features = ["cuda"] }
```

## Features

- **In-process inference** — mistral.rs runs inside the application; no daemon
- **Tool calling** — through the ADK `Llm` interface, streamed or not; an `LlmAgent` runs the
  calls on the governed tool path
- **MCP tools** — `McpClientConfig::connect` (feature `mcp`) connects MCP servers as `adk-tool`
  toolsets for the agent
- **GGUF and safetensors** — from the Hugging Face Hub or local files
- **ISQ (in-situ quantization)** — quantize safetensors weights while loading
- **PagedAttention** — memory-efficient attention for long contexts
- **Devices** — CPU, CUDA, and Metal, and layer ranges split across GPUs
- **Multimodal** — vision, speech, image generation, and embedding models
- **LoRA and X-LoRA** — adapters with runtime swapping
- **UQFF** — load pre-quantized models

`MistralRsModel`, `MistralRsAdapterModel`, `MistralRsVisionModel`, and `MistralRsMultiModel`
implement `adk_core::Llm`, so they work with `LlmAgent` and the runner.

## Quick start

<!-- ignore: adk-mistralrs is outside the adk-rust `full` tier -->
```rust,ignore
use adk_core::{Content, Llm, LlmRequest};
use adk_mistralrs::MistralRsModel;
use futures::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Downloads the 640 MB GGUF file to the Hugging Face cache on first use.
    let model = MistralRsModel::from_hf_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf").await?;

    let request = LlmRequest::new(
        "Qwen/Qwen3-0.6B",
        vec![Content::new("user").with_text("Name one planet in a short sentence.")],
    );
    let mut responses = model.generate_content(request, false).await?;
    while let Some(response) = responses.next().await {
        if let Some(content) = response?.content {
            for part in &content.parts {
                if let Some(text) = part.text() {
                    print!("{text}");
                }
            }
        }
    }
    println!();
    Ok(())
}
```

## Loading models

| Source | Constructor | Loader |
|--------|-------------|--------|
| Hugging Face model ID | `MistralRsModel::from_hf`, `ModelSource::huggingface` | safetensors |
| Local model directory | `ModelSource::local` | safetensors |
| GGUF file in a Hugging Face repository | `MistralRsModel::from_hf_gguf`, `ModelSource::huggingface_gguf` | GGUF |
| Local GGUF file | `MistralRsModel::from_gguf`, `ModelSource::gguf` | GGUF |
| UQFF files in a Hugging Face repository | `MistralRsModel::from_uqff` | UQFF |

A GGUF model takes its tokenizer and chat template from the file's metadata unless
`tokenizer_path` or `chat_template` name others. ISQ does not apply to a GGUF model, which is
already quantized, so a GGUF source with `isq` fails to load.

<!-- ignore: adk-mistralrs is outside the adk-rust `full` tier -->
```rust,ignore
use adk_mistralrs::{MistralRsConfig, MistralRsModel, ModelSource, QuantizationLevel};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // A GGUF file from the Hugging Face Hub, and the same file loaded from disk.
    let hub = MistralRsModel::from_hf_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf").await?;
    let local = MistralRsModel::from_gguf("/models/Qwen3-0.6B-Q8_0.gguf").await?;

    // Pre-quantized UQFF files from a Hugging Face repository.
    let uqff = MistralRsModel::from_uqff(
        "EricB/Phi-3.5-mini-instruct-UQFF",
        vec!["phi3.5-mini-instruct-q8_0.uqff".into()],
    )
    .await?;

    // In-situ quantization and PagedAttention.
    let config = MistralRsConfig::builder()
        .model_source(ModelSource::huggingface("Qwen/Qwen3-4B"))
        .isq(QuantizationLevel::Q4K)
        .paged_attention(true)
        .build();
    let quantized = MistralRsModel::new(config).await?;

    let _ = (hub, local, uqff, quantized);
    Ok(())
}
```

## Tool calling

A mistral.rs model takes tools the way every ADK-Rust model does: put them on an `LlmAgent`.

<!-- ignore: adk-mistralrs is outside the adk-rust `full` tier -->
```rust,ignore
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_mistralrs::{MistralRsConfig, MistralRsModel, ModelSource};
use adk_tool::FunctionTool;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::json;

#[derive(Serialize, JsonSchema)]
struct City {
    city: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = MistralRsModel::new(
        MistralRsConfig::builder()
            .model_source(ModelSource::huggingface_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf"))
            .enable_thinking(false)
            .build(),
    )
    .await?;
    let weather = FunctionTool::new("get_weather", "Returns today's weather for a city.", |_ctx, args| async move {
        Ok(json!({ "city": args["city"], "forecast": "rainy", "temperature_c": 17 }))
    })
    .with_parameters_schema::<City>();

    let agent = LlmAgentBuilder::new("assistant")
        .model(Arc::new(model))
        .instruction("Always call get_weather first, then answer with the temperature it returns.")
        .tool(Arc::new(weather))
        .build()?;
    // Run the agent through a `Runner`.
    let _ = agent;
    Ok(())
}
```

| Step | What the crate does |
|------|---------------------|
| Request | Declares the request's tools to mistral.rs with their JSON Schemas, with automatic tool choice (`adk-core` has no tool-choice setting) |
| History | Sends earlier function calls as the assistant message's `tool_calls`, and function responses as `tool` messages with the call's ID and the function's name |
| Reply | Turns each tool call, parallel calls included, into a `Part::FunctionCall` with mistral.rs's call ID and the arguments parsed as JSON |
| Malformed arguments | Keeps the call with `adk_core::invalid_tool_arguments`, so the agent answers it with an error instead of running the tool |
| Finish | A tool-call turn finishes with `FinishReason::Stop` and `turn_complete: false`, as the other Chat Completions providers report it |

The model's chat template must render tools (Qwen 3's does), and the model must emit tool
calls in a format mistral.rs parses. The agent runs every call through `adk_core::authorize_tool_call`, so tool policies,
confirmations and the governance kill switch apply as they do on hosted models.

### Streaming

A streamed turn yields partial responses for the text and thinking deltas, then one non-partial
response with the whole content, the tool calls, the finish reason and the token usage, marked
`content_complete`. An engine error ends the stream with an `AdkError` whose code starts with
`model.mistralrs.`, and a stream that closes before its final chunk ends with
`model.mistralrs.unfinished_stream`.

### Generation settings

| `GenerateContentConfig` | mistral.rs |
|-------------------------|------------|
| `temperature`, `top_p`, `top_k` | Sampling; without any of them decoding is greedy. `MistralRsConfig` values are the defaults |
| `max_output_tokens` | Token limit; `MistralRsConfig::max_tokens` is the default |
| `stop_sequences`, `frequency_penalty`, `presence_penalty` | Stop strings and penalties |
| `response_schema` | Not sent: mistral.rs 0.8.1's schema constraint keeps generating end tokens after the JSON on models whose tokenizer and chat template name different end tokens (Qwen 3 GGUF) |
| `seed`, `top_logprobs`, `response_modalities` | Rejected with `model.unsupported_config` |
| `effort` | Ignored; `MistralRsConfig::enable_thinking` turns a template's thinking mode on or off |

Reasoning that mistral.rs returns separately (`reasoning_content`) becomes `Part::Thinking`.

## MCP tools

MCP tools reach a local model as `adk-tool` `McpToolset`s on the agent, so every call goes
through the governed tool path. mistral.rs's own MCP client is not used: it runs tools inside
the inference engine, where tool policies, confirmations, the kill switch and audit cannot see
the call. With the `mcp` feature, `McpClientConfig::connect` builds the toolsets:

<!-- ignore: adk-mistralrs is outside the adk-rust `full` tier -->
```rust,ignore
use std::sync::Arc;

use adk_agent::LlmAgentBuilder;
use adk_mistralrs::{McpClientConfig, McpServerConfig, MistralRsModel};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = MistralRsModel::from_hf_gguf("Qwen/Qwen3-0.6B-GGUF", "Qwen3-0.6B-Q8_0.gguf").await?;
    let toolsets = McpClientConfig::new()
        .add_server(
            McpServerConfig::process("filesystem", "mcp-server-filesystem")
                .with_args(vec!["/srv/docs".to_string()])
                .with_allowed_tools(vec!["read_file".to_string()]),
        )
        .add_server(McpServerConfig::http("search", "https://mcp.example.com/mcp").with_bearer_token("token"))
        .connect()
        .await?;

    let mut agent = LlmAgentBuilder::new("assistant").model(Arc::new(model));
    for toolset in toolsets {
        agent = agent.toolset(toolset);
    }
    let _agent = agent.build()?;
    Ok(())
}
```

| `McpServerConfig` | Effect |
|-------------------|--------|
| `Process` source | Starts the command with its arguments, working directory and environment, and speaks MCP over stdio |
| `Http` source | Streamable HTTP with the source's headers and timeout (30 seconds by default) |
| `name` | The toolset's name; its tools report the origin `mcp:<name>`, which policies and approvals bind to |
| `allowed_tools` | The only tools the model sees |
| `tool_prefix` | Tool names become `<prefix>_<name>` |
| `bearer_token` | `Authorization: Bearer` for a Streamable HTTP server |
| `enabled: false` | The server is not connected |

`McpServerSource::WebSocket`, `McpClientConfig::auto_register_tools`, `tool_timeout_secs`,
`max_concurrent_calls`, `McpServerConfig::resources`, `McpToolInfo`, and
`MistralRsConfig::mcp_config` and `mcp_client` are deprecated: they only made sense for
mistral.rs's own MCP client. `connect` refuses a WebSocket server; `LlmAgentBuilder::tool_timeout`
bounds tool calls.

## LoRA adapters

<!-- ignore: adk-mistralrs is outside the adk-rust `full` tier -->
```rust,ignore
use adk_mistralrs::{AdapterConfig, MistralRsAdapterModel, MistralRsConfig, ModelSource};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = MistralRsConfig::builder()
        .model_source(ModelSource::huggingface("meta-llama/Llama-3.1-8B-Instruct"))
        .adapter(AdapterConfig::lora_multi(["username/adapter-a", "username/adapter-b"]))
        .build();

    let model = MistralRsAdapterModel::new(config).await?;
    println!("adapters: {:?}", model.available_adapters());
    model.swap_adapter("username/adapter-b").await?;
    Ok(())
}
```

`AdapterConfig::lora(source)` loads one adapter, and `AdapterConfig::xlora(source, ordering)`
an X-LoRA model.

## Multimodal models

<!-- ignore: adk-mistralrs is outside the adk-rust `full` tier -->
```rust,ignore
use adk_mistralrs::{
    DiffusionParams, MistralRsDiffusionModel, MistralRsEmbeddingModel, MistralRsSpeechModel,
    MistralRsVisionModel, image_from_path,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Vision: images go in as `image::DynamicImage` values.
    let vision = MistralRsVisionModel::from_hf("Qwen/Qwen3-VL-4B-Instruct").await?;
    let description =
        vision.generate_with_image("What's in this image?", vec![image_from_path("photo.jpg")?]).await?;
    println!("{description}");

    // Speech: Dia text-to-speech, saved as WAV.
    let speech = MistralRsSpeechModel::from_hf("nari-labs/Dia-1.6B").await?;
    let audio = speech.generate_dialogue("[S1] Hello! How are you? [S2] Doing great, thanks!").await?;
    std::fs::write("dialogue.wav", audio.to_wav_bytes()?)?;

    // Image generation: FLUX needs a GPU with substantial memory.
    let flux = MistralRsDiffusionModel::from_hf("black-forest-labs/FLUX.1-schnell").await?;
    let image = flux.generate_image("A sunset over mountains", DiffusionParams::new().with_size(1024, 1024)).await?;
    println!("image at {:?}", image.file_path);

    // Embeddings.
    let embedder = MistralRsEmbeddingModel::from_hf("google/embeddinggemma-300m").await?;
    let vectors = embedder.embed_batch(["First text", "Second text"]).await?;
    println!("{} vectors", vectors.len());
    Ok(())
}
```

## Multi-model serving

`MistralRsMultiModel` holds several models and routes each request by name; its `Llm`
implementation uses the default model.

<!-- ignore: adk-mistralrs is outside the adk-rust `full` tier -->
```rust,ignore
use adk_core::{Content, LlmRequest};
use adk_mistralrs::{MistralRsConfig, MistralRsMultiModel, ModelSource};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let multi = MistralRsMultiModel::new();
    multi
        .add_model("qwen", MistralRsConfig::builder().model_source(ModelSource::huggingface("Qwen/Qwen3-4B")).build())
        .await?;
    multi.set_default("qwen").await?;

    let request = LlmRequest::new("qwen", vec![Content::new("user").with_text("Hello!")]);
    let _responses = multi.generate_with_model(Some("qwen"), request, false).await?;
    Ok(())
}
```

`MistralRsMultiModel::from_config("models.json")` loads the models listed in a JSON file.

## Devices and layer splitting

| `DeviceConfig` | Placement |
|----------------|-----------|
| `Device::Auto` (default) | The build's best device (Metal with `metal`, CUDA 0 with `cuda`, otherwise the CPU), layers placed by free memory |
| `Device::Cpu` | Every layer on the CPU, also in a GPU build |
| `Device::Cuda(0)` | Every layer on CUDA device 0; needs `cuda` |
| `Device::Metal` | Every layer on the Metal device; needs `metal` |
| `DeviceConfig::multi_gpu(ranges)` | Each range's layers on its device, in order from layer 0; layers after the last GPU range run on the CPU |

Model loading rejects, with an error naming the broken rule, ranges that are empty, overlap,
leave a gap, start after layer 0, mix CUDA and Metal, put a GPU range after a CPU range, or end
past the model's last layer (read from its `config.json` or GGUF metadata). It also rejects a
device the build lacks, and `Device::Cuda(n)` with `n > 0` as the only device: mistral.rs 0.8.1
loads a single-GPU model on CUDA 0, so select the GPU with `CUDA_VISIBLE_DEVICES`.
`DeviceConfig::validate` runs the checks that need no model.

<!-- ignore: adk-mistralrs is outside the adk-rust `full` tier -->
```rust,ignore
use adk_mistralrs::{Device, DeviceConfig, LayerDeviceRange, MistralRsConfig, ModelSource};

fn main() {
    // Split a 32-layer model across two GPUs.
    let config = MistralRsConfig::builder()
        .model_source(ModelSource::huggingface("meta-llama/Llama-3.1-8B-Instruct"))
        .device(DeviceConfig::multi_gpu(vec![
            LayerDeviceRange::new(0, 16, Device::Cuda(0)),
            LayerDeviceRange::new(16, 32, Device::Cuda(1)),
        ]))
        .build();
    assert_eq!(config.device.device_count(), 2);
}
```

## Supported models

These are the loader architectures of mistral.rs 0.8.1, with example models.

### Text models

| Architecture | Example model |
|---|---|
| Mistral | mistralai/Mistral-7B-Instruct-v0.3 |
| Gemma, Gemma2 | google/gemma-2-9b-it |
| Mixtral | mistralai/Mixtral-8x7B-Instruct-v0.1 |
| Llama | meta-llama/Llama-3.1-8B-Instruct |
| Phi2, Phi3, Phi3_5MoE | microsoft/Phi-3.5-MoE-instruct |
| Qwen2, Qwen3, Qwen3Moe, Qwen3Next | Qwen/Qwen3-4B |
| DeepSeekV2, DeepSeekV3 | deepseek-ai/DeepSeek-V3 |
| GLM4, GLM4Moe, GLM4MoeLite | zai-org/GLM-4.7-Flash |
| SmolLm3 | HuggingFaceTB/SmolLM3-3B |
| GraniteMoeHybrid | ibm-granite/granite-4.0-micro |
| GptOss | openai/gpt-oss-20b |
| Starcoder2 | bigcode/starcoder2-7b |

### Multimodal models

| Architecture | Example model | Modalities |
|---|---|---|
| Gemma4 | google/gemma-4-E4B-it | Text, image, audio, video |
| Gemma3, Gemma3n | google/gemma-3n-E4B-it | Text, image (Gemma3n: audio, video) |
| Qwen3_5, Qwen3_5Moe | Qwen/Qwen3.5-27B | Text, image |
| Qwen3VL, Qwen3VLMoE, Qwen2VL, Qwen2_5VL | Qwen/Qwen3-VL-4B-Instruct | Text, image, video |
| Llama4 | meta-llama/Llama-4-Scout-17B-16E-Instruct | Text, image |
| Mistral3 | mistralai/Mistral-Small-3.2-24B-Instruct-2506 | Text, image |
| Voxtral | mistralai/Voxtral-Mini-3B-2507 | Text, audio |
| VLlama | meta-llama/Llama-3.2-11B-Vision-Instruct | Text, image |
| Phi3V, Phi4MM | microsoft/Phi-4-multimodal-instruct | Text, image (Phi4MM: audio) |
| MiniCpmO | openbmb/MiniCPM-o-2_6 | Text, image, audio |
| LLaVA, LLaVANext | llava-hf/llava-v1.6-mistral-7b-hf | Text, image |
| Idefics2, Idefics3 | HuggingFaceM4/Idefics3-8B-Llama3 | Text, image |

### Speech, image generation, and embeddings

| Architecture | Example model |
|---|---|
| Dia (speech) | nari-labs/Dia-1.6B |
| Flux, FluxOffloaded (image generation) | black-forest-labs/FLUX.1-schnell |
| EmbeddingGemma, Qwen3Embedding | google/embeddinggemma-300m |

## Configuration reference

### MistralRsConfig

| Field | Type | Description |
|-------|------|-------------|
| `model_source` | `ModelSource` | `huggingface`, `local`, `gguf`, `huggingface_gguf`, or `uqff` |
| `architecture` | `ModelArchitecture` | `Plain`, `Vision`, `Diffusion`, `Speech`, `Embedding`, `Lora`, `XLora` |
| `dtype` | `DataType` | `F32`, `F16`, `BF16`, `Auto` |
| `device` | `DeviceConfig` | `Device::Auto`, `Cpu`, `Cuda(index)`, `Metal`, or layer ranges |
| `isq` | `Option<IsqConfig>` | In-situ quantization |
| `adapter` | `Option<AdapterConfig>` | LoRA or X-LoRA adapters |
| `temperature`, `top_p`, `top_k`, `max_tokens` | `Option<_>` | Defaults a request's `GenerateContentConfig` overrides |
| `num_ctx` | `Option<usize>` | The sequence length `Device::Auto` plans memory for, and the PagedAttention KV-cache size; mistral.rs 0.8.1 has no setting that caps a model's context |
| `max_num_seqs` | `Option<usize>` | Most sequences the engine runs at once (mistral.rs default 32) |
| `enable_thinking` | `Option<bool>` | Turns a chat template's thinking mode on or off |
| `paged_attention` | `bool` | PagedAttention; needs a GPU |
| `topology_path`, `tokenizer_path`, `chat_template` | `Option<_>` | Topology file, tokenizer, chat template |
| `matformer` | `Option<MatFormerConfig>` | MatFormer slicing |
| `mcp_config`, `mcp_client` | `Option<_>` | Deprecated: no model reads them; see [MCP tools](#mcp-tools) |

### Quantization levels

`QuantizationLevel` has `Q4_0`, `Q4_1`, `Q5_0`, `Q5_1`, `Q8_0`, `Q8_1`, `Q2K`, `Q3K`, `Q4K`,
`Q5K`, and `Q6K`.

## Benchmarks

```bash
# Configuration and conversion benchmarks (no model download)
cargo bench -p adk-mistralrs

# Inference benchmarks (downloads models)
cargo bench -p adk-mistralrs --features bench-inference
```

## Tests

The real-inference tests download `Qwen/Qwen3-0.6B-GGUF` (`Qwen3-0.6B-Q8_0.gguf`, 640 MB) and
run on the CPU:

```bash
cargo nextest run -p adk-mistralrs --features mcp --test inference_tests --run-ignored all --no-capture
```

## Diagnostic logging

The crate logs through `tracing`: `info` for model loading and inference completion with timing,
`debug` for configuration details. Enable it with a subscriber and, for example,
`RUST_LOG=adk_mistralrs=debug`.

## Further reading

- [mistral.rs guide](../docs/official_docs/models/mistralrs.md) in the ADK-Rust documentation

## License

Apache-2.0
