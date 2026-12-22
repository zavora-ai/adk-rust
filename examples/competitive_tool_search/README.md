# Tool Search and Interruption Detection Example

Validation example for `ToolSearchConfig` filtering and the `InterruptionDetection` type.

## What This Shows

- **`ToolSearchConfig`** — regex-based tool filtering for the Anthropic provider
- **`InterruptionDetection`** — the default, equality and serialized form of its two values. No session reads the setting yet; turn detection (`VadConfig`) decides an interruption

## Prerequisites

- **Rust 1.95+** (edition 2024)
- No API key required

## Run

```bash
cargo run --manifest-path examples/competitive_tool_search/Cargo.toml
```
