- **Video input on `OpenAIResponsesClient`** (`adk-model`): a video `FileData` part with a
  Files API ID becomes an `input_video_reference` read by the hosted `video_read` tool, which
  the request gains unless it declares one. Its `video_metadata_call` and `video_read_call`
  items replay in order. Inline video and video URLs fail with
  `model.openai_responses.video_upload_required` before sending.
