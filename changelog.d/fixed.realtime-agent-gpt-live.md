- **`RealtimeAgent` hosts GPT-Live** (`adk-realtime`): the agent no longer asks a model that
  decides when to answer for a response after the user's typed text, which GPT-Live refused and
  which ended the run. `RealtimeModel::answers_on_its_own` (default `false`; `true` for
  `OpenAILiveModel`) reports it. The agent closes its session on every path that ends the run,
  and when a runner drops the run's stream after the first error, rather than dropping it open.
