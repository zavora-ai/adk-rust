- **`cargo adk new --with-yaml` no longer writes `config: temperature: 0.7`** (`cargo-adk`): the YAML
  agent loader never read the `config` map, and the default Gemini model ignores temperature.
