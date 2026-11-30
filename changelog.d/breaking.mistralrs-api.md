- **`adk-mistralrs` conversion and configuration API** (`adk-mistralrs`):
  - `convert::tools_to_mistralrs` takes `&adk_core::ToolDeclarations` and returns
    `Vec<mistralrs::Tool>`; `convert::content_to_message` and the `extract_tool_*` helpers are
    removed.
  - `ModelSource` has a `HuggingFaceGguf` variant, `MistralRsConfig` has `max_num_seqs` and
    `enable_thinking`, and `McpServerConfig` has `allowed_tools`, so exhaustive matches and
    struct literals need updating.
  - A `DeviceConfig` with a `device_map`, a `Device::Cuda` or `Device::Metal` the build lacks,
    `Device::Cuda(n)` with `n > 0` as the only device, or PagedAttention on the CPU now fails to
    load instead of being ignored; ISQ on a GGUF source fails instead of being ignored.
  - `MistralRsVisionModel`, `MistralRsAdapterModel` and `MistralRsEmbeddingModel` reject GGUF
    sources.
  - Deprecated: `MistralRsConfig::mcp_config` and `mcp_client`, `DeviceConfig::device_map` and
    `with_map`, `McpServerSource::WebSocket`, `McpServerConfig::websocket` and `resources`,
    `McpClientConfig::auto_register_tools`, `tool_timeout_secs`, `max_concurrent_calls` and
    their setters, and `McpToolInfo`.
