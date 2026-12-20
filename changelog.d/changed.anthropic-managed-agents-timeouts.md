- **`ManagedAgentsClient` timeouts** (`adk-anthropic`): non-streaming calls give up after 600
  seconds (`with_request_timeout` sets another) and every call after 60 seconds without a
  connection; 3.0 waited without limit. Event streams keep their per-read `with_sse_timeout`.
