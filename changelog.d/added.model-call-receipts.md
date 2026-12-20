- **Receipts for every metered model call** (`adk-core`, `adk-runner`): `Receipt` records
  the requested and served model, the tier served, usage by modality (`ModalityUsage`:
  text, image, audio and video input, text and audio output, reasoning, cache reads, short
  and long cache writes), cost in micro-USD, the provider request id, the prompt-cache
  diagnostics a request asked for (`cache_diagnostics`), a SHA-256 digest of the canonical
  request with its media, and the acting agent. `ModelCallScope` attaches it
  to the turn-complete response at `provider_metadata["adk"]["receipt"]` and stores it in
  each `ReceiptSink` — set with `Runner::builder().receipt_sink`,
  `RunConfig::builder().receipt_sink` or `ModelCallScope::with_receipt_sink`;
  `InMemoryReceiptSink` keeps them in memory. Model clients report the provider's echo
  (served model, tier, request id, cache diagnostics) with `ProviderEcho`: OpenAI Responses
  and Chat Completions, the OpenAI-compatible presets, Mistral, Anthropic, Gemini
  (`generateContent` and Interactions), DeepSeek, Muse and Groq record the response or
  message id as the request id, and OpenAI (`service_tier`), Mistral (`usage.service_tier`)
  and Anthropic (`usage.speed`) the tier served.
