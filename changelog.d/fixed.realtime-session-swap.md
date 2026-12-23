- **`update_session` keeps the event stream** (`adk-realtime`): on a provider that takes a new
  connection for new settings (Gemini Live), `RealtimeRunner::run` ended while the session was
  being swapped and left the new one unread. `run` and `next_event` now wait for the swap and
  go on with the new session. A failed reconnection is attempted three times before the stream
  ends as a disconnect, a swap waits for the running tools, whose results belong to the old
  session, and `close` during a swap closes the new session too. `next_event` also runs a
  queued update and keeps Gemini's resumption handle, which only `run` did.
