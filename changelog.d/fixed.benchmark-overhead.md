- **`cargo adk bench` measures the same overhead for every framework** (`adk-bench`, `cargo-adk`):
  the LangGraph and Gemini SDK harnesses time each model call and leave it out, and call the model
  `--model` names; the time a streamed response takes to arrive counts as model time for ADK-Rust
  too. The June 2026 comparison in the README, whose LangGraph overhead included the model's
  response time, is withdrawn.
