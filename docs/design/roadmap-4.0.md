# Roadmap to ADK-Rust 4.0

> **Status:** Living document, opened December 2026 from the end-to-end review of 3.1.0.
> [ROADMAP.md](../../ROADMAP.md) lists what each release ships; this page tracks the work from 3.1 to 4.0.

3.0 made agents autonomous. **4.0 makes them trustworthy**: an agent can run for days without a person beside it,
stay inside one budget, keep track of which information it may act on, and prove what it did.

## Contents

- [How this page is kept current](#how-this-page-is-kept-current)
- [Releases](#releases)
- [Measures](#measures)
- [Tracker](#tracker)
- [Themes](#themes)
- [Not planned for 4.0](#not-planned-for-40)
- [Open decisions](#open-decisions)

## How this page is kept current

1. A pull request that starts, finishes or changes a tracked item updates its row in the same pull request.
2. A finished row carries the pull request number. The release commit changes **Merged** to **Released** with the version.
3. New work gets a new ID under its theme. IDs are never reused, and a dropped item keeps its row with the reason.
4. A measure changes only with a measurement: the pull request that changes it names the command that produced it.
5. An unfixed security defect is not described here. It is reported as [SECURITY.md](../../SECURITY.md) says, and
   its row appears with the fix.

| Status | Meaning |
|--------|---------|
| **Planned** | Agreed, not started |
| **Design** | Has a specification or a design pull request |
| **In progress** | Has an open pull request |
| **Merged** | On `main`, not yet released |
| **Released** | In a published version |
| **Dropped** | Will not be done; the row gives the reason |

## Releases

| Release | Scope | Done when |
|---------|-------|-----------|
| **3.1.0** | Decision models, receipts, new realtime providers, and the corrections in the [3.1.0 table](#310) | Every 3.1.0 row is merged, the pull request, merge and nightly tiers are green on the release commit, and the packaged crates build |
| **3.1.x** | Fixes only | Each fix has a regression test |
| **3.2.0** | Additive work: live surfaces, one realtime runner, a one-call API, measured speed-ups | No public API breaks; the measures below move or hold |
| **4.0.0** | One breaking window | The migration guide covers every break, `cargo adk` upgrades a 3.x project, and the 3.x line receives security fixes for six months |

The breaking changes land in this order, because each builds on the one before: the model contract (LLM) and shared
history (PERF), then orchestration (ORC), durability (DUR) and information flow (FLOW), then surfaces (UI),
real-time (RTC) and memory (MEM).

## Measures

Baselines are 3.1.0 before its corrections, measured in December 2026 on one shared Apple silicon machine. Ratios are
more reliable than absolute times.

| Measure | Baseline | Target for 4.0 | Latest |
|---------|----------|----------------|--------|
| Framework CPU per tool step at step 1,000, no budget | 317–336 µs | Flat: at most twice the first step | Baseline |
| The same with a run budget | 4.7–4.9 ms (3.0.0: 322–324 µs) | Within 1.2x of a run without a budget | Whole run against 3.0.0: 1.13x over 100 model calls, 0.99x over 400 (median of 193 pairs) |
| Memory for a 1,000-turn in-memory session | 292–295 MB | Under 40 MB | Baseline |
| Added audio delay while a one-second tool runs | 1,001 ms on two of three runners | Under 5 ms on every runner | Baseline |
| Lines of code to ask your own tool-using agent one question | 49 | 10 | Baseline |
| Model calls made under a limit of three across eight approvals | 9 | 3 | Baseline |
| Crates in the dependency graph, `minimal` / `full` | 214 / 502 | 150 / 400 | Baseline |
| Nightly tier, consecutive green runs before a release | 0 | 7 | Baseline |
| Time from opening a pull request to a complete result | 28–294 min | Under 60 min | Baseline |

## Tracker

### 3.1.0

| ID | Work | Crates | Status |
|----|------|--------|--------|
| REL-1 | Files that make the harness start a process or grant a permission are protected and part of the workspace trust decision | `adk-harness`, `adk-cli` | Released in 3.1.0 ([#1691](https://github.com/zavora-ai/adk-rust/pull/1691), [#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-2 | Secret files stay unreadable to sandboxed commands where the platform can enforce it | `adk-sandbox`, `adk-devtools` | Released in 3.1.0 ([#1691](https://github.com/zavora-ai/adk-rust/pull/1691), [#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-3 | A run budget covers the whole run across approvals, freezes and restarts; goals take cost and call limits | `adk-server`, `adk-runner`, `adk-kernel`, `adk-cli` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-4 | The rubric judge returns a verdict for every criterion | `adk-eval` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-5 | Late tool results pass the acting agent's guardrails in every wrapper | `adk-agent`, `adk-harness` | Released in 3.1.0 ([#1689](https://github.com/zavora-ai/adk-rust/pull/1689)) |
| REL-6 | Several skills stay active together | `adk-agent`, `adk-skill` | Released in 3.1.0 ([#1689](https://github.com/zavora-ai/adk-rust/pull/1689), [#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-7 | A graph resumed after its nodes changed fails with a coded error instead of finishing | `adk-graph` | Released in 3.1.0 ([#1689](https://github.com/zavora-ai/adk-rust/pull/1689)) |
| REL-8 | A request digest is computed only when a receipt or journal needs it, in a versioned format | `adk-core` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-9 | Spend, budget and checkpoint stores use their indexes and a write-ahead log | `adk-session`, `adk-graph` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-10 | Gemini Interactions, Bedrock and large Anthropic events work in the default configuration | `adk-model`, `adk-anthropic` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-11 | Keyword memory answers ordinary questions on every backend | `adk-memory` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-12 | Built-in guardrails screen thinking text | `adk-guardrail` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-13 | Realtime tools run beside the audio; interruption tells the provider what was heard; `build_voice_agent` runs the agent | `adk-realtime`, `adk-audio` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-14 | Surface forms follow the current drawing; adding a passkey needs the person | `adk-surface` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-15 | Published comparisons, feature lists and first-contact documentation match the code | documentation | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-16 | A payment left unfinished by a crash is reconciled before the same payment can be sent again | `adk-payments` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-17 | Agent, model and tool wrappers forward every trait method; a gate finds one that does not | workspace | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-18 | Agents that run side by side share one database file with the session and its ledgers | `adk-session`, `adk-memory`, `adk-harness`, `adk-auth` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-19 | A decision given before the session or the durable run has settled still resumes the call | `adk-surface`, `adk-server`, `adk-core` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-20 | A dropped connection does not block the signed audit log until a restart | `adk-auth` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-21 | A scheduled process runs at its time although it has not gone to sleep yet, and a wake that failed is tried again | `adk-kernel` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-22 | An attempt that stops ends its own turn, not the attempt that replaced it | `adk-server`, `adk-runner` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |
| REL-23 | The cost of a model call is recorded once when several callers settle it together | `adk-kernel` | Released in 3.1.0 ([#1699](https://github.com/zavora-ai/adk-rust/pull/1699)) |

### 3.1.x

These are in 3.0.0 as well, except RTC-11: `DelegationBridge` is new in 3.1.0.

| ID | Work | Crates | Status |
|----|------|--------|--------|
| DUR-9 | A message sent while an MCP server's question is open does not record the call that asked it as done | `adk-core`, `adk-server` | Planned |
| DUR-10 | A worker that claims a run again ends its own earlier attempt at once | `adk-server` | Planned |
| DUR-11 | A publish that is cancelled while its release is logged leaves the log and the site at the same release | `adk-site` | Planned |
| DUR-12 | The kernel's stores and the graph checkpointers finish a write on their own, so a pool may be smaller than its agents | `adk-kernel`, `adk-graph` | Planned |
| DUR-13 | A run interrupted from outside its worker is not recorded as completed | `adk-server` | Planned |
| DUR-14 | The share a run sets aside for a background sub-agent counts towards the daily caps once it is spent, not when it is set aside | `adk-core`, `adk-harness`, `adk-kernel` | Planned |
| DUR-15 | A spend record the store refused is tried again, and a replica that lost a run stops counting it | `adk-kernel` | Planned |
| DUR-16 | A run that waits for an approval continues on its decision only, and does not finish while another of its calls is undecided | `adk-server`, `adk-agent`, `adk-kernel` | Planned |
| DUR-17 | A freeze holds on the replica that received it before the shared record of it is stored | `adk-core`, `adk-kernel` | Planned |
| RTC-11 | Stopping a voice delegation bridge ends the runs it started and no other run of the session | `adk-realtime` | Planned |
| UI-9 | Every surface command works while voice is on | `adk-surface` | Planned |

### 3.2.0

| ID | Work | Crates | Status |
|----|------|--------|--------|
| UI-1 | One live event channel for every surface: text, reasoning, tool progress and partial drawings, with replay after a disconnect | `adk-surface` | Planned |
| UI-2 | Expiry, receipts, effect class and unknown outcomes on the approval card | `adk-surface` | Planned |
| UI-3 | Drawings stay out of the model's history; the model reads them on request | `adk-surface` | Planned |
| UI-7 | An owner settles an uncertain or held payment from the website and the terminal | `adk-website`, `adk-payments` | Planned |
| UI-8 | A tool that holds a call itself is not asked about again before the call, so a held payment that may repeat another is paid after one approval under every host | `adk-agent`, `adk-core`, `adk-payments` | Planned |
| RTC-1 | One realtime runner behind every transport, with one governed tool path | `adk-realtime` | Planned |
| RTC-2 | End-of-turn prediction by default; no fixed waits in the media path | `adk-realtime` | Planned |
| RTC-6 | `RealtimeAgent` takes microphone input and replays session history on connect | `adk-realtime` | Planned |
| RTC-7 | LiveKit clears queued playback on interruption; a LiveAvatar provider replaces the retired HeyGen one | `adk-realtime` | Planned |
| RTC-8 | An interrupted turn stores only the speech that was heard; avatar sessions close on every exit; Gemini tool cancellation reaches the running tool | `adk-realtime` | Planned |
| RTC-9 | Audio pipelines honour pause and resume, and report provider errors | `adk-audio` | Planned |
| RTC-10 | Realtime runners stop a batch after a failed call, honour a paused task, report tool lanes and give a sub-agent its tool ceiling, as `LlmAgent` does; CI runs the LiveKit tests | `adk-realtime` | Planned |
| RTC-3 | The digest of a vision frame is computed from pixels, not from a PNG | `adk-vision` | Planned |
| PERF-1 | Sessions share events instead of copying them; unchanged tool declarations are reused; compaction counts only new entries | `adk-runner`, `adk-session`, `adk-agent` | Planned |
| PERF-2 | Hardware SHA-256 on every supported platform | workspace | Planned |
| PERF-3 | One indexed process snapshot per kernel tick; finished rows are pruned | `adk-kernel` | Planned |
| PERF-6 | Every SQLite store uses a write-ahead log and waits 30 seconds for a lock, the website's included; the in-memory budget ledger drops settled holds | `adk-session`, `adk-core`, `adk-website` | Planned |
| PERF-7 | A daily spend total per agent, so checking an agent's limit is one read | `adk-kernel`, `adk-session` | Planned |
| DUR-8 | A team budget continues across the attempts of a durable run, as the run budget does | `adk-agent`, `adk-server` | Planned |
| TRUST-1 | An unattended run on Linux has a preset that approves less than `--yes`: publishing and other outside effects still wait for a person | `adk-harness`, `adk-cli` | Planned |
| TRUST-2 | A trust decision also covers the workspace files a trusted server or hook loads in turn | `adk-harness` | Planned |
| DX-1 | `ask` and `ask_typed` return an agent's answer in one call; a session is created on first use | `adk-runner`, `adk-core` | Planned |
| DX-2 | Three reading paths by role; everything else is reference | documentation | Planned |
| DX-3 | A test with a scripted model in every template, and a "Test your agent" page | `cargo-adk` | Planned |
| DX-4 | Prebuilt `cargo-adk` and `adk-rust` binaries | release tooling | Planned |
| DX-7 | Tool errors reach the model with their guidance and without private detail | `adk-core`, `adk-agent` | Planned |
| DX-8 | Every template honours the chosen provider; `#[tool]` accepts a single plain argument; benchmark reports print only like-for-like differences | `cargo-adk`, `adk-rust-macros`, `adk-bench` | Planned |
| SIZE-1 | A gate runs every wrapper against every defaulted trait method | `adk-core` | Planned |
| PROOF-1 | Traces cover handoffs, graphs and code-writing agents, and cross process boundaries as W3C trace context | `adk-telemetry`, `adk-runner`, `adk-graph` | Planned |
| PROOF-2 | Pull request feedback in under 60 minutes | CI | Planned |
| PROOF-5 | Benchmark harnesses time the same work for every framework, so cross-framework comparisons can return | `adk-bench` | Planned |
| PROOF-6 | CI checks every tracked lockfile for withdrawn and vulnerable versions, and tells a failed build from an API break | CI | Planned |
| MEM-1 | An agent proposes a skill; nothing uses it until an evaluation and a person or rule promote it | `adk-skill`, `adk-harness`, `adk-eval` | Planned |
| LLM-7 | Bedrock returns past thinking in its signed form; `MuseClient` reports its context window | `adk-model` | Planned |

### 4.0.0

| ID | Work | Breaking | Status |
|----|------|----------|--------|
| LLM-1 | Message parts, requests, responses and `RunConfig` accept new fields without a break | Yes | Planned |
| LLM-2 | Typed stream events: block start, append, replace, action, end | Yes | Planned |
| LLM-3 | One provider-neutral conversation handle; a call handle with cancel, status and resume | Yes | Planned |
| LLM-4 | Tool search with a local index where the provider has none; result handles for large outputs | No | Planned |
| LLM-5 | Programmatic tool calling and mid-turn steering on the governed path | No | Design ([spec 3.8](spec-3.8-release-3.1.md)) |
| LLM-6 | A conformance suite and a published tier per provider | No | Planned |
| PERF-4 | History is immutable and shared from the store to the provider; only new content is encoded, counted and hashed | Yes | Planned |
| PERF-5 | Fan-out and parallel tools use more than one core | No | Planned |
| ORC-1 | Teams, workflow agents and code-writing agents run on the graph engine and are durable, traced and resumable | Yes | Planned |
| ORC-2 | Typed fan-out over a list produced at run time, with a merge step | No | Planned |
| ORC-3 | Roles defined at run time within the parent's authority; a claimable shared task list; messages in both directions | No | Planned |
| ORC-4 | Best-of-several with a judge and an early stop | No | Planned |
| DUR-1 | Model turns are journalled in every agent, so a crash never pays for a turn twice | No | Planned |
| DUR-2 | One budget tree for agents, teams, graphs, goals and voice sessions | Yes | Planned |
| DUR-3 | One durable run host behind `adk-server`, `adk-kernel` and `adk-managed` | Yes | Planned |
| DUR-4 | Versioned graphs and agents with migrations, and steering inside graph nodes | No | Planned |
| DUR-5 | An uncertain outcome shared by payments, tools, budgets and turns, with one way to reconcile it | Yes | Planned |
| DUR-6 | A goal's checks are fixed when it starts; a change to them is held or reported | No | Planned |
| DUR-7 | One retention policy for every durable store | No | Planned |
| FLOW-1 | Values carry integrity and confidentiality labels from tool results through model output to tool arguments | Yes | Planned |
| FLOW-2 | `authorize_tool_call` enforces labels; the audit log records the source that drove a call | No | Planned |
| FLOW-3 | A sub-agent's authority is declared, and its report is data to its supervisor | No | Planned |
| UI-4 | Components a developer ships, with typed events and local state | No | Planned |
| UI-5 | State shared between a person and an agent; documents they edit together with versions and merge | No | Planned |
| UI-6 | The `adk_ui` profile is removed; a client that names no protocol gets the current one | Yes | Planned |
| RTC-4 | Continuous video, screen and camera input on one timeline with audio | No | Planned |
| RTC-5 | A fast voice in front of a full agent, with one session and one budget | No | Planned |
| MEM-2 | Facts, episodes and procedures in `adk-memory`, on every backend, with sources and team scope | Yes | Planned |
| SIZE-2 | `adk-core` splits into core, governance, spend, durable, decision and schema crates | Yes | Planned |
| SIZE-3 | The website product (`adk-site`, `adk-drivers`, `adk-website`) moves to its own repository | Yes | Planned |
| SIZE-4 | Tools describe themselves with one descriptor that wrappers copy | Yes | Planned |
| DX-5 | Typed graph state from a derive | No | Planned |
| DX-6 | Python and TypeScript clients generated from the server's OpenAPI document | No | Planned |
| PROOF-3 | Performance budgets in CI for each shipped configuration: budget, receipts, tools, SQLite | No | Planned |
| PROOF-4 | Evaluation of long, team, voice and screen tasks, with intervals | No | Planned |

## Themes

### ORC: one orchestration model

3.1 has 13 ways to combine agents, with different limits on durability, tracing and resuming. 4.0 has one declarative
front and one engine; `SequentialAgent`, `ParallelAgent` and `LoopAgent` stay as short forms.

- **Evidence for:** a parent that writes a script to start full sub-agents raised Oolong-Synthetic from 71.75% to
  81.36% with the model fixed ([Recursive Agent Harnesses](https://arxiv.org/abs/2606.13643)).
- **Evidence against overuse:** automatically generated teams did worse than one agent sampled several times, at up to
  ten times the cost ([2606.13003](https://arxiv.org/abs/2606.13003)). One agent stays the default.

### DUR: work that runs for days and is charged once

The task length public models complete doubles about every 3.6 months, up to 27 hours in the fourth quarter of 2026
([METR](https://metr.org/blog/2026-11-20-q4-2026-capability-update/)). `BudgetLedger` and `TurnJournal` exist in 3.1
and serve calls made through `DecisionTurn`; 4.0 puts them under every agent.

### FLOW: know where information came from

3.1 marks untrusted text and does not follow it. One governed path already sees every tool call, so labels have one
place to be enforced.

- Microsoft Agent Framework ships this as an experimental, Python-only feature
  ([FIDES](https://devblogs.microsoft.com/agent-framework/fides/)).
- Published defences are validated on fixed attacks only ([2606.26479](https://arxiv.org/abs/2606.26479)), so the
  acceptance test uses attacks that adapt.
- Sub-agents can steer a supervisor ([Show-Up Attack](https://arxiv.org/abs/2610.27574)), which FLOW-3 addresses.

### UI: interfaces that are alive

Drawn screens are checked on every view and cannot forge an approval. They appear only when complete, and what a person
types stays in the browser until they send it. A2UI 1.0 adds calls in both directions and a compact format
([announcement](https://developers.googleblog.com/a2ui-10-build-delightful-fast-reliable-agentic-experiences/)).

### RTC: voice and video in real time

The best system completes all stages of 31.7% of live audio-video tasks
([DuplexWorld-Omni](https://arxiv.org/abs/2612.14354)). A chain of separate speech and language models took 10.12 s
where the fastest realtime model took 4.25 s ([Full-Duplex-Bench v3](https://arxiv.org/abs/2604.04847)). The
framework's own processing is 1.7 µs per 20 ms of audio; the delay is in fixed waits and blocking tools.

### MEM: one memory that learns skills

- Versioned procedures with sources and tracked harm raised one agent from 101 to 123 of 134 tasks
  ([MOV-Evol](https://arxiv.org/abs/2612.01258)).
- A harness tuned from its own past runs went from 59% to 78% on SWE-Bench Pro
  ([RHO](https://arxiv.org/abs/2606.05922)).
- [LongMemEval-V2](https://arxiv.org/abs/2605.12493) is the recall benchmark.
- [Spec 3.4](spec-3.4-self-improving-harness.md) holds the design for the harness.

### LLM: a model contract that can grow

[Spec 3.8](spec-3.8-release-3.1.md#31-deferred-to-40) defers 19 changes to 4.0 because the types they touch are
exhaustive. Current provider features that need the new contract include mid-turn steering, server-side
multi-agent runs and programmatic tool calling
([OpenAI model guide](https://developers.openai.com/api/docs/guides/latest-model?model=gpt-6)).

### PERF: speed by design

About 90% of the framework's CPU in a long run copies and drops history. Append-only history also keeps provider
caches warm ([Leyline](https://arxiv.org/abs/2606.01065)). Starting likely tool calls early saves time only for calls
without effects ([PASTE](https://arxiv.org/abs/2603.18897), [ETA](https://arxiv.org/abs/2611.23239)).

### SIZE and DX: a smaller framework and an easier first hour

3.1 has 51 published crates, 612 features and 230 documentation pages. The README shows about 15 crates in 4.0; the
rest are parts of them.

### PROOF: results others can check

A release needs a green nightly tier, a performance budget for each shipped configuration, and evaluation results with
intervals. [OrchestraBench](https://arxiv.org/abs/2608.05263) defines how far one agent's error spreads through a team
and whether the team recovers.

## Not planned for 4.0

| Idea | Reason |
|------|--------|
| More orchestration types | ORC-1 merges the existing ones first |
| A diffusion language model as the main agent | Current ones fail at strict tool calls ([2601.12979](https://arxiv.org/abs/2601.12979)); LLM-2 keeps the stream able to carry them |
| New model providers | LLM-6 gives each current provider a published result first |

## Open decisions

| # | Question | Default until decided |
|---|----------|-----------------------|
| 1 | Does the website product leave this repository in 4.0 (SIZE-3)? | It stays, Experimental |
| 2 | How long does 3.x receive security fixes after 4.0? | Six months |
| 3 | Which client comes first, Python or TypeScript (DX-6)? | TypeScript, which the web home already uses |
