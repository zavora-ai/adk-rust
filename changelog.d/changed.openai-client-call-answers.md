- **Client-call answers follow the call's outcome** (`adk-model`): a held `shell_call`,
  `apply_patch_call` or `computer_call` (the call or any of its actions) is left unanswered until
  a later run decides it, as an approval request already was; an unmade shell or patch call is
  answered as failed (exit code 1, or `status: "failed"`). A computer call acknowledges only the
  safety checks its item listed in `pending_safety_checks`, and only from an answer that ran —
  not one that was unmade or held. An `mcp_approval_request` whose `arguments` are not valid JSON
  is declined with the parse error instead of reaching the policy as `{}`.
