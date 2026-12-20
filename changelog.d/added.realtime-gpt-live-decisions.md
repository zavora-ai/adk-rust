- **GPT-Live Decisions delegation and transcript triggers** (`adk-realtime`, `openai-live`):
  `LiveDelegationMode::Decisions(DecisionsBackend)` and `LiveConfig::with_triggers` ask
  `adk_core::NamedQuestion`s of OpenAI Decisions, per delegation or as either transcript
  arrives. Each `decision.event` reads as `LiveEvent::Decision` carrying a
  `DecisionResponse` with `Readout::Native` and a receipt. `LiveSession::set_triggers`,
  `force_delegation` (`response.create`) and `create_decision` (`decision.create`) are new, and
  `ForceDelegation` forces a delegation at most once per utterance, and only for the caller's
  current utterance, when a predicate passes a threshold; a short backchannel from Live does
  not split an utterance. `LiveDelegationMode` no longer implements `Eq`.
