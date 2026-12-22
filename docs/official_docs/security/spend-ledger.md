# Spend Ledger

A `SpendLedger` holds one budget for everything an agent spends: model calls and payments
draw on the same limits. Set it on `RunConfig::spend_ledger` and every model call reserves its upper-bound cost
before it is sent, while the payment tools reserve each checkout before it completes.

## Reserve, commit, release

| Step | Method | Effect |
|------|--------|--------|
| Before spending | `reserve(&key, amount)` | Holds the amount against every limit that covers the key, or fails with `spend.limit_exceeded` |
| After spending | `commit(id, actual)` | Records the actual amount and drops the hold |
| When nothing was spent | `release(id)` | Drops the hold |
| After spending that a refused reservation did not stop | `commit_unreserved(&key, actual)` | Records the actual amount without a hold, past every limit |

Amounts are integer micro-USD (`1_000_000` is one US dollar). A hold that is neither
committed nor released stops counting once its time to live passes (15 minutes by
default), so a process that dies mid-call does not lock budget. A commit is recorded even
when it exceeds the reservation or a limit: the money was already spent.

`commit_unreserved` is for spend a vendor incurred although its reservation was refused,
such as a response a GPT-Live session ran before the refusal reached it.
`ModelCallScope::commit_unreserved(&call, usage)` records it as `UsageHold::commit` would:
the cost in the ledger, the cost and units in the run budget, and the receipt. The trait's
default reserves nothing and commits that reservation, which a ledger already past a
covering limit refuses. `InMemorySpendLedger`, `SqliteSpendLedger` and
`PostgresSpendLedger` override it to record past their limits; the Redis, MongoDB, Neo4j and
Firestore ledgers use the default.

## Keys and limits

A `SpendKey` names an organization and, optionally, one agent and one vendor. A reservation
attributes spend to its key; a limit caps every entry its key covers within a period.

| Period | Window |
|--------|--------|
| `SpendPeriod::Day` | UTC calendar day |
| `SpendPeriod::Month` | UTC calendar month |
| `SpendPeriod::Lifetime` | All recorded spend |

```rust
use adk_core::{InMemorySpendLedger, SpendKey, SpendLimits, SpendPeriod};

let ledger = InMemorySpendLedger::new(
    SpendLimits::new()
        // 50 USD per day for the whole app
        .limit(SpendKey::org("support-app").per(SpendPeriod::Day), 50_000_000)
        // 200 USD per month on Gemini
        .limit(
            SpendKey::org("support-app").with_vendor("gemini").per(SpendPeriod::Month),
            200_000_000,
        )
        // 5 USD per day for one agent
        .limit(
            SpendKey::org("support-app")
                .with_agent("urn:adk:agent:support-app/triage")
                .per(SpendPeriod::Day),
            5_000_000,
        ),
);
```

Every limit that covers a reservation is checked, so the app, vendor, and agent caps above
apply together.

## Backends

| Ledger | Crate and feature | Concurrency |
|--------|-------------------|-------------|
| `InMemorySpendLedger` | `adk-core` | One mutex; process-local, nothing survives a restart |
| `SqliteSpendLedger` | `adk-session`, `sqlite` | `BEGIN IMMEDIATE` takes the write lock before the limit check |
| `PostgresSpendLedger` | `adk-session`, `postgres` | `SELECT ... FOR UPDATE` on the organization's row |
| `RedisSpendLedger` | `adk-session`, `redis` | One Lua script per reservation |
| `MongoSpendLedger` | `adk-session`, `mongodb` | Compare-and-set on the organization document |
| `Neo4jSpendLedger` | `adk-session`, `neo4j` | Transaction that writes the organization node first |
| `FirestoreSpendLedger` | `adk-session`, `firestore` | Serializable transaction over the organization's documents |

Concurrent reservations never overshoot a cap; every backend passes the same conformance
suite (see [Durable Stores](durable-stores.md)). Limits are configuration, not data: give
every process that shares a database the same `SpendLimits`. `with_clock` replaces the
system clock, which tests use to cross a day or month boundary.

```rust
use adk_core::{SpendKey, SpendLimits, SpendPeriod};
use adk_session::SqliteSpendLedger;

let ledger = SqliteSpendLedger::new("sqlite://spend.db?mode=rwc")
    .await?
    .with_limits(SpendLimits::new().limit(SpendKey::org("support-app").per(SpendPeriod::Day), 50_000_000));
ledger.migrate().await?;
```

The SQLite and PostgreSQL ledgers check a limit against the entries committed in its window and
the holds still live, each read from an index of its own, so the check does not slow down as past
spend accumulates. `migrate` adds the two indexes to a database from ADK-Rust 3.0 and leaves its
schema version unchanged, so processes on both releases can share it during a rolling deployment.

> **Note:** On PostgreSQL, writes to `adk_spend_entries` wait while the first `migrate` after the
> upgrade builds the indexes. For a very large table, create `adk_spend_entries_committed` and
> `adk_spend_entries_reserved` beforehand with `CREATE INDEX CONCURRENTLY`:
>
> ```sql
> CREATE INDEX CONCURRENTLY adk_spend_entries_committed ON adk_spend_entries
>     (org, settled_at_us, agent, vendor, committed_micro_usd) WHERE state = 'committed';
> CREATE INDEX CONCURRENTLY adk_spend_entries_reserved ON adk_spend_entries
>     (org, expires_at_us, agent, vendor, reserved_micro_usd) WHERE state = 'reserved';
> ```
>
> A concurrent build that is interrupted leaves an index of that name which no query reads.
> `migrate` logs a warning for it and does not replace it: run `DROP INDEX CONCURRENTLY` on it,
> then create it again.

## Model spend

With a ledger on the run config, every model call made on behalf of the run reserves before
it is sent and commits once it completes, through `adk_core::ModelCallScope`. The key is the
runner's app name, the calling agent's `AgentId` (see [Agent Identity](agent-identity.md);
`urn:adk:agent:{app}/{agent}` unless configured), and the vendor. The reservation precedes the response,
so it names the vendor read from the model id (`gemini-*` is `gemini`, `claude-*` is
`anthropic`, `gpt-*`, `chatgpt*`, `codex*`, `o1`, `o3`, and `o4` are `openai`, `deepseek-*` is `deepseek`,
`grok-*` is `xai`, Mistral model families are `mistral`; unrecognized ids are `unknown`).
The cost is committed under the provider the response reports in `LlmResponse::provider` —
`bedrock` for a Claude model served by Amazon Bedrock, for example.

> **Note:** when a limit already refuses a zero-amount reservation under the reported
> provider, the cost is committed under the vendor read from the model id and a warning is
> logged. Organization and agent totals are correct either way.

### Hard caps

The reservation is an upper bound on the call's cost, `Llm::max_cost_micro_usd`, so the
committed cost never exceeds it and a cap is never overshot — apart from the result tokens of
server-run built-in tools, which the note under the table describes.

| Bound term | Value |
|------------|-------|
| Input tokens | UTF-8 byte length of every text and JSON part, tool declaration and response schema (no tokenizer emits more than one token per byte), inline media at least 16,384 tokens per part, plus 2,048 tokens of framing and 16 per message and per tool |
| Input rate | The highest of the uncached, cache-read and cache-write rates, at the long-context tier when the input bound reaches it |
| Output tokens | The request's output cap (`max_output_tokens`, reasoning and thinking included), or the model's published output limit when the request sets none |
| Output rate | The model's output rate at the same tier |
| Built-in tool fees | Each declared built-in tool at its own recorded fee, never another tool's: a per-response fee once; a per-use fee, zero included, × the uses the request allows — the tool's `max_uses`, or `max_tool_calls` in `extensions["openai"]` (OpenAI) or `extensions["muse"]` (Muse), which caps a response's built-in tool calls together and is counted against the dearest tools first. A fee recorded with an end (Meta's `code_interpreter` pilot) counts only while it stays in force for the next day. A tool the client executes (computer use, Anthropic's bash and text editor, OpenAI's `apply_patch` and a `local` shell) needs neither. A server-run tool with no recorded fee — OpenAI's `code_interpreter` and hosted shell (billed by container time), MCP, image generation, Anthropic code execution — or a per-use tool without a cap leaves the call unbounded |

> **Note:** the input tokens a server-run built-in tool's results add — search results,
> fetched pages — are billed by the provider but not bounded by the request's size, so they
> are not in the reservation. A tight cap on a run that uses server-run tools can be exceeded
> by those tokens; cap the tools' uses (`max_uses`, `max_tool_calls`) to limit them.

| Provider | Output tokens used for the bound |
|----------|----------------------------------|
| Gemini, OpenAI (Chat and Responses), OpenAI-compatible, Azure AI | Request cap, else the model's output limit |
| Anthropic | The `max_tokens` the client sends (request cap, `AnthropicConfig::max_tokens`, or the model default) |
| Groq | The model's output limit; Groq does not state whether reasoning counts toward the request cap |
| DeepSeek | The model's output limit |
| Bedrock | Request cap only |
| Ollama (local), mistral.rs | Zero: local inference has no per-token price |
| OpenRouter, OpenCode, xAI without a request cap, unpriced models | No bound |

A call with no bound reserves `UNBOUNDED_HOLD_MICRO_USD`, which every cap refuses: it is
refused wherever a limit covers its key, and runs only where none does. It then commits its
reported cost, or the `LlmSpendEstimate` when it reports none. Set an output cap on the
agent (`LlmAgentBuilder::max_output_tokens`) to keep reservations small under a tight cap.

> **Important:** a custom `Llm` wrapper must forward `max_cost_micro_usd` to the model it
> wraps; without it the wrapper's calls are unbounded and refused under a cap.

```rust
use adk_core::{RunConfig, SpendKey, SpendLimits, SpendPeriod};
use adk_runner::{LlmSpendEstimate, Runner};
use adk_session::SqliteSpendLedger;
use std::sync::Arc;

let ledger = Arc::new(
    SqliteSpendLedger::new("sqlite://spend.db?mode=rwc")
        .await?
        .with_limits(SpendLimits::new().limit(SpendKey::org("support-app").per(SpendPeriod::Day), 50_000_000)),
);
ledger.migrate().await?;

let runner = Runner::builder()
    .app_name("support-app")
    .agent(agent)
    .session_service(sessions)
    .run_config(RunConfig::builder().spend_ledger(ledger).build())
    .build()?
    // Committed by calls to unpriced models whose responses report no cost.
    .with_llm_spend_estimate(LlmSpendEstimate::per_call(50_000));
```

| What the call returned | Ledger action |
|------------------------|---------------|
| A response reporting `usage_metadata.cost` | Commit that cost at the turn-complete response |
| An error reporting usage (`AdkError::usage_metadata`), such as a response rejected for an unfinished tool call | Commit the cost it reports, under `details.provider`, before the caller sees the error |
| Responses, but no cost | Commit the bound (or, for an unbounded call, the estimate) and log a warning |
| No response (the call failed) | Release |

The committed cost includes the published fees of provider-executed built-in tools — web
search, file search, Google Search grounding — the call used; see
[Built-in tool uses and fees](../models/providers.md#built-in-tool-uses-and-fees). The
bound covers them: per-response fees once each, per-use fees up to each declared built-in
tool's `max_uses`. A request declaring a fee-bearing built-in tool without `max_uses` has no
bound, so it is refused under a cap.

A refused reservation fails the model call with the ledger's `spend.limit_exceeded` error,
so the run stops before it spends past the cap.

### What is metered

Every model call made on behalf of a run reserves, commits and releases through the same
ledger and counts against the same [run budget](../core/runner.md#run-budgets).

| Model call | Metered through | Attributed to |
|------------|-----------------|---------------|
| `LlmAgent` and `CodeActAgent` turns | `ModelCallScope::for_run` | The calling agent |
| `LlmConditionalAgent` routing | `ModelCallScope::for_run` | The routing agent |
| Post-run compaction (`EventsCompactionConfig`) | `ModelCallScope`, made current around the summarizer | The agent whose context is compacted |
| Auto-compaction (`IntraCompactionConfig`) | `ModelCallScope`, made current around the summarizer | The agent whose history is compacted |
| Auto-compaction with a strategy (`context-compaction` feature) | `ModelCallScope`, made current around the strategy | The agent whose history is compacted |
| MCP sampling (`mcp-sampling` feature) | `ModelCallScope` of the run whose tool call is in flight | The agent that called the MCP tool |

The built-in summarizers (`LlmEventSummarizer`, `SummarisationCompaction`) and
`LlmSamplingHandler` call their model through `adk_core::generate_metered`, which meters
against the scope the runner or the MCP client made current. A custom `BaseEventsSummarizer`,
`CompactionStrategy` or `SamplingHandler` is metered the same way when it calls its model
through `generate_metered` or wraps it in `adk_core::MeteredLlm`.

| Behaviour | Detail |
|-----------|--------|
| Refusal | A call the ledger or the budget refuses is never sent; a refused compaction is skipped with a warning and the run continues, a refused sampling request returns an error to the MCP server |
| Hold size | The call's upper bound; see [Hard caps](#hard-caps) |
| Sampling outside a run | Counts against the scope attached with `McpToolset::with_sampling_scope`, otherwise unmetered |
| Several runs on one MCP connection | A sampling request counts against the run whose tool call started most recently |

```rust
use adk_core::{InMemorySpendLedger, ModelCallScope};
use std::sync::Arc;

// Calls outside any run: meter them explicitly.
let scope = ModelCallScope::new()
    .with_spend_ledger(Arc::new(InMemorySpendLedger::default()), "support-app")
    .with_agent("nightly-digest");
let stream = scope.generate(model.as_ref(), request, false).await?;
```

Out of scope: evaluation judges, prompt optimizers and simulators in `adk-eval` run in the
evaluation harness, not on behalf of a run; wrap their model in `MeteredLlm` with an explicit
scope to meter them. `OpenAIResponsesClient::compact_history` and `compact_response` are
called by application code, not by the runner. Realtime sessions (`adk-realtime`) do not go
through the `Llm` trait: `RealtimeAgent` and `RealtimeRunner` meter each response
(`ResponseMeter`), and connect inside the run's `ModelCallScope`, where a GPT-Live session
is metered by duration (`LiveMeter`) — each next minute reserved on the client's clock ahead
of use, Live's running totals committed once each with an `openai-live` receipt, and the
session closed on a refusal. A GPT-Live session connected outside any scope is not metered
and logs a warning.

### Calls billed in units

Image generation, transcription and speech synthesis bill per image, per second of audio or
per character, not per token. They go through `ModelCallScope::meter`, or
`adk_core::meter_usage` against the current scope, which applies the same two gates:

| Step | Spend ledger | Run budget |
|------|--------------|------------|
| Before the call | Reserves `UsageCall::max_cost_micro_usd`, or the unbounded hold when no price is known | Refuses when a limit is reached, when no price is known under a cost cap (`budget.cost_unknown`), or when `UsageCall::units` would take a unit past `RunBudget::max_units` (`budget.units`); otherwise holds those units |
| After the call | Commits `MeteredUsage::cost_micro_usd` in micro-USD | Counts the cost and tokens, and every unit in `BudgetTracker::units`, in place of the units held |
| Call failed | Releases the hold | Counts nothing; returns the units held |

| Call | Unit | Price | Vendor key |
|------|------|-------|------------|
| `MuseImagesClient::generate`, `edit`, `generate_image`, `edit_images` | `images` returned | $0.01 per image (`muse-image-1.0`, `muse-image-2.0`); the hold covers the requested `n`, which is committed when a successful answer cannot be read | `muse` |
| `MuseVideosClient::create`, `generate` | `videoMillis` requested | $0.08 per second (`muse-video-2.0`); 10 seconds when unset, 30 for `auto`; committed when the job is accepted | `muse` |
| `MuseAsrClient::transcribe` | `audioMillis` reported | $0.18 per hour, whole seconds rounded down; the hold covers the WAV file's duration, or the 10-minute file limit when the header cannot be read | `muse` |
| `TranscribeTool` | `audioMillis` sent | The provider's `AudioBilling` rate; none for the bundled cloud providers | The provider's |
| `SpeakTool` | `characters` sent | The provider's `AudioBilling` rate; none for the bundled cloud providers | The provider's |
| `VisionRuntime::analyze_video` with `SamVideoTracker` | `frames` of the clip, per concept request | $0.20 per 1,000 frames, at least 50 frames per request (`sam-3.1`) | `muse` |

`adk_model::pricing::PricingCatalog::unit_cost_micro_usd` prices a `UsageVector` from the
catalog's per-unit prices (`muse-image-1.0`, `muse-voice-transcribe-1.0`, `sam-3.1` images and
video frames). Units are
never ledger amounts: the ledger stays in micro-USD, and a unit call is not a model call.

A `UnitRate` prices one unit: `micro_usd` per `per` units, billed in whole multiples of its
granularity, and at least `minimum_per_request` units for any request that uses the unit at
all. `UsageUnit::Frames` counts video frames analysed.

```rust
use adk_core::{UnitRate, UsageUnit};

// $0.20 per 1,000 frames, at least 50 frames per request.
let rate = UnitRate::new(UsageUnit::Frames, 200_000, 1_000).with_minimum_per_request(50);
assert_eq!(rate.cost_micro_usd(12), 10_000);
assert_eq!(rate.cost_micro_usd(900), 180_000);
```

A run that caps a unit holds each declaring call against the cap before it is sent. A run
capped at 20 images that makes 30 calls of one image each sends 20, refuses the 21st with
`budget.units` before any request, and commits 20 holds to the ledger:

```rust
use std::sync::Arc;

use adk_core::{
    BudgetTracker, MeteredUsage, ModelCallScope, RunBudget, UsageCall, UsageUnit, UsageVector,
};

async fn segment_all(images: &[Vec<u8>]) -> adk_core::Result<usize> {
    let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_units(UsageUnit::Images, 20)));
    let scope = ModelCallScope::new().with_budget(tracker);
    let one = UsageVector::new().with(UsageUnit::Images, 1);
    let mut segmented = 0;
    for _image in images {
        let call = UsageCall::new("meta", "sam-3.1")
            .with_max_cost_micro_usd(2_500)
            .with_units(one.clone());
        // The 21st call returns `budget.units` here, before the closure runs.
        scope
            .meter(call, async {
                Ok(((), MeteredUsage::new(one.clone()).with_cost_micro_usd(2_500)))
            })
            .await?;
        segmented += 1;
    }
    Ok(segmented)
}
```

| Behaviour | Detail |
|-----------|--------|
| Inside a tool | `LlmAgent`, `CodeActAgent` and the realtime runtimes make the run's scope current around every tool call (`ModelCallScope::within_tool`), so media calls a tool makes count against the run and its agent |
| Unknown price | Refused under any covering ledger limit, and under a budget cost cap unless the budget `allow_unpriced_models()`; without a cap the ledger commits the run's per-call spend estimate |
| Local models | The bundled local audio providers report no `AudioBilling` and are not metered. A local backend that meters itself declares `with_max_cost_micro_usd(0)` and commits its units at zero cost, so per-unit caps and unit counts cover local and remote calls alike |
| Kernel totals | A harness-hosted process's spend is read from its run budget, so media cost reaches the partition's daily total and `Quotas::daily_spend_cap` |
| Outside a run | Unmetered unless a scope is made current |

```rust
use std::sync::Arc;

use adk_core::{InMemorySpendLedger, ModelCallScope, SpendKey, SpendLimits, SpendPeriod};
use adk_model::muse::{ImageOptions, ImagesResponse, MuseConfig, MuseImagesClient};

async fn render(api_key: &str) -> adk_core::Result<ImagesResponse> {
    let cap = SpendKey::org("studio").with_vendor("muse").per(SpendPeriod::Day);
    let ledger = Arc::new(InMemorySpendLedger::new(SpendLimits::new().limit(cap, 1_000_000)));
    let scope = ModelCallScope::new().with_spend_ledger(ledger, "studio");
    let images = MuseImagesClient::new(MuseConfig::new(api_key, "muse-image-1.0"))?;
    // Holds $0.04 for four images, then commits $0.01 for each image returned.
    let options = ImageOptions { n: Some(4), ..ImageOptions::default() };
    scope.within(images.generate("a red barn at dawn", options)).await
}
```

## Receipts

A `Receipt` records what one metered model call asked for, was served, used and cost.
`ModelCallScope` builds one for every call it meters, whenever the scope has a run budget,
a spend ledger or a receipt sink, and stores it in each `ReceiptSink` the scope carries.

| Field | Source |
|-------|--------|
| `id` | A new `rcpt-` id for each receipt |
| `requestedModel` | The request's model id, or the model's name when the request names none |
| `servedModel` | The provider's echo (`ProviderEcho::model`), else `LlmResponse::model` |
| `tierServed` | The provider's echo (`ProviderEcho::service_tier`) only; never the requested tier |
| `provider` | `LlmResponse::provider` |
| `usage` | `ModalityUsage`: the echo's split when the provider reports one, else derived from `UsageMetadata` |
| `costMicroUsd` | `UsageMetadata::cost` in micro-USD; absent when the provider reported none |
| `requestId` | The provider's echo (`ProviderEcho::request_id`) |
| `cacheDiagnostics` | The provider's echo (`ProviderEcho::cache_diagnostics`): the prompt-cache diagnostics `CachePolicy::diagnostics` asked for, when the provider reports them; absent otherwise, and on receipts stored before the field existed |
| `inputDigest` | `Receipt::digest_request`: SHA-256 over the canonical request, media included ([Input digest](#input-digest)). Absent when the scope has neither a receipt sink nor a `DecisionTurn` reading the receipt |
| `actingAgent` | The run's acting agent (`ModelCallScope::for_run`) |
| `at` | When the receipt was made |

Each model client records what its provider reports in a `ProviderEcho`:

| Client | `requestId` | `tierServed` |
|--------|-------------|--------------|
| OpenAI Responses (`OpenAIResponsesClient`; Muse with `MuseApi::Responses`) | The response `id` | `service_tier` |
| OpenAI Chat Completions (`OpenAIClient`) | The response `id` | `service_tier` |
| OpenAI-compatible presets (`OpenAICompatible`) | The response `id` | Not echoed: each server names its tiers apart from the rate cards |
| Mistral (`OpenAICompatibleConfig::mistral`) | The response `id` | `usage.service_tier` |
| Anthropic (`AnthropicClient`) | The message `id`; the `request-id` header is not exposed on a successful response | `usage.speed` |
| Gemini `generateContent` (`GeminiModel`) | `responseId` | Not reported: `adk_gemini::GenerationResponse` has no service-tier field |
| Gemini Interactions (`GeminiModel::use_interactions_api`) | The interaction `id` | Not reported: `adk_gemini::Interaction` has no `service_tier` field |
| DeepSeek (`DeepSeekClient`) | The response `id` | None: DeepSeek serves one tier |
| Muse Chat Completions (`MuseClient`) | The response `id` | None: Muse serves one tier |
| Groq (`GroqClient`) | The response `id` | Not read |
| Ollama, Bedrock, Azure AI Inference, OpenRouter | Not read | Not read |

The call is priced at the tier the echo reports.

| `ModalityUsage` field | Counts |
|-----------------------|--------|
| `inputText`, `inputImage`, `inputAudio`, `inputVideo` | Prompt tokens per modality, cached and cache-written tokens included |
| `outputText`, `outputAudio` | Generated tokens per modality, reasoning excluded |
| `reasoning` | Reasoning and thinking tokens |
| `cacheRead` | Prompt tokens read from the provider cache |
| `cacheWriteShort`, `cacheWriteLong` | Prompt tokens written to the cache at the short (5-minute) and long (1-hour) TTL |
| `durationActiveMs`, `durationStandbyMs` | Session time for calls billed by duration |

| How the call ended | Receipt |
|--------------------|---------|
| A turn-complete response | Attached to that response at `provider_metadata["adk"]["receipt"]`, then stored |
| Responses, but none turn-complete | Stored when the stream ends |
| The stream dropped mid-call | Stored on the current Tokio runtime |
| An error reporting usage (`AdkError::usage_metadata`), such as a response rejected for an unfinished tool call | Built from the usage and `details.provider` the error reports, and stored before the caller sees the error |
| Refused, or failed before any response | None |
| A call billed in units (`ModelCallScope::meter`) | `MeteredUsage::receipt` when the client attaches one, else one naming the call's model, vendor and cost with an empty input digest |

A sink that fails is logged as a warning and never fails the call. Receipts reach the sink
of every metered call in the run: agent turns, compaction summaries, LLM routing and MCP
sampling.

```rust
use adk_core::InMemoryReceiptSink;
use adk_runner::Runner;
use std::sync::Arc;

let receipts = Arc::new(InMemoryReceiptSink::new());
let runner = Runner::builder()
    .app_name("support-app")
    .agent(agent)
    .session_service(sessions)
    .receipt_sink(receipts.clone())
    .build()?;

// After a run: one receipt per model call.
for receipt in receipts.receipts().await {
    println!("{} served {:?} for {:?} micro-USD", receipt.requested_model, receipt.served_model, receipt.cost_micro_usd);
}
```

### Input digest

The input digest identifies what a call was asked. Receipts carry it, and a `TurnJournal`
stores it to recognise a turn's input after a restart. It reads the whole request, so a run
with only a budget or a spend ledger computes none; add a receipt sink to have it.

A digest is `v1:sha256:` (`Receipt::DIGEST_PREFIX`) followed by 64 lowercase hex digits. The
`v1` format does not change: another format takes another prefix, so digests of both can be
stored side by side.

The hash is SHA-256 over lines of canonical JSON in UTF-8, each ended by one `\n`:

1. The head: `config` when the request has one, `model`, and `tools` when it declares any, as an
   array of `{"declaration":…,"name":…}` in declaration order.
2. One line per content, in order: `{"parts":[…],"role":…}`.
3. `{"previousResponseId":…}`, only when the request has one.

| Element | Canonical form |
|---------|----------------|
| Object | Members sorted by key in code point order, no whitespace |
| Field of a request, config, content or part | Its serialized name; left out while unset — `None`, an empty `stop_sequences`, `extensions`, `inline_data` or `file_data`, or `null` in an optional JSON field |
| Inline bytes (`data` of inline data and of a blob resource) | The string `sha256:<hex>` of the bytes |
| String | `"` and `\` escaped with `\`; U+0008, U+0009, U+000A, U+000C and U+000D as `\b`, `\t`, `\n`, `\f`, `\r`; other characters below U+0020 as `\u00xx` in lowercase hex; everything else as it is |
| Number with an integral value from -2^63 to 2^64 - 1 | The integer in decimal: `1`, `1.0` and `1e0` are one number |
| Any other number | `0x` and the 16 lowercase hex digits of its IEEE 754 double; a number that is not finite is `null` |

Test vectors, for a reader in another language:

| Hashed text | Digest |
|-------------|--------|
| `{"model":"gemini-4-hydrogen"}⏎{"parts":[{"text":"hello"}],"role":"user"}⏎` | `v1:sha256:7c6c1d6b59e56c63e7a40b0a7ca3ac1b868b8fa75e088cff98d1f2d6e806f86e` |
| `{"a":1,"b":[true,null],"c":0xc029000000000000,"é":0}⏎`, from `{"b":[true,null],"a":1.0,"é":-0.0,"c":-12.5}` | `v1:sha256:00a021e35257b584093269a80d701133275e28553dc2f3ed194ed86355cc7b3f` |

`⏎` stands for one `\n`. `adk-core/tests/input_digest_property_tests.rs` holds a third vector
with every part kind. `Receipt::digest_json` digests one line: decision requests and
threshold fingerprints use it.

### Reading and storing receipts

`Receipt::of_response` reads the receipt an event carries:

```rust
use adk_core::Receipt;

if let Some(receipt) = Receipt::of_response(event.llm_response.provider_metadata.as_ref()) {
    tracing::info!(receipt.id = %receipt.id, receipt.cost = ?receipt.cost_micro_usd, "model call");
}
```

| Set a sink with | Reaches |
|-----------------|---------|
| `Runner::builder().receipt_sink(..)`, `Runner::with_receipt_sink` | Every run of the runner, including runs started with their own `RunConfig` |
| `RunConfig::builder().receipt_sink(..)`, `RunConfig::add_receipt_sink` | Runs using that config |
| `ModelCallScope::with_receipt_sink` | Calls metered through that scope |
| An `InvocationHooks` whose `receipt_sink` returns one | Runs whose `invocation_hooks` hold the hook |

A model client reports what the provider echoed — the served model, the tier served, the
request id, a modality split — by attaching a `ProviderEcho` to its responses
(`ProviderEcho::attach`, at `provider_metadata["adk"]["echo"]`). A client that attaches none
produces receipts with the served model from `LlmResponse::model` and no tier or request id.

## Payment spend

The payment tools reserve each checkout total at completion under the key
`app / agent id / merchant_id`, commit it when the checkout completes, and release it when the
checkout fails. See [Payments and Commerce](payments.md#payment-policies).

## Budget tree

A `BudgetLedger` (module `budget_tree`) caps a programme → batch → slot tree across processes. Your
code calls it around its own model calls; agent, graph and team runs do not reserve in it.
`BudgetPath::new(["suave", "series-1", "slot-03"])` names a node; `BudgetCeilings` puts a ceiling
on any node, over its whole life or per day or month in an IANA time zone
(`BudgetWindow::month_in("Africa/Nairobi")`; zones other than UTC need `adk-core`'s `cron`
feature).

| Step | Behaviour |
|------|-----------|
| `reserve(path, claim, worst_case)` | Holds the worst case — `worst_case_micro_usd` prices the prompt and `max_output_tokens` at the highest applicable rate, times `1 + retries` — against every node on the path at once, or fails with `budget.ceiling_exceeded` naming the node |
| Create-only claims | A second `reserve` with the same claim returns the first hold, in whatever state it is, and holds nothing more |
| `charge(hold, Charge::Known(micro_usd))` | Settles the hold; charging it again at the same amount does nothing, so a replay never charges twice |
| `charge(hold, Charge::Uncertain)` | The provider was called and the outcome is unknown: the hold keeps counting past `DEFAULT_RESERVATION_TTL` until reconciliation settles it; it is never released to make room |
| `reconcile(statement)` | Matches `StatementLine`s to holds by request ID (`BudgetHold::with_request_id`, `with_receipts`), else by claim; matches charged holds, settles uncertain ones at the billed amount, and reports unexplained lines and still-unsettled holds; `ReconcileReport::unexplained_micro_usd` sums the difference |

A held reservation that is never charged stops counting after its time to live, as a spend
reservation does. `SpendMirroredBudgetLedger` also holds every reservation in a `SpendLedger`
under one `SpendKey`, so run budgets, spend limits and the developer panel see the same spend.
`InMemoryBudgetLedger` is process-local; `adk_session::SqliteBudgetLedger` and
`adk_session::PostgresBudgetLedger` hold budgets across processes, and every backend passes
`adk_core::budget_ledger_conformance_tests!`. A ceiling check in the two SQL ledgers reads an
index over the holds under its node, not the other holds in the table.

```rust
use adk_core::{
    BudgetCeilings, BudgetLedger, BudgetPath, BudgetWindow, Charge, InMemoryBudgetLedger,
    worst_case_micro_usd,
};

#[tokio::main]
async fn main() -> adk_core::Result<()> {
    let programme = BudgetPath::new(["suave"])?;
    let batch = programme.child("series-1")?;
    let ledger = InMemoryBudgetLedger::new(
        BudgetCeilings::new()
            .ceiling_per(programme.clone(), 300_000_000, BudgetWindow::month_in("UTC"))
            .ceiling(batch.clone(), 20_000_000),
    );

    let worst_case = worst_case_micro_usd(12_000, 4_000, 3_000_000, 15_000_000, 2);
    let hold = ledger.reserve(&batch.child("slot-03")?, "series-1/slot-03", worst_case).await?;
    ledger.charge(hold.with_request_id("req_7f2"), Charge::Known(41_250)).await?;
    Ok(())
}
```

## Error codes

| Code | Category | Meaning |
|------|----------|---------|
| `spend.limit_exceeded` | `Forbidden` | The reservation would exceed a limit; the details carry the limit key, cap, consumed, and requested amounts |
| `spend.ledger_unavailable` | `Unavailable` | The backing store failed; nothing was reserved |
| `spend.unknown_reservation` | `NotFound` | The reservation was never taken or was already settled |
| `spend.amount_too_large` | `InvalidInput` | The amount does not fit the ledger's storage |
| `budget.ceiling_exceeded` | `ResourceExhausted` | A budget-tree reservation would take a node past its ceiling; the details carry the node, ceiling, used and requested amounts |
| `budget.claim_conflict` | `Conflict` | The claim is held at another path |
| `budget.already_charged` | `Conflict` | The hold is charged at another amount; reconcile to correct it |
| `budget.unknown_claim` | `NotFound` | No hold has the claim |
| `budget.invalid_path`, `budget.time_zone` | `InvalidInput` | A path segment is empty or holds a control character; a window's time zone is unknown or needs the `cron` feature |
| `budget.ledger_unavailable` | `Unavailable` | The budget ledger's store failed; nothing was reserved |
