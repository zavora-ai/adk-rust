- **Audio input on `OpenAIResponsesClient`** (`adk-model`): audio parts in user messages and
  in tool results become `input_audio` blocks — a data URL of inline bytes or a Files API ID,
  with the format from the MIME type (`audio/pcm;rate=16000` for PCM). Other formats, audio
  URLs, audio in model turns, data URLs over 50 MiB and more than 64 MiB of audio in one
  request are refused before sending. Inline PCM and WAV audio is counted in
  `UsageMetadata::audio_input_token_count` at the rate card's 1,200 tokens a minute, so
  receipts report it as `input_audio`.
