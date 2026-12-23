- **What a workspace starts is part of trusting it** (`adk-harness`, `adk-cli`): a trust
  decision covers the content of `.mcp.json` and of the workspace files its servers and the
  workspace's hooks run, however the command names them: through a start directory, a shell
  script, a Python module, a package directory, or a server's `npx` package that the workspace
  holds a copy of, with or without a version. For an `npx` server it also covers `.npmrc`. Any
  change needs a new decision before a server or hook starts, also while the harness runs. The
  prompt lists each command, names the servers for which no workspace file is known for certain
  to be the program, and says that the files a program loads in turn are not checked. An agent
  cannot write these files without an approval that no rule waives, nor can a sandboxed command,
  except for copies of packages and other build output; the same holds for the files of lefthook,
  husky, pre-commit, mise, npm, yarn and rustup, and for `.codex`, `.cursor`, `.gemini` and
  `.kiro`. A workspace trusted by 3.0 is asked about once more when it has a `.mcp.json` or hooks
  that run its own scripts. Under bubblewrap and in a container, `auto_allow_sandboxed` also needs a
  `.mcp.json` to exist; an empty file is enough.
- **An instruction file that is a link loads only from the repository** (`adk-harness`,
  `adk-cli`): an `AGENTS.md` that links to a file outside the git root, or to an excluded one such
  as `.env`, is left out with a warning, and the trust prompt shows the target of any other link.
