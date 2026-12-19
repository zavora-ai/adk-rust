- **Gemini on Vertex AI reaches the `us` and `eu` multi-region hosts** (`adk-gemini`): a
  `us` or `eu` location now resolves to `aiplatform.us.rep.googleapis.com` or
  `aiplatform.eu.rep.googleapis.com` instead of `{location}-aiplatform.googleapis.com`, which
  answers 404 or 501. `global` and single-region locations keep their hosts, and the Studio
  backend recognises the `.rep` hosts as Vertex AI.
