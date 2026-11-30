- **Layer ranges across GPUs, and GGUF from the Hugging Face Hub** (`adk-mistralrs`):
  `DeviceConfig` layer ranges map onto mistral.rs's device mapping, and model loading rejects
  ranges that are empty, overlap, leave a gap, mix CUDA and Metal, or end past the model's last
  layer (read from `config.json` or GGUF metadata). `DeviceConfig::validate` runs the checks that
  need no model. `ModelSource::huggingface_gguf` and `MistralRsModel::from_hf_gguf` load a GGUF
  file from a Hub repository.
