- **Sandboxed commands cannot read the workspace's secret files** (`adk-harness`,
  `adk-devtools`, `adk-cli`): Seatbelt refuses reads of what `read_file` refuses (`.env`,
  `*.pem`, `*.key` and the other excluded patterns), and bubblewrap and the harness's containers
  cover those that exist, at any depth. A directory the harness cannot search is covered whole,
  and no command runs while the workspace root cannot be searched. A command's result names in
  `sandbox.note` the directories kept from it whole. Commands on the host and
  under the Windows restricted token can still read them. A build that needs one names it in
  `sandbox_reads` of the user config or with `Workspace::allow_bash_reads`.
- **`bash` output is redacted** (`adk-devtools`, `adk-harness`): values that look like secrets
  become `[redacted: secret-pattern]` before the model, the progress events, the kept output or
  the session store receive them; references, also several joined or followed by a query, calls,
  paths and placeholders stay as they are, and a symbol in a password does not make it pass for
  one of them. In JSON a password, secret or key counts when it holds a letter and a digit.
  `Workspace::redact_bash_output(false)` turns it off, and `redact_command_output` is public.
- **`grep` skips files with more than one hard link** (`adk-devtools`), as `read_file` refuses
  them, and reports how many as `skipped_hard_linked`. Excluded names also match the letters a
  case-insensitive volume folds to ASCII.
