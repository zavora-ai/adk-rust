- **Goals and kernel runs take spending limits** (`adk-cli`, `adk-harness`): `adk-rust goal
  --max-cost USD --max-calls N` and `GoalSpec::with_budget` give a goal one total over its
  iterations, tools, grading rounds and every `--resume`; a goal that reaches it is `exhausted`
  and continues with a higher limit. `adk-rust up` takes the same flags for each run it starts.
- **`adk-rust goal --home DIR`** (`adk-cli`): queues the goal on the kernel at that home, and
  needs no provider when a kernel answers.
