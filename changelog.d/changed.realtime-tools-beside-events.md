- **Tools no longer hold back a voice session** (`adk-realtime`): `RealtimeAgent` runs its
  tools beside the event stream, and `IntegratedRealtimeRunner` does so by default, as
  `RealtimeRunner` already did, so audio, transcripts and interruptions are handled while a
  tool runs. `IntegratedRealtimeRunner::next_event` returns a `FunctionCallDone` before its
  tool has finished; `concurrent_tool_dispatch(false)` restores inline dispatch. Tools that are
  read-only, concurrency-safe and in no batch run beside each other, as on `LlmAgent`; any other
  runs alone, in the order the model made the calls. `RealtimeAgentBuilder::max_concurrent_tools`
  bounds the agent's calls (4 by default), and `RunnerConfig::max_concurrent_tools` now bounds
  the integrated runner's too.
