- **Output guardrails screen the model's thinking** (`adk-guardrail`, `adk-agent`):
  `PiiRedactor`, `ContentFilter`, `ModelArmor` and every other output guardrail saw only the
  text of a turn, so personal data or a blocked keyword in the model's reasoning reached the
  client and the session. Thinking is now screened in final answers and in turns that call
  tools, streamed or not, through the new `Guardrail::validate_thinking`, which defaults to
  `validate_preamble`. Rewritten thinking loses its provider signature, so no provider is sent a
  signed block that was edited; refused thinking is withheld and recorded as a warning. The
  copies in `provider_metadata` and in provider-native reasoning items are cleaned the same way.
