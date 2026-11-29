- **Stability tiers match the code** (`STABILITY.md`): four crates leave Stable, two join it, and the
  features that carry a lower tier than their crate are listed. Every crate's README, and so
  its crates.io page, opens with its tier, and `scripts/check-stability-labels.sh` keeps the
  labels and `STABILITY.md` in step.
  - `adk-audio`, Stable → Beta: the local ONNX TTS backends are untested, `MlxTtsProvider`
    does not synthesize, and MLX Whisper is new.
  - `adk-mistralrs`, Stable → Beta: no CI job runs real-model inference.
  - `adk-payments`, Stable → Beta: AP2 is `v0.1-alpha` and the ACP extensions a draft;
    `wallet` and its `sqlite`, `postgres` and `redis` stores are Experimental.
  - `adk-bench`, Stable → Experimental: the `tau2` and `bfcl` adapters are placeholders.
  - `adk-gcp`, Beta → Stable: the Vertex backends of session, memory, RAG, eval, code,
    telemetry and artifact consume it, and `adk-tool` exposes its `LroPoller`.
  - `adk-devtools`, Beta → Stable: its tool surface held through 2.0, 2.3 and 3.0.
  - Beta inside Stable crates: `adk-sandbox`'s `sandbox-windows`, `remote-e2b`,
    `remote-daytona` and `remote-modal`, and `adk-code`'s `vertex-sandbox`.
  - Experimental inside Stable crates: `adk-code`'s `embedded-python`, and `adk-tool`'s
    `mcp-server` and `code-embedded-python`.
  - Alpha backends: `adk-memory`'s `redis-memory`, `mongodb-memory` and `neo4j-memory`.
  - `adk-rust`, `adk-cli` and `cargo-adk` stay Stable for their own API; each crate they
    re-export, run or scaffold keeps its own tier.
