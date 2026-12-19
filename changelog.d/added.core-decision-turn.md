- **Typed decision turns with validator-driven repair** (`adk-core`): `DecisionTurn<T>` asks
  any `Llm` for one structured value of `T` matching a JSON Schema — `schemars::schema_for!(T)`
  or one written by hand — with images in as `Part::InlineData`, no tools and no forced
  `tool_choice`. A reply that does not deserialize, or that the caller's validator rejects, is
  repaired with the validator's message at most `with_repair_budget` times. The result is a
  `Receipted<T>` carrying one `Receipt` per call, the repairs made and whether it was replayed;
  `DecisionTurn::input_digest` identifies the turn's input before any call.
