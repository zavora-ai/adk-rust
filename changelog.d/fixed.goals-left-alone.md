- **A daily cap stops work that is already running** (`adk-kernel`): a background process whose
  partition reaches its daily spend, unit or proactive cap, or its agent's daily limit, parks at
  its next model call and continues when the budget replenishes. Only new processes were held.
  Admission also counts the cost a run or a goal declares.
- **Rubric graders answer every criterion** (`adk-eval`, `adk-harness`): the reply schema has one
  required key per criterion, and an incomplete reply is asked for once more instead of failing
  the criteria it left out and using up a grading round. The grader also reads the output of the
  goal's `--until` command.
- **`adk-rust goal` and `up` stop an agent that repeats itself** (`adk-cli`): after 5 identical
  calls in a row, or `--loop-limit N`.
- **Stalled goals are recognised by what their checks find** (`adk-harness`): a repeated failure
  that prints a new duration, time or process id parks the goal, and a rubric goal answered in
  text no longer does.
- **`adk-rust ps` shows a goal that used up its iterations or budget as `exhausted`** (`adk-cli`,
  `adk-kernel`, `adk-harness`), also as `goal.outcome` in the process view. It showed `completed`.
- **`goal --resume` keeps the goal's own iteration cap** (`adk-cli`) when `--max-iters` is not
  given. It was set back to 8.
- **Every kernel command reads `[kernel] home`** (`adk-cli`): `ps`, `attach`, `kill`, `goal` and
  the others looked for the kernel only in the default home unless `--home` was given.
