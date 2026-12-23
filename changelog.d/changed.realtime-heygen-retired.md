- **The HeyGen avatar says that its API is gone** (`adk-realtime`): HeyGen retired Interactive
  Avatar on 31 March 2026, so `HeyGenProvider` could no longer open a session. `start_session` now
  returns an error that says so and names LiveAvatar, the successor, which has its own API keys
  and session flow and is not implemented here. An agent configured with it goes on with audio
  alone, as before.
