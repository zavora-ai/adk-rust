- **What a process spends is recorded once, and is not lost** (`adk-kernel`): the kernel records a
  process's spend at each scheduler tick, after each model call and when its run parks or ends.
  Two of these at the same moment recorded one amount twice, so `adk-rust ps`, the activity log and
  the daily caps showed more than was spent, and a cap could hold work too early. In 3.0.0 this
  needed a run to end during a tick; the check of the cap after each model call made it more
  likely. An amount was also lost when the worker stopped while recording it, or when a run was
  woken and claimed again while it parked.
