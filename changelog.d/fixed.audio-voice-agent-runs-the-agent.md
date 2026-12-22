- **`adk-audio`: a voice agent pipeline runs its agent.** `build_voice_agent` and `ivr_pipeline`
  spoke the caller's own words back and never called the agent. Each thing the caller says is now
  one run of the agent through a `Runner`, in one session for the life of the pipeline, and the
  agent's answer is spoken sentence by sentence; when a run fails, no further sentence is
  spoken. `AudioPipelineBuilder::runner(runner, user_id, session_id)` uses a `Runner` and a
  session of your own instead.
