- **`adk_core::tool_may_overlap`** (`adk-core`): states whether a tool's calls may run beside
  others — read-only, concurrency-safe and in no batch — for code that dispatches tools itself.
  `LlmAgent` and the realtime runners share it.
