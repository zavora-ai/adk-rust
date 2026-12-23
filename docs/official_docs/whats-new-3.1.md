# What's New in 3.1

ADK-Rust 3.1.0 adds decision models, receipts for every metered model call, provider-neutral
request options and three new realtime transports, and moves every default to a
current-generation model. This page lists what 3.1 adds, by area, with the feature that turns
it on and the guide that covers it.

> **Note:** 3.1.0 is a minor release: every public change to a Stable crate is additive, and a
> 3.0 project compiles unchanged unless it uses `adk_kernel::drivers::EffectClass` (Beta), whose
> `ALL` is now a slice and whose parse error is a new type. [Changed defaults](#changed-defaults)
> and [Upgrading from 3.0](#upgrading-from-30) list what differs without a code change; the
> [changelog](../../CHANGELOG.md) has an entry for every change.

| Area | Crates | Feature | Start with |
|------|--------|---------|------------|
| [Decision models](#decision-models) | `adk-core`, `adk-model`, `adk-gemini`, `adk-agent`, `adk-graph`, `adk-eval` | every tier; `decisions` in `full` for the Gemini, System One and logprob backends | [Decision models](core/core.md#decision-models) |
| [Receipts and budgets](#receipts-and-budgets) | `adk-core`, `adk-runner`, `adk-model`, `adk-session` | every tier | [Receipts](security/spend-ledger.md#receipts) |
| [Request options](#request-options) | `adk-core`, `adk-model` | every tier | [Request options](core/core.md#request-options) |
| [Governance](#governance) | `adk-core`, `adk-agent`, `adk-runner`, `adk-tool`, `adk-computer-use` | every tier | [Tool authorization](security/tool-authorization.md) |
| [Realtime](#realtime) | `adk-realtime` | `openai-live`, `muse-voice`, `gemini-live-interactions`, `realtime-recovery`; in no tier | [Realtime providers](realtime/providers.md) |
| [Models and providers](#models-and-providers) | `adk-model`, `adk-anthropic`, `adk-gemini` | per provider feature | [Model providers](models/providers.md) |

## Decision Models

A decision model answers a named, bounded question — approve or deny, pick one of these, score
this — instead of writing prose.

- **`DecisionModel`** (`adk-core`) is the trait; `DecisionTurn<T>` asks for a typed answer and
  repairs a reply its validator rejects.
- **Backends**: OpenAI Decisions (`OpenAIDecisionModel`, feature `openai`), Gemini Decisions
  (feature `gemini-decisions`), System One, vLLM and logprob backends (feature `systemone`), and
  `PromptedDecisionModel`, which asks any `Llm`.
- **On the tool path**: `DecisionGate` puts an advisory decision in front of a governed call; a
  model reviewer and the `adk-eval` judges run on any decision model.
- **In workflows**: `DecisionNode` (`adk-graph`) and `DecisionAgent` (`adk-agent`) branch on a
  decision; `RoutedLlm` sends each request to the client its route names.
- **Calibration**: `ThresholdStore` keeps the threshold each question passes at, and `adk-eval`
  runs calibration sets against it.

Guides: [Decision models](core/core.md#decision-models),
[Typed decision turns](core/core.md#typed-decision-turns),
[Decision gate](security/tool-authorization.md#decision-gate),
[Gemini Decisions](models/gemini-decisions.md), [System One](models/systemone.md),
[Routing](models/routing.md).

## Receipts and Budgets

- **`Receipt`** records every metered model call: the model and tier the provider served, the
  request ID, token and unit usage, and the cost the rate card gives it. A run is metered when it
  has a budget, a spend ledger or a receipt sink.
- **Rate cards** (`adk_model::pricing::RateCard`) price every current-generation model,
  including cache writes, dated snapshots, service tiers and built-in tool fees. A tier the
  catalog does not price leaves the cost unset instead of guessing.
- **`BudgetLedger`** is a ledger your code calls around its own model calls: `reserve` holds a
  call's worst case across a tree of parent and child budgets and across processes, and `charge`
  settles it. `SqliteBudgetLedger` and `PostgresBudgetLedger` make it durable. Agent, graph and
  team runs do not reserve in it; their limits are the run budget and the
  [spend ledger](security/spend-ledger.md).
- **`TurnJournal`** makes a [typed decision turn](core/core.md#exactly-once-turns) exactly once:
  `DecisionTurn::with_journal` answers a turn it has already recorded from the record instead of
  paying for it twice, and `adk-session` ships durable journals. An agent run is not journaled:
  resuming one calls the model again for a turn that was not saved.
- **Capability rows**: `catalog::capabilities(provider, model)` states what a model accepts —
  audio and video input, effort levels, sampling parameters — and providers shape requests
  from it.

Guides: [Receipts](security/spend-ledger.md#receipts),
[Budget tree](security/spend-ledger.md#budget-tree),
[Durable stores](security/durable-stores.md).

## Request Options

`RequestOptions` carries the options every provider understands in one neutral form: effort
and its fallback policy, tool choice, service tier, cache policy, end-user identity, compaction
policy and a per-request model. Each provider maps the options it supports and reports the
ones it does not.

- `EndUser::hashed` and `EndUserIdentity::hashed_session_user` name the end user by a salted
  hash, so a provider never receives the raw user ID.
- History carries configuration changes, opaque provider items and pending tool results, so a
  conversation that used them replays on the same provider.
- Async tools: on a model that supports them, a long-running tool returns a pending result
  and the answer arrives in a later turn (`OpenAIResponsesClient`, `AnthropicClient`).

Guides: [Request options](core/core.md#request-options),
[History items](core/core.md#history-items), [GPT-6](models/openai-gpt6.md).

## Governance

Each item extends the one governed tool path 3.0 introduced.

| Addition | What it does |
|----------|--------------|
| Effect classes | `adk_core::EffectClass` names what a tool does to the world; policies and grants match on it |
| Policy verdicts and approval windows | A verdict can return a call unmade, and a held call's approval deadline is fixed when it is first held |
| Standing grants and pause per task | A run names its task; a grant covers that task's calls of one effect class, and a task pauses on its own |
| Tool-declared confirmation | `Tool::requires_confirmation` asks for approval from inside the tool; `ConfirmationSource` records whether a person or a program answered |
| Resource lanes | `Tool::resource_lane` makes calls that share a resource, such as the desktop, run one at a time |
| Post-condition checks | A tool states what a successful action leaves behind; an unmet check on a non-idempotent call is reported as outcome unknown |
| Policy stops | `AdkError::policy_stop` marks a provider's safety refusal as final, so nothing retries it |
| Client-executed provider calls | OpenAI's shell, patch and computer calls run through the governed path, one governed call per action |

Guides: [Tool authorization](security/tool-authorization.md),
[Computer use](computer-use/index.md).

## Realtime

| Transport | Feature | Tier | Adds |
|-----------|---------|------|------|
| OpenAI GPT-Live 1.2 | `openai-live` | Experimental | Speech and video sessions over WebSocket, WebRTC and SIP; sideband and standby; store, fork and reconnect; delegation to a Responses or Decisions run; duration metering |
| Meta Muse Realtime Voice | `muse-voice` | Experimental | Voice sessions with tool calls and a delegation bridge |
| Gemini Live Interactions | `gemini-live-interactions` | Experimental | `gemini-live-1` over the Interactions API |
| Session recovery | `realtime-recovery` | Experimental | `RecoverySupervisor` reconnects a long-lived session before or after the provider ends it and restores its state |

`gemini-live-1` is the Gemini Live default. `RealtimeAgent` and the realtime runners host all
three transports and meter sessions billed by duration.

Tools run beside the event stream on `RealtimeAgent` and both runners, so a slow tool no
longer holds back audio, transcripts or an interruption. Tools that are read-only and
concurrency-safe run beside each other, and any other runs alone, as on `LlmAgent`. One
response is requested once every result is in; see
[Tool concurrency](realtime/tools.md#tool-concurrency).

Guides: [Realtime providers](realtime/providers.md), [Recovery](realtime/recovery.md),
[Telephony](realtime/telephony.md).

## Models and Providers

| Provider | Additions |
|----------|-----------|
| OpenAI | GPT-6.3, GPT-6.2, GPT-Live and the Decisions models in the catalog; audio and video input, persistent reasoning, standalone compaction and configuration changes on `OpenAIResponsesClient` |
| Anthropic | API version `2026-10-21`, bearer-token credentials, async tools, raw requests, detailed errors, the generally available Files and Skills APIs, Managed Agents completeness, current tool versions |
| Gemini | `gemini-helium`, Gemini Decisions, request options, the `us` and `eu` multi-region Vertex AI hosts |
| DeepSeek | Files API, hosted web tools, model discovery and balance, effort on its own scale, the safety check |
| Mistral | Mistral 5, Small 4 and Large 4 in the catalog; thinking replay; requests that follow Mistral's chat schema |
| Meta Muse | Ember 1.1, Image 2, Video 2 and Realtime Voice in the catalog; the Image 2 and Video 2 clients; metered built-in tools |

Guides: [Model providers](models/providers.md), [Anthropic](models/anthropic.md),
[OpenAI Responses](models/openai-responses.md).

## Changed Defaults

A 3.0 project that names no model, or names one of the models below, behaves differently on
3.1 without a code change.

| Default | 3.0 | 3.1 |
|---------|-----|-----|
| Gemini (`GEMINI_DEFAULT`) | `gemini-3.8-flash` | `gemini-helium` |
| OpenAI (`OPENAI_DEFAULT`) | `gpt-6.1-sol` | `gpt-6.2-sol` |
| Gemini Live (`GEMINI_LIVE_DEFAULT`) | `gemini-3.1-flash-live-preview` | `gemini-live-1` |
| Codestral 25.08 | Accepted | Refused before sending; `mistral-small-latest` replaces it |
| Muse Contributor checkpoints | Accepted | Retired by Meta; refused before sending |
| `cargo adk new --with-yaml` | Writes `temperature: 0.7` | Writes no sampling parameter |
| DeepSeek requests | Send the output cap and penalties | Leave them out |

`adk-model/src/catalog.rs` lists every provider's default, deprecated and retired IDs.

## Upgrading from 3.0

No code change is needed. These steps apply to a deployment that shares a store between
processes or keeps data from 3.0.

| If you run | Do this |
|------------|---------|
| Background workers over a shared run store | Stop the 3.0 workers before you start 3.1 ones. A 3.0 worker records no spend, so an attempt it runs is not counted against the run's budget |
| The agent wallet on a shared store | Upgrade every process together. 3.0 cannot read an `uncertain` payment or a `may_repeat` hold |
| The spend ledger on PostgreSQL | The first `migrate` builds two indexes and blocks spend writes until they exist. On a large table, create them beforehand as [Spend ledger](security/spend-ledger.md#backends) shows |
| Graph checkpoints in a SQLite file | The file moves to a write-ahead log. Back it up with `VACUUM INTO` or `.backup` instead of copying it, and open a file on a network drive with `SqliteCheckpointer::from_pool` |
| The harness in a workspace with an `.mcp.json`, or with hooks that run its own scripts | Trust the workspace once more when it asks: a decision now covers the content of those files |

These behave differently without a code change:

| Area | 3.0 | 3.1 |
|------|-----|-----|
| Durable runs | A budget starts again after an approval, a freeze or a crash | One budget covers every attempt |
| `adk-rust goal` and `adk-rust up` | An agent may repeat a call without limit | They stop once the same call, or the same sequence of up to four calls, gives the same results 5 times in a row; `--loop-limit` changes it |
| Kernel daily caps | Hold new processes | Also park a running background process until the budget replenishes; one that has started continues while anything is left of the cap |
| Keyword memory search | An entry holds every word of the query | An entry holds any significant word, best match first; `min_score` asks for more |
| Preloaded memories | Part of the system instruction | Marked data in the user's message |
| Output guardrails | Screen the answer | Also screen the model's thinking |
| Realtime tools | `RealtimeAgent` and `IntegratedRealtimeRunner` stop reading events while a tool runs | Tools run beside the events; `concurrent_tool_dispatch(false)` restores the old order on `IntegratedRealtimeRunner` |
| Wallet payments | Parallel payments of one amount to one payee are all made | One is made at a time, unless their rail data differs |

## Security

- `serde_json` 1.0.157 is the workspace minimum.
- `adk-sandbox` requires Wasmtime 48.0.12 with the `wasm` feature.
- Tool wrappers in `adk-auth`, `adk-harness` and the other wrapping crates forward a call's
  intent and resource lanes, so a wrapped tool is governed as the tool it wraps.

## Known Issues

- **A question of an MCP server left open while you send another message.** When a tool on an MCP
  server asks a question of its own during an approved call, answer it before you send another
  message in that session. A message sent in between can make the agent report the call as done
  although it did not run. 3.0 behaves the same.
- **A daily cap that acts early when a background sub-agent has a share of a run's budget.** When a
  run with a budget of its own starts a background sub-agent, the kernel counts the whole share it
  sets aside as spent by the parent, and then counts what the sub-agent spends. `adk-rust ps` and
  the daily caps show more than was spent, so a cap can park work too early; it never lets more
  through. Leave room for the share in the daily cap. 3.0 counts the same way.

## Not in 3.1.0

| Item | State |
|------|-------|
| Budget tree and turn journal in agent, graph and team runs | `BudgetLedger` is called by your own code, and `TurnJournal` serves `DecisionTurn::with_journal`; no run uses either |
| Steering a model response while it streams | Designed; not built. `Runner::steer` delivers a message after a tool step, before the run's next model call |
| Programmatic tool calling | Designed; not built |
| `Runner::builder().end_user_identity(..)` | `EndUserIdentity` ships in `adk-core`; the runner does not apply it yet |
| Recovery on the Gemini Live Interactions transport | The transport reports `requiresReconnection`; `RecoverySupervisor` does not act on it yet |
