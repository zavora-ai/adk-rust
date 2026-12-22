- **`#[tool]` explains a signature it cannot use** (`adk-rust-macros`): a function that is not
  `async`, takes more than one arguments value, takes the `ToolContext` last, or does not return
  `Result<serde_json::Value, AdkError>` gets an error at that part of the signature that says what
  to write, instead of type errors from the generated code.
