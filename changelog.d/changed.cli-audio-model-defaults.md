- **The CLI's and `GeminiStt`'s model defaults follow the catalog** (`adk-cli`, `adk-audio`):
  - An agent added through `adk-rust up` starts on `catalog::OPENAI_DEFAULT` (`gpt-6.2-sol`,
    the same $2 / $10 per million tokens as `gpt-6.1-sol`) and `catalog::GEMINI_DEFAULT`
    (`gemini-helium`, $1.50 / $7.50 against `gemini-3.8-flash`'s $0.75 / $3.75 until
    2026-12-31 and equal from 2027-01-01).
  - `adk-rust vision run describe --backend gemini` defaults to `catalog::GEMINI_ECONOMY`
    (`gemini-3.5-flash-lite`, $0.30 / $2.50) in place of the deprecated `gemini-3.7-flash`,
    which Google routes to `gemini-3.8-flash`.
  - `GeminiStt` transcribes with `gemini-helium`, `catalog::GEMINI_TRANSCRIPTION_DEFAULT`, in
    place of `gemini-3.8-flash`, at the prices above; `with_model` keeps another model.
