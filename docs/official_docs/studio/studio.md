# ADK Studio

ADK Studio designs, checks and runs ADK-Rust agents. It lives in its own repository,
[zavora-ai/adk-studio](https://github.com/zavora-ai/adk-studio), and is published on crates.io as
[`adk-studio`](https://crates.io/crates/adk-studio) and
[`adk-studio-core`](https://crates.io/crates/adk-studio-core). Studio 3.1 runs on ADK-Rust 3.1.

## Install

Studio compiles the agents it runs, so it needs Rust 1.95:

```bash
rustup toolchain install 1.95.0
cargo install adk-studio
adk-studio serve --open
```

> **Note:** The 1.x Studio stays at the repository's `v1.0.1` tag.

## A Project Is Two Files

A Studio project is two plain files in a workspace folder, so a project diffs, reviews and
merges like the rest of the code.

| File | Holds |
|---|---|
| `studio.project.json` | What the project does: agents, workflows, entrypoints and tool servers |
| `studio.layout.json` | Where each part sits on the canvas |

Secrets never enter the project file: a tool server's credential is a named slot that Studio
reads from its own environment when a run starts.

## Three Surfaces, One Core

The canvas, the command line and the MCP server are the same operations over the same two files.

| Surface | What it is |
|---|---|
| Canvas | The UI that `adk-studio serve` serves; every save writes the files, and a change made to them from outside (a coding agent, an editor, `git checkout`) is marked for **Keep changes** or **Revert** |
| `adk-studio` CLI | `new`, `check`, `test`, `run`, `replay`, `diff`, `schedule` and the rest; commands that report something take `--json` |
| MCP server | `adk-studio mcp` serves the workspace to a coding agent as `studio_*` tools over stdio |

A VS Code extension puts the canvas, findings, tests and a terminal conversation in the editor.

## What It Does

| Capability | Detail |
|---|---|
| Agent library | 51 templates in 12 categories, each a working project with suggested first messages and scripted tests |
| Checks | 76 checks with stable codes (`agent.unreachable`, `workflow.cycle_without_exit`, ...) run on every change; `adk-studio check` exits 1 on an error, so it serves as a CI gate |
| Builder | A built-in ADK-Rust agent that changes the project through the same tools an external agent uses, fixes the findings it caused and stops inside a token budget |
| Runs | Studio generates a native ADK-Rust 3.1 target, builds it and runs it; a conversation runs on the canvas, in a terminal with `adk-studio run`, or from a coding agent with `studio_talk` |
| Tests | Tests replay scripted replies, so they need no provider key; a baseline marks later regressions, and `adk-studio replay` sends an earlier conversation to the project as it is now |
| Schedules | A project's agent answers a fixed message at set times while a Studio server runs over the workspace |

## Studio and the Workflow Observer

The [workflow observer](../surfaces/workflow.md) is a separate tool in `adk-surface`: it observes a
running graph agent.

| | ADK Studio | Workflow observer |
|---|---|---|
| Where it lives | [zavora-ai/adk-studio](https://github.com/zavora-ai/adk-studio) | `adk-surface`'s `workflow` feature (Beta) |
| What it works on | A project's two files | A running graph agent's runs and steps |
| What it does | Designs, checks, tests, builds and runs agents | Draws each step and what it changed, and forks a run from an earlier step |
