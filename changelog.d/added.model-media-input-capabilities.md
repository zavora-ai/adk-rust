- **Audio and video input in the capability rows** (`adk-model`): `ModelCapabilities` gains
  `audio_input` and `video_input`, `Supported` on `gpt-6.3-astra` and `Unsupported` on the
  other GPT-6 models. `OpenAIResponsesClient` refuses an audio or video part before sending
  to a model whose row says `Unsupported`, with `model.openai_responses.audio_input_unsupported`
  or `model.openai_responses.video_input_unsupported`.
