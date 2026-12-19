- **A wake that reaches a sleeper while it parks is no longer lost** (`adk-kernel`): the park
  hook rewrote the process row it had read, restoring a wake set that a wake routed in between
  had consumed, so the woken run parked again at its claim and slept through the occurrence.
  The hook now clears only the sleep request.
