- **Long documents embed in several requests** (`adk-rag`, `adk-gemini`): every chunk of a
  document went into one embeddings request, so one of more than 100 chunks failed on Gemini and
  one of more than 2,048 chunks, or 300,000 tokens, failed on OpenAI. Each provider now splits a
  batch by its API's limits and returns the vectors in order.
- **Batches of embeddings work on Vertex AI** (`adk-gemini`, `adk-rag`): `batch_embed_contents`
  answered that Vertex does not support it, so `RagPipeline::ingest` failed there. The Vertex
  backend sends one request per content, which is what the Gemini embedding models take.
