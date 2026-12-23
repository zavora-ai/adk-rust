- **An attempt that stops no longer ends the attempt that replaced it** (`adk-server`): when a
  run's lease expired while its attempt was still stopping, for example because the computer
  slept, the worker that claimed the run again had two attempts on one session. The earlier one
  interrupted every run of the session, so the later one ended too and the run was recorded as
  `Completed` with an empty answer. A stopping attempt now interrupts its own turn only, with the
  new `RunnerInvocation::interrupt_token` (`adk-runner`).
