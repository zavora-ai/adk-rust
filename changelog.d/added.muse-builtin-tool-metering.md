- **Muse built-in tools are metered** (`adk-model`): web search at $2.50 per 1,000 queries, and
  `code_interpreter` at $0 until Meta's pilot ends at 23:59 UTC on 2027-01-15, recorded with
  `PricingCatalog::with_builtin_tool_fee_until` and read back with `builtin_tool_fee_ends`. A
  spend hold counts `max_tool_calls` from `extensions["muse"]` and `extensions["openai"]`, and a
  zero-fee or client-executed built-in tool (computer use) no longer leaves a call unbounded.
  `ModelCapabilities` gains `web_search`, `code_execution` and `computer_use`, which the Muse
  rows mark as supported on Responses.
- **Muse realtime transcription options** (`adk-model`, feature `muse-realtime`):
  `AsrEncoding::OggOpus`, `RealtimeAsrOptions::with_partial_mode` (`AsrPartialMode`),
  `with_speaker_label_emission` (`AsrSpeakerLabelEmission`) and `with_audio_progress`.
