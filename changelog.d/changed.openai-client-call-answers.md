- **Client-call answers follow the call's outcome** (`adk-model`): a held `shell_call`,
  `apply_patch_call` or `computer_call` is left unanswered until a later run decides it, as an
  approval request already was; an unmade one is answered as failed (exit code 1, or
  `status: "failed"`). A computer call that was refused or not run repeats the last screenshot
  the conversation answered with instead of failing the request, and acknowledges no safety
  check. A computer call acknowledges only the safety checks its item listed in
  `pending_safety_checks`. An `mcp_approval_request` whose `arguments` are not valid JSON is
  declined with the parse error instead of reaching the policy as `{}`.
