- **Gemini Interactions video blocks and modalities** (`adk-gemini`, feature `interactions`):
  `Content::video_uri` infers the MIME type from the URI's extension (`video/mp4` for any other
  URI, YouTube included), which Vertex AI requires, and `Content::video_uri_with_mime` sets it.
  A usage entry for a modality `ResponseModality` does not name is skipped, with one warning
  per process, and kept in `Usage::raw` instead of failing the interaction. The Interactions examples use
  `Model::gemini_helium()`.
