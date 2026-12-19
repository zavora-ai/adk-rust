- **Intent and hidden arguments** (`adk-tool`): `IntentTool::wrap(tool).with_intent()` adds the
  required `why` and `effect` arguments to a tool's schema; the policy and approval requests see
  them with the call's arguments, and the wrapped tool runs without them. `hide(["force"])`
  removes arguments from the schema the model sees, and a call that sets one anyway is returned
  unmade: the tool does not run and the model reads a `not_run` result with a note.
  `DeclaredIntent::from_args` reads a call's declared effect for a policy. With an audit trail
  on the run, each such call adds a `tool_intent` record with the declared and effective
  classes.
