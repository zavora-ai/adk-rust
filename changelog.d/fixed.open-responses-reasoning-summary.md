- **Open Responses mode accepts reasoning items that omit `summary`** (`adk-model`).
  The HTTP client supplies an empty array for missing summaries in JSON responses
  and server-sent events. Standard mode keeps its existing validation.
