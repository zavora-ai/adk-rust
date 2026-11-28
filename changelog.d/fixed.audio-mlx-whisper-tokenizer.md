- **MLX Whisper tokenizer fallback when `tokenizer.json` is absent** (`adk-audio`, feature
  `mlx`; fixes #1548): `MlxSttProvider` now uses `tokenizer.json` in the model directory when
  present and otherwise downloads only `tokenizer.json` from the matching `openai/whisper-*`
  Hugging Face repository based on `config.json` `n_vocab`, unblocking the default
  `mlx-community/whisper-large-v3-turbo` checkpoint.
