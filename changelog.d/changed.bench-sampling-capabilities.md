- **`cargo adk bench` sends only the sampling parameters the model takes** (`adk-bench`,
  `cargo-adk`): `InstrumentedLlm::with_provider` makes the wrapped model's capability row decide,
  and the bench runner names `gemini`, so `gemini-helium`, the default, and `gemini-3.8-flash`
  are sent the seed without `temperature` or `top_p`. Every call of a default run failed with
  `model.gemini.sampling_unsupported`. A model without a row is still sent all three.
