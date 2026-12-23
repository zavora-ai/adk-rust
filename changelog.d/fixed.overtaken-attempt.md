- **A run its own worker claimed again no longer executes twice at once** (`adk-server`): when a
  run's lease expired while its attempt still ran, for example because the computer slept, the
  worker that claimed it again left the earlier attempt running until its next heartbeat. That
  attempt could make a model call, and a request to suspend the run did not reach it. It is now
  dropped as soon as the run is claimed again.
