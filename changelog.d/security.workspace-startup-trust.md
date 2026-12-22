- **What a workspace starts is part of trusting it** (`adk-harness`, `adk-cli`): a trust
  decision covers the content of `.mcp.json` and of the workspace files its servers and the
  workspace's hooks run, however the command names them: through a start directory, a shell
  script, a Python module or a package directory. Any change needs a new decision before a server
  or hook starts, also while the harness runs, and the prompt lists each command and the servers
  that name no workspace file. An agent cannot write these files without an approval that no
  rule waives, nor can a sandboxed command; the same holds for the files of lefthook, husky,
  pre-commit, mise, npm, yarn and rustup, and for `.codex`, `.cursor`, `.gemini` and `.kiro`. A
  workspace trusted by 3.0 is asked about once more when it has a `.mcp.json` or hooks that run
  its own scripts. Under bubblewrap and in a container, `auto_allow_sandboxed` also needs a
  `.mcp.json` to exist; an empty file is enough.
