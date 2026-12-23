- **`adk-rust goal` and `up` stop an agent that repeats itself** (`adk-cli`): when it
  makes the same call, or the same sequence of up to four calls, 5 times in a row with the same
  results, or `--loop-limit N` times. A poll that returns something new, or only a longer elapsed
  time, does not count, also in a harness built with `loop_guard`. A failure that prints another
  duration or log file time does.
- **Stalled goals are recognised by what their checks find** (`adk-harness`): a repeated failure
  that prints a new duration, time or process id parks the goal, and a rubric goal answered in
  text no longer does.
- **A goal's grader reads the output of its `--until` command** (`adk-harness`), and a reply that
  leaves verdicts out no longer uses up a grading round.
- **`adk-rust ps` shows a goal that used up its iterations or budget as `exhausted`** (`adk-cli`,
  `adk-kernel`, `adk-harness`), also as `goal.outcome` in the process view. It showed `completed`.
- **`goal --resume` keeps the goal's own iteration cap** (`adk-cli`) when `--max-iters` is not
  given. It was set back to 8.
- **Every kernel command reads `[kernel] home`** (`adk-cli`): `ps`, `attach`, `kill`, `goal` and
  the others looked for the kernel only in the default home unless `--home` was given.
