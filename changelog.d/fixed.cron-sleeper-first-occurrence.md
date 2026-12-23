- **A cron sleeper no longer misses an occurrence that comes due before it sleeps**
  (`adk-kernel`): a process that `adk-rust wake --cron` or `ProcessTable::spawn` started just
  before its time, or that the kernel re-armed just before the next one, slept through it until
  the occurrence after. The same happened while every worker was busy and the process was still
  queued. The tick now wakes it once, on every store.
