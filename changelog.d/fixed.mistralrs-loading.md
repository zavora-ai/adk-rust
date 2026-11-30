- **mistral.rs loading does what its configuration says** (`adk-mistralrs`):
  - GGUF sources load through mistral.rs's GGUF loader instead of the safetensors one, so
    `MistralRsModel::from_gguf` and `adk-rust --provider mistralrs --model <file>.gguf` work.
  - `Device::Cpu` forces the CPU in a GPU build, `Device::Cuda` and `Device::Metal` fail when
    the build lacks the device, and `dtype` applies.
  - `num_ctx` sets the memory plan of automatic placement and the PagedAttention KV-cache size,
    instead of the number of concurrent sequences.
  - The embedding model examples use `google/embeddinggemma-300m`, which exists on the Hub.
