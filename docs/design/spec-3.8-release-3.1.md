# Spec 3.8: ADK-Rust 3.1 — decision models, current-generation models and governed live voice

| | |
|---|---|
| **Status** | Draft / RFC |
| **Builds on** | [`spec-3.1-harness-agent.md`](spec-3.1-harness-agent.md) (the governed path, standing approvals, the computer-use pack, `Effort`), [`spec-3.2-agent-kernel.md`](spec-3.2-agent-kernel.md) (wake sources, drivers and their effect classes, quotas), [`spec-3.3-harness-ui.md`](spec-3.3-harness-ui.md) (the decision contract, approvals on surfaces), [`spec-3.7-vision.md`](spec-3.7-vision.md) (frames as a usage unit, approval evidence, the computer-use grounding work) |
| **Target** | Release **3.1.0**: a minor release, additive only, with the semver gate at `minor` ([`.github/workflows/semver.yml:20`](../../.github/workflows/semver.yml)) |
| **Grounding commit** | `origin/main` @ `77ec8a228` (2026-12-09) for every `file:line` reference. Files marked *not yet on main* are read from the working tree of the downstream integration branch and cited by path only |
| **Evidence** | Fourteen research reports dated 2026-12-17/19: OpenAI GPT-6 and GPT-6.3 Astra, GPT-Live, GPT-Live 1.2, decision models, Gemini Decisions, Anthropic and Google, the official Anthropic Rust SDK, DeepSeek, Meta Muse, Mistral, a downstream desktop agent, Suave Art, and the state of the workspace. The Muse report ends with live checks run on 2026-12-19; the Mistral report rests on Mistral's published schema and docs, with no live call. Register entries FT, DT and SB come from CI runs and a live run of a downstream desktop agent ([§8](#8-defect-register)). Where two reports disagree the later, deeper one wins ([§4.4](#44-conflicts-between-reports-and-how-they-resolve)). Provider claims carry the reports' tags: **[P]** primary source, **[S]** secondary source, **[N]** looked for and not found. A claim without a tag is a code fact at the grounding commit |
| **Affected crates** | `adk-core` (request options, decision models, receipts, the turn journal, the budget tree, effect classes, policy verdicts, a standby usage unit); `adk-model` (OpenAI GPT-6 defects and surfaces, Anthropic, DeepSeek, Muse and Mistral fixes, catalog, rate cards, decision backends, routing, a Muse video client); `adk-gemini` (Decisions, regional endpoints); `adk-anthropic` (raw paths, Files and Skills GA, error detail); `adk-realtime` (GPT-Live under `openai-live`, Muse Realtime Voice under `muse-voice`); `adk-agent`, `adk-graph`, `adk-runner` (decision consumers, async tools, lanes); `adk-session` (durable journal and budget stores); `adk-tool` (intent and hidden arguments, delegated MCP OAuth); `adk-computer-use` (OpenAI computer tool, accessibility targets); `adk-eval` (calibration, judges on the trait); `adk-kernel` (effect classes re-exported from core; timing-sensitive tests); `adk-cli`, `adk-harness` (timing-sensitive tests); `adk-devtools` (size-bounded search results); `adk-payments` (auctions); NEW `adk-creative`; `cargo-adk` (template defaults); `adk-rust` (umbrella features) |
| **Stability** | Every change passes `cargo-semver-checks --release-type minor`. New features `openai-live` and `muse-voice` (adk-realtime; the second name is [Q22](#13-open-questions)) and the Cloud path of `gemini-decisions` (Preview upstream) enter as **Experimental** carve-outs in `STABILITY.md`. `adk-creative`, if it ships ([Q8](#13-open-questions)), enters at **Experimental** |

---

## 1. Summary

A person at a desk says "send that to Ana and book the room", then changes their mind halfway through the sentence. A desktop agent has to decide, several times a second and for a fraction of a cent, whether the words so far are a command, how grave the action is, and whether it may run without asking. In another room an autonomous artist runs a paid live production: each sitting is a typed model turn with images in, a hard ceiling per slot, and a receipt the buyer can check, and a crash between the charge and the artifact must neither bill twice nor lose the work. A voice-first desktop agent and Suave Art, an autonomous artist running paid productions, are both built on ADK-Rust, and both work around the framework at exactly these points.

ADK-Rust 3.0.0 has the pieces but not the shapes. Typed decisions exist only as a prompted choice with a self-reported confidence ([`adk-core/src/decision.rs:151`](../../adk-core/src/decision.rs)); no type carries a probability vector, says how a confidence was produced, or reaches the decision endpoints OpenAI and Google now sell. Effort stops at `High` ([`adk-core/src/model.rs:757`](../../adk-core/src/model.rs)) while current models take `none` to `max`. The OpenAI catalog's newest flagship is `gpt-6-astra` ([`adk-model/src/catalog.rs:266`](../../adk-model/src/catalog.rs)); `gpt-6.3-astra` and `gpt-6.2-sol` are unpriced, so a cost cap refuses them outright ([`adk-core/src/metering.rs:79`](../../adk-core/src/metering.rs)). The Responses decoder fails on output items it does not know, classifies a policy stop as retryable, and calls a compaction endpoint that does not exist ([`adk-model/src/openai/compaction.rs:35`](../../adk-model/src/openai/compaction.rs)). GPT-Live sessions run outside the realtime traits, so no Live tool call reaches the governed path. Spend is capped per run ([`adk-core/src/budget.rs:128`](../../adk-core/src/budget.rs)), never per programme across processes, and no journal makes a model turn happen once.

Release 3.1.0 closes those gaps without breaking a 3.0 caller. It adds a `DecisionModel` trait with five backends and a provenance tag on every answer; a receipt on every model call and a receipted typed decision turn; an exactly-once model-turn journal and a durable programme → batch → slot budget; a neutral vocabulary for effort, tool choice, service tiers, caching, end-user identity, configuration changes and compaction; correct and complete OpenAI GPT-6 support; GPT-Live as a governed provider, with `gpt-live-1.2` video from the browser; current Anthropic, DeepSeek, Gemini, Meta Muse and Mistral surfaces; one governance stack a desktop agent can adopt in place of its own; and current-generation models as the defaults, every one of them priced. The work ships as an ordered plan of small pull requests in six waves ([§12](#12-phased-delivery)).

---

## 2. Goals

- **G1. One decision-model trait.** Named questions — binary, choice, score, verbatim extension — over multimodal state, answered with ordered probability vectors, a confidence that records its kind, and a provenance tag. Five backends behind it: OpenAI Decisions, Gemini Decisions, System One over HTTP, a first-token logprob readout, and a structured-output adapter over any `Llm`.
- **G2. A receipt for every model call.** Requested and served model, tier served, usage by modality, cache reads and writes, cost, request ID, input digest and acting agent — the same record for an ordinary call, a decision-model call and a typed decision turn.
- **G3. Paid work that happens once.** An exactly-once model-turn journal beside the action ledger, and a durable, cross-process, hierarchical budget with worst-case reservation, create-only claims, held uncertain charges and reconciliation.
- **G4. Current-generation defaults.** Every provider default moves to the current model the research supports, each with a priced catalog entry; stale entries are retired or deprecated with dates.
- **G5. A neutral vocabulary for current model controls.** An open effort scale validated per model, `ToolChoice`, `ServiceTier` metered by the tier served, cache policy and diagnostics, end-user identity, configuration changes, compaction policy, async-tool pending results, opaque provider items, two finish reasons and a policy-stop error — all additive.
- **G6. OpenAI GPT-6, complete and correct.** Defects D1–D15 fixed, the 6.x catalog and rate cards, request hygiene for 6.2 and later, the GA `computer` tool, client-executed calls, audio and video input, async tools, persistent reasoning and steering.
- **G7. GPT-Live as a governed provider.** Its own feature, the four client bugs fixed, delegation into a governed `Runner` run, Decisions triggers, WebRTC with `gpt-live-1.2` video from the browser, sideband, telephony with DTMF, per-minute metering including video time, and reconnect.
- **G8. Anthropic's current API without exposing a 0.x SDK.** Errors classified with request IDs, raw-JSON escape hatches for new tools and fields, async tools, Files and Skills GA shapes, stale values corrected.
- **G9. DeepSeek V4.1-Flash-1214 and Gemini Decisions.** DeepSeek correct by default with its 2026-11 application APIs; a Gemini Decisions client on Studio and Cloud; the Gemini client gaps closed.
- **G10. One governance stack for desktop agents.** Effect classes in core, raise-only declared effects, a "returned unmade" outcome, expiring approvals, standing grants and pause per task, hidden and intent arguments, an exclusive desktop lane, and accessibility-first computer use.
- **G11. Downstream code on main.** Delegated MCP OAuth, auctions and (if accepted) `adk-creative` land with tests, error mapping and changelog fragments; Suave Art and downstream desktop agents get porting notes.
- **G12. A clean release.** The nightly tier green again, six timing-sensitive tests deterministic, ROADMAP and model tables current, live verification against real APIs, and the 3.1.0 release mechanics run as documented.
- **G13. Meta Muse and Mistral correct against current docs.** Muse: Ember 1.1, Image 2, Video 2 and Realtime Voice priced and reachable, the retired contributor IDs marked, and requests the API refuses stopped before sending. Mistral: Mistral 5 priced, reasoning replies read, and request fields named as Mistral's schema names them, on the existing OpenAI-compatible preset.

---

## 3. Non-goals

| Non-goal | Why | Where it belongs |
|---|---|---|
| **N1.** Device relay and push notifications | A product transport, not a framework primitive; the application owns its relay | Downstream; revisit with spec 3.2's kernel pairing |
| **N2.** A multi-device live broadcast timeline | Needs a shared timeline model the research did not design | A later spec |
| **N3.** Routine replay | Depends on the journal and lanes landing first | 3.2 or later |
| **N4.** Provider-neutral image, video and 3D generation | Four vendors with no common request shape in the research | A later spec |
| **N5.** Commerce settlement adapters | `adk-payments` is Beta and its protocols are drafts | `adk-payments` roadmap |
| **N6.** A streaming high-frequency action-policy API | No public API exists; the one named product (Skydive) has none [N] | When a provider publishes one |
| **N7.** DeepSeek OCR, TTS and STT providers | Standalone APIs outside the `Llm` path; prices are known, demand is not | 3.2, in `adk-audio` and `adk-rag` |
| **N8.** Adopting the official Anthropic Rust SDK | Pre-1.0, and 0.2.0 broke the API four hours after 0.1.0 [P] | 4.0, after the SDK reaches 1.0 |
| **N9.** Everything in [§3.1](#31-deferred-to-40) | Each needs a breaking change | 4.0 |
| **N10.** Mistral Agents and Conversations, Voxtral speech-to-text, realtime transcription and text-to-speech, Voice Agents, OCR, and embeddings (Clipstral) | Outside the Chat Completions shape the OpenAI-compatible preset speaks; Voice Agents run their pipeline and tools at Mistral, outside the governed tool path [P] | 3.2 or later: a `mistral` module in `adk-model`, Voxtral in `adk-audio`, OCR and embeddings in `adk-rag`; Voice Agents in a later spec |
| **N11.** Native video send from a Rust GPT-Live client | The workspace has no H.264 encoder; str0m 0.17 can packetize H.264, but its interop with Live is untested. Browsers send video through the SDP pass-through of [§7.7](#77-gpt-live) | A later native Live WebRTC client |

### 3.1 Deferred to 4.0

Each item reshapes an exhaustive public type. 3.1 ships the stand-in in the last column.

| Item | Why it needs a major version | 3.1 stand-in |
|---|---|---|
| `adk_core::Effort` gains `None`, `Minimal`, `XHigh`, `Max` | Exhaustive enum ([`model.rs:757`](../../adk-core/src/model.rs)) | New `#[non_exhaustive] EffortLevel` in request options ([§7.2](#72-the-neutral-vocabulary-in-adk-core)) |
| `ErrorCategory::PolicyStop` | Exhaustive enum ([`error.rs:92`](../../adk-core/src/error.rs)) | `Forbidden` with code `model.policy_stop` and `AdkError::is_policy_stop()` |
| `Part::ProviderItem` and `#[non_exhaustive]` on `Part` | Exhaustive, untagged ([`types.rs:349`](../../adk-core/src/types.rs)) | An opaque envelope inside `Part::ServerToolCall` |
| Typed `tool_choice`, `service_tier`, `end_user` fields on `GenerateContentConfig` and `LlmRequest` | Exhaustive structs with public fields ([`model.rs:721, 801`](../../adk-core/src/model.rs)) | `RequestOptions` in `extensions["adk"]` |
| Served tier, cache-write TTL split and modality fields on `UsageMetadata` | Exhaustive ([`model.rs:1006`](../../adk-core/src/model.rs)) | `Receipt` and `provider_usage` |
| New `RunConfig` fields | 22 public fields ([`context.rs:1670`](../../adk-core/src/context.rs)) | `InvocationHooks` and builder methods on `Runner` |
| `PolicyDecision` and `ToolAuthorization` variants | Exhaustive ([`policy.rs:31`](../../adk-core/src/policy.rs), [`governance.rs:2216`](../../adk-core/src/governance.rs)) | `PolicyVerdict` and `ToolGateOutcome` beside them |
| `SpendKey` hierarchy fields | Exhaustive ([`spend.rs:105`](../../adk-core/src/spend.rs)) | `BudgetPath` and `BudgetLedger` |
| `MouseButton::{Back, Forward}` | Exhaustive ([`computer.rs:45`](../../adk-core/src/computer.rs)) | `ComputerAction::ExtraButton` |
| `ModelRole::{Decision, Video}`, `#[non_exhaustive]` on `ModelRole` and `ModelLifecycle` | Exhaustive ([`catalog.rs:104, 118`](../../adk-model/src/catalog.rs)) | Decision providers keyed `openai-decisions` and `gemini-decisions`; the `muse-video-2.0` row per [Q19](#13-open-questions) |
| Cache-write TTL fields on `ModelRates` | Exhaustive with public fields ([`pricing.rs:247`](../../adk-model/src/pricing.rs)) | `RateCard` beside it |
| `DeepSeekConfig` `#[non_exhaustive]`; `ReasoningEffort::{None, Low}` | Exhaustive (`adk-model/src/deepseek/config.rs`) | `DeepSeekEffort` and `DeepSeekClient::with_effort` |
| A catch-all variant on `adk-gemini`'s `ResponseModality` | Exhaustive (`adk-gemini/src/interactions/model.rs:462`) | A tolerant decoder that keeps an unknown modality in the interaction's raw JSON and logs at `warn` |
| `RealtimeUsage` and `RealtimePricing` duration fields | Exhaustive with public fields ([`adk-realtime/src/metering.rs:55, 188`](../../adk-realtime/src/metering.rs)) | `DurationUsage` and `DurationPricing` |
| A speech-eagerness field on `RealtimeConfig` | Exhaustive with public fields ([`adk-realtime/src/config.rs:248`](../../adk-realtime/src/config.rs)) | `SpeechEagerness` on the GPT-Live session configuration ([§7.7](#77-gpt-live)) |
| Image 2 fields on Muse `ImageOptions` and `ImagesResponse` | Exhaustive with public fields ([`adk-model/src/muse/images.rs:63, 73`](../../adk-model/src/muse/images.rs)) | New `#[non_exhaustive]` request and result types ([§7.13](#713-meta-muse)) |
| Mistral fields on `OpenAICompatibleConfig` | Exhaustive with public fields ([`adk-model/src/openai_compatible.rs:45`](../../adk-model/src/openai_compatible.rs)) | Rules keyed on provider `mistral` inside the client ([§7.14](#714-mistral)) |
| `adk-anthropic` request types `#[non_exhaustive]`, `ToolUnionParam::Unknown`, an error struct, default API version `2026-10-21` | Exhaustive types; the new version rejects sampling values callers send today | Raw send and stream, typed constructors returning JSON |
| `AnthropicConfig` new fields | 23 public fields | `AnthropicClient::with_*` methods |

---

## 4. Relationship to the existing crates and specs

### 4.1 What 3.1 builds on

| Subsystem | Today at `77ec8a228` | 3.1 uses it for |
|---|---|---|
| Typed decisions | `Choice`, `Decision<T>`, `decide`, `Decider` ([`adk-core/src/decision.rs:129, 151, 183, 214`](../../adk-core/src/decision.rs)); `DecisionNode` ([`adk-graph/src/decision.rs:59`](../../adk-graph/src/decision.rs)); `DecisionAgent` ([`adk-agent/src/workflow/decision_agent.rs:56`](../../adk-agent/src/workflow/decision_agent.rs)) | Re-based on `DecisionModel` through `PromptedDecisionModel`, source-compatible |
| Model-evaluated approval | `ModelApprover` ([`adk-core/src/review.rs:502`](../../adk-core/src/review.rs)), `ToolReviewer` ([`review.rs:290`](../../adk-core/src/review.rs)) | Moved onto the trait; a score question replaces the prompted verdict |
| Eval judges | `LlmJudge` ([`adk-eval/src/llm_judge.rs:23`](../../adk-eval/src/llm_judge.rs)), `StructuredJudge` ([`adk-eval/src/structured_judge.rs:86`](../../adk-eval/src/structured_judge.rs)) | Moved onto the trait; the calibration run lives beside them |
| Governed tool path | `authorize_tool_call` ([`adk-core/src/governance.rs:2286`](../../adk-core/src/governance.rs)), `ToolPolicy::evaluate_call` ([`adk-core/src/policy.rs:309`](../../adk-core/src/policy.rs)), `PolicyCall` (`#[non_exhaustive]`, [`policy.rs:230`](../../adk-core/src/policy.rs)) | Advisory decision gate, `PolicyVerdict`, declared effects, intent arguments |
| Effect vocabulary | `ToolEffect` ([`adk-core/src/tool.rs:668`](../../adk-core/src/tool.rs)); `EffectClass` ([`adk-kernel/src/drivers.rs:134`](../../adk-kernel/src/drivers.rs)) | `EffectClass` promoted to core and extended |
| Pause and kill switch | `GovernanceControl` ([`governance.rs:148`](../../adk-core/src/governance.rs)), `GovernanceScope` `Org`/`Tenant`/`Agent`, `#[non_exhaustive]` ([`adk-core/src/governance_state.rs:52`](../../adk-core/src/governance_state.rs)) | A `Task` scope |
| Spend and budgets | `SpendLedger` ([`adk-core/src/spend.rs:376`](../../adk-core/src/spend.rs)), durable in `adk-session/src/spend.rs`; `RunBudget` ([`adk-core/src/budget.rs:128`](../../adk-core/src/budget.rs)); `ModelCallScope`, `UsageCall`, `MeteredUsage`, `meter_usage` ([`adk-core/src/metering.rs:458, 905, 957, 1060`](../../adk-core/src/metering.rs)) | Receipts, the budget tree, per-minute voice metering |
| At-most-once tool calls | `ActionLedger` ([`adk-core/src/action_ledger.rs:245`](../../adk-core/src/action_ledger.rs)), SQLite and PostgreSQL stores (`adk-session/src/sqlite_action_ledger.rs`, `postgres_action_ledger.rs`) | The model-turn journal follows its semantics |
| Steering | `Runner::steer` ([`adk-runner/src/runner.rs:2604`](../../adk-runner/src/runner.rs)), `SteeringInbox` ([`adk-core/src/steering.rs:208`](../../adk-core/src/steering.rs)) | OpenAI `response.steer`; GPT-Live barge-in |
| Computer use | `ComputerAction` (`#[non_exhaustive]`), `ComputerActuator` ([`adk-core/src/computer.rs:90, 319`](../../adk-core/src/computer.rs)); `computer_toolset_20260801` as governed tools ([`adk-computer-use/src/toolset.rs:1`](../../adk-computer-use/src/toolset.rs)) | OpenAI GA `computer`, step batches, accessibility targets |
| Realtime | `RealtimeModel` ([`adk-realtime/src/model.rs:37`](../../adk-realtime/src/model.rs)), `RealtimeSession` ([`adk-realtime/src/session.rs:76`](../../adk-realtime/src/session.rs)), governed dispatch ([`adk-realtime/src/runner.rs:1460`](../../adk-realtime/src/runner.rs)); `CallControl`, `CallAnswerer`, `OutboundDialer` ([`adk-realtime/src/telephony/mod.rs:306, 350, 397`](../../adk-realtime/src/telephony/mod.rs)) | GPT-Live behind the same traits |
| Model catalog and pricing | `MODEL_CATALOG` ([`adk-model/src/catalog.rs:249`](../../adk-model/src/catalog.rs)), `PricingCatalog` ([`adk-model/src/pricing.rs:551`](../../adk-model/src/pricing.rs)) | New defaults, rate cards, capability table |
| Per-request options | `GenerateContentConfig::extensions` ([`adk-core/src/model.rs:873`](../../adk-core/src/model.rs)); `InvocationHooks::before_model` ([`adk-core/src/callbacks.rs:255`](../../adk-core/src/callbacks.rs)) | The `adk` namespace for neutral options |

### 4.2 Specs 3.1–3.7

| Spec | Relationship |
|---|---|
| 3.1 harness agent | Keeps the governed path as the one place a tool call is decided; 3.1's verdicts, declared effects and lanes extend it, never bypass it |
| 3.2 agent kernel | Its driver effect classes become the core vocabulary; the kernel re-exports them |
| 3.3 harness UI | Approvals that expire and standing grants per task appear on the same approval cards |
| 3.5 agentic web | Its pattern — traits with conformance suites, backends that are not defaults over anyone's choice — governs the decision backends |
| 3.7 vision | Shares the computer-use grounding work; accessibility targets and set-of-marks targets resolve through one `Target` type |

### 4.3 What the research settles and leaves open

**Settled [P]:**

- OpenAI `POST /v1/decisions` is GA (2026-10-22) on `gpt-6-luna` only: 1–400 questions (64 inside GPT-Live), predicate, choice (2–255 options) and score (2–10 levels), a per-question refusal, input at $0.10 per million and output free.
- Gemini Decision 2 (2026-12-15) answers up to 1,000 keyed questions with full-range probabilities and a spread-aware score confidence; it is sensitive to batch shape, has no per-question refusal, and blocks a whole request instead.
- GPT-6.3 Astra (2026-12-11) rejects sampling parameters, appends `instructions` after `input` uncached on 6.2 and later, and adds persistent reasoning, `configuration_update`, three compaction modes, async tools and steering.
- `gpt-live-1.2` (2026-12-18) is the current Live model: audio, text and WebRTC video in. `gpt-live-1.1` stays active and is not deprecated; `gpt-live-1` shuts down on 2027-06-01. Live bills $0.05 per active minute, $0.07 while video is shared and $0.02 per standby minute, per second. US and EU data residency is published only for `gpt-live-1` and `gpt-live-1.1`.
- Meta added `muse-ember-1.1` (2026-12-07/08), `muse-image-2.0` and `muse-video-2.0` (2026-12-15) and `muse-realtime-voice-1.0` (2026-12-17), and removed `muse-spark-1.3-contributor` and `muse-spark-1.2-contributor` on 2026-12-16. Live checks on 2026-12-19 confirmed that Muse Chat Completions refuses `stop`, accepts only `tool_choice: "auto"`, requires every property in `required` under strict output, and answers the contributor IDs with 404 `model_not_found`.
- Mistral 5 Flash and Nano entered Public Preview on 2026-12-17; Codestral 25.08 retires on 2026-12-31 with no replacement named; `mistral-large-latest` resolves to Mistral Large 4, which always reasons.
- Claude 5.x rejects `thinking: enabled`, non-default sampling values and forced `tool_choice` on Opus 5.5, Sonnet 5.5 and Fable 5.x; async tools (`wait_20261101`) are GA since 2026-12-09.
- DeepSeek's `deepseek-flash` serves V4.1-Flash-1214 (2026-12-14), with real `low` effort, hosted web tools and a Files API.

**Left open:**

- Calibration of every decision endpoint is undocumented, and a peer-reviewed study shows typed decision probabilities can fail silently [P, arXiv 2611.40528]. The framework stores thresholds the user sets and makes no accuracy promise (D-3).
- Video enters a GPT-Live session only as an H.264 WebRTC track negotiated at creation [P]. The guide and the reference disagree on whether client delegations receive frames on `gpt-live-1.2` (R9). Unpublished for 1.2 [N]: residency, concurrency limits, whether speech eagerness and the new voices work on 1.1, the video billing unit and whether video shared in standby is charged, frame limits, video in stored recordings, and whether Instant Connect is public API.
- Meta publishes no API changelog [N], so most Muse capabilities documented on 2026-12-19 cannot be dated; Image 2, Video 2 and Realtime Voice carry no GA or preview label.
- The Mistral request defects MI-1…MI-4 rest on Mistral's published schema and docs; no Mistral key is available for a live call.
- Four OpenAI questions recorded as [N] in the Astra report decide metering and defaults: the `fast` tier echo, the cache lookup rule, whether the code-execution recommendation covers 6.3, and async-tool limits ([§13](#13-open-questions)).
- Gemini Live and `gemini-transcribe-1` prices are not in the research.

### 4.4 Conflicts between reports and how they resolve

| # | Earlier claim | Resolution | Source |
|---|---|---|---|
| R1 | The first Astra pass: "no video in Realtime or Live" | Live sends camera frames to client delegations as `session.delegation.video.delta`; the voice model itself takes no image | GPT-Live report §0.1 [P] |
| R2 | Inbound SIP uses `live.call.incoming` | Deprecated; `live.transport.incoming` replaces it and adds `sip_media_security` | GPT-Live report §2.3 [P] |
| R3 | Each append takes an optional `delegation_id` | Required but nullable; a non-null ID is rejected under Responses delegation | GPT-Live report §4 [P] |
| R4 | GPT-6 pricing from the first pass | The 6.3 report's rate table governs: tiers, long context, 30-minute and 12-hour cache writes, background windows, regional uplift | Astra 6.3 report [P] |
| R5 | The decision-models report's Gemini facts | The Gemini Decisions report governs: Decision 2 uses the full probability range and a spread-aware confidence; whole-request blocks, not refusals | Gemini Decisions report [P] |
| R6 | `AGENTS.md`: `gemini-4-argon` is "the efficient one" | Argon is deprecated since 2026-12-15 and routes to Carbon | Gemini Decisions report §11.5 [P] |
| R7 | Gemini 4 sampling parameters are ignored, not rejected [P] | The code refuses them before sending ([`adk-gemini/src/client.rs:660`](../../adk-gemini/src/client.rs)), as it already does for `gemini-3.8-flash`; the default change therefore changes no sampling behaviour, and the refusal stays | Anthropic and Google report |
| R8 | The 3.0 DeepSeek docs: effort `low` is served as `high` | `low` is a real level since 2026-08-13 | DeepSeek report §2.4 [P] |
| R9 | The GPT-Live report: `gpt-live-1.1` is the only snapshot, and the voice model takes no image | `gpt-live-1.2` (2026-12-18) takes video as an H.264 WebRTC track and sends up to 8 sampled frames per Responses delegation. For client delegation the 1.2 guide says no frames are sent, while the reference still defines `session.delegation.video.delta`; 3.1 reassembles frames when they arrive and depends on none | GPT-Live 1.2 report §3, §7 [P] |

### 4.5 Semver facts that shape the design

The PR tier runs `cargo-semver-checks` strict against `minor` for Stable crates; `enum_variant_added` and `constructible_struct_adds_field` are active. Every type below is public in a Stable crate unless noted.

| Type | Shape at `77ec8a228` | 3.1 rule |
|---|---|---|
| `LlmRequest`, `GenerateContentConfig`, `UsageMetadata`, `LlmResponse`, `Event`, `EventActions`, `RunConfig`, `SpendKey`, `ApprovalScope` | Exhaustive structs, public fields | No new field; new data goes to `extensions`, `provider_metadata`, new types or builder methods |
| `Effort`, `ErrorCategory`, `Part`, `PolicyDecision`, `ToolAuthorization`, `MouseButton`, `ModelRole`, `ModelLifecycle` | Exhaustive enums | No new variant; a new `#[non_exhaustive]` type sits beside each |
| `RealtimeConfig`, `RealtimeUsage`, `RealtimePricing`, `OpenAICompatibleConfig`, Muse `ImageOptions` and `ImagesResponse` | Exhaustive structs, public fields | No new field; new `#[non_exhaustive]` types, builder methods or provider-keyed rules ([§3.1](#31-deferred-to-40)) |
| `FinishReason`, `ToolEffect`, `GovernanceScope`, `ComputerAction`, `ComputerActionKind`, `NativeWebSearchTool`, `ActionOutcome`, `ReviewVerdict`, `BudgetLimit`, `EffectClass` (kernel, Beta), `UsageUnit` ([`adk-core/src/usage.rs:53`](../../adk-core/src/usage.rs)), `ReasoningReplayField` ([`openai_compatible.rs:33`](../../adk-model/src/openai_compatible.rs)), `MuseApi`, `AsrEncoding` | `#[non_exhaustive]` | New variants allowed |
| `PolicyCall`, `MeteredUsage`, `UsageCall`, `RunBudget`, `Decision<T>`, `ChoiceOption` | `#[non_exhaustive]` structs | New fields allowed |
| `Tool`, `Llm`, `ToolPolicy`, `ApprovalStore`, `ComputerActuator`, `RealtimeSession`, `CallControl` | Traits | New methods only with default bodies |
| `Decider`, `DeepSeekClient`, `Anthropic`, `AnthropicClient`, `OpenAIResponsesClient` | Private fields | New builder methods are free |

The name `Decision<T>` is taken by the prompted choice ([`decision.rs:151`](../../adk-core/src/decision.rs)); the receipted typed turn of decision 4 is therefore `DecisionTurn<T>` ([§7.4](#74-receipts-the-typed-decision-turn-the-turn-journal-and-the-budget-tree)).

---

## 5. Headline capabilities and demonstration scenarios

Each scenario is a test in a new standalone crate, `examples/release_3_1` (`release-scenarios`), in the pattern of `examples/harness_kernel`. The PR tier runs every scenario against recorded responses; the nightly tier runs the live variant of each ([§11](#11-testing-and-live-verification)). Fixtures:

- **Transcripts.** Forty labelled partial transcripts of desk commands, asides and self-corrections, with the utterance boundary and the intended action recorded.
- **Recorded sessions.** A GPT-Live session with one client delegation, one Responses delegation, a trigger, a barge-in and a `session.closed` carrying usage; an Astra 6.3 turn carrying every one of the 35 Responses item types the Live reference lists.
- **Decision batch.** Twelve questions — four binary, four choice, four score — over a screenshot and a paragraph, with recorded answers from OpenAI Decisions, Gemini Decision 2, a System One server and Claude.
- **Production.** A twenty-slot series with a programme ceiling, a batch ceiling and a $3.00 slot ceiling, and a provider statement for reconciliation.
- **Desktop.** The `computer-use-mcp` fixture application, an accessibility tree with twelve labelled elements, and a recorded `computer_call` with a five-action batch.

| # | Wave | Capability | Scenario | Pass condition | Machinery |
|---|---|---|---|---|---|
| S1 | B, D | **The fast mind** | A GPT-Live session runs a Decisions trigger on `session.input_transcript.delta` with three questions: is this a command, how grave is the action, which application | Every recorded `decision.event` becomes one `DecisionResponse` with `Readout::Native` and the trigger ID; a predicate above the stored threshold sends `response.create` once per utterance and never twice; on the forty transcripts the gate's command recall and false-start rate match the values recorded when the scenario was accepted; a property test over 1,000 random answers shows the advisory gate never turns `RequireApproval` into `Allow` | §7.3, §7.7, §7.11 |
| S2 | D | **Delegate, govern, speak, bill** | A GPT-Live call delegates "move my 3 pm"; the delegation runs a governed `Runner` run whose calendar tool needs approval | The run carries the session's acting agent; the calendar call is held, then approved; progress reaches Live as thinking and the result as one commentary append of at most 500 tokens; a barge-in during the run reaches `Runner::steer`; the spend ledger holds one duration entry equal to `active_seconds × $0.05/60 + paused_seconds × $0.02/60` to the micro-dollar, plus one receipt per backend model call | §7.7 |
| S3 | E | **A paid series that survives restarts** | Twenty slots, each a `DecisionTurn<Artwork>` with images in, under programme → batch → slot ceilings; the process is killed three times — after reservation, after the provider answered, after the artifact was written | Committed spend never exceeds any ceiling; no slot is charged twice; a turn whose input digest matches its journal record returns the stored artifact without a provider call; a turn whose digest differs is refused; a charge whose outcome is unknown keeps its hold until reconciliation; reconciliation against the statement fixture leaves zero unexplained micro-dollars | §7.4 |
| S4 | B | **One question, four backends** | The twelve-question batch goes to OpenAI Decisions (`gpt-6-luna`), Gemini Decision 2, a System One server and `claude-sonnet-5-5` through one `Arc<dyn DecisionModel>` | Answers come back in request order; every probability vector sums to 1 ± 1e-6 in option order; provenance is `Native`, `Native`, `Native` and `Prompted`; a 65-question batch to a Live delegation and a 1,001-question batch to Gemini are refused before sending by `DecisionProfile::check`; each receipt carries the requested model, the served model where the provider reports one, and the request ID | §7.3 |
| S5 | C | **A long Astra turn, replayed without storage** | `gpt-6.3-astra` with `store: false` runs an async tool, takes a `configuration_update` that adds a tool mid-turn, compacts automatically, and finishes; the history is then replayed into a second turn | No `unknown_variant` decode error on any of the 35 item types; opaque items replay byte-identical; the async call returns a pending result and its late output is delivered with the same `call_id`; no request to 6.3 carries `temperature` or `top_p`; system text travels as the leading `developer` message; `steered` and `reasoning_deadline_exceeded` endings finish with `FinishReason::Steered` and `FinishReason::DeadlineExceeded`, not errors | §7.6 |
| S6 | A | **Every default, under a cost cap** | One short turn on each provider default — OpenAI, Anthropic, Gemini, DeepSeek, OpenAI Live, Gemini Live, both decision defaults — each under `RunBudget::max_cost_usd(0.05)` | Every call is admitted (none reserves the unbounded hold); every receipt's cost equals the rate-card cost of its reported usage within 1%; every served model resolves in the catalog | §7.5 |
| S7 | E | **One governance stack for the desktop** | A desktop task asks to send a message, delete a file and click a button labelled "OK", with a standing grant for `write_local` | The send is held and its approval expires into a denial; the delete runs only after approval; a call that sets the hidden `force` argument is returned unmade as a readable result; a model-declared effect raises `write_local` to `send_external` and never lowers a class; pausing the task holds its next call boundary while a second task's calls proceed; two tasks that both need the desktop run one after the other with a `Queued` event between | §7.11 |
| S8 | E | **OpenAI computer use, governed per action** | A recorded `computer_call` with five actions on the fixture application, targets given as accessibility references | Each action passes the governed path in order; refusing the third answers the rest with the halt text and performs none of them; clicks resolve by element reference, not pixel; the screenshot returns as `computer_call_output` with `acknowledged_safety_checks` only for checks a person approved | §7.11 |

---

## 6. Architecture

```mermaid
flowchart LR
  subgraph CALLERS["Callers"]
    direction TB
    A1["LlmAgent / CodeActAgent"]
    A2["DecisionAgent / DecisionNode"]
    A3["RealtimeRunner (GPT-Live, Gemini Live, Muse Realtime Voice)"]
    A4["Applications: desktop agents, Suave Art"]
  end
  subgraph GOV["Governed path (adk-core)"]
    direction TB
    G1["authorize_tool_call"]
    G2["PolicyVerdict: allow, deny, approve-with-expiry, returned unmade, not now"]
    G3["Advisory DecisionGate (raise-only)"]
    G4["EffectClass + declared effect (raise-only)"]
    G5["Lanes, Task pause scope"]
  end
  subgraph MODELS["Model layer (adk-model, adk-gemini, adk-anthropic)"]
    direction TB
    M1["Llm clients: OpenAI Responses, Anthropic, Gemini, DeepSeek, Muse, OpenAI-compatible (Mistral)"]
    M2["RoutedLlm (escalate on low confidence, per-request override)"]
    M3["DecisionModel backends: OpenAI, Gemini, System One, logprob, prompted"]
    M4["Catalog + capability table + RateCard"]
  end
  subgraph LIVE["adk-realtime openai-live"]
    direction TB
    L1["LiveSession (WebSocket, WebRTC, sideband, SIP)"]
    L2["DelegationBridge -> governed Runner run"]
    L3["Triggers -> DecisionResponse"]
  end
  subgraph LEDGERS["Ledgers (adk-core traits, adk-session stores)"]
    direction TB
    R1["Receipt sink"]
    R2["TurnJournal (exactly-once model turns)"]
    R3["BudgetLedger (programme -> batch -> slot)"]
    R4["SpendLedger + RunBudget"]
    R5["ActionLedger"]
  end
  CALLERS --> GOV
  A1 --> M1
  A2 --> M3
  G3 --> M3
  A3 --> L1
  L1 --> L2 --> GOV
  L1 --> L3 --> M3
  M1 --> M4
  M2 --> M1
  M2 --> M3
  M1 --> R1
  M3 --> R1
  L1 --> R4
  R1 --> R4
  R2 --> R1
  R3 --> R4
  GOV --> R5
```

### Decisions

| # | Decision | Grounding |
|---|---|---|
| **D-1** | **Target 3.1.0**, titled as this spec; one release, six waves | Owner decision |
| **D-2** | **Minor release, additive only.** One pattern everywhere: new `#[non_exhaustive]` types, builder methods on clients, the per-request `extensions` map, new trait methods with default bodies. No field or variant is added to an exhaustive public type; [§3.1](#31-deferred-to-40) lists the reshaping for 4.0 | `semver.yml:20`; [§4.5](#45-semver-facts-that-shape-the-design) |
| **D-3** | **A `DecisionModel` trait in `adk-core`** with named questions in request order, multimodal state reusing `Part`, probability vectors, a typed confidence and a `Readout` provenance, per-question `Refused`/`Unsure`/`Unavailable`, a `DecisionProfile` check and a receipt. Calibration belongs to the user: a threshold store keyed by model version and question-batch fingerprint, and an `adk-eval` calibration run. The framework makes no accuracy promise | Decision-models report §3, §11; Gemini Decisions report §12 |
| **D-4** | **Receipted decision turns, a model-turn journal and a durable budget ship in 3.1**, all writing one `Receipt` type | Suave Art report gaps 1, 3, 4 |
| **D-5** | **Current-generation models become the defaults**, each priced; a changed default is a `changed` changelog entry with its price difference | [§7.5](#75-defaults-catalog-capability-table-and-rate-cards) |
| **D-6** | **A neutral vocabulary in `adk-core`**, carried in `extensions["adk"]` and new types | [§7.2](#72-the-neutral-vocabulary-in-adk-core) |
| **D-7** | **OpenAI GPT-6**: D1–D15 and the dead setters fixed first; catalog and rate cards; request hygiene; the GA `computer` tool on `ComputerActuator`; client-executed calls; audio then video input; async tools, persistent reasoning, steering; other OpenAI-only surfaces as optional later PRs | Astra 6.3 report §4 |
| **D-8** | **GPT-Live as a governed provider** under its own `openai-live` feature with an Experimental carve-out, built in the GPT-Live report's order. `gpt-live-1.2` is the Live default; a residency deployment sets `gpt-live-1.1`; speech eagerness, caller audio to the backend and browser video join the same steps | GPT-Live report §17; GPT-Live 1.2 report §6 |
| **D-9** | **`adk-anthropic` stays the public Anthropic type layer** (hybrid option d); no official-SDK type is exposed; ranked items 1–11 ship; item 12 is [Q1](#13-open-questions) | Anthropic SDK report §3.3–3.4 |
| **D-10** | **DeepSeek ranked items 1–12 and its defer list; a Gemini Decisions client** behind `decisions`, the client gaps and a catalog refresh | DeepSeek report §4; Gemini Decisions report §11 |
| **D-11** | **Governance for desktop agents**: effect classes in core, raise-only declared effects, returned unmade, expiring approvals, standing grants and pause per task, hidden and intent arguments, an exclusive desktop lane; computer use with accessibility-first targets, step batches and the OpenAI adapter | [§7.11](#711-governance-for-desktop-agents-and-computer-use) |
| **D-12** | **Downstream code lands properly on main**: delegated MCP OAuth with tests and discovery, auctions with error mapping and a non-bool API, `adk-creative` as Experimental with open enums, porting notes | Workspace report §2; Suave Art report |
| **D-13** | **Non-goals N1–N11** | [§3](#3-non-goals) |
| **D-14** | **Release hygiene**: the three failing nightly jobs, the six timing-sensitive tests (FT-1…6), stale ROADMAP rows, the `AGENTS.md` Gemini table, `CATALOG_AS_OF`, and the release mechanics of the workspace report §6 | [§10](#10-release-hygiene-and-changes-outside-the-provider-crates) |
| **D-15** | **Live verification against real APIs**: OpenAI (Astra, Decisions, GPT-Live), Anthropic, Gemini Decisions, Meta Muse, and DeepSeek and Mistral where credit exists, as `#[ignore]`d nightly tests | [§11](#11-testing-and-live-verification) |
| **D-16** | **Meta Muse and Mistral on their existing paths.** Muse: catalog and rate rows for Ember 1.1, Image 2, Video 2 and Realtime Voice; the contributor IDs retired; refused requests stopped before sending; an async Video client; Realtime Voice as an Experimental `adk-realtime` feature on GPT-Live's delegation types. Mistral: the OpenAI-compatible preset stays the 3.1 path, with provider-keyed request and response rules; its other APIs wait (N10) | Muse report §6; Mistral report, proposed changes; [§7.13](#713-meta-muse), [§7.14](#714-mistral) |

## 7. Component specifications

Type and trait sketches in this section show shape and responsibility; names may change in review, and none of them compiles today. Each subsection names the crate and feature, the code it extends, the defects it fixes (by register ID, [§8](#8-defect-register)) and its tests.

### 7.1 Crate layout and features

| Crate | Feature | Contents | New dependencies | Tier |
|---|---|---|---|---|
| `adk-core` | (always) | Modules `request_options`, `decision_model`, `receipt`, `turn_journal`, `budget_tree`, `effect`; `PolicyVerdict`, `ToolGateOutcome`; new `ComputerAction` variants; `FinishReason::{Steered, DeadlineExceeded}` | — (`sha2` is already a dependency) | Stable |
| `adk-model` | `openai` (existing) | Responses defect fixes, 6.x rate cards, OpenAI Decisions client, `computer_call` mapping, client-executed calls, audio and video input, async tools, persistent reasoning, `response.steer` | — | Stable |
| `adk-model` | `systemone` (new) | `SystemOneDecisionModel` (System One `/v1/systemone`, vLLM `/v1/decisions`) and `LogprobDecisionModel` (first-token readout over any OpenAI-compatible chat endpoint) | `reqwest` (already optional) | Stable |
| `adk-model` | `gemini-decisions` (new; implies `gemini`, `adk-gemini/decisions`) | `GeminiDecisionModel` | — | Stable; the Cloud path is an Experimental carve-out |
| `adk-model` | (always) | `RoutedLlm`, `DecisionRouter`, capability table, `RateCard` | — | Stable |
| `adk-gemini` | `decisions` (new) | `decisions::{model, builder, validate}`, `GeminiBackend::create_decision`, block decoder | — | Stable; Cloud path Experimental |
| `adk-anthropic` | (always) | Raw send and stream, detailed API errors, GA Files and Skills, typed tool constructors returning JSON | — | Stable |
| `adk-model` | `muse`, `muse-responses`, `muse-realtime` (existing) | Muse request fixes, `safety_identifier`, the Ember 1.1 preset, Image 2 request types, `MuseVideosClient`, built-in tool metering, ASR options ([§7.13](#713-meta-muse)) | — | Stable |
| `adk-model` | `openai` (existing; the Mistral preset) | Mistral rules keyed on provider `mistral` in `openai_compatible.rs` and `openai/convert.rs`; `ReasoningReplayField::ContentChunks` ([§7.14](#714-mistral)) | — | Stable |
| `adk-realtime` | `openai-live` (new; implies `openai`) | `LiveSession`, `LiveSessions` (WebRTC and SIP create), `LiveSideband`, `DelegationBridge`, `LiveResponsesDriver`, triggers, telephony, metering, `SpeechEagerness`, video-sharing sync | `reqwest` (already optional) | **Experimental** carve-out |
| `adk-realtime` | `muse-voice` (new; name per [Q22](#13-open-questions)) | Muse Realtime Voice session on the delegation types it shares with `openai-live` ([§7.13](#713-meta-muse)) | `tokio-tungstenite`, as `openai` uses | **Experimental** carve-out |
| `adk-devtools` | (always) | `grep` and `glob` results bounded by size (DT-1) | — | Stable |
| `adk-session` | `sqlite`, `postgres` (existing) | `TurnJournal` and `BudgetLedger` stores | — | Stable |
| `adk-eval` | (always) | `CalibrationRun`, judges on `DecisionModel` | — | Stable |
| `adk-computer-use` | `openai-computer` (new) | `OpenAIComputerTool`: `computer_call` batches through the governed path | `adk-model` with `openai` | Beta |
| `adk-tool` | (always); MCP features (existing) | `IntentTool` (intent and hidden arguments); delegated MCP OAuth in the MCP client | `sha2` under the MCP feature, as the working tree declares | Stable |
| `adk-payments` | (existing domain module) | Auctions | — | Beta |
| `adk-creative` | NEW crate | Brush gestures and pigment rendering ([§7.12](#712-downstream-code-on-main)) | `schemars` (workspace pin) | **Experimental** |
| `adk-rust` | `decisions` (new; `systemone`, `gemini-decisions`), `openai-live` (new) | Umbrella forwards; `decisions` joins the `full` tier; `openai-live` stays in no tier while Experimental | — | — |

Each new umbrella feature changes what links, as [`docs/feature-surface.md`](../../docs/feature-surface.md) requires, except `decisions`: it compiles modules of crates `gemini` already links (the Gemini client and the reqwest stack), so it links nothing new and is recorded there as a `kind="keep"` exception. `OpenAIDecisionModel` stays under `openai` and `RoutedLlm` under `models`.

### 7.2 The neutral vocabulary in `adk-core`

**Crate and feature:** `adk-core`, always on. **Extends:** `GenerateContentConfig::extensions` ([`model.rs:873`](../../adk-core/src/model.rs)), `Effort` ([`model.rs:757`](../../adk-core/src/model.rs)), `FinishReason` ([`model.rs:1306`](../../adk-core/src/model.rs)), `RetryHint::for_category` ([`error.rs:191`](../../adk-core/src/error.rs)), `ErrorDetails::metadata` ([`error.rs:230`](../../adk-core/src/error.rs)), `Part::ServerToolCall` ([`types.rs:433`](../../adk-core/src/types.rs)), `FunctionResponseData::{inline_data, file_data}` ([`types.rs:210`](../../adk-core/src/types.rs)), `Tool::is_long_running` ([`tool.rs:69`](../../adk-core/src/tool.rs)).

```rust
use serde::{Deserialize, Serialize};

use adk_core::{Effort, GenerateContentConfig, Part, Result};

/// Reasoning effort on the open scale current models accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum EffortLevel { None, Minimal, Low, Medium, High, XHigh, Max }

impl From<Effort> for EffortLevel {
    fn from(effort: Effort) -> Self {
        match effort {
            Effort::Low => Self::Low,
            Effort::Medium => Self::Medium,
            Effort::High => Self::High,
        }
    }
}

/// What to do when a model does not accept the requested level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum EffortPolicy { #[default] Clamp, Refuse }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolChoice { Auto, None, Required, Only(Vec<String>) }

/// The processing tier asked for; receipts record the tier the provider served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ServiceTier { Auto, Standard, Priority, Ultrafast, Flex, Batch, Scale }

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CachePolicy {
    /// Routing key for providers that take one (OpenAI `prompt_cache_key`).
    pub key: Option<String>,
    /// `Short` is Anthropic 5 m and OpenAI 30 m; `Long` is Anthropic 1 h and OpenAI 12 h.
    pub ttl: Option<CacheTtl>,
    /// Indexes into `LlmRequest::contents` after which a breakpoint is placed.
    pub breakpoints: Vec<usize>,
    /// Ask for the provider's cache diagnostics and put them on the receipt.
    pub diagnostics: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum CacheTtl { Short, Long }

/// An opaque, caller-hashed end-user identifier; never a raw address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EndUser { pub id: String }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum CompactionPolicy { Auto { threshold_tokens: Option<u64> }, OnDemand, Standalone }

/// Neutral per-request options, stored in `GenerateContentConfig::extensions["adk"]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RequestOptions {
    pub effort: Option<EffortLevel>,
    pub effort_policy: EffortPolicy,
    pub tool_choice: Option<ToolChoice>,
    pub service_tier: Option<ServiceTier>,
    pub cache: Option<CachePolicy>,
    pub end_user: Option<EndUser>,
    pub compaction: Option<CompactionPolicy>,
    /// A route of a `RoutedLlm`, by route name or by the model of one route, for this call only.
    pub model: Option<String>,
}

impl RequestOptions {
    pub const NAMESPACE: &'static str = "adk";
    /// # Errors
    /// `InvalidInput` with code `request_options.invalid` when the `adk` entry does not parse.
    pub fn from_config(config: &GenerateContentConfig) -> Result<Self> { todo!() }
    pub fn apply(self, config: &mut GenerateContentConfig) { todo!() }
}

/// A configuration change in append-only history: tools, effort or output format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ConfigChange {
    pub tools: Option<ToolSetChange>,
    pub effort: Option<EffortLevel>,
    pub output_format: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ToolSetChange { Replace(Vec<serde_json::Value>), Incremental { add: Vec<serde_json::Value>, remove: Vec<String> } }

/// A provider item the framework does not model, round-tripped unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct OpaqueItem { pub provider: String, pub item_type: String, pub payload: serde_json::Value }

impl OpaqueItem {
    /// Key that marks the envelope inside `Part::ServerToolCall`.
    pub const MARKER: &'static str = "x-adk-opaque";
    pub fn to_part(&self) -> Part { todo!() }
    pub fn from_part(part: &Part) -> Option<Self> { todo!() }
}

/// The immediate answer to an async tool call; the result arrives later under `call_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PendingToolResult { pub call_id: String, pub name: String, pub handle: String }
```

| Term | OpenAI Responses | Anthropic Messages | Gemini | DeepSeek | GPT-Live |
|---|---|---|---|---|---|
| `EffortLevel` | `reasoning.effort` none…max, per model [P] | `output_config.effort` low…max [P] | `thinking_level`; Carbon low–high, Neon and Hydrogen add `xhigh`; `minimal` returns 400 on Gemini 4 [P] | `reasoning_effort` none/low/high/max; `minimal`→low, `medium`/`xhigh`→high [P] | `delegation.responses.reasoning.effort` [P] |
| `ToolChoice` | `tool_choice` incl. `allowed_tools` [P] | `auto` only on Opus 5.5, Sonnet 5.5, Fable 5.x; forced choice returns 400 [P] | function-calling mode | `required`/named refused in thinking mode before sending [P] | `delegation.responses.tool_choice` [P] |
| `ServiceTier` | `service_tier`; `priority` ≡ Fast [P] | `speed: "fast"` on Opus 5.5 and Fable 5.2 [P] | `service_tier` `flex` (50 % off) and `priority` on Gemini 4 and the 3.x Flash models; Decisions on Cloud: a Priority header [P] | ignored [P] | `delegation.responses.service_tier` [P] |
| `CachePolicy` | `prompt_cache_key`, breakpoints, 30 m / 12 h, `prompt_cache_diagnostics` [P] | `cache_control` 5 m / 1 h [P] | `cached_content` on Gemini 3.x; Gemini 4 implicit only, with `cache_control: {mode: "off"}` from 2027-01-12 [P] | automatic, no controls [P] | — |
| `EndUser` | `safety_identifier` [P] | `metadata.user_id`; user profiles (`anthropic-user-profile-id`) through the raw path [P] | [N] | `user_id` [P] | `session.safety_identifier` [P] |
| `ConfigChange` | `configuration_update` item [P] | mid-conversation `system` messages and inline tool changes [P] | [N] | `tool_addition` (Messages, Flash) [P] | `response.item.create{configuration_update}` [P] |
| `CompactionPolicy` | `context_management`, `compaction_trigger`, `POST /v1/responses/compact` [P] | `compact-2026-09-04` [P] | [N] | — | automatic above 90 % [P] |
| `OpaqueItem` | the 35 item types | `ContentBlock::Unknown` | — | `server_tool_calls` with `signature` [P] | `response.event` items |
| `PendingToolResult` | `async: true` on the tool; nothing is sent while pending; the late output goes on the original `call_id` with the latest `previous_response_id` [P] | `tool_result.status: "running"` + `wait_20261101` [P] | — | — | — |

**Rules.**

- **Precedence.** A provider's own extension key (`extensions["openai"]["service_tier"]`) wins over the neutral option for the same control; `RequestOptions::effort` wins over `GenerateContentConfig::effort`; `None` keeps the client's configuration.
- **Validation.** Each client checks `RequestOptions` against the model's capability row ([§7.5](#75-defaults-catalog-capability-table-and-rate-cards)) before sending: an effort the model lacks is clamped to the nearest accepted level and logged at `debug`, or refused with code `model.<provider>.effort_unsupported` under `EffortPolicy::Refuse`; a rejected parameter is stripped and logged when the provider ignores it, refused when the provider returns 400.
- **Append-only history.** An `OpaqueItem` or `ConfigChange` part is never edited by compaction, redaction or a history processor; it replays unchanged to the provider that produced it and is dropped, with a `debug` log, for any other provider.
- **Finish reasons.** `FinishReason::Steered` (OpenAI `incomplete_details.reason = "steered"`) and `FinishReason::DeadlineExceeded` (`reasoning_deadline_exceeded`, Live `expired`) are terminal states, not errors.
- **Policy stop.** A provider's safety stop (OpenAI 403 `misalignment_policy_violation`, cyber policy) is `ErrorCategory::Forbidden` with code `model.policy_stop`, `retry.should_retry = false`, the provider's reason in `details.metadata["policy"]`, and `AdkError::is_policy_stop()` true. Retry loops, fallbacks and budgets treat it as final.
- **Async tools.** When the model's capability row has `async_tools` and `Tool::is_long_running()` is true, the agent records a `PendingToolResult` part in history (a `FunctionResponse` whose `annotations` carry `{"adk":{"pending":true,"handle":…}}`), keeps the turn going, and delivers the late result through `Runner::deliver_tool_result(session, call_id, value)`. Anthropic receives the pending part as `status: "running"`; OpenAI receives nothing until the late output [P]. Without the capability the run waits, as in 3.0.
- **Media in tool results.** `FunctionResponseData` already carries `inline_data` and `file_data`; 3.1 makes the OpenAI (OA-D14) and DeepSeek (DS-3) clients send them instead of dropping or moving them.
- **End-user identity.** The runner fills `RequestOptions::end_user` only when the application opts in with `Runner::builder().end_user_identity(EndUserIdentity::HashedSessionUser)`; the hash is SHA-256 of the session user ID with an application salt.
- **Per-request override.** `RequestOptions::model` is honoured by `RoutedLlm` ([§7.3](#73-decision-models)), which holds one client per route, of any provider: it names a route by the route's name, else by the model of exactly one route; that route serves the call alone with no decision asked and never escalates, a name that matches no route fails with `model.routed.unknown_model`, and a model name several routes share fails with `model.routed.ambiguous_model`. A bare provider client ignores it and logs at `debug`.

**Tests.** Unit tests per term; a property test (100+ cases) that `RequestOptions` round-trips through `extensions`; a property test that `OpaqueItem` survives compaction and history processors byte-identical; contract tests per provider that each neutral term reaches the documented wire field.

### 7.3 Decision models

**Crate and feature:** `adk-core` (trait, types, `PromptedDecisionModel`); `adk-model` (`openai`, `gemini-decisions`, `systemone`, `RoutedLlm`); `adk-gemini` (`decisions`); `adk-eval` (calibration). **Extends:** `Decider` ([`decision.rs:214`](../../adk-core/src/decision.rs)), `DecisionNode` ([`adk-graph/src/decision.rs:59`](../../adk-graph/src/decision.rs)), `DecisionAgent` ([`decision_agent.rs:56`](../../adk-agent/src/workflow/decision_agent.rs)), `ModelApprover` ([`review.rs:502`](../../adk-core/src/review.rs)), `FallbackLlm` ([`adk-model/src/fallback.rs:235`](../../adk-model/src/fallback.rs)), `ModelCallScope` ([`metering.rs:458`](../../adk-core/src/metering.rs)).

```rust
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use adk_core::{Part, Receipt, Result};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DecisionRequest {
    pub model: String,
    /// What the questions are about: text, images, documents.
    pub state: Vec<Part>,
    pub instructions: Vec<Part>,
    /// Answered in this order; names are unique and invisible to the model where the API allows.
    pub questions: Vec<NamedQuestion>,
    pub options: DecisionOptions,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct NamedQuestion { pub name: String, pub text: String, pub kind: QuestionKind }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum QuestionKind {
    Binary { true_description: Option<String>, false_description: Option<String> },
    Choice { options: Vec<ChoiceKey> },
    Score { levels: Vec<ScoreLevel> },
    /// Sent verbatim to the named provider, such as a System One `box` question.
    Extension { provider: String, body: serde_json::Value },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ChoiceKey { Text(String), Bool(bool) }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ScoreLevel { pub label: String, pub description: Option<String> }

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DecisionOptions {
    pub cache_key: Option<String>,
    pub end_user: Option<adk_core::EndUser>,
    pub priority: bool,
    /// Provider-specific fields, keyed by provider.
    pub extensions: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DecisionResponse {
    pub outcome: DecisionOutcome,
    pub answers: Vec<NamedAnswer>,
    pub receipt: Receipt,
}

/// A whole-request block (Gemini) is an outcome; a single refusal is an answer status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum DecisionOutcome { Answered, Blocked { reason: String } }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct NamedAnswer { pub name: String, pub status: AnswerStatus }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum AnswerStatus {
    Answered { answer: Answer, confidence: Confidence, readout: Readout },
    Refused { reason: String },
    /// Answered, but below the threshold the caller stored for this question.
    Unsure { answer: Answer, confidence: Confidence, readout: Readout },
    Unavailable { reason: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Answer {
    Binary { p_true: f64 },
    /// One probability per option, in request order.
    Choice { probabilities: Vec<f64> },
    /// One probability per level, in request order.
    Score { probabilities: Vec<f64> },
    Extension(serde_json::Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Confidence { pub value: f64, pub kind: ConfidenceKind }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ConfidenceKind { MaxProbability, SpreadAware, NormalizedEntropy, Prompted, ProviderDefined }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Readout { Native, LogprobReadout, Recalibrated, Sampled, Prompted }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DecisionProfile {
    pub max_questions: u32,
    pub max_choices: u32,
    pub max_score_levels: u32,
    pub image_state: bool,
    pub per_question_refusal: bool,
    pub batch_shape_sensitive: bool,
    pub readout: Readout,
    pub caches: bool,
}

impl DecisionProfile {
    /// # Errors
    /// `InvalidInput` with code `decision.profile` naming the first limit the request breaks.
    pub fn check(&self, request: &DecisionRequest) -> Result<()> { todo!() }
}

#[async_trait]
pub trait DecisionModel: Send + Sync {
    fn name(&self) -> &str;
    fn profile(&self) -> DecisionProfile;
    /// Runs inside the current `ModelCallScope`, so budgets and the spend ledger apply.
    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse>;
}
```

**Backends.**

| Backend | Crate, feature | Endpoint | Profile | Mapping notes |
|---|---|---|---|---|
| `OpenAIDecisionModel` | `adk-model`, `openai` | `POST /v1/decisions`, `gpt-6-luna` [P] | 400 questions, 255 choices, 10 levels, images, per-question refusal, `Native`, caches (`prompt_cache_key`, 30 m) [P] | The reference documents no response ID [P]; the receipt takes the HTTP request-ID header (inferred in the report) and the served model from the reply's `model`; `{type:"refusal"}` → `Refused`; choice and score confidence is the reply's `confidence` (`ProviderDefined`), `Unavailable` without one; `misalignment_policy_violation` and `cyber_policy` → `AdkError::policy_stop`; `cache_key` → `prompt_cache_key`, `end_user` → `safety_identifier`; `priority` and `prompt_cache_options` are not sent; `extensions["openai"]` and `extensions["openai-decisions"]` are both merged into the body; spend vendor `openai` |
| `GeminiDecisionModel` | `adk-model`, `gemini-decisions`; client in `adk-gemini`, `decisions` | Studio `v1beta/decisions` with `x-goog-api-key`; Cloud `aiplatform.googleapis.com` (`global`) or `aiplatform.{us,eu}.rep.googleapis.com`, ADC, `X-Goog-User-Project`, Priority header [P] | 1,000 keyed questions, 255 options, 255 score levels, image, audio, video and document state, no per-question refusal, `Native`, batch-shape sensitive, no caching [P] | `noul` → `Binary`; confidence `MaxProbability` for `noul` and `choice`, `SpreadAware` for a later model's score and `Unavailable` when it reports none (`MaxProbability` on Decision 1, named with or without `models/`), `ProviderDefined` for an extension; the request's instructions open every question's instructions, except an extension question's, which is sent as given; when any name is not a valid key, every question is keyed by position (`q0`, `q1`, …); a boolean `ChoiceKey` fails with `decision.profile`; Studio drops `priority`, and `cache_key` and `end_user` are never sent; Studio 400 with a non-empty string `error.code` (an unnamed one as `Other(code)`) and Cloud 200 with `prompt_feedback` both → `DecisionOutcome::Blocked` with every answer `Refused` [P], a block without usage costing 0; `from_google_cloud_client` takes the location of the client it wraps; no response ID or served model in the response [N]; spend vendor `gemini` |
| `SystemOneDecisionModel` | `adk-model`, `systemone` | `POST /v1/systemone` (`state`, keyed questions); vLLM `/v1/decisions` (text, 1–64 questions, needs `--logprobs-mode`) [P] | 64 questions, 255 choices, 10 levels and text state by default, `with_profile` per server; System One `Native`, vLLM `LogprobReadout` with per-question refusal | Confidence `1 − H/ln N` (`NormalizedEntropy`) over the normalised probabilities; `box` questions stay `Extension`, with a `ProviderDefined` confidence; score probabilities keyed by zero-based level index; a System One `refusal` → `Unavailable` unless the profile declares per-question refusal; a 2xx without `answers` → `model.systemone.response`; vLLM 501 → every question `Unavailable` at zero cost; both unpriced, metered in tokens |
| `LogprobDecisionModel` | `adk-model`, `systemone` | Any OpenAI-compatible chat endpoint returning `top_logprobs` | One call per question, 64 questions by default; `LabelStyle::Letters` by default (26 choices, 10 levels) | A label's probability is the summed `exp(logprob)` of the first token's top candidates (20 by default) that begin it, case-insensitively, a missing label counting 0, normalised over the labels; the confidence is the top label's share times the label mass (`ProviderDefined`); `Readout::LogprobReadout`; with no tokenizer, labels must differ in their first character and hold no whitespace, and with `LabelStyle::Names` start with an ASCII character, else `model.logprob.label_tokens` before sending; an authentication, quota or policy-stop failure on any call fails the request; the hold covers every call; priced through a rate card when `with_provider` names one, else unpriced, metered in tokens and requests |
| `PromptedDecisionModel` | `adk-core` | Any `Arc<dyn Llm>` through structured output | Model's own limits | The `Decider` path today: schema-constrained JSON; `Readout::Prompted`, `ConfidenceKind::Prompted`; a reply that names no option is an error, never a guess |

Every backend runs `DecisionProfile::check` before metering and before any network call, and digests with `DecisionRequest::input_digest`. A choice or score answer is read only when it gives every option or level one probability and they sum to 1 within 0.01; any other is `Unavailable`, never renormalised. A 2xx reply that cannot be read commits the call's hold and fails with the receipt under `details.metadata["receipts"]`, and every attempt is bounded by a 60-second total timeout (`with_request_timeout`). An `Extension` question for another provider, or a question kind a backend does not ask, is not sent and is answered `Unavailable`.

**Names and providers.** A threshold key takes `Receipt::provider`, so these strings are part of the calibration contract; the spend vendor keys spend limits.

| Backend | `DecisionModel::name()` | `Receipt::provider` | Spend vendor |
|---|---|---|---|
| `OpenAIDecisionModel` | `openai-decisions` | `openai-decisions` | `openai` |
| `GeminiDecisionModel` | `gemini-decisions` | `gemini-decisions` | `gemini` |
| `SystemOneDecisionModel::new` | `systemone` | `systemone` | `systemone` |
| `SystemOneDecisionModel::vllm_decisions` | `vllm-decisions` | `vllm` | `vllm` |
| `LogprobDecisionModel` | `logprob` | `with_provider`, else `logprob`; priced through the rate card of the provider and model when one exists | the provider |
| `PromptedDecisionModel` | the wrapped model's name | the last call's provider | the wrapped model's |

**Error codes.** Core types use `decision.*` (`decision.invalid_request`, `decision.profile`, `decision.invalid_probabilities`, `decision.invalid_choice`, `decision.blocked`, `decision.refused`, `decision.unavailable`), `decision_turn.*` and `decision_gate.*`. A backend uses `model.<provider>.*`, the provider name with hyphens as underscores (`model.openai_decisions.*`, `model.gemini_decisions.*`, `model.systemone.*`, `model.logprob.*`); a transport error from a client the backend wraps keeps that client's code (`model.gemini.*`); `RoutedLlm` uses `model.routed.*`. A request a backend does not accept fails with `decision.profile`.

**Consumers.**

| Consumer | Change | Code |
|---|---|---|
| `Decider`, `decide` | Re-based on `PromptedDecisionModel`; `Decider::with_decision_model(Arc<dyn DecisionModel>)` routes a choice to any backend; `Decision<T>` keeps its fields; `confidence` is the answer's value | [`decision.rs:183, 214`](../../adk-core/src/decision.rs) |
| `DecisionNode`, `DecisionAgent` | The `decision_model` builder method takes an `Arc<dyn DecisionModel>`; with one, the decision record in state — `DecisionNode`'s `<output_key>_decision`, `DecisionAgent`'s `output_key` — gains `readout` and `confidence_kind` (snake_case) beside the choice; without one, each record keeps its 3.0 shape | [`adk-graph/src/decision.rs:154`](../../adk-graph/src/decision.rs), [`decision_agent.rs:259`](../../adk-agent/src/workflow/decision_agent.rs) |
| `DecisionRouter` / `RoutedLlm` | An `Llm` over ordered routes that asks a decision model one choice question, `route`, about the latest user text, and serves the most likely route. An `Unsure` answer, or a confidence below `with_min_confidence`, escalates to the next route. A route that fails on a `FallbackTrigger` before its first response fails over to the next one, as `FallbackLlm` does, never after. No answer — refused, unavailable, blocked, a failed decision call, an answer that is not a choice over every route, or no user text — goes to the no-answer route (the last unless `no_answer_route` names another), so no answer never takes a cheaper route than `Unsure`; without a router, the default route serves (the first unless `default_route` names another). `build` refuses a router whose decision model takes fewer choices than there are routes. The router remembers recent choices by the decision's input digest, so a tool loop pays for one decision, and counts toward the routed model's data locality (`Remote` with unknown destinations unless declared). Every complete response carries `provider_metadata["routed"]`: route, model, reason (`decided`, `escalated`, `default`, `override`, `no_answer`) and the decision's confidence. Also honours `RequestOptions::model` ([§7.2](#72-the-neutral-vocabulary-in-adk-core)) | Beside `FallbackLlm` ([`fallback.rs:235`](../../adk-model/src/fallback.rs)) |
| `DecisionGate` | An advisory `ToolCallScreen`-style predicate in the governed path, set per agent (`LlmAgentBuilder::decision_gate`, `CodeActAgentBuilder::decision_gate`) or on a custom loop's `ToolGate::with_decision_gate`, not on `RunConfig`. It is asked only about a call the policy allows, that needs no confirmation and that no person requested; its answer can turn `Allow` into `RequireApproval`, never the reverse; a `Refused`, `Unsure` or `Unavailable` answer raises scrutiny. A call it holds is decided by a person's confirmation sources, never by the `ToolReviewer`. A call the policy holds is not assessed, so the run's reviewer may still decide it, as intended. Realtime runners, governed graph nodes, the MCP server, AWP executors, surface verbs and provider-executed built-in tools take no gate | [`authorize_tool_call`, `governance.rs:2286`](../../adk-core/src/governance.rs) |
| Post-condition checks | `PostCondition::check(screenshot, expectation)` after a governed action; a failed check returns the step as unmade | §7.11 |
| GPT-Live triggers | `decision.event` → `DecisionResponse` | §7.7 |
| `ModelApprover`, `LlmJudge`, `StructuredJudge` | `with_decision_model` asks the verdict as a score question; the legacy prompted JSON verdict, not `PromptedDecisionModel`, stays the default backend. `ModelApprover` asks `verdict` with the levels `deny`, `escalate` and `approve`: approve or deny needs the level's probability and the answer's confidence both at `min_confidence`, a tie goes to the lower level, anything else escalates, and the reviewer is `model:<DecisionModel::name()>`; whether a decision answer may approve is [Q32](#13-open-questions). A judge's score is Σ p·level over levels scored from 0.0 to 1.0 and its verdict the most likely level; `StructuredJudge` asks `score` (over a rubric's scale) then `verdict`; no answer is a `JudgeError` for `LlmJudge` and a `Fail` with score 0.0 for `StructuredJudge`. `LlmJudge::*_request` and `StructuredJudge::*_request` return each judgement's request, so its questions can be calibrated; `Evaluator::set_judge` is new | [`review.rs:502`](../../adk-core/src/review.rs), [`llm_judge.rs:23`](../../adk-eval/src/llm_judge.rs), [`structured_judge.rs:86`](../../adk-eval/src/structured_judge.rs) |

**Calibration.** `ThresholdStore` is a trait with one implementation in 3.1, `InMemoryThresholdStore`; durable stores are deferred. It keys a threshold by `(provider, model version, question fingerprint, batch fingerprint)`:

| Key part | Definition |
|---|---|
| Provider | `Receipt::provider` (the names table above) |
| Model version | The receipt's served model, else the requested model; an alias, or a backend that reports no served model, gives no isolation across a provider-side model update |
| Question fingerprint | SHA-256 over the canonical question: name, text and kind |
| Batch fingerprint | SHA-256 over the ordered list of question fingerprints, so a threshold tuned on one batch shape never applies to another — Gemini Decision 2 is batch-shape sensitive [P] |
| Not in the key | The instructions, the state and the options: a threshold tuned under one set of instructions (`ModelApprover` guidance, `DecisionModelGate` instructions) also applies under another |

A threshold records the `ConfidenceKind` and `Readout` it was tuned on; an answer of another kind or readout is not compared with it, stays `Answered` and is logged at `warn`. `adk_eval::CalibrationRun` takes labelled examples and runs a backend. A binary answer is correct when `p_true >= 0.5` matches its label, a choice or score answer when its most likely option or level is the label, and a boolean label names a boolean option. The threshold is the lowest observed confidence at which the answers at or above it reach the target accuracy (0.9 by default), chosen only with at least `min_samples` answers (20 by default), and carries its reliability curve. Every label is checked before the first call; an example whose call fails is listed in the report and the run goes on, while a budget, spend-cap or kill-switch refusal ends it. Nothing is stored until `CalibrationReport::write`, and nothing in the framework sets a threshold the user did not store. A question with no stored threshold is answered `Answered`, never `Unsure`.

**Defects fixed:** GM-1 and GM-4, the Gemini groundwork Decisions needs ([§8](#8-defect-register)). **Tests:** a conformance macro every backend passes (order, normalisation, profile refusal, block versus refusal, receipt fields); response-fixture tests per backend, OpenAI's derived from the API reference rather than live recordings; a property test (100+ cases) that `DecisionGate` never lowers a verdict; a property test that probability vectors normalise within 1e-6; `#[ignore]`d live tests for OpenAI and Gemini Studio.

### 7.4 Receipts, the typed decision turn, the turn journal and the budget tree

**Crate and feature:** `adk-core` (types and traits, in-memory implementations); `adk-session` (`sqlite`, `postgres` stores). **Extends:** `MeteredUsage` (`#[non_exhaustive]`, [`metering.rs:957`](../../adk-core/src/metering.rs)), `meter_usage` ([`metering.rs:1060`](../../adk-core/src/metering.rs)), `SpendLedger::{reserve, commit, release}` ([`spend.rs:387, 398, 405`](../../adk-core/src/spend.rs)), `DEFAULT_RESERVATION_TTL` ([`spend.rs:31`](../../adk-core/src/spend.rs)), `ActionLedger` ([`action_ledger.rs:245`](../../adk-core/src/action_ledger.rs)), `Runner::builder().spend_ledger` and `.action_ledger` ([`adk-runner/src/builder.rs:511, 492`](../../adk-runner/src/builder.rs)).

```rust
use std::fmt::Debug;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use adk_core::{AgentId, Result};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Receipt {
    pub requested_model: String,
    pub served_model: Option<String>,
    pub tier_served: Option<String>,
    pub usage: ModalityUsage,
    pub cost_micro_usd: Option<u64>,
    pub request_id: Option<String>,
    /// SHA-256 over the canonical request body, media included.
    pub input_digest: String,
    pub acting_agent: Option<AgentId>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ModalityUsage {
    pub input_text: u64, pub input_image: u64, pub input_audio: u64, pub input_video: u64,
    pub output_text: u64, pub output_audio: u64, pub reasoning: u64,
    pub cache_read: u64, pub cache_write_short: u64, pub cache_write_long: u64,
    pub duration_active_ms: u64, pub duration_standby_ms: u64,
}

/// One typed turn: structured output over any `Llm`, images in, validator-driven repair.
pub struct DecisionTurn<T> { /* model, instruction, schema, validator, repair budget, journal key */ _t: std::marker::PhantomData<T> }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Receipted<T> { pub value: T, pub receipts: Vec<Receipt>, pub repaired: u32, pub replayed: bool }

#[async_trait]
pub trait TurnJournal: Debug + Send + Sync {
    /// Create-only: exactly one caller gets `Fresh` for a key.
    async fn claim(&self, key: &TurnKey) -> Result<TurnClaim>;
    async fn complete(&self, key: &TurnKey, record: TurnRecord) -> Result<()>;
    /// The provider was called and its outcome is unknown.
    async fn mark_uncertain(&self, key: &TurnKey) -> Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TurnKey { pub scope: String, pub turn: String, pub input_digest: String }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum TurnClaim { Fresh, Completed(TurnRecord), InFlight { since: DateTime<Utc> }, Uncertain { since: DateTime<Utc> }, DigestMismatch }

/// programme → batch → slot, outermost first.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BudgetPath(Vec<String>);

#[async_trait]
pub trait BudgetLedger: Debug + Send + Sync {
    /// Holds `worst_case` (retries included) against every node on the path, or fails.
    async fn reserve(&self, path: &BudgetPath, claim: &str, worst_case_micro_usd: u64) -> Result<BudgetHold>;
    async fn charge(&self, hold: BudgetHold, charge: Charge) -> Result<()>;
    async fn reconcile(&self, statement: &Statement) -> Result<ReconcileReport>;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Charge { Known(u64), Uncertain }
```

**Rules.**

| Rule | Behaviour |
|---|---|
| One receipt type | `meter_usage` builds a `Receipt` for every metered call and puts it on `MeteredUsage::receipt`; `LlmResponse::provider_metadata["adk"]["receipt"]` carries it in the event stream; `Runner::builder().receipt_sink(Arc<dyn ReceiptSink>)` stores it. Decision-model calls and `DecisionTurn` write the same type |
| Served model and tier | From the provider's echo (`model`, `service_tier`), never from the request; a dated snapshot resolves to its family for pricing ([§7.5](#75-defaults-catalog-capability-table-and-rate-cards)) |
| Typed turn | `DecisionTurn::new(model, schema)` takes the JSON Schema of `T` as an argument — `schemars::schema_for!(T)` or a hand-written `serde_json::Value` — rather than deriving it. The validator is synchronous, `Fn(&T) -> Result<(), String>`. A reply that does not parse, or that the validator rejects, is repaired at most `repair_budget` times with the reason; it never forces `tool_choice`, which Claude 5.x rejects [P]; it accepts images as `Part::InlineData` |
| Typed turn errors | An empty input fails with `decision_turn.invalid_input` before any call; a reply still rejected when the budget is spent fails with `decision_turn.rejected`, every call's receipt under `details.metadata["receipts"]` |
| Exactly once | `DecisionTurn::with_journal(key)` arrives with the journal in E1; B8's shape takes it additively. It claims before calling. `Completed` with a matching digest returns the stored value and receipts with `replayed: true` and no provider call; `DigestMismatch` is an error; `InFlight` past its lease and `Uncertain` are errors the caller resolves — the turn is never re-sent silently. An approval is never replayed |
| Worst-case reservation | The hold is the price of `max_output_tokens` plus the prompt at the model's highest applicable rate, times `1 + retries` |
| Create-only claims | `reserve` takes a caller claim string; a second reserve with the same claim returns the first hold (SQLite `INSERT … ON CONFLICT DO NOTHING`, PostgreSQL the same, object stores `If-None-Match: *`) |
| Uncertain charges | `Charge::Uncertain` keeps the hold past `DEFAULT_RESERVATION_TTL` until reconciliation settles it; it is never released to make room |
| Reconciliation | `reconcile` matches receipts to a provider statement by request ID and amount, settles uncertain holds, and reports unexplained deltas |
| One total | Every `BudgetLedger` reservation also holds in the run's `SpendLedger`, so `RunBudget`, spend limits and the developer panel see the same spend |
| Calendar windows | Budget nodes take an IANA time zone for month and day windows (the Suave Art series bills in Africa/Nairobi months); `SpendPeriod` stays UTC |

**Tests.** Property tests (100+ cases) that concurrent reservations never exceed any node and that a replayed claim never double-charges; crash tests at each of the three kill points of S3 against SQLite and PostgreSQL (`scripts/test-postgres.sh`); a reconciliation test over the statement fixture.

### 7.5 Defaults, catalog, capability table and rate cards

**Crate and feature:** `adk-model` (always); `adk-gemini`, `adk-realtime`, `cargo-adk`, docs. **Extends:** `MODEL_CATALOG` ([`catalog.rs:249`](../../adk-model/src/catalog.rs)), `recommended_model` ([`catalog.rs:906`](../../adk-model/src/catalog.rs)), `lookup_model` ([`catalog.rs:1022`](../../adk-model/src/catalog.rs)), `ModelRates` ([`pricing.rs:247`](../../adk-model/src/pricing.rs)), `ModelPrice::cost_usd_at` ([`pricing.rs:465`](../../adk-model/src/pricing.rs)), `PricingCatalog::lookup` ([`pricing.rs:758`](../../adk-model/src/pricing.rs)), `lookup_pricing` ([`adk-model/src/openai/pricing.rs:410`](../../adk-model/src/openai/pricing.rs)).

**Defaults.** Prices are USD per million tokens (input / output, cached input in parentheses) at the standard tier unless stated.

| Constant or default site | Current value | New value | Reason |
|---|---|---|---|
| `CATALOG_AS_OF`, [`catalog.rs:21`](../../adk-model/src/catalog.rs) | `"2026-11-17"` | The date the catalog PR re-reads its sources | Snapshot date |
| `GEMINI_DEFAULT`, [`catalog.rs:24`](../../adk-model/src/catalog.rs) | `gemini-3.8-flash` ($0.75 / $3.75 (0.075) to 2026-12-31; $1.50 / $7.50 (0.15) from 2027-01-01) | `gemini-helium` ($1.50 / $7.50 (0.075)) | Owner decision 2026-12-19: Gemini Helium, GA 2026-12-18 and Google's stated successor to Hydrogen, replaces `gemini-4-hydrogen` [P]; 2× before 2027-01-01, equal after, cached input halves ([Q12](#13-open-questions)) |
| `OPENAI_DEFAULT`, [`catalog.rs:26`](../../adk-model/src/catalog.rs) | `gpt-6.1-sol` ($2 / $10 (0.10)) | `gpt-6.2-sol` ($2 / $10 (0.10)) | OpenAI's "go-to model for everyday work" and its selection default at medium effort [P]; no price change ([Q7](#13-open-questions)) |
| `ANTHROPIC_DEFAULT`, [`catalog.rs:28`](../../adk-model/src/catalog.rs) | `claude-sonnet-5-5` | unchanged | Current Balanced model ($2 / $10 (0.10)) [P] |
| `DEEPSEEK_DEFAULT`, [`catalog.rs:48`](../../adk-model/src/catalog.rs) | `deepseek-flash` | unchanged | The floating ID now serves V4.1-Flash-1214 [P] |
| `OPENAI_REALTIME_DEFAULT`, [`catalog.rs:83`](../../adk-model/src/catalog.rs); `DEFAULT_MODEL`, [`adk-realtime/src/openai/mod.rs:61`](../../adk-realtime/src/openai/mod.rs) | `gpt-realtime-2.1` | unchanged | The Realtime path keeps its model; Live has its own constant |
| `OPENAI_LIVE_DEFAULT` (new); `DEFAULT_LIVE_MODEL` in `adk-realtime/src/openai/live.rs:72` (*not yet on main*) | `gpt-live-1.1` in the working tree | `gpt-live-1.2`, in the catalog under provider `openai-live`; `gpt-live-1.1` active; `gpt-live-1` deprecated, replacement `gpt-live-1.1`, shutdown 2027-06-01 | Current model; OpenAI's quickstarts, reference examples and migration guide use it [P]; $0.05 / min active, $0.02 / min standby, plus $0.02 / min while video is shared [P]. US and EU residency is documented only for `gpt-live-1` and `gpt-live-1.1` [P], so a residency deployment sets `gpt-live-1.1` |
| `MUSE_DEFAULT`, [`catalog.rs:52`](../../adk-model/src/catalog.rs) | `muse-spark-1.3` | unchanged | Meta still recommends it for new work [P]; new Muse constants and rows in [§7.13](#713-meta-muse) |
| `MISTRAL_DEFAULT`, [`catalog.rs:64`](../../adk-model/src/catalog.rs) | `mistral-large-latest` | unchanged | Resolves to Mistral Large 4, priced at $0.70 / $2.10 (0.07) [P]; Mistral rows in [§7.14](#714-mistral) |
| `GEMINI_LIVE_DEFAULT`, [`catalog.rs:85`](../../adk-model/src/catalog.rs); `DEFAULT_MODEL`, [`adk-realtime/src/gemini/mod.rs:65`](../../adk-realtime/src/gemini/mod.rs) | `gemini-3.1-flash-live-preview` (Preview) | `gemini-live-1` (GA 2026-12-16) | Google lists it as the replacement for 3.1 Flash Live Preview and 3.8 Live [P]; priced on the Gemini API pricing page (read 2026-12-20) and served over Gemini Live and the Live Interactions API (#1622) |
| `GEMINI_TRANSCRIPTION_DEFAULT`, [`catalog.rs:89`](../../adk-model/src/catalog.rs) | `= GEMINI_DEFAULT` | open | `gemini-transcribe-1` exists (2026-12-10) [P], its price is not in the research ([Q13](#13-open-questions)); until settled the constant follows `GEMINI_DEFAULT` |
| `OPENAI_DECISION_DEFAULT` (new) | — | `gpt-6-luna` under provider `openai-decisions` | The only Decisions model [P]; $0.10 (0.01) input, output free [P] |
| `GEMINI_DECISION_DEFAULT` (new) | — | `gemini-decision-2` under provider `gemini-decisions` | Current Decisions model [P]; $0.10 input, output free; $0.11 on `us`/`eu`; priority $0.18 / $0.198 [P] |
| Role constants (new) | — | `OPENAI_FLAGSHIP = gpt-6.3-astra` ($8 / $40 (0.40)); `OPENAI_FAST = gpt-6.1-terra` ($1 / $5 (0.05)); `OPENAI_ECONOMY = gpt-6-luna` ($0.10 / $0.50 (0.01)); `ANTHROPIC_FLAGSHIP = claude-fable-5-2` ($8 / $40); `ANTHROPIC_REASONING = claude-opus-5-5` ($4 / $20); `ANTHROPIC_ECONOMY = claude-haiku-5-5` ($0.10 / $0.50 to 100K prompt); `GEMINI_FLAGSHIP = gemini-4-carbon` ($4 / $20 (0.20)); `GEMINI_ECONOMY = gemini-3.5-flash-lite` ($0.30 / $2.50) | Additive constants; per-role picks from the model-selection guidance [P] ([Q7](#13-open-questions)) |
| `Model::default`, [`adk-gemini/src/client.rs:142`](../../adk-gemini/src/client.rs) | `Model::gemini_3_8_flash()` | `Model::gemini_helium()` (new factory, beside `Model::gemini_4_hydrogen()` at [`client.rs:153`](../../adk-gemini/src/client.rs)) | Follows `GEMINI_DEFAULT` |
| `cargo adk` `--model` default, [`cargo-adk/src/main.rs:315`](../../cargo-adk/src/main.rs) | `gemini-3.8-flash` | `gemini-helium` | Follows `GEMINI_DEFAULT` |
| Template model literals, [`cargo-adk/src/provider.rs:29, 37, 45`](../../cargo-adk/src/provider.rs); generated code, [`cargo-adk/src/main.rs:2285, 2292, 2298`](../../cargo-adk/src/main.rs) | `gemini-3.8-flash`, `gpt-6.1-sol`, `claude-sonnet-5-5` | Generated from the catalog constants | One source of truth; the template test asserts the constant |
| `azure-ai` template default, [`cargo-adk/src/main.rs:2224`](../../cargo-adk/src/main.rs) | `gpt-5.5` | unchanged | Azure's catalog is not in the research |
| `adk-eval` price table, [`adk-eval/src/pricing.rs:107, 119`](../../adk-eval/src/pricing.rs) | A second hand-kept table | Derived from `PricingCatalog` | Duplicate tables drift (OA-C6) |
| `AGENTS.md` model table, `AGENTS.md:361–368` | 3.8 Flash default; Argon "the efficient one"; 3.1 Flash Live Preview; 3.8 Live rows | The values above; a decision row; Argon removed; Live rows replaced | R6 |

**Lifecycle corrections** ([`catalog.rs`](../../adk-model/src/catalog.rs)): `gemini-4-argon` (:255) → deprecated, replacement `gemini-4-carbon` [P]; `gemini-3.8-flash` → active, role note "previous generation"; `gemini-3.6-flash` (:256) and `gemini-3.1-pro-preview` (:259) gain the replacements Google's upgrade table names, `gemini-4-hydrogen` and `gemini-4-neon` [P], with the lifecycle Google lists; `gemini-3.8-live` and `-extended-thinking` (:336–340) → deprecated toward `gemini-live-1` [P]; `gemini-3.1-flash-tts-preview` (:418) → retired after 2026-12-18 [P]; `gpt-5`, `gpt-5-mini`, `gpt-5-nano`, `gpt-5-pro`, `o3` (:446–474) → retired (shut down 2026-12-11) [P]; `claude-sonnet-4-5` (:530, :537) → retired 2026-11-30 [P]; `claude-opus-4-5` → new deprecated entry, retirement 2027-01-22 [P]; `deepseek-v4-flash` (:551) → retirement date 2026-09-10 and new `deepseek-v4-flash-vision-exp` deprecated entry [P]; new active rows `gpt-6.3-astra`, `gpt-6.2-astra`, `gpt-6.2-sol`, `gpt-6.1-sol`, `gemini-live-1`, `gemini-4-live`, `gemini-decision-1`, `gemini-decision-2`, `gpt-live-1.2`, `gpt-live-1.1`; `gpt-live-1` → new deprecated entry, replacement `gpt-live-1.1`, shutdown 2027-06-01 [P]. Muse and Mistral rows are in [§7.13](#713-meta-muse) and [§7.14](#714-mistral).

**A changed default** is a `changed` changelog fragment with its price difference, as `changelog.d/README.md` prescribes for user-facing changes.

**Capability table.** A new `#[non_exhaustive] struct ModelCapabilities` per catalog row, looked up with `catalog::capabilities(provider, model)`:

| Field | Example: `gpt-6.3-astra` [P] | Example: `claude-opus-5-5` [P] | Example: `gemini-4-hydrogen` [P] |
|---|---|---|---|
| `effort_levels` | low, medium, high, xhigh, max | low, medium, high, xhigh, max | low, medium, high, xhigh |
| `default_effort` | medium (reference default) | medium | high |
| `rejects` | `temperature`, `top_p`; `instructions` uncached | `thinking: enabled`, non-default sampling, forced `tool_choice` | `minimal`, `thinking_budget`, explicit caching; sampling ignored |
| `tiers` | standard, fast, batch (no ultrafast or flex on 6.3) | standard, fast (`speed`), batch | standard, flex, priority, batch |
| `async_tools`, `persistent_reasoning`, `config_change`, `compaction` | yes, yes, yes, yes | yes, unknown, yes, on demand (beta) | unknown, unknown, unknown, none [N] |
| `context`, `max_output` | 1,050,000, 128,000 | 1,000,000, 128,000 | the catalog's Gemini 4 values ([`pricing.rs:1323`](../../adk-model/src/pricing.rs)) |

**Rate cards.** `ModelRates` keeps its shape. A new `#[non_exhaustive] struct RateCard` holds rates by tier × context band × cache-write TTL, with background-window discounts (2 h −30 %, 8 h −40 %), the regional-processing uplift (10 % in total on 6.3) and audio at 1,200 tokens per minute [P]; `PricingCatalog::with_rate_card` registers one and `ModelPrice::cost_usd_at` consults it first, keyed by the tier the receipt says was served. `gpt-6.3-astra` [P]:

| Tier | Input | Cached | Output | Write 30 m | Write 12 h |
|---|---|---|---|---|---|
| Standard ≤272K | 8.00 | 0.40 | 40.00 | 10.00 | 20.00 |
| Standard >272K | 16.00 | 0.80 | 60.00 | 20.00 | 40.00 |
| Fast ≤272K | 16.00 | 0.80 | 80.00 | 20.00 | 40.00 |
| Batch ≤272K | 4.00 | 0.20 | 20.00 | 5.00 | 10.00 |

Lookup accepts dated snapshots (`gpt-6.3-astra-2026-12-11` → `gpt-6.3-astra`), which fixes the exact-match miss in [`openai/pricing.rs:410–417`](../../adk-model/src/openai/pricing.rs) (OA-C3).

**Defects fixed:** OA-C1…OA-C6, AN-5…AN-7, DS-12, GM-5, GM-6, DOC-1. **Tests:** a catalog test that every `*_DEFAULT` and role constant has a priced, active row; a test that no `Deprecated` row has a shutdown date in the past relative to `CATALOG_AS_OF`; rate-card tests against the published tables; the S6 smoke run.

### 7.6 OpenAI GPT-6

**Crate and feature:** `adk-model`, `openai`. **Extends:** `OpenAIResponsesClient` ([`adk-model/src/openai/responses_client.rs:358`](../../adk-model/src/openai/responses_client.rs) `with_request_adapter`), `build_create_response` ([`responses_convert.rs:339`](../../adk-model/src/openai/responses_convert.rs)), `output_item_to_parts` ([`responses_convert.rs:737`](../../adk-model/src/openai/responses_convert.rs)), the wire projection ([`responses_wire.rs:16–36`](../../adk-model/src/openai/responses_wire.rs)), `create_event` ([`ws_transport.rs:521`](../../adk-model/src/openai/ws_transport.rs)), `compact_response` ([`compaction.rs:34`](../../adk-model/src/openai/compaction.rs)), `OpenAIResponsesConfig` ([`config.rs:336–439`](../../adk-model/src/openai/config.rs)).

The work follows the Astra 6.3 report's order: decode robustness first, because one unknown item fails a whole turn today.

| Step | Change | Defects |
|---|---|---|
| 1. Decode robustness | Decode `output` as `Vec<serde_json::Value>`, then project the item types async-openai 0.41.3 knows and carry every other item as an `OpaqueItem`; tolerate a typed MCP error object; accept `steered`, `reasoning_deadline_exceeded` and `max_messages` as terminal states; classify misalignment and cyber stops as `model.policy_stop`; keep compaction and `tool_search` items; pass unknown native tool declarations through verbatim; map audio and video `InlineData` and `FileData` or refuse them with a named error | OA-D1, D2, D3, D4, D11, D13, D14 |
| 2. Catalog and rate cards | 6.x rows, `RateCard` with tiers, long context, 30 m and 12 h cache writes, background windows; dated-snapshot lookup; `adk-eval` derives its table | OA-C1…C6 |
| 3. Request hygiene | Strip `temperature` and `top_p` for 6.2+ and Astra per the capability row; send system text as a leading `developer` message on 6.2+ (cacheable, unlike `instructions` [P]); apply the `RequestAdapter` and the `max_output_tokens` rewrite on the WebSocket path; wire `with_service_tier` and `with_prompt_cache_retention` into the request; send `context_management` instead of `metadata.auto_compaction`; call `POST /v1/responses/compact` with the history; keep `phase: "final_answer"` | OA-D5, D6, D7, D8, D9, D10, D12 |
| 4. Neutral core | `RequestOptions` mapping: effort clamp per model, `ToolChoice` (incl. `allowed_tools`), `ServiceTier` with the served tier on the receipt, `CachePolicy` (breakpoints, TTL, diagnostics), `EndUser` → `safety_identifier`, `CompactionPolicy`, `ConfigChange` → `configuration_update` | — |
| 5. Client-executed calls | `shell_call`, `apply_patch_call`, `local_shell_call`, `computer_call`, `tool_search_call` and `mcp_approval_request` become governed tool calls whose outputs return as the matching `*_output` item; `mcp_approval_response` is written from the confirmation decision | OA-D15 |
| 6. Multimodal input | `input_audio` (billed at 1,200 tokens per minute [P]), then video through `video_read` and file inputs; screenshots in tool outputs | OA-D14 |
| 7. Long-running control | Async tools (`async: true`, late `call_id`); persistent reasoning (`clock` tool, `reasoning_deadline`, `current_time_reminder` items replayed in order, effort omitted [P]); `response.steer` over WebSocket from `Runner::steer` | — |
| 8. Optional later PRs | Programmatic tool calling, tool search, multi-agent items, `input_transformations`, `prewarm`, Batch client, webhooks beyond `adk-server`'s receiver | — |

```rust
use adk_core::{ComputerAction, OpaqueItem, Result};

/// One Responses output item, projected or carried opaque (OA-D1).
pub enum ProjectedItem {
    Known(async_openai::types::responses::OutputItem),
    Opaque(OpaqueItem),
}

/// Maps a GA `computer_call` to an ordered batch the governed toolset runs (§7.11).
pub fn computer_call_actions(item: &serde_json::Value) -> Result<Vec<ComputerAction>> { todo!() }
```

**Tests.** A decode fixture with all 35 item types; wire snapshots per step; the dead-setter test asserting `service_tier` reaches the body; WebSocket and HTTP produce identical bodies for the same request; S5; `#[ignore]`d live tests on `gpt-6.3-astra` (async tool, compaction, `store: false` replay) and `gpt-6.2-sol` (computer call, recorded application).

### 7.7 GPT-Live

**Crate and feature:** `adk-realtime`, `openai-live` (new; Experimental carve-out). **Starts from:** `adk-realtime/src/openai/live.rs` (*not yet on main*): a standalone primary-WebSocket client with client delegation only — URL at :68, `DEFAULT_LIVE_MODEL` at :72, `LiveUsage` at :142, `LiveDelegation` at :149, `#[non_exhaustive] LiveEvent` at :183, `LiveSession` at :283, the append check at :400. **Extends:** `RealtimeModel` ([`model.rs:37`](../../adk-realtime/src/model.rs)), `RealtimeSession` ([`session.rs:76`](../../adk-realtime/src/session.rs)), governed dispatch ([`runner.rs:1460–1472`](../../adk-realtime/src/runner.rs)), `CallControl::send_dtmf` ([`telephony/mod.rs:340`](../../adk-realtime/src/telephony/mod.rs)), `DtmfTones` ([`telephony/mod.rs:257`](../../adk-realtime/src/telephony/mod.rs)), `DialRequest` ([`telephony/mod.rs:375`](../../adk-realtime/src/telephony/mod.rs)), `Runner::steer` ([`adk-runner/src/runner.rs:2604`](../../adk-runner/src/runner.rs)).

The build order is the GPT-Live report's (§17); numbers in brackets are rows of its gap table, and `1.2/n` is row n of the GPT-Live 1.2 report's gap table (§5), whose additions join steps 1, 2, 3, 6 and 7.

| Step | Change | Defects |
|---|---|---|
| 1. Feature and correctness | Move `live` from the Stable `openai` feature to `openai-live`; the append guard counts tokens and refuses over 500, and refuses a non-null `delegation_id` under Responses delegation [9]; `error` becomes `LiveEvent::Error { code, kind, param, client_event_id, fatal }`, and only a fatal error ends the loop [21]; `session.closed` yields `CloseReason` and duration usage [19, 20]; `with_base_url` for `us.api` and `eu.api` residency [3], whose documented models are `gpt-live-1` and `gpt-live-1.1`, so a residency deployment sets `gpt-live-1.1` [P] [1.2/15]; the telephony docs stop saying OpenAI has no outbound calls or DTMF [28] | GL-1…GL-6 |
| 2. Configuration | Four audio formats [4]; `Voice::{Named, Custom { id }}` [5]; multi-role startup `input` within 128 messages and 8,192 tokens [7]; `safety_identifier` from `EndUser` and an instructions length check [8]; `store`; `acknowledgement_delay_ms` [10]; mute and unmute [16]; `play_fixture` with the 30 s and 1.92 M-character guard [17]; caller-supplied event IDs [34]; `SpeechEagerness` (`low`, `medium` by default, `high`), startup-only: refused in `session.update` before sending, and read back from `session.started` as an `Option` that is `None` when an older snapshot omits it [P] [1.2/4, 1.2/14]; `ResponsesBackend::include_input_audio(bool)`, creation-only: each delegated request carries up to 15 s of the caller's latest turn to an audio-input backend model, and `update_delegation()` refuses a change [P] [1.2/5]; `OPENAI_LIVE_VOICES`, the 48 built-in names, returned by `available_voices()`, with `Voice::Named` kept an open string because the API accepts names outside the SDK's 23-value enum [P] [1.2/11] | — |
| 3. Production topology | `LiveSessions::create_webrtc(offer, config)` for browser apps (server-created session, `transport.dcid` in the body) [23]; it forwards the browser's SDP offer unchanged, so ADK needs no codec, and logs at `warn` when the model is `gpt-live-1.2` and the offer has no H.264 `m=video` section, since video cannot be added to a session later [P] [1.2/6]; `LiveSession::video_sharing_changed(on)` sends the documented silent `session.instructions.append` (`delegation_id: null`) when sharing starts or stops, and repeats the state on `session.resumed` [P] [1.2/8]; `DataChannelPolicy` whose default lets the browser send only mute, unmute and close, so a page cannot change instructions, tools or what Live says [24]; `LiveSideband::attach(session_id)` with `event_id` dedupe over the 3 s replay and reflected audio [25]; standby `idle_timeout_s` and `wake_policy` [22]; only microphone speech wakes a session, and the first frame after a wake can be the last one received in standby [P] [1.2/12] | — |
| 4. Delegation | `DelegationBridge` for client delegation [11]; `LiveResponsesDriver` for Responses delegation, with client-actioned items read from the inner `response.output_item.done` and run through the governed path [12–14]; Decisions delegation and transcript triggers on the shared decision types [15] | — |
| 5. Telephony | `CallAnswerer`/`CallControl` for inbound SIP via `live.transport.incoming` (the deprecated `live.call.incoming` accepted) [26]; `OutboundDialer` for outbound SIP with a warning that a retry after 502 or 504 can dial twice [27]; DTMF send and receive and a neutral `CallProgress` event [28]; store, fork, recording and reconnect through `SessionContinuation` [29] | — |
| 6. Media | Video is an H.264 WebRTC track on `gpt-live-1.2`, sent by the browser through step 3; 3.1 sends no video from Rust (N11). Under Responses delegation Live forwards up to 8 sampled frames per delegation to an image-capable backend model, and `LiveResponsesDriver` meters their image tokens from the nested `response.event` usage [P] [1.2/9]. Client-delegation frames (`session.delegation.video.delta`) are reassembled per delegation into image parts for the delegated run when they arrive [30]; no code depends on their arriving (R9) [1.2/10]; images to a Responses backend [31] | — |
| 7. Metering and limits | `DurationUsage` and `DurationPricing` ($0.05 active, $0.02 standby, and $0.02 more while video is shared, per second [P]) into the spend ledger; `video_ms` is measured on the client from the track turning on and off, because `session.usage.updated` reports no video time [P] [1.2/3]; standard-catalog `UnitPrice` rows for each `openai-live` row — `AudioMillis` at 50,000 µUSD per 60,000 ms, and `VideoMillis` at 20,000 µUSD per 60,000 ms on `gpt-live-1.2` — with a new `UsageUnit` variant for standby milliseconds at 20,000 per 60,000, and `PriceVendor::OpenAI` billing `openai-live` [1.2/2]; the 15 s WebRTC initialisation charge credited when the session reports [P]; a session-concurrency limiter honouring `Retry-After` [33] | — |
| 8. Trait integration | `LiveSession` implements `RealtimeSession`; operations Live lacks (`commit_audio`, `create_response`, `interrupt`, `send_tool_response`) return `RealtimeError::Unsupported`, as LiveKit and Pydantic AI do [S] [1] | — |

```rust
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use adk_core::{Agent, Result};
use adk_runner::Runner;

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LiveDelegationMode {
    Client { ack_delay_ms: Option<u16> },
    Responses(ResponsesBackend),
    Decisions(Vec<adk_core::NamedQuestion>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CloseReason { Requested, Expired, Content, RemoteHangup, ConnectionLost }

/// Turns `session.delegation.created` into a governed run and its outcome into appends.
pub struct DelegationBridge {
    runner: Arc<Runner>,
    agent: Arc<dyn Agent>,
    transcript: TranscriptBuffer,
}

#[async_trait]
pub trait DelegationHandler: Send + Sync {
    /// Progress goes back as `session.thinking.append`, the verified result as one
    /// `session.commentary.append` of at most 500 tokens, both with the delegation ID.
    async fn on_delegation(&self, delegation: LiveDelegation, context: DelegationContext) -> Result<()>;
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[non_exhaustive]
pub struct DurationPricing { pub active_per_minute_usd: f64, pub standby_per_minute_usd: f64, pub video_per_minute_usd: f64 }

/// Active and standby time come from the session's usage events; video time from the
/// client, since the API reports none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DurationUsage { pub active_ms: u64, pub standby_ms: u64, pub video_ms: u64 }

/// Fixed at session start; `session.update` and fork overrides are refused before sending.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum SpeechEagerness { Low, #[default] Medium, High }
```

**Rules.**

- **Governed delegation.** The bridge runs the delegation as a `Runner` run with the Live session's acting agent, so `authorize_tool_call` decides every tool; a held call tells Live through `session.thinking.append` that approval is pending.
- **Barge-in.** No API cancels a delegation [P]. A new user utterance during a run goes to `Runner::steer`; an explicit stop cancels the run; a result whose task revision is stale is discarded, never spoken.
- **Triggers.** At most two, one per transcript event type [P]; each `decision.event` becomes a `DecisionResponse` with the trigger ID; the application's threshold decides whether to send `response.create`, which can force a delegation [P].
- **Reconnect.** No resume handle exists [P]: reconnect forks a stored session, or creates a new one seeded with saved `input` history, and re-routes late delegation results.
- **Video.** Video enters only on `gpt-live-1.2`, as an H.264 track negotiated in the WebRTC offer at creation; a session created without it is recreated to add video [P]. The design depends on no client-delegation frame arriving (R9).
- **Fork immutability.** Forks inherit `speech_eagerness` and `include_input_audio` and reject overrides, even an explicit `false`, so `fork()` refuses both before sending [P].
- **Visual facts.** Compaction carries text forward but no frames, and frames sent to a Responses backend are not replayed in later delegations [P]; the bridge keeps verified visual facts in application state, not in Live history.

**Tests.** Recorded-session tests for every row; the append guard against a tokenizer fixture; property tests (100+ cases) for frame reassembly and sideband dedupe; telephony conformance through the existing call-trait suite; S1 and S2; wire snapshots of `session.start` carrying `speech_eagerness` and `include_input_audio`; an SDP fixture with an H.264 `m=video` section, and the warning for an audio-only offer on `gpt-live-1.2`; the guide's worked example as a unit test — 120 s active with 60 s of video costs $0.12 [P]; fork-override refusal; a recorded Responses delegation whose nested usage carries image tokens, counted by the cost cap; `#[ignore]`d live tests: start a `gpt-live-1.2` session with `speech_eagerness: "low"` and read the value back from `session.started`, one client delegation round trip, a trigger, `session.closed` usage within one second of wall time.

### 7.8 Anthropic

**Crate and feature:** `adk-anthropic` (always) and `adk-model`, `anthropic`. **Decision:** `adk-anthropic` stays the public type layer; no type of the official `anthropic` 0.x crate appears in any public API; the 4.0 redesign revisits adoption at SDK 1.0.

| # | Change | Crate | Code at `77ec8a228` | Register |
|---|---|---|---|---|
| 1 | Map each non-HTTP `adk_anthropic::Error` to a real category (`Serialization`/`Encoding` → `Internal` with a decode code; `Streaming` → `Unavailable` or by its embedded `error.type`; `Io`/`HttpClient` → `Unavailable`; `Validation`/`Url` → `InvalidInput`; `Abort` → `Cancelled`; `Unknown`/`ToDo` → `Internal`); never record upstream status 0 | `adk-model` | [`adk-model/src/anthropic/client.rs:856, 967–969`](../../adk-model/src/anthropic/client.rs) | AN-1 |
| 2 | Opt-in detailed API errors (`Anthropic::with_detailed_errors`) carrying status, `error_type`, message, request ID and `retry_after` for every status; `adk-model` turns it on, so request IDs reach `AdkError` for 400, 401, 403, 404 and 429 | both | [`adk-anthropic/src/client.rs:812–883`](../../adk-anthropic/src/client.rs) | AN-2 |
| 3 | Raw send and stream of a `serde_json::Value` body returning the typed `Message` and stream; `RequestAdapter` sends unmodelled top-level fields through the raw path instead of failing; `built_in_tools` that `ToolUnionParam` cannot hold pass through as JSON instead of `model.anthropic.invalid_tool` | both | [`adk-model/src/anthropic/client.rs:529`](../../adk-model/src/anthropic/client.rs) | AN-3 |
| 4 | Async tools: a long-running tool answers `tool_result.status: "running"`, `wait_20261101` is declared, the late result is delivered; gated on the model's capability row | `adk-model` | — | — |
| 5 | Stale values: drop `claude-opus-4-8` from fast mode and fix the fast-mode docs; Sonnet 4.5 retired; Opus 4.5 deprecated (2027-01-22); 128 MB first-party request limit, 32 MB kept for other base URLs; memory stores send `agent-memory-2026-07-22` | both | [`adk-model/src/anthropic/client.rs:143–145`](../../adk-model/src/anthropic/client.rs); [`adk-anthropic/src/pricing.rs:196–201`](../../adk-anthropic/src/pricing.rs); [`catalog.rs:530, 537`](../../adk-model/src/catalog.rs); [`adk-anthropic/src/types/message_create_params.rs:28`](../../adk-anthropic/src/types/message_create_params.rs); [`adk-anthropic/src/managed_agents/client.rs:1082, 1758`](../../adk-anthropic/src/managed_agents/client.rs) | AN-5…AN-8 |
| 6 | Files and Skills GA: `FilePage` and `list_files_page`, `expires_in_seconds`; GA `Skill` and `SkillVersion` with multipart `create_skill_files`; `serde(default)` on `has_more`; the current Skills methods deprecated ([Q3](#13-open-questions)); their live tests run in the nightly secrets tier | `adk-anthropic` | [`adk-anthropic/src/client.rs:1755, 1780`](../../adk-anthropic/src/client.rs); [`types/paginated_list.rs:11`](../../adk-anthropic/src/types/paginated_list.rs); [`types/skills.rs:5`](../../adk-anthropic/src/types/skills.rs); [`files/client.rs:276`](../../adk-anthropic/src/files/client.rs) | AN-9, AN-10 |
| 7 | With `api_version` `2026-10-21` or later, refuse `temperature`, `top_p` and `top_k` on every model before sending; the default version stays `2023-06-01` until 4.0 | `adk-model` | [`adk-anthropic/src/client.rs:86`](../../adk-anthropic/src/client.rs); `rejects_sampling` at [`adk-model/src/anthropic/client.rs:63`](../../adk-model/src/anthropic/client.rs) | AN-11 |
| 8 | Typed constructors returning JSON: `tools::web_search_20260318()`, `tools::web_fetch_20260318()`, `tools::wait_20261101()`, `tools::code_execution_20260521()`, `tools::memory_20250818()` | `adk-anthropic` | — | — |
| 9 | Managed Agents: agent update and versions, session update, deployments and runs, environment list and update, work poll, ack and heartbeat. Paths and fields are unverified against the live API and marked so in rustdoc and docs; `budget` and the work queue need a sourced research addendum before 3.1.0 (decision D-11) | `adk-anthropic`, `managed-agents` | — | — |
| 10 | `AnthropicClient::with_auth_token`, an environment constructor reading `ANTHROPIC_AUTH_TOKEN`, an async refreshable-token hook | `adk-model` | — | — |
| 11 | Honour `x-should-retry` in `Anthropic`'s retry loop (`false` stops a retry; `true` never retries a 4xx; multipart uploads never retry); make the 60 s `retry-after` cap configurable. `AnthropicClient` retries on the error category: `adk_anthropic::Error` has no field for the header until 4.0 | `adk-anthropic` | [`adk-anthropic/src/client.rs:753`](../../adk-anthropic/src/client.rs) | AN-12 |
| 12 | Cloud platforms through the pinned SDK behind an off-by-default feature | `adk-model` | — | [Q1](#13-open-questions) |

Neutral vocabulary on Anthropic: `EffortLevel` → `output_config.effort`; `EndUser` → `metadata.user_id`, with user profiles reachable through item 3's raw path; `CachePolicy` → `cache_control` breakpoints and TTLs; `ConfigChange` → a mid-conversation `system` message and inline tool changes [P], sent through the raw path where the typed request lacks a field; `ToolChoice` other than `Auto` is refused before sending on the models that return 400 for it [P]. The error-code change of item 1 is [Q2](#13-open-questions).

**Tests.** A table test per error variant (category, code, retryability, no status 0); wiremock tests for request IDs on each 4xx; raw-path tests proving a new tool reaches the wire unchanged; recorded GA Files and Skills shapes; `#[ignore]`d live tests on `claude-sonnet-5-5` (async tool, request ID on a forced 400) and Files.

### 7.9 DeepSeek

**Crate and feature:** `adk-model`, `deepseek`; `adk-tool` for the hosted-tool builder. **Constraint:** `DeepSeekConfig` and `ReasoningEffort` are exhaustive, so every new option is a `DeepSeekClient` builder method, a new `#[non_exhaustive]` type, or `extensions["deepseek"]`.

| # | Change | Code at `77ec8a228` | Register |
|---|---|---|---|
| 1 | Map each neutral effort level (`Low`→`low`, `Medium`/`High`→`high`) instead of forcing `high`; `#[non_exhaustive] DeepSeekEffort { None, Low, High, Max }` and `DeepSeekClient::with_effort`; correct the `ReasoningEffort` docs; update the effort test | [`adk-model/src/deepseek/client.rs:229–238`](../../adk-model/src/deepseek/client.rs); [`config.rs:33–37`](../../adk-model/src/deepseek/config.rs) | DS-1, DS-2 |
| 2 | Stop setting `max_tokens: 8192` in `v4_pro()` and `reasoner()`; document that the cap includes thinking | [`config.rs:158, 189`](../../adk-model/src/deepseek/config.rs) | DS-4 |
| 3 | Images in `tool` and `system` messages for `deepseek-flash`; `deepseek-v4-pro` keeps today's move | [`client.rs:226`](../../adk-model/src/deepseek/client.rs); [`convert.rs:302–313`](../../adk-model/src/deepseek/convert.rs) | DS-3 |
| 4 | Parse a 200 body carrying `error` as a retryable `Unavailable` with usage; `insufficient_system_resource` → retryable, `aborted` → interrupted | [`client.rs:592–596`](../../adk-model/src/deepseek/client.rs); [`convert.rs:448–454`](../../adk-model/src/deepseek/convert.rs) | DS-5, DS-6 |
| 5 | Stream reasoning live for the default Flash config (`thinking: None` is on server-side) | [`client.rs:324`](../../adk-model/src/deepseek/client.rs) | DS-7 |
| 6 | Catalog, pricing and docs refresh: `deepseek-v4-flash-vision-exp`, retirement date for `deepseek-v4-flash`, pricing source date, module docs (duplicate row, "no thinking by default", "function tools only", "no `json_schema`"), `ollama.md` | [`catalog.rs:551`](../../adk-model/src/catalog.rs); [`pricing.rs:1208`](../../adk-model/src/pricing.rs); [`deepseek/mod.rs:5–9, 19–22, 64–72`](../../adk-model/src/deepseek/mod.rs); [`adk-tool/src/builtin/deepseek.rs:9–13`](../../adk-tool/src/builtin/deepseek.rs) | DS-8…DS-12 |
| 7 | Hosted web tools `deepseek_web_search` and `deepseek_read_url` on Chat Completions: declarations, `server_tool_calls` replayed through `OpaqueItem` with `signature` kept, citations, `server_tool_use` usage, a new `NativeWebSearchTool` variant (declared; `DeepSeekClient::native_web_search` returns `None`, so the harness does not attach the hosted tools and callers declare them with `adk_tool::DeepSeekHostedWebTool`), and pre-send guards for the documented 400s. `tool_choice: "required"` beside a hosted tool acts as `auto` and is sent in thinking mode; the 400 `Content Exists Risk` input rejection is a policy stop | [`adk-core/src/model.rs:1168`](../../adk-core/src/model.rs) (`#[non_exhaustive]`) | — |
| 8 | Builder and extension options: `safety_check` (refusal mapping, `safety_tokens`), `user_id` (from `EndUser` when set), `tool_choice` with the thinking-mode guard, `title` | — | — |
| 9 | Files API client and `file_id` parts for images and parsed documents | — | — |
| 10 | Structured output: document `OpenAIResponsesClient` on `api.deepseek.com` as the native `json_schema` path; a blank `json_object` reply fails with `model.deepseek.blank_json_output`, category `Unavailable`, which the retry policy retries, with its usage | — | DS-13 |
| 11 | `list_models()` and `balance()`; a catalog drift test fed by a recorded `/models` fixture | — | — |
| 12 | Computer use recipe: the `adk-tool` MCP client with `dsh --profile cua-mcp`, or the computer-use toolset as function tools, with screenshots as tool-message images (needs item 3); a parallel-call fixture; one live proof on V4.1-Flash-1214 where credit exists | — | — |

**Deferred** (the DeepSeek report's list): OCR, TTS, ASR and Fetch providers (N7); deferred tool loading until a neutral tool-search design; prefix completion and FIM; `latest_reminder` and logprobs; the Chinese public-holiday calendar; Anthropic-endpoint parity; the V4.1 DSML text-parser fallback ([`adk-model/src/tool_call_parser.rs:17–20`](../../adk-model/src/tool_call_parser.rs) knows only V3 forms, DS-14); 4.0 reshaping of `DeepSeekConfig`. Naming of the hosted tools, automatic `user_id` and a `deepseek-pro` alias are [Q4–Q6](#13-open-questions).

**Tests.** Updated per-call effort tests; wiremock tests for the 200-with-error body and each finish reason; a 1214-shaped multi-call stream fixture; hosted-tool replay with `signature`; `#[ignore]`d live tests on `deepseek-flash` (effort `low`, a web tool, a tool image) where credit exists.

### 7.10 Gemini

**Crate and feature:** `adk-gemini`, `decisions` (new) with `vertex` for Cloud; `adk-model`, `gemini-decisions` (new). **Layout** (the Gemini Decisions report §11.2): `adk-gemini/src/decisions/{model.rs, builder.rs, validate.rs}`; `GeminiBackend::create_decision` with a default body returning `GoogleCloudUnsupported`, so the trait change is additive; a `decisions_endpoint(location, api_version)` helper; a block decoder; tracing per `adk-gemini/AGENTS.md`; pricing rows; `adk-model/src/gemini/decisions.rs` implementing `DecisionModel`.

```rust
use adk_gemini::decisions::{CreateDecisionRequest, DecisionQuestion};

let request = CreateDecisionRequest::builder()
    .model("gemini-decision-2")
    .state_text("Caller: can you move my three o'clock to Friday?")
    .question("is_command", DecisionQuestion::noul("Is the caller asking for a change?"))
    .question("risk", DecisionQuestion::score("How risky is the change?", ["none", "low", "high"]))
    .build()?;
```

| Item | Change | Code at `77ec8a228` | Register |
|---|---|---|---|
| Regional endpoints | `GoogleCloudConfig::endpoint()` maps `us` and `eu` to `aiplatform.{us,eu}.rep.googleapis.com`, as `adk-session` already does; `StudioBackend::detect_vertex_url` also recognises the `.rep` hosts | [`adk-gemini/src/client.rs:1099–1105`](../../adk-gemini/src/client.rs); [`adk-session/src/vertex.rs:219–220`](../../adk-session/src/vertex.rs) | GM-1 |
| Cloud Decisions locations | Decisions serves only `global`, `us` and `eu`; a single region such as `us-central1` is refused before sending. `GeminiDecisionModel::from_google_cloud_client(client, location)` wraps a Cloud client | `adk-gemini/src/decisions/`; `adk-model/src/gemini/decisions.rs` | — |
| Video MIME type | `Content::video_uri` infers the MIME type from the URI, and `video_uri_with_mime` sets it; Cloud rejects a video block without one [P] | [`adk-gemini/src/interactions/model.rs:73–79`](../../adk-gemini/src/interactions/model.rs) | GM-2 |
| Unknown modalities | Tolerant decode (§3.1 stand-in) | [`interactions/model.rs:462`](../../adk-gemini/src/interactions/model.rs) | GM-3 |
| String error codes | The response decoder accepts a string `error.code` beside a number, which a Decisions block returns [P] | [`adk-gemini/src/backend/mod.rs:43–54`](../../adk-gemini/src/backend/mod.rs) | GM-4 |
| Stale examples | `Model::Gemini35Flash` in the Interactions module docs → `gemini-4-hydrogen` | [`adk-gemini/src/interactions/mod.rs:32`](../../adk-gemini/src/interactions/mod.rs) | GM-5 |
| Catalog refresh | §7.5 lifecycle corrections; Gemini Live, transcription and Decisions rows | [`catalog.rs:24, 85, 89, 255, 336–340, 418`](../../adk-model/src/catalog.rs) | GM-6 |
| Interactions content gaps | Annotations, audio and video processing, video name, document resolution on `interactions::Content` blocks, as new builder methods [P] | `adk-gemini/src/interactions/model.rs` | — |

Gemini Live has no triggers, decision events or delegation: the Decision 2 model card lists "Live API: Not supported" and the duplex documentation says client delegation is not supported [P]; it offers non-blocking function calls [P]; a Live session that needs decisions runs a `DecisionModel` beside it on its transcripts. From 2027-01-12 Gemini 4 bills cache writes at 1.25× with a default five-minute minimum TTL, opted out per request with `cache_control: {mode: "off"}` [P]; `CachePolicy` maps to that field and the rate card carries the write price.

**Tests.** Endpoint table tests for `global`, `us`, `eu` and a regional location; recorded Studio and Cloud responses including both block shapes; the decision conformance macro; an `#[ignore]`d live test on Studio `gemini-decision-2`.

### 7.11 Governance for desktop agents, and computer use

**Crate and feature:** `adk-core` (always); `adk-tool` (`IntentTool`); `adk-runner` (lanes); `adk-computer-use` (`openai-computer`); `adk-kernel` (re-export). **Replaces** the workarounds a downstream desktop agent builds today: a second governance stack, an effect taxonomy, intent arguments, strict argument reading, an exclusive desktop lane, user-presence retry, timeout overrides, computer-use tool tables, and channel-aware approvals.

```rust
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Gravity of a tool's effect, lowest first; promoted from `adk_kernel::drivers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EffectClass {
    Read, WriteLocal, Execute, ScheduleWithOthers, SendExternal, PublishPublic,
    Financial, Delete, SystemChange, Other,
}

/// The policy outcome beside `PolicyDecision`, which stays as it is.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum PolicyVerdict {
    Allow,
    Deny { reason: String },
    RequireApproval { reason: String, expires_at: Option<DateTime<Utc>>, anchor: Option<String> },
    /// Not run; the model receives `note` as a readable result, not an error.
    ReturnUnmade { note: String },
    /// Not now; the runner retries after `retry_after` without a model call.
    NotNow { retry_after: Duration, reason: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StandingGrant {
    pub scope: adk_core::ApprovalScope,
    pub task: Option<String>,
    pub effect: EffectClass,
    pub expires_at: Option<DateTime<Utc>>,
}
```

| Piece | Change | Code at `77ec8a228` |
|---|---|---|
| Effect classes in core | `adk_core::EffectClass` adds `Execute` and `SystemChange`; `adk_kernel::drivers::EffectClass` becomes a re-export, and its `ALL` constant becomes a slice (a `changed` entry in a Beta crate); `Tool::effect_class()` with a default derived from `Tool::effect()` | [`adk-kernel/src/drivers.rs:134`](../../adk-kernel/src/drivers.rs); [`adk-core/src/tool.rs:245`](../../adk-core/src/tool.rs) |
| Declared effect, raise-only | A model may declare an effect through the intent argument; the gate takes `max(declared, tool's class)`, so a declaration only raises gravity | `PolicyCall` (`#[non_exhaustive]`) gains `declared_effect`, [`policy.rs:230`](../../adk-core/src/policy.rs) |
| Returned unmade, not now, expiring approvals | `ToolPolicy::evaluate_verdict` with a default body converting `evaluate_call`'s `PolicyDecision`; `authorize_tool_call_outcome` returns `#[non_exhaustive] ToolGateOutcome`, and `authorize_tool_call` keeps its signature by mapping `ReturnUnmade` to a readable `Refuse`; `LlmAgent`, `CodeActAgent` and the realtime runners call the new function; an approval past `expires_at` is a denial, never an approval by silence | [`governance.rs:2216, 2286`](../../adk-core/src/governance.rs); [`policy.rs:309`](../../adk-core/src/policy.rs) |
| Standing grants per task | `ApprovalStore::grant_standing` and `standing_grant_for` with default bodies; a grant keys on scope, task and effect class | [`governance.rs:1040`](../../adk-core/src/governance.rs) |
| Pause per task | `GovernanceScope::Task(String)` (the enum is `#[non_exhaustive]`); a paused task holds its next call boundary and resumes it, instead of ending the run | [`governance_state.rs:52`](../../adk-core/src/governance_state.rs) |
| Hidden and intent arguments | `IntentTool::wrap(tool).with_intent().hide(["force"])` adds `why` and `effect` to the schema, strips them before execution, passes them to the policy and the audit record; a call that sets a hidden argument is returned unmade | [`adk-core/src/tool.rs:15`](../../adk-core/src/tool.rs) |
| Exclusive lane | `Tool::resource_lane()` with a default of `None`; the runner's `LaneRegistry` serialises calls on one lane across sessions, emits `Queued` and `Acquired` events, and excludes approval waits from tool timeouts | [`adk-runner/src/builder.rs`](../../adk-runner/src/builder.rs) |
| MCP annotations | `McpToolset` already maps `readOnlyHint` and `idempotentHint` to `ToolEffect`; 3.1 also reads `destructiveHint` into `effect_class()`, and `adk-computer-use` publishes an effect manifest for `computer-use-mcp` tools | [`adk-tool/src/mcp/toolset.rs:415–419`](../../adk-tool/src/mcp/toolset.rs) |
| Advisory decision gate (B13) | Set per agent and on `ToolGate::with_decision_gate`, not on `RunConfig`; asked only about policy-allowed calls that need no confirmation and that no person requested. Realtime runners take no gate, so a live session's calls are not assessed; nor are governed graph nodes, the MCP server, AWP executors, surface verbs or built-in tools ([§7.3](#73-decision-models) Consumers) | [`authorize_tool_call`, `governance.rs:2286`](../../adk-core/src/governance.rs) |

**Computer use.** `ComputerAction` is `#[non_exhaustive]` ([`computer.rs:90`](../../adk-core/src/computer.rs)), so 3.1 adds variants: `DragPath { path, modifiers }`, `ScrollBy { at, dx, dy, modifiers }`, `ExtraButton { button: ExtraMouseButton, at }` (back and forward), `MoveWith { at, modifiers }`, and `ClickTarget { target: Target, button, count }` where `Target` is `Point`, `Element { reference }` or `Text { label }` — accessibility references first, pixels last. `ComputerActuator::perform_batch` has a default body that performs in order and stops at the first failure. `adk_computer_use::OpenAIComputerTool` takes the GA `computer_call.actions[]` (OA-D15) and runs each action through the governed path as the Claude toolset already does ([`adk-computer-use/src/toolset.rs:1–10`](../../adk-computer-use/src/toolset.rs)); after a refused or held action, the rest of the batch is answered with the halt text; safety checks are acknowledged only when a person approved them. `computer-use-preview` shut down on 2026-07-23 [P]; OpenAI's samples use `gpt-6.2-sol` for `computer` and its selection guide names 6.1 Terra or 6.2 Sol [P].

**Tests.** A property test (100+ cases) that a declared effect never lowers the class and that the advisory gate and verdicts never turn a stricter outcome into a weaker one; expiry tests with a fake clock; lane tests across two sessions; batch-halt tests; S7 and S8; `#[ignore]`d live test of a five-action batch on `gpt-6.2-sol` against the fixture application.

### 7.12 Downstream code on main

| Module | State (*not yet on main*) | Work before merge | Register |
|---|---|---|---|
| Delegated MCP OAuth, `adk-tool/src/mcp/delegated.rs` (269 lines) | Endpoint validation (:52), `DelegatedClient::new` (:95), `register` (:117), `begin` (:135), `exchange` (:175), `refresh` (:201), `revoke` (:214) | An injectable HTTP client or test constructor so a local mock issuer works (the HTTPS-only check at :52 blocks one); RFC 9728 and RFC 8414 discovery; automatic refresh through `McpAuth`; precise errors in place of `NotSupported` for a bad endpoint and `TokenExpired` for a state mismatch (:54, :188); authorize URLs with a query string; `expires_at`; `zeroize` on secrets; a doc note that `DelegatedGrant` serialises its token; the changelog fragment already drafted | MCP-1…MCP-5 |
| Auctions, `adk-payments/src/domain/auction.rs` (158 lines) | `AuctionRules` (:11), `AuctionPhase` (:27), `AuctionError` (:40), `inspect` (:60), `offer` (:98) with a bare `leading: bool` (:103) | `From<AuctionError> for AdkError`; a non-bool API (`Standing::{Leading, Outbid}` in place of `leading: bool`) and a named struct in place of `inspect`'s `(phase, minimum)` tuple; `Deserialize`; `Paused` and `Cancelled` phases on a `#[non_exhaustive]` enum; reserve price; a `pay_within` helper; property tests; a changelog fragment | AU-1…AU-3 |
| `adk-creative` (NEW crate, `src/lib.rs` 280 lines) | `PaintError` (:19), exhaustive `Brush` (:35) and `Material` (:58), `Stroke` with public fields (:78), `Canvas` (:124); `schemars = "1"` declared directly; no `adk-core` dependency | `#[non_exhaustive]` on every public enum and struct, with constructors; camelCase serde throughout; the workspace `schemars` pin; `STABILITY.md` row and README label at Experimental (else `check-stability-labels.sh` fails); README crate count 51 → 52 (else `check-release-consistency.sh` fails); a workspace member entry; tests | CR-1…CR-3 |

**Porting notes** ship as `docs/official_docs/migration/3.1.md`, one section per application:

- **Suave Art** builds against commit `39c3a64ab` plus two private patches (`suave-adk.patch`, `suave-studio.patch`), whose content is now the uncommitted code above. On 3.1 it moves to crates.io versions; enables `adk-realtime/openai-live` where it used `openai` for Live (the module path `adk_realtime::openai::live` stays); replaces its eight hand-made receipt blocks with `DecisionTurn` and `Receipt`; replaces `If-None-Match: *` claims and "never refund" holds with `BudgetLedger`; and drops `with_request_adapter` uses for `store`, `max_tool_calls` and `tool_choice: "required"` in favour of `RequestOptions` and OpenAI builder methods.
- **A desktop agent** replaces its own governance gate with §7.11, per-effort runners and a keyword router with `RoutedLlm` and `RequestOptions`, raw Live HTTP and a browser delegation loop with `LiveSessions::create_webrtc` and `DelegationBridge`, hard-coded model IDs with catalog constants, and cost read from the event stream with receipts.

### 7.13 Meta Muse

**Crate and feature:** `adk-model`, `muse` with `muse-responses` and `muse-realtime` (existing); `adk-realtime`, `muse-voice` (new, Experimental; the name is [Q22](#13-open-questions)). **Constraint:** Muse `ImageOptions` and `ImagesResponse` ([`muse/images.rs:63, 73`](../../adk-model/src/muse/images.rs)) and `ModelRole` ([`catalog.rs:118`](../../adk-model/src/catalog.rs)) are exhaustive, so Image 2 takes new `#[non_exhaustive]` types and a video role waits for 4.0 ([§3.1](#31-deferred-to-40)). **Evidence:** Meta publishes no API changelog [N]; the capabilities below are documented on 2026-12-19, and only those with a dated blog post or notice carry a date.

**Catalog and prices.** USD per million tokens (input / output, cached input in parentheses) unless stated [P].

| Model | Kind, release | Lifecycle, role, constant | Price | Limits | At `77ec8a228` |
|---|---|---|---|---|---|
| `muse-spark-1.3` | Reasoning LLM | Active; `MUSE_DEFAULT`, unchanged | $1.25 / $4.25 (0.15) | Context 1,048,576 | Default, priced |
| `muse-ember-1.1` | Reasoning LLM; 2026-12-07 on Meta's developer blog, 2026-12-08 on its research blog | Active, `Economy`; `MUSE_ECONOMY` per [Q21](#13-open-questions) | $0.07 / $0.35 (0.002), no long-context band | Context 1,048,576; output 524,288 | Missing; a cost cap refuses it (MU-6) |
| `muse-image-2.0` | Image generation and editing; 2026-12-15 | Active, `Image`; the Images client default per [Q20](#13-open-questions) | $0.01 per image returned | 1–10 images per request; 262,144–4,608,000 px | Missing; [`pricing.rs:1637`](../../adk-model/src/pricing.rs) asserts it is unpriced |
| `muse-video-2.0` | Video with audio; 2026-12-15 | Active, `Image` until a video role exists ([Q19](#13-open-questions)); `MUSE_VIDEO_DEFAULT` | $0.08 per second generated plus $0.08 per second of input video, billed on the requested duration | 4–30 s, 720p | Missing |
| `muse-realtime-voice-1.0` | Speech to speech; 2026-12-17 | Active, `Realtime`; `MUSE_REALTIME_DEFAULT` | $0.02 per minute of session time, per second, silence included; the delegated model at its token rates, plus web search | 60-minute session | Missing |
| `muse-spark-1.3-contributor`, `muse-spark-1.2-contributor` | — | `Retired` 2026-12-16; replacements `muse-spark-1.3` and `muse-spark-1.2`; price rows per [Q25](#13-open-questions) | — | — | Active and priced (MU-4) |

Image 2, Video 2 and Realtime Voice carry no GA or preview label, and their rate limits are not published [N]. `muse-video-2.0` is a `UnitPrice` on `UsageUnit::VideoMillis` at 80,000 µUSD per 1,000 ms for generated and input video alike, with the spend hold at the requested `duration` (30 s for `"auto"`). `muse-realtime-voice-1.0` meters through §7.7's `DurationPricing`, with active and standby both at $0.02 per minute. `web_search` costs $2.50 per 1,000 queries; `code_interpreter` is free during a pilot that ends at 23:59 UTC on 2027-01-15 ([Q26](#13-open-questions)).

**Capability rows** [P]:

| Models | Effort levels | Default effort | Notes |
|---|---|---|---|
| `muse-wonder-1.0`, `muse-spark-1.3`, `muse-ember-1.1`, `muse-ember-1.0` | `minimal` … `max` | `max` on Wonder and Ember, `high` on Spark | `none` returns 400 and is refused before sending; per-model support for `xhigh` is not tabulated (unverified) |
| `muse-spark-1.2`, `muse-spark-1.1` | `minimal` … `xhigh` | `high` | `max` refused before sending |
| Every reasoning model | — | — | `tool_choice` `auto` only on Chat and Responses; computer use on Responses only; standard tier only; compaction client-side; audio input on Spark 1.3 "may be degraded" |

**Changes.**

| # | Change | Code at `77ec8a228` | Register |
|---|---|---|---|
| 1 | Correctness: Chat Completions stops sending `stop` and the penalties, and keeps `seed`, which is deprecated but accepted; `tool_choice` other than `auto` is refused with `model.unsupported_config`, and the test that sends `required` is fixed; strict structured output per [Q23](#13-open-questions); `max` effort reaches the Responses path through a parser arm and a per-request rewrite; built-in tools are refused before sending on Chat | [`muse/client.rs:18–49, 296–300, 345, 799`](../../adk-model/src/muse/client.rs); [`openai/responses_convert.rs:452–460`](../../adk-model/src/openai/responses_convert.rs); [`openai/responses_client.rs:139`](../../adk-model/src/openai/responses_client.rs) | MU-1, MU-2, MU-3, MU-5 |
| 2 | Effort on the open scale: `EffortLevel` maps to Chat `reasoning_effort` and Responses `reasoning.effort`, checked against the capability rows | [`muse/client.rs:324`](../../adk-model/src/muse/client.rs) | — |
| 3 | Request options: `safety_identifier` (at most 64 characters) from `EndUser` on Chat, Responses, Images and Videos; Responses mode also forwards `prompt_cache_key`, `prompt_cache_retention`, `max_tool_calls` and `parallel_tool_calls`; `MuseConfig::ember_1_1()` beside the existing presets | [`muse/client.rs:266`](../../adk-model/src/muse/client.rs); [`muse/config.rs:114–121`](../../adk-model/src/muse/config.rs) | — |
| 4 | Catalog and prices: the rows above; OpenCode's Muse routes change only after OpenCode's own catalog is checked | [`catalog.rs:300–310`](../../adk-model/src/catalog.rs); [`pricing.rs:1226–1241, 1540–1560, 1637`](../../adk-model/src/pricing.rs); [`opencode/service.rs:51–52`](../../adk-model/src/opencode/service.rs) | MU-4, MU-6 |
| 5 | Image 2: new `#[non_exhaustive]` request and result types carrying `output_format`, an exact `size`, `n` up to 10, multi-image JSON edits (`images: [{image_url \| file_id}]`) and `safety_identifier`; `ImageOptions` and `ImagesResponse` stay as they are | [`muse/images.rs:63, 73, 181`](../../adk-model/src/muse/images.rs) | — |
| 6 | Video 2: `MuseVideosClient` in a new `muse/videos.rs` — create, get, list with cursor, content, and `wait` polling every 10–20 s; a typed error carrying `retryable` and `block_reasons`, where a content-policy block maps to `model.policy_stop`; metered through `meter_usage` | — | — |
| 7 | Built-in tools: capability rows and metering for computer use (Responses only, through the GA `computer` mapping of [§7.6](#76-openai-gpt-6) and [§7.11](#711-governance-for-desktop-agents-and-computer-use)), `code_interpreter` with a Containers file client in `muse/containers.rs`, and `web_search` | — | — |
| 8 | Realtime ASR options: `AsrEncoding::OggOpus`, `with_partial_mode`, `with_speaker_label_emission`, `with_audio_progress` | [`muse/asr_realtime.rs:76, 401–402`](../../adk-model/src/muse/asr_realtime.rs) | — |

**Neutral vocabulary on Muse:** `EffortLevel` → Chat `reasoning_effort` and Responses `reasoning.effort` per the capability rows, and Realtime Voice `session.delegation.responses.reasoning.effort` `low`…`max` [P]; `ToolChoice` other than `Auto` is refused before sending [P]; `ServiceTier` has no Muse field on Chat or Responses [N]; `CachePolicy` → `prompt_cache_key` and `prompt_cache_retention` (`in_memory`, `24h`) over automatic prefix caching [P]; `EndUser` → `safety_identifier` [P]; `CompactionPolicy` is client-side only, with no endpoint [P]; `OpaqueItem` rides the shared Responses engine; `ConfigChange` and `PendingToolResult` have no Muse equivalent [N].

**Realtime Voice.** `muse-voice` implements `RealtimeModel` and `RealtimeSession` over `wss://api.meta.ai/v1/voice/realtime` [P]. It builds after GPT-Live, whose delegation types it reuses.

| Aspect | Behaviour |
|---|---|
| Shared types | `DelegationHandler`, `DelegationBridge`, `CloseReason`, `DurationUsage` and `DurationPricing` from [§7.7](#77-gpt-live) move into a module both `openai-live` and `muse-voice` compile, so one governed path serves both providers |
| Handshake | The first text frame carries `model`, `authorization.access_token`, `session.instructions` (at most 16,384 tokens) and PCM16 at 24 kHz in and out; audio travels base64-encoded inside JSON text frames [P] |
| Voices | More than 200, default `jade`; an unknown ID falls back to `jade` [P] |
| Responses delegation | `delegation.tool_call` → `authorize_tool_call` → `delegation.item.create {function_call_output}` → `delegation.response.create`; backend tools are `function` and `web_search` only, and any other type fails the handshake [P] |
| Client delegation | `conversation.delegation.created` → a governed `Runner` run → `conversation.item.create {role: "delegation_output", type: "commentary"}` [P] |
| Errors and limits | `safety_violation` → `model.policy_stop`; close code 1008 is fatal, 1011 is retried, 1013 is rate-limited; at the 60-minute limit the session reconnects seeded through `preseeded_history` (at most 8,192 tokens) [P] |
| Transport and metering | No WebRTC, SIP or ephemeral tokens [P], so no telephony; browsers reach it through a server relay or the existing LiveKit bridge. Session time goes to the spend ledger at $0.02 per minute, and the delegated model is metered as an ordinary Muse call |

Unverified: whether Realtime Voice events wrap their fields in a `message` object, and whether `response.done` carries usage; cost is therefore wall-clock session time.

**Outside 3.1.** `MuseApi::Messages` ([Q24](#13-open-questions)). Muse Glimmer 1.5 and Muse Spark Open are open-weight models the Meta Model API does not serve; they stay on the Ollama and OpenAI-compatible paths.

**Tests.** Wire tests for each refusal and each forwarded key; image and video request and response fixtures from Meta's documented shapes; a pricing test per new row; recorded-session tests for both Realtime Voice delegation types; `#[ignore]`d live tests: one Ember 1.1 turn with an output budget above its reasoning (the 2026-12-19 check spent all 20 output tokens on reasoning and returned no content), one Image 2 generation, one 4-second video, one Realtime Voice session.

### 7.14 Mistral

**Crate and feature:** `adk-model`, `openai` (the `OpenAICompatibleConfig` Mistral preset). **Path:** the OpenAI-compatible preset stays the 3.1 path. Mistral's request and response rules go into `openai_compatible.rs` and `openai/convert.rs`, keyed on provider `mistral` as the Gemini sampling check ([`openai_compatible.rs:671`](../../adk-model/src/openai_compatible.rs)) and the `native_pdf` capability (`:1020`) are keyed; `OpenAICompatibleConfig` gains no field ([§3.1](#31-deferred-to-40)). **Evidence:** MI-1…MI-4 come from Mistral's published schema, whose `ChatCompletionRequest` and `AssistantMessage` are `additionalProperties: false` [P]; none has run live, because no Mistral key is available.

**Catalog and prices.** USD per million tokens (input / output, cached input in parentheses) [P].

| Model and aliases | Lifecycle, role | Price | Limits | At `77ec8a228` |
|---|---|---|---|---|
| `mistral-large-latest` (Large 4); `mistral-large-4`, `mistral-large-4-0`, alias `mistral-large` | Active; `MISTRAL_DEFAULT`, unchanged; new row `mistral-large-4-0`, `Flagship` | $0.70 / $2.10 (0.07) | Context 1M | Active and priced; `mistral-large` unpriced; no `-4-0` row |
| `mistral-5-flash`, `mistral-5-0-flash` | Preview (Public Preview 2026-12-17), `Balanced` | $0.21 / $0.60 (0.025) | Context 1M, output 256K; text and image in | Missing (MI-5) |
| `mistral-5-nano`, `mistral-5-0-nano` | Preview (2026-12-17), `Economy`; the economy recommendation at GA per [Q31](#13-open-questions) | $0.105 / $0.30 (0.0125) | Context 1M, output 256K; text and image in | Missing (MI-5) |
| `mistral-small-2603` (`mistral-small-latest`) | Active, `Economy` | $0.15 / $0.60 (0.015 under the 10 % cache rule) | Context 256K | Priced; no row for the dated ID |
| `codestral-2508`, `codestral-latest` | `Retired` 2026-12-31; Mistral names no replacement, so ADK's is [Q29](#13-open-questions) | Price rows removed once retired, since retired dated Mistral IDs stay unpriced (`docs/official_docs/models/providers.md:980`) | — | Priced, no catalog row (MI-5) |

Hosted third-party models, per [Q30](#13-open-questions): `zai-glm-5-4` $1.40 / $4.40 (0.18); `zai-glm-5-3` $1.40 / $4.40 (0.14); `zai-glm-5-3-flash` $0.15 / $0.50 (0.03); `deepseek-v4-1-flash-1017` $0.30 / $1.20 (0.007), whose ID differs between its model card and the pricing page (unverified); each has a 1M context and a 128K output limit. The Mistral `RateCard` [P]: priority at 1.75× on input, output and cached tokens, applied after the cache discount; batch at 50 % off; regional inference at +10 %.

**Capability rows** [P]:

| Models | Effort levels | Default effort | Notes |
|---|---|---|---|
| `mistral-large-4`, `-4-0`, `-latest` | `low`, `medium`, `high` | `high` | Always reasons; `none` returns 400; `none`, `minimal`, `xhigh` and `max` are refused before sending |
| `mistral-small-2603`, `-latest` | `none`, `high` | unverified | Replies with a string at `none` |
| `mistral-medium-3-5` | `none`, `high` | unverified | Deprecated, retires 2027-04-30 |
| `mistral-5-flash`, `mistral-5-nano` | not documented [N] | — | Left unvalidated until documented |

**Changes.**

| # | Change | Code at `77ec8a228` | Register |
|---|---|---|---|
| 1 | Reasoning replies: read chunk-list `content` in `from_raw_openai_response` and in the streaming loop — `text` → `Part::Text`, `thinking` → `Part::Thinking` with its inner text joined and `signature` kept, other chunk types kept as provider metadata. The parser is generic, so any OpenAI-compatible provider that sends arrays benefits | [`openai/convert.rs:465, 475`](../../adk-model/src/openai/convert.rs); [`openai_compatible.rs:1190, 1305, 1337`](../../adk-model/src/openai_compatible.rs) | MI-1 |
| 2 | Request fields for provider `mistral`: `max_tokens` in place of `max_completion_tokens`, `random_seed` in place of `seed`, and no `stream_options`; usage still arrives on the final chunk, which Mistral's `CompletionChunk` carries (unverified live) | [`openai_compatible.rs:731, 759, 1037`](../../adk-model/src/openai_compatible.rs) | MI-2 |
| 3 | Thinking replay: `ReasoningReplayField::ContentChunks` replays `Part::Thinking` as a ThinkChunk, with its `signature`, inside the assistant `content` array; whether it is the default for `mistral` is [Q28](#13-open-questions) | [`openai_compatible.rs:33, 614–643`](../../adk-model/src/openai_compatible.rs) | MI-3 |
| 4 | Per-request effort: the request's `EffortLevel` reaches Mistral models through the capability rows instead of `takes_reasoning_effort`, which matches OpenAI names only | [`openai/config.rs:85–120`](../../adk-model/src/openai/config.rs) | MI-4 |
| 5 | Catalog, prices and the rate card above | [`catalog.rs:317–320`](../../adk-model/src/catalog.rs); [`pricing.rs:1260–1282, 1381–1389, 1506–1511`](../../adk-model/src/pricing.rs) | MI-5 |
| 6 | Neutral vocabulary: `ServiceTier` → `service_tier` (`auto`, `standard_only`, `priority`, `fast`), with `usage.service_tier` on the receipt as the tier served; `CachePolicy::key` → `prompt_cache_key` | [`openai_compatible.rs:776–788`](../../adk-model/src/openai_compatible.rs) | — |
| 7 | Documentation: reasoning output and replay, effort per model, `watermarking`, `guardrails` and `safe_prompt` through `extensions["openai"]`, and the Responses path through `OpenAIResponsesClient` (Open Responses mode, Mistral's base URL), marked untested | `docs/official_docs/models/providers.md`; `adk-model/README.md` | — |

**Deferred.** N10 (Agents and Conversations, Voxtral, Voice Agents, OCR, embeddings); built-in server tools on Chat Completions (`image_generation`, `document_library`, `connector`) until an opaque-tool pass-through exists; a Mistral Responses preset. The live leg needs a funded key ([Q27](#13-open-questions)).

**Tests.** The two documented chunk shapes — non-streamed, and the three-phase stream — as fixtures; wire snapshots of each renamed field and of a stream without `stream_options`; a replay snapshot with `signature`; effort refusals per capability row; a pricing test per new row; `#[ignore]`d live tests on `mistral-large-latest` (non-streamed, streamed, one tool call) and `mistral-5-nano`, which skip without `MISTRAL_API_KEY`.

---

## 8. Defect register

Every defect the research, CI runs and a live run of a downstream desktop agent found, verified at `77ec8a228` unless marked *not yet on main*. The PR column refers to [§12](#12-phased-delivery).

| ID | Crate | File:line | Defect | Fix | PR |
|---|---|---|---|---|---|
| OA-D1 | `adk-model` | [`openai/responses_wire.rs:18`](../../adk-model/src/openai/responses_wire.rs) | `output: Vec<OutputItem>`; async-openai 0.41.3 has no catch-all, so any new item fails the turn with `unknown_variant` | Decode as values; opaque items | A6 |
| OA-D2 | `adk-model` | async-openai `MCPToolCall.error: Option<String>` (dependency) | A typed MCP error object fails to parse (inferred in the report) | Tolerant decode | A6 |
| OA-D3 | `adk-model` | [`openai/responses_wire.rs:247–261`](../../adk-model/src/openai/responses_wire.rs) | `incomplete` with `steered`, `reasoning_deadline_exceeded` or `max_messages` becomes an error | Terminal states; `FinishReason::{Steered, DeadlineExceeded}` | A6 |
| OA-D4 | `adk-model` | [`openai/responses_wire.rs:313, 328`](../../adk-model/src/openai/responses_wire.rs); [`openai/responses_errors.rs:137–142`](../../adk-model/src/openai/responses_errors.rs) | Unrecognised failure codes default to retryable `Unavailable`, so a misalignment or cyber stop is retried | `model.policy_stop`, not retryable | A6 |
| OA-D5 | `adk-model` | [`openai/compaction.rs:35`](../../adk-model/src/openai/compaction.rs) | Calls `POST /responses/{id}/compact` with no body; the endpoint is `POST /v1/responses/compact` with the history [P] | Correct endpoint and body | A7 |
| OA-D6 | `adk-model` | [`openai/responses_convert.rs:496–510`](../../adk-model/src/openai/responses_convert.rs) | `webhook_url` and `auto_compaction` written into `metadata` | `context_management` | A7 |
| OA-D7 | `adk-model` | [`openai/config.rs:427, 436`](../../adk-model/src/openai/config.rs); read only from extensions at [`responses_convert.rs:529–541`](../../adk-model/src/openai/responses_convert.rs); advertised at `docs/official_docs/models/openai-responses.md:163` | `with_service_tier` and `with_prompt_cache_retention` set fields nothing reads | Wire them into the request | A7 |
| OA-D8 | `adk-model` | [`openai/ws_transport.rs:521–540`](../../adk-model/src/openai/ws_transport.rs) vs [`responses_client.rs:539`](../../adk-model/src/openai/responses_client.rs) | The WebSocket path skips the `RequestAdapter` and the `max_output_tokens` rewrite | Same JSON pass on both paths | A7 |
| OA-D9 | `adk-model` | [`openai/responses_convert.rs:441–443, 582–586`](../../adk-model/src/openai/responses_convert.rs) | `temperature` and `top_p` forwarded to 6.2+ and Astra, which reject them [P] | Strip per capability row | A7 |
| OA-D10 | `adk-model` | [`openai/responses_convert.rs:369–370, 567–568`](../../adk-model/src/openai/responses_convert.rs) | System text sent as `instructions`, appended after `input` and uncached on 6.2+ [P] | Leading `developer` message | A7 |
| OA-D11 | `adk-model` | [`openai/responses_convert.rs:846`](../../adk-model/src/openai/responses_convert.rs) | `_ => Vec::new()` drops compaction and `tool_search` items from history | Opaque items | A6 |
| OA-D12 | `adk-model` | [`openai/responses_convert.rs:741–760`](../../adk-model/src/openai/responses_convert.rs) | Only `commentary` keeps its phase; `final_answer` becomes plain text and loses it on replay | Preserve phase | A7 |
| OA-D13 | `adk-model` | [`openai/responses_convert.rs:284–312`](../../adk-model/src/openai/responses_convert.rs) | An unknown native tool becomes a function tool and loses its fields | Verbatim pass-through | A6 |
| OA-D14 | `adk-model` | [`openai/responses_convert.rs:124–145, 162–165`](../../adk-model/src/openai/responses_convert.rs) | Audio and video `InlineData` skipped with `continue`; `FileData` dropped silently | Map, or refuse with a named error | A6 |
| OA-D15 | `adk-model` | [`openai/responses_convert.rs:800–846`](../../adk-model/src/openai/responses_convert.rs) | Client-executed calls are opaque history only; no executor and no `mcp_approval_response` writer | Governed executors | C5 |
| OA-C1 | `adk-model` | [`catalog.rs:266–269`](../../adk-model/src/catalog.rs); [`pricing.rs:1125–1135`](../../adk-model/src/pricing.rs) | `gpt-6.3-astra`, `gpt-6.2-astra`, `gpt-6.2-sol` absent; a cost cap refuses them ([`metering.rs:79`](../../adk-core/src/metering.rs)) | Rows and rate cards | A12 |
| OA-C2 | `adk-model` | [`pricing.rs:44–45`](../../adk-model/src/pricing.rs); [`openai/pricing.rs:14`](../../adk-model/src/openai/pricing.rs) | Standard tier only; cache writes not modelled for OpenAI | `RateCard` | A11 |
| OA-C3 | `adk-model` | [`openai/pricing.rs:410–417`](../../adk-model/src/openai/pricing.rs) | Exact-match lookup misses dated snapshots | Snapshot normalisation | A11 |
| OA-C4 | `adk-model` | [`catalog.rs:446–474`](../../adk-model/src/catalog.rs) | `gpt-5`, `gpt-5-mini`, `gpt-5-nano`, `gpt-5-pro`, `o3` still `Deprecated` after their 2026-12-11 shutdown [P] | `Retired` | A12 |
| OA-C5 | `adk-model` | [`catalog.rs:266`](../../adk-model/src/catalog.rs) | No `openai-live` or `openai-decisions` provider rows | New rows | A12 |
| OA-C6 | `adk-eval` | [`adk-eval/src/pricing.rs:107, 119–120`](../../adk-eval/src/pricing.rs) | A second price table that drifts from `PricingCatalog` | Derive from the catalog | A12 |
| GL-1 | `adk-realtime` | `adk-realtime/src/openai/live.rs:400` (*not yet on main*) | Appends allowed up to 8,192 bytes; the API limit is 500 tokens [P] | Token guard | D1 |
| GL-2 | `adk-realtime` | `live.rs:262–279` (*not yet on main*) | Every `error` ends the loop; moderation cuts and `responses_validation_failed` are nonfatal [P] | Errors as events | D1 |
| GL-3 | `adk-realtime` | `live.rs:142–145, 245–250` (*not yet on main*) | Usage keeps `seconds` only; no close reason | Duration usage, `CloseReason` | D1 |
| GL-4 | `adk-realtime` | `live.rs:68` (*not yet on main*) | Hard-coded URL; no residency hosts | `with_base_url` | D1 |
| GL-5 | `adk-realtime` | [`openai/sip.rs:14–15`](../../adk-realtime/src/openai/sip.rs); [`docs/official_docs/realtime/telephony.md:221–223`](../../docs/official_docs/realtime/telephony.md) | States that `adk-realtime` implements no GPT-Live session and that OpenAI offers no outbound calls or DTMF, and names `gpt-live-1`; stale once Live ships | Rewrite with D8, naming `gpt-live-1.2` and `gpt-live-1.1` | D13 |
| GL-6 | `adk-realtime` | `adk-realtime/src/openai/mod.rs` (*not yet on main*, adds `pub mod live` under `openai`) | Live ships inside the Stable `openai` feature | `openai-live` with a carve-out | D1 |
| AN-1 | `adk-model` | [`anthropic/client.rs:856, 967–969`](../../adk-model/src/anthropic/client.rs) | Non-HTTP errors become `client_error` with status 0, category `InvalidInput`, never retried | Real categories | A8 |
| AN-2 | `adk-anthropic` | [`client.rs:812–883`](../../adk-anthropic/src/client.rs) | Request ID kept only for 500 and the generic variant; `error_type` dropped for 400 | Detailed errors | A8 |
| AN-3 | `adk-model` | [`anthropic/client.rs:529`](../../adk-model/src/anthropic/client.rs) | A tool `ToolUnionParam` cannot hold fails with `model.anthropic.invalid_tool` | Raw pass-through | C13 |
| AN-4 | `adk-anthropic` | [`client.rs:86`](../../adk-anthropic/src/client.rs) | Default API version `2023-06-01` | Kept; 4.0 changes it (§3.1); item 7 guards the opt-in | C16 |
| AN-5 | `adk-model` | [`anthropic/client.rs:143–145`](../../adk-model/src/anthropic/client.rs); [`adk-anthropic/src/pricing.rs:196–201`](../../adk-anthropic/src/pricing.rs) | Fast mode still lists `claude-opus-4-8`, removed 2026-11-30 [P] | Remove | A9 |
| AN-6 | `adk-model` | [`catalog.rs:530, 537`](../../adk-model/src/catalog.rs) | `claude-sonnet-4-5` `Deprecated` after its 2026-11-30 retirement; no `claude-opus-4-5` entry (retires 2027-01-22) [P] | `Retired`; new entry | A9 |
| AN-7 | `adk-anthropic` | [`types/message_create_params.rs:28`](../../adk-anthropic/src/types/message_create_params.rs) | 32 MB request cap; the Messages limit is 128 MB since 2026-10-28 [P] | 128 MB first-party | A9 |
| AN-8 | `adk-anthropic` | [`managed_agents/client.rs:1082, 1758`](../../adk-anthropic/src/managed_agents/client.rs) | Memory stores send `managed-agents-2026-04-01`, not `agent-memory-2026-07-22` [P] | Correct header | A9 |
| AN-9 | `adk-anthropic` | [`client.rs:1755`](../../adk-anthropic/src/client.rs); [`types/paginated_list.rs:11`](../../adk-anthropic/src/types/paginated_list.rs); [`files/client.rs:276`](../../adk-anthropic/src/files/client.rs) | `list_files` receives the GA `{data, next_page}` shape but requires `has_more`; `FilesClient` still sends the beta header (high confidence from code and docs, not run live) | GA page type | C15 |
| AN-10 | `adk-anthropic` | [`client.rs:1780`](../../adk-anthropic/src/client.rs); [`types/skills.rs:5`](../../adk-anthropic/src/types/skills.rs) | `create_skill` posts base64 JSON; the API takes multipart `files[]`; `SkillObject` matches neither shape (not run live) | GA Skill types; deprecate old | C15 |
| AN-11 | `adk-model` | [`anthropic/client.rs:63`](../../adk-model/src/anthropic/client.rs) | Under `2026-10-21` sampling is rejected on every model [P], but `rejects_sampling` ignores the version | Version-aware guard | C16 |
| AN-12 | `adk-anthropic` | [`client.rs:753`](../../adk-anthropic/src/client.rs) | `x-should-retry` ignored; gives up when `retry-after` exceeds 60 s | Honour; configurable cap | C16 |
| DS-1 | `adk-model` | [`deepseek/client.rs:229–238`](../../adk-model/src/deepseek/client.rs) | Every per-request effort sent as `high`; `low` is real since 2026-08-13 [P] | Per-level map | A10 |
| DS-2 | `adk-model` | [`deepseek/config.rs:33–37`](../../adk-model/src/deepseek/config.rs) | Docs describe the alias mapping wrongly | Correct | A10 |
| DS-3 | `adk-model` | [`deepseek/client.rs:226`](../../adk-model/src/deepseek/client.rs); [`convert.rs:302–313`](../../adk-model/src/deepseek/convert.rs) | Tool images moved out of tool messages; DeepSeek accepts them in `tool` and `system` [P] | Keep in place on Flash | A10 |
| DS-4 | `adk-model` | [`deepseek/config.rs:158, 189`](../../adk-model/src/deepseek/config.rs) | `max_tokens: 8192` with thinking; the cap includes thinking [P] | Server default | A10 |
| DS-5 | `adk-model` | [`deepseek/client.rs:592–596`](../../adk-model/src/deepseek/client.rs) | A 200 body with `error` is a generic parse error; usage lost | Retryable `Unavailable` with usage | A10 |
| DS-6 | `adk-model` | [`deepseek/convert.rs:448–454`](../../adk-model/src/deepseek/convert.rs) | `insufficient_system_resource` and `aborted` → `Other` | Retryable; interrupted | A10 |
| DS-7 | `adk-model` | [`deepseek/client.rs:324`](../../adk-model/src/deepseek/client.rs) | Default Flash reasoning buffered to the end | Stream live | A10 |
| DS-8 | `adk-model` | [`deepseek/mod.rs:5–9`](../../adk-model/src/deepseek/mod.rs) | Model table lists `deepseek-v4-pro` twice; says Flash thinking is optional | Correct | C22 |
| DS-9 | `adk-model`, `adk-tool` | [`deepseek/mod.rs:64–72`](../../adk-model/src/deepseek/mod.rs); [`adk-tool/src/builtin/deepseek.rs:9–13`](../../adk-tool/src/builtin/deepseek.rs) | "Chat Completions accepts function tools only"; stale since 2026-11-13 [P] | Correct with hosted tools | C18 |
| DS-10 | `adk-model` | [`deepseek/mod.rs:19–22`](../../adk-model/src/deepseek/mod.rs) | "No `json_schema` mode" is true only for Chat Completions [P] | Qualify | C21 |
| DS-11 | `adk-model` | [`deepseek/client.rs:252–253`](../../adk-model/src/deepseek/client.rs) | `frequency_penalty` and `presence_penalty` forwarded; DeepSeek documents them as deprecated [P] | Stop sending | A10 |
| DS-12 | `adk-model` | [`catalog.rs:551`](../../adk-model/src/catalog.rs); [`pricing.rs:1208`](../../adk-model/src/pricing.rs) | No Vision-Exp row; no retirement date; pricing source dated 2026-10-11 | Rows and dates | A12 |
| DS-13 | docs | `docs/official_docs/models/ollama.md:51` | Suggests `deepseek-r1:*` | Current DeepSeek tags | C22 |
| DS-14 | `adk-model` | [`tool_call_parser.rs:17–20`](../../adk-model/src/tool_call_parser.rs) | Knows V3 tool-call markup, not V4.1 spaced DSML | Deferred (local weights only) | — |
| GM-1 | `adk-gemini` | [`client.rs:1099–1105`](../../adk-gemini/src/client.rs) | `us` and `eu` map to `{loc}-aiplatform.googleapis.com`; the regional hosts are `aiplatform.{us,eu}.rep.googleapis.com` | Map, as `adk-session` does | B4 |
| GM-2 | `adk-gemini` | [`interactions/model.rs:73–79`](../../adk-gemini/src/interactions/model.rs) | `video_uri` sets no MIME type; Cloud rejects it [P] | Infer or set | C23 |
| GM-3 | `adk-gemini` | [`interactions/model.rs:462`](../../adk-gemini/src/interactions/model.rs) | `ResponseModality` has no catch-all | Tolerant decode; variant in 4.0 | C23 |
| GM-4 | `adk-gemini` | [`backend/mod.rs:43–54`](../../adk-gemini/src/backend/mod.rs) | Error `code` read as `u64`; a Decisions block's string code is lost [P] | Accept both | B3 |
| GM-5 | `adk-gemini` | [`interactions/mod.rs:32`](../../adk-gemini/src/interactions/mod.rs) | Module example uses deprecated `gemini-3.5-flash` | Current model | C23 |
| GM-6 | `adk-model`, `adk-realtime` | [`catalog.rs:24, 85, 255, 336–340, 418`](../../adk-model/src/catalog.rs); [`adk-realtime/src/gemini/mod.rs:65`](../../adk-realtime/src/gemini/mod.rs) | Argon active after deprecation; Preview live default; TTS preview past shutdown; no Live 1, Decision or transcription rows | §7.5 | A12, A13 |
| MU-1 | `adk-model` | [`muse/client.rs:296–300`](../../adk-model/src/muse/client.rs) | Chat Completions sends `stop` (`stop_sequences: true`); the API refuses it with HTTP 400 (confirmed live 2026-12-19). The penalties are sent too, which Meta documents as able to return an error [P] | `stop` and penalties off; `seed` kept, deprecated but accepted | C27 |
| MU-2 | `adk-model` | [`muse/client.rs:345, 799`](../../adk-model/src/muse/client.rs) | Any `extensions["muse"]["tool_choice"]` is forwarded, and the test sends `"required"`; the API accepts only `"auto"` and refuses `"none"`, `"required"` and named choices with HTTP 400 (confirmed live 2026-12-19) | Refuse before sending with `model.unsupported_config`; fix the test | C27 |
| MU-3 | `adk-model` | [`muse/client.rs:18–49`](../../adk-model/src/muse/client.rs) | Structured output is always `strict: true` and closes every object but leaves `required` as given; a strict schema with a property outside `required` returns HTTP 400 (confirmed live 2026-12-19) | Per [Q23](#13-open-questions) | C27 |
| MU-4 | `adk-model` | [`catalog.rs:305–306`](../../adk-model/src/catalog.rs); [`pricing.rs:1233–1234`](../../adk-model/src/pricing.rs); [`opencode/service.rs:51–52`](../../adk-model/src/opencode/service.rs) | `muse-spark-1.3-contributor` and `muse-spark-1.2-contributor` are active and priced; Meta removed them on 2026-12-16 [P], and a request returns HTTP 404 `model_not_found` (confirmed live 2026-12-19) | `Retired`, shutdown 2026-12-16, replacements `muse-spark-1.3` and `muse-spark-1.2`; OpenCode routes after its own catalog is checked | C26 |
| MU-5 | `adk-model` | [`openai/responses_convert.rs:452–460`](../../adk-model/src/openai/responses_convert.rs); [`openai/responses_client.rs:139`](../../adk-model/src/openai/responses_client.rs) | `"max"` in `extensions["muse"]["reasoning"]` has no parser arm and keeps the previous effort, and the Muse engine is built without an effort, so the `max` rewrite is never armed (from the documentation and code; not run live) | A `"max"` arm; the rewrite armed per request | C27 |
| MU-6 | `adk-model` | [`catalog.rs:300–310`](../../adk-model/src/catalog.rs); [`pricing.rs:1226–1241, 1637`](../../adk-model/src/pricing.rs) | `muse-ember-1.1`, `muse-image-2.0`, `muse-video-2.0` and `muse-realtime-voice-1.0` absent; a cost cap refuses them | Rows and unit prices (§7.13) | C26 |
| MI-1 | `adk-model` | [`openai/convert.rs:475`](../../adk-model/src/openai/convert.rs); [`openai_compatible.rs:1305, 1337`](../../adk-model/src/openai_compatible.rs) | A reasoning model's `content` is an array of `thinking` and `text` chunks, but only string `content` is read: a non-streamed reply from the default `mistral-large-latest` has no text, and a stream loses its thinking and first answer fragment (from Mistral's published schema, not run live — no Mistral key is available) | Read chunk lists | C32 |
| MI-2 | `adk-model` | [`openai_compatible.rs:731, 759, 1037`](../../adk-model/src/openai_compatible.rs) | `max_completion_tokens`, `seed` and `stream_options` are sent; Mistral's schema expects `max_tokens` and `random_seed` and has no `stream_options` (from Mistral's published schema, not run live — no Mistral key is available) | Provider-keyed names; no `stream_options` | C32 |
| MI-3 | `adk-model` | [`openai_compatible.rs:614–643`](../../adk-model/src/openai_compatible.rs) | Thinking replays only as `reasoning_content` or `reasoning` fields, which `AssistantMessage` does not accept; Mistral directs replay of the whole assistant message with its ThinkChunk (from Mistral's published schema, not run live — no Mistral key is available) | `ReasoningReplayField::ContentChunks` | C33 |
| MI-4 | `adk-model` | [`openai/config.rs:85–120`](../../adk-model/src/openai/config.rs) | The request's effort is ignored for Mistral models, since `takes_reasoning_effort` matches only OpenAI names, and nothing stops `none`, `minimal` or `xhigh` reaching Large 4 (from Mistral's published schema, not run live — no Mistral key is available) | Capability rows | C33 |
| MI-5 | `adk-model` | [`catalog.rs:317–320`](../../adk-model/src/catalog.rs); [`pricing.rs:1260–1282`](../../adk-model/src/pricing.rs) | `mistral-5-flash` and `mistral-5-nano` unpriced, so a cost cap refuses them; `codestral-2508` and `codestral-latest` priced with no catalog row, so selection is not refused after their 2026-12-31 retirement; the `mistral-large` alias unpriced | Rows (§7.14) | C31 |
| DOC-1 | docs | `AGENTS.md:361–368` | Gemini table names Argon "the efficient one" and 3.1 Flash Live Preview as the live default | Rewrite | A13 |
| DOC-2 | docs | `ROADMAP.md:32, 187–189` | "3.0.0 — Current"; the three refusal rows are stale (`FinishReason` gained refusal handling, [`model.rs:1306`](../../adk-core/src/model.rs)) | Update | F6 |
| CI-1 | CI | [`.github/workflows/ci-nightly.yml:237`](../../.github/workflows/ci-nightly.yml) `supply-chain` | 17 cargo-audit advisories: `serde_json` 1.0.154 (×3, incl. RUSTSEC-2026-0659) and `wasmtime` 48.0.10 (×14); unmaintained warnings for `chrono`, `chrono-tz`, `humantime`, `ocipkg`, `pin-utils`, `http-types` | `serde_json` 1.0.157 is the workspace minimum in #1595; bump `wasmtime`, or record an audited exception | #1595, A14 |
| CI-2 | CI | [`ci-nightly.yml:521`](../../.github/workflows/ci-nightly.yml) `website-wordpress` | WooCommerce PHP memory exhaustion | Raise the PHP memory limit in the job's container | A15 |
| CI-3 | CI | [`ci-nightly.yml:192`](../../.github/workflows/ci-nightly.yml) `feature-coverage-isolated` | 9 of 11 shards end with an orphaned nextest (a timeout is inferred) | Per-shard timeout and nextest slow-test termination | A16 |
| FT-1…3 | `adk-kernel` | [`tests/surface_routes.rs:878`](../../adk-kernel/tests/surface_routes.rs); [`tests/sleeper_cron_watermarks.rs:328`](../../adk-kernel/tests/sleeper_cron_watermarks.rs); [`tests/subagents.rs:203`](../../adk-kernel/tests/subagents.rs) | Timing-sensitive: `surface_routes::a_mode_tightened_in_the_home_holds_the_tidy_up_back`, `sleeper_cron_watermarks::a_restarted_kernel_fires_the_missed_occurrences_each_policy_picks_once` and `subagents::a_sub_agent_is_a_process_of_its_parent_and_its_finish_wakes_the_parent` each failed once in CI on an unrelated pull request and passed on rerun | Remove the dependence on timing | A18 |
| FT-4…5 | `adk-cli` | [`tests/harness_plan_restart.rs:11`](../../adk-cli/tests/harness_plan_restart.rs); [`tests/harness_personal_cli.rs:266`](../../adk-cli/tests/harness_personal_cli.rs) | The same for `an_approved_plan_runs_in_the_next_process` and `serve_reads_the_kernel_home_and_starts_despite_a_kernel_error` | Remove the dependence on timing | A18 |
| FT-6 | `adk-harness` | [`tests/work_stays_at_work.rs:508`](../../adk-harness/tests/work_stays_at_work.rs) | The same for `work_stays_at_work::work_stays_at_work_on_sqlite` | Remove the dependence on timing | A18 |
| DT-1 | `adk-devtools` | [`workspace.rs:179`](../../adk-devtools/src/workspace.rs), read only by [`tools/bash.rs:178`](../../adk-devtools/src/tools/bash.rs); [`tools/grep.rs:15`](../../adk-devtools/src/tools/grep.rs); [`tools/glob.rs:15`](../../adk-devtools/src/tools/glob.rs) | `Workspace::max_output_bytes` bounds only `bash` output; `grep` caps 500 matches and `glob` 1,000 results by count, not bytes. In a live run of a downstream desktop agent one tool result reached 1.35 MB and Anthropic refused the request (message text limit 1,000,000 bytes) | Bound `grep` and `glob` results by size, as `bash` results are bounded at `INLINE_OUTPUT_CHARS` ([`tools/output.rs:20`](../../adk-devtools/src/tools/output.rs)) | A19 |
| SB-1 | `adk-sandbox` | [`sandbox/windows/msys2.rs:268`](../../adk-sandbox/src/sandbox/windows/msys2.rs) | Git for Windows 2.56.1(2) builds `msys-2.0.dll` with ASLR, so the restricted-token sandbox's private copy and the installation's runtime load at different addresses; every installation program a confined shell starts exits 127, and the PR-tier `windows` job fails `shell_sandbox_windows_tests::a_freeze_kills_a_sandboxed_command` | Write the private copy relocated to the installation runtime's address, with ASLR cleared | #1604 |
| MCP-1…5 | `adk-tool` | `adk-tool/src/mcp/delegated.rs:52, 54, 188` (*not yet on main*) | Mock issuer blocked; loose error mapping; query-string authorize URLs rejected; no `expires_at`; no zeroize | §7.12 | F1 |
| AU-1…3 | `adk-payments` | `adk-payments/src/domain/auction.rs:40, 98–110` (*not yet on main*) | No `AdkError` mapping; bare `bool`; no fragment or property tests | §7.12 | F2 |
| CR-1…3 | `adk-creative` | `adk-creative/src/lib.rs:35, 58, 78`; `adk-creative/Cargo.toml:15` (*not yet on main*) | Exhaustive enums and public fields; direct `schemars`; release checks fail | §7.12 | F3 |

---

## 9. Security invariants and audit records

### 9.1 Threats

| # | Threat | Where it would enter | Countered by |
|---|---|---|---|
| T1 | A decision probability or trigger answer authorizes an action | `DecisionGate`, Live triggers, `RoutedLlm` | V-I1 |
| T2 | A model declares a low effect to escape approval | Intent arguments, MCP annotations | V-I2 |
| T3 | A journal replay repeats an approval, a tool call or a payment | `TurnJournal`, `DecisionTurn` | V-I4 |
| T4 | A Live or Muse Realtime Voice delegation, or the browser on the WebRTC data channel, acts outside the governed path | `DelegationBridge`, `LiveResponsesDriver`, the Muse Realtime Voice session, data channel | V-I5, V-I6 |
| T5 | An opaque provider item carries content into another provider's request | `OpaqueItem`, history processors | V-I7 |
| T6 | An end-user identifier leaks personal data to a provider | `EndUser`, `safety_identifier`, `user_id` | V-I8 |
| T7 | An uncertain charge is released and the ceiling exceeded | `BudgetLedger` | V-I9 |
| T8 | A model sets a hidden argument such as `force` | `IntentTool` | V-I10 |
| T9 | Computer-use safety checks are acknowledged without a person | `OpenAIComputerTool` | V-I11 |
| T10 | A provider's policy stop is retried or failed over until something complies | Retry loops, `FallbackLlm`, `RoutedLlm` | V-I12 |
| T11 | A raw request path skips the guards the typed path applies | `AnthropicClient`'s raw fallback (`Anthropic::send_raw` and `stream_raw` are documented as unguarded beyond the request size limit), OpenAI WebSocket path | V-I13 |
| T12 | A delegated MCP token leaks through logs or serialised state | `DelegatedGrant` | V-I14 |
| T13 | A request for `us` or `eu` data residency leaves the region | Gemini Cloud endpoints (GM-1) | V-I15 |
| T14 | A retried outbound SIP call dials twice | `OutboundDialer` | V-I16 |

### 9.2 Invariants

| # | Invariant | Test |
|---|---|---|
| V-I1 | No decision answer, confidence or trigger authorizes anything; the advisory gate can only turn `Allow` into `RequireApproval`, and a `Refused`, `Unsure` or `Unavailable` answer never lowers scrutiny | Property test, 100+ cases |
| V-I2 | The effective effect class is `max(declared, tool's class)`; a declaration never lowers it | Property test |
| V-I3 | An approval past `expires_at` is a denial; silence never approves | Fake-clock test |
| V-I4 | The journal replays only a completed model turn with a matching input digest; it never replays an approval, a tool call or an action-ledger entry | Crash tests, S3 |
| V-I5 | Every Live delegation — GPT-Live or Muse Realtime Voice — runs as a `Runner` run with the session's acting agent, so `authorize_tool_call` decides each tool call; Responses-delegation items marked client-actioned, and Muse `delegation.tool_call` events, go through the same path | S2; Muse recorded sessions |
| V-I6 | The data-channel default lets a browser send only mute, unmute and close; the browser never receives an API key, and GPT-Live issues no client secret [P]; the sideband attaches with server credentials | Recorded-session tests |
| V-I7 | An `OpaqueItem` replays only to the provider that produced it; for any other provider it is dropped and logged | Unit test |
| V-I8 | `EndUser` is a salted SHA-256 of the session user ID and is sent only when the application opts in; no raw user ID or address is sent | Unit test |
| V-I9 | An uncertain charge keeps its hold until reconciliation; reservation TTLs never release it | Property test |
| V-I10 | A call that sets a hidden argument is returned unmade and audited; the tool never sees the argument | Unit test, S7 |
| V-I11 | Safety checks are acknowledged only after a person approved them; a refused or held action halts the rest of the batch | S8 |
| V-I12 | A policy stop is never retried, and neither `FallbackLlm` nor `RoutedLlm` sends the same request to another model after one; a policy stop from `RoutedLlm`'s decision model fails the call before any route is asked | Unit test |
| V-I13 | Raw and WebSocket paths run the same pre-send guards and adapters as the typed HTTP path | Wire-equality tests |
| V-I14 | Delegated tokens are zeroized on drop and never logged; `DelegatedGrant`'s rustdoc states that its serialised form is a secret | Unit test |
| V-I15 | A `us` or `eu` location reaches only the matching `.rep` host, for every URL `adk-gemini` builds through `GoogleCloudConfig::endpoint()` or `decisions_endpoint`. Vertex Live in `adk-realtime` and the Vertex REST clients of other crates build `{location}-aiplatform` hosts themselves and are outside it in 3.1 | Endpoint table test |
| V-I16 | An outbound call is not retried after 502 or 504 without the caller's explicit choice [P] | Unit test |

### 9.3 Audit records

| Event | Record | Written to |
|---|---|---|
| Advisory gate raised a verdict | Question fingerprint, answer, readout, confidence kind, threshold, verdict before and after | Action ledger, `tracing` span |
| Returned unmade, not now | Tool, reason, the readable note the model received | Action ledger |
| Approval expired, standing grant created or used | Scope, task, effect class, expiry, approver | Approval store, action ledger |
| Live delegation | Delegation ID, session ID, acting agent, run ID, outcome, the appends sent | Action ledger, receipt sink |
| Journal replay or refusal | Turn key, input digest, receipt IDs, replayed or refused | Turn journal, `tracing` span |
| Budget hold, charge, uncertain charge, reconciliation | Path, claim, amounts in micro-dollars, request IDs | Budget ledger |
| Policy stop | Provider, code, request ID, acting agent | Receipt, `tracing` at `warn` |
| Computer batch | Per action: kind, target, verdict, outcome; safety checks and who acknowledged them | Action ledger |

---

## 10. Release hygiene and changes outside the provider crates

### 10.1 The nightly tier

| Job | Failure since 2026-12-12 (run `50017422542`) | Fix | PR |
|---|---|---|---|
| `supply-chain` ([`ci-nightly.yml:237`](../../.github/workflows/ci-nightly.yml)) | 17 advisories: `serde_json` 1.0.154 ×3 including RUSTSEC-2026-0659 (stack overflow on untrusted input), `wasmtime` 48.0.10 ×14; six unmaintained crates | Bump `serde_json` and `wasmtime`; each unmaintained crate either replaced or recorded in `deny.toml` with its reason | A14 |
| `website-wordpress` ([`ci-nightly.yml:521`](../../.github/workflows/ci-nightly.yml)) | WooCommerce PHP memory exhaustion in the test container | Raise `memory_limit` in the container's PHP configuration | A15 |
| `feature-coverage-isolated` ([`ci-nightly.yml:192`](../../.github/workflows/ci-nightly.yml)) | 9 of 11 shards: tests pass, the job ends with an orphaned nextest (a timeout is inferred) | A per-shard `timeout-minutes` above the observed run time and nextest's slow-test termination, so a hang names its test | A16 |

### 10.2 Documentation and records

| File | Change | PR |
|---|---|---|
| `ROADMAP.md:32, 187–189` | 3.1.0 becomes current; the stale refusal rows close; 3.1's deferred items (§3.1) get rows | F6 |
| `AGENTS.md:361–368, 372–377` | Model table and deprecated list from §7.5; a decision-model row; `muse-voice` in the `adk-realtime` feature list | A13, D17 |
| `STABILITY.md` carve-outs | `adk-realtime` `openai-live` Experimental (path: GPT-Live API stable for two releases); `adk-realtime` `muse-voice` Experimental (path: Meta labels the model's status and publishes the Realtime Voice event schema); `adk-gemini` `decisions` Cloud path Experimental (path: the Cloud API leaves Preview); `adk-creative` row at Experimental if it ships | D1, D17, B3, F3 |
| `docs/feature-surface.md` | Records for `decisions` (a `kind="keep"` exception: it links nothing new) and `openai-live` in the umbrella | B14, D13 |
| `docs/official_docs/` | Decision models guide; GPT-Live guide with the 1.2 model table, video rules and pricing in `realtime/providers.md`; telephony corrections (GL-5); OpenAI GPT-6 guide and `openai-responses.md:163`; DeepSeek and `ollama.md:51`; Muse models, the contributor retirement and the Spark 1.3 audio note, and Mistral reasoning, effort and field rules, in `models/providers.md` and `adk-model/README.md`; Muse Realtime Voice in `realtime/providers.md`; governance reference; migration notes | per PR, F4 |
| `CATALOG_AS_OF` ([`catalog.rs:21`](../../adk-model/src/catalog.rs)) | Set to the date the catalog PR re-reads its sources; re-read in the release PR | A12, F8 |
| `changelog.d/` | One fragment per user-facing PR; a changed default is a `changed` fragment with its price difference; fragments that describe only a downstream application stay in that application's repository | every PR |

### 10.3 Release mechanics

The process is `CONTRIBUTING.md`'s "Release Process", as the workspace report §6 summarises it.

1. **Release candidate (F7).** `python3 scripts/bump-version.py 3.1.0`; `cargo update --workspace`; refresh every `examples/*` lockfile (the examples gate runs `--locked`); README banner "release candidate — unpublished"; a `## [3.1.0] - <date>` heading, which `scripts/check-release-consistency.sh` requires from the start of the cycle; `SEMVER_RELEASE_TYPE` stays `minor`. `cargo-adk` follows through `ADK_VERSION` ([`cargo-adk/src/main.rs:42`](../../cargo-adk/src/main.rs)).
2. **Release PR (F8).** `bash scripts/changelog-assemble.sh --into 3.1.0`; README "v3.1.0 Released!", ROADMAP marker, `SECURITY.md` supported versions, `STABILITY.md` milestone; `scripts/check-release-consistency.sh`, `scripts/check-publish-order.sh` and `cargo xtask publish --dry-run`.
3. **Tag and publish.** After the PR tier and the post-merge macOS and Windows tier pass on the release commit: `git tag -a v3.1.0`; `scripts/check-release-consistency.sh --release`; push the tag; GitHub release; `cargo xtask publish` (`--resume` after an interruption).

### 10.4 Working-tree hygiene

Downstream PRs (F1–F3) take only their owned files from the integration branch. Untracked artifacts there — editor and agent configuration directories, `generated_images/`, a root `package-lock.json`, a stray file whose name is a shell fragment — and changelog fragments that belong to a downstream application are never committed; each PR's file list is checked against its owned files before merge.

---

## 11. Testing and live verification

| Layer | Cases |
|---|---|
| Unit | Each neutral term's mapping per provider; error categories per variant; effort clamp per capability row; endpoint tables; append and frame guards |
| Property (100+ cases) | Probability vectors normalise; the advisory gate and declared effects never lower a verdict; budgets never exceed a node under concurrency; replayed claims never double-charge; opaque items survive history processing; frame reassembly; sideband dedupe |
| Conformance | A decision-model macro every backend passes; the realtime session and call-trait suites for GPT-Live; the existing `ComputerActuator` suite for the new actions |
| Recorded | Wire snapshots per provider; the 35-item Responses fixture; Studio and Cloud Decisions blocks; GPT-Live sessions and 1.2 SDP offers; DeepSeek 1214 streams; Muse image, video and Realtime Voice shapes; Mistral chunk-list replies |
| Durability | Turn-journal and budget-ledger crash tests on SQLite and PostgreSQL (`scripts/test-postgres.sh`) |
| Scenario | S1–S8 in `examples/release_3_1`, recorded in the PR tier (`release-scenarios`), live in the nightly tier |
| Live (`#[ignore]`) | The table below, in the nightly secrets tier; locally with keys from the repository `.env` |

| Provider | Model | Live checks |
|---|---|---|
| OpenAI Responses | `gpt-6.3-astra`, `gpt-6.2-sol` | Decode of a real turn with `store: false` and replay; an async tool; compaction; a five-action `computer_call` against the fixture; receipt cost against the rate card |
| OpenAI Decisions | `gpt-6-luna` | The twelve-question batch with an image; a refusal; request ID on the receipt |
| GPT-Live | `gpt-live-1.2` | Session start with `speech_eagerness: "low"`, echoed on `session.started`; one client delegation round trip; a transcript trigger; `session.closed` usage within one second of wall time |
| Anthropic | `claude-sonnet-5-5` | An async tool; a forced 400 carrying a request ID; Files GA paging |
| Gemini Decisions | `gemini-decision-2` (Studio) | The twelve-question batch; a whole-request block where one can be provoked safely |
| Gemini | `gemini-helium` | One turn under a $0.05 cap (S6) |
| DeepSeek | `deepseek-flash` | Effort `low`; a hosted web tool; a tool-message image — where the account has credit |
| Meta Muse | `muse-spark-1.3`, `muse-ember-1.1`, `muse-image-2.0`, `muse-video-2.0`, `muse-realtime-voice-1.0` | One turn on each LLM, Ember with an output budget above its reasoning; one Image 2 generation; one 4-second video; one Realtime Voice session with a delegation |
| Mistral | `mistral-large-latest`, `mistral-5-nano` | Non-streamed, streamed and one tool call — only with a funded `MISTRAL_API_KEY`; none was available on 2026-12-19 ([Q27](#13-open-questions)) |

Each live test skips when its key is absent. The release candidate runs the live suite once; a provider skipped for lack of credit is named in the release notes.

---

## 12. Phased delivery

Six waves. Each PR is one or two engineer-days; at most six run in parallel; a wave ends with review and one fix PR per area, and fixes land only there. Sizes: **S** under a day, **M** one to two days. New feature-coverage pairs join `scripts/feature-coverage-pairs.txt` in their crate's shard.

### Wave A — foundations

| PR | Title | Crates | Depends on | Feature-coverage pair | Tests | Size |
|---|---|---|---|---|---|---|
| A1 | `feat(core): add RequestOptions and the neutral request vocabulary` | adk-core | — | — | Round-trip property test, unit | M |
| A2 | `feat(core): add ConfigChange, opaque items and pending tool results` | adk-core | A1 | — | Opaque survival property test | M |
| A3 | `feat(core): add policy-stop errors and steered and deadline finish reasons` | adk-core, adk-model | — | — | Unit | S |
| A4 | `feat(core): add Receipt, ModalityUsage and the receipt sink` | adk-core, adk-runner | — | — | Unit, runner integration | M |
| A5 | `feat(model): add model capability rows and per-model effort validation` | adk-model | A1 | — | Table tests | M |
| A6 | `fix(openai): decode unknown Responses items, terminal states and media inputs` | adk-model | A2, A3 | `adk-model openai` (existing build) | 35-item fixture | M |
| A7 | `fix(openai): wire dead setters, fix compaction and 6.2+ request hygiene` | adk-model | A5 | — | Wire snapshots, WS/HTTP equality | M |
| A8 | `fix(anthropic): classify non-HTTP errors and keep request ids on every status` | adk-anthropic, adk-model | — | — | Variant table, wiremock | M |
| A9 | `fix(anthropic): correct fast mode, retirements, request limit, memory header` | adk-anthropic, adk-model | — | — | Unit | S |
| A10 | `fix(deepseek): per-level effort, uncapped thinking, tool images, 200 errors` | adk-model | A1 | `adk-model all-providers` (existing) | wiremock, stream fixture | M |
| A11 | `feat(model): add rate cards with tiers, context bands and cache-write TTLs` | adk-model | A4 | — | Published-table tests | M |
| A12 | `fix(model): refresh the catalog: 6.x, Live and Decisions rows, lifecycles` | adk-model, adk-eval | A11 | — | Catalog invariants | M |
| A13 | `feat(model): make gemini-4-hydrogen and gpt-6.2-sol the defaults` | adk-model, adk-gemini, adk-realtime, cargo-adk | A12 | — | Template tests, S6 recorded | M |
| A14 | `fix(ci): clear the supply-chain advisories` | workspace | — | — | Nightly `supply-chain` | S |
| A15 | `fix(ci): raise the WordPress test container's PHP memory` | CI | — | — | Nightly `website-wordpress` | S |
| A16 | `fix(ci): bound feature-coverage-isolated shards` | CI | — | — | Nightly run | S |
| A18 | `test(kernel,cli,harness): remove the timing dependence of six tests` | adk-kernel, adk-cli, adk-harness | — | — | FT-1…6 under repeated runs | S |
| A19 | `fix(devtools): bound grep and glob results by size` | adk-devtools | — | — | A result over the bound is cut with a marker | S |
| A17 | Wave A review fixes | as found | A1–A16, A18, A19 | — | — | S–M |

### Wave B — decision models

| PR | Title | Crates | Depends on | Feature-coverage pair | Tests | Size |
|---|---|---|---|---|---|---|
| B1 | `feat(core): add the DecisionModel trait, answers and profiles` | adk-core | A4 | — | Conformance macro, normalisation property test | M |
| B2 | `feat(core): re-base Decider on PromptedDecisionModel` | adk-core | B1 | — | Existing `Decider` tests unchanged, new adapter tests | M |
| B3 | `feat(gemini): add the Decisions client behind a decisions feature` | adk-gemini | — | `adk-gemini decisions` (new) | Recorded Studio and Cloud, both block shapes | M |
| B4 | `fix(gemini): send us and eu Cloud locations to the .rep hosts` | adk-gemini | — | `adk-gemini vertex` | Endpoint table | S |
| B5 | `feat(model): add GeminiDecisionModel behind gemini-decisions` | adk-model | B1, B3 | `adk-model gemini-decisions` (new) | Conformance | M |
| B6 | `feat(model): add OpenAIDecisionModel on gpt-6-luna` | adk-model | B1 | — | Conformance, recorded | M |
| B7 | `feat(model): add System One, vLLM and logprob decision backends` | adk-model | B1 | `adk-model systemone` (new) | Conformance, label-token refusal | M |
| B8 | `feat(core): add DecisionTurn with validator-driven repair` | adk-core | B1, A4 | — | Repair budget, image input | M |
| B9 | `feat(eval): add the threshold store and calibration runs` | adk-core, adk-eval | B1 | — | Batch-fingerprint isolation | M |
| B10 | `feat(graph,agent): run DecisionNode and DecisionAgent on any DecisionModel` | adk-graph, adk-agent | B2 | — | Existing tests unchanged | M |
| B11 | `feat(model): add RoutedLlm with decision routing and per-request override` | adk-model | B1, A1 | — | Escalation, policy-stop no-failover | M |
| B12 | `feat(core,eval): run ModelApprover and the judges on DecisionModel` | adk-core, adk-eval | B2 | — | Existing judge tests unchanged | M |
| B13 | `feat(core): add the advisory DecisionGate to the governed path` | adk-core, adk-agent | B1 | — | Raise-only property test, S1 gate part | M |
| B14 | `feat(rust): add the decisions umbrella feature` | adk-rust | B5–B7 | `adk-rust decisions` (new) | `check-feature-growth.sh` | S |
| B15 | Wave B review fixes; S4 recorded | as found | B1–B14 | — | S4 | S–M |

### Wave C — providers

| PR | Title | Crates | Depends on | Feature-coverage pair | Tests | Size |
|---|---|---|---|---|---|---|
| C1 | `feat(openai): map RequestOptions: effort, tool choice, tier, cache, end user` | adk-model | A1, A5, A7 | — | Wire snapshots | M |
| C2 | `feat(openai): send configuration updates and context-management compaction` | adk-model | A2, C1 | — | Wire snapshots | M |
| C3 | `feat(openai): meter the served tier and record cache diagnostics` | adk-model | A4, A11 | — | Receipt vs rate card | M |
| C4 | `feat(openai): add audio input` | adk-model | A6 | — | Wire, billing at 1,200 tokens per minute | S |
| C5 | `feat(openai): run client-executed calls through the governed path` | adk-model, adk-agent | A6 | — | Each call type, `mcp_approval_response` | M |
| C6 | `feat(openai): add video input through video_read and file inputs` | adk-model | C4 | — | Wire | M |
| C7 | `feat(openai,agent): add async tools with late results` | adk-model, adk-agent, adk-runner | A2 | — | Pending and late delivery | M |
| C8 | `feat(openai): add persistent reasoning and reasoning deadlines` | adk-model | A6, C2 | — | Replay order | M |
| C9 | `feat(openai,runner): steer a WebSocket response from Runner::steer` | adk-model, adk-runner | A6 | — | `FinishReason::Steered`; S5 recorded | M |
| C10 | `feat(openai): add the Batch client with batch rate cards` (optional) | adk-model | A11 | — | Recorded | M |
| C11 | `feat(openai): add tool search and programmatic tool-calling items` (optional) | adk-model | A6 | — | Recorded | M |
| C12 | `docs(openai): GPT-6 guide, model selection and migration notes` | docs | C1–C9 | — | `check-doc-examples.sh` | S |
| C13 | `feat(anthropic): add raw send and stream; pass unmodelled tools through` | adk-anthropic, adk-model | A8 | — | Raw-path wire tests | M |
| C14 | `feat(anthropic): add async tools with wait_20261101` | adk-model | A2, C13 | — | Pending and late delivery | M |
| C15 | `feat(anthropic): add GA Files pages and GA Skills; deprecate old Skills methods` | adk-anthropic | — | — | Recorded GA shapes | M |
| C16 | `fix(anthropic): version-aware sampling guard, retry hints, auth-token credentials` | adk-anthropic, adk-model | A8 | — | Unit, wiremock | M |
| C17 | `feat(anthropic): typed tool constructors and Managed Agents completeness` | adk-anthropic | C13 | `adk-anthropic managed-agents` | Recorded | M |
| C18 | `feat(deepseek): add hosted web search and read-URL tools` | adk-model, adk-tool, adk-core | A2, A10 | — | Replay with `signature` | M |
| C19 | `feat(deepseek): add safety_check, user_id, tool_choice and title` | adk-model | A1, A10 | — | Wire, thinking-mode guard | S |
| C20 | `feat(deepseek): add the Files API and file parts` | adk-model | A10 | — | Recorded | M |
| C21 | `fix(deepseek): document Responses json_schema; retry blank json_object replies` | adk-model | A10 | — | Unit | S |
| C22 | `feat(deepseek): list models and balance, drift test, computer-use recipe, docs` | adk-model, docs | A10 | — | `/models` fixture | M |
| C23 | `fix(gemini): video MIME types, tolerant modalities, current examples` | adk-gemini | — | `adk-gemini interactions` | Unit | S |
| C24 | `feat(gemini): map RequestOptions and add Interactions content fields` | adk-gemini, adk-model | A1 | — | Wire snapshots | M |
| C26 | `fix(model): Muse rows: Ember 1.1, Image 2, Video 2, Realtime Voice, retired contributors` | adk-model | A11, A12 | — | Catalog invariants, a pricing test per row | S |
| C27 | `fix(muse): refuse stop and non-auto tool choice; fix strict output and max effort` | adk-model | A1, A5 | `adk-model all-providers`, `adk-model muse-responses` (existing) | Wire refusals, Responses `max` | M |
| C28 | `feat(muse): send safety_identifier and cache keys; add the Ember 1.1 preset` | adk-model | C27 | `adk-model muse-responses` (existing) | Wire snapshots | S |
| C29 | `feat(muse): add Image 2 request types and the Video 2 client` | adk-model | C26 | `adk-model all-providers` (existing) | Documented-shape fixtures, policy-stop block | M |
| C30 | `feat(muse): meter built-in tools; add realtime ASR options` | adk-model | C26, C5 | `adk-model muse-realtime` (existing) | Metering per tool, handshake snapshot | M |
| C31 | `fix(model): Mistral rows: Mistral 5, Small 4, Large alias, Codestral retirement` | adk-model | A11, A12 | — | Catalog invariants, rate card | S |
| C32 | `fix(openai): read Mistral reasoning chunks and send Mistral's field names` | adk-model | A6 | `adk-model openai` (existing build) | Chunk fixtures (non-streamed, three-phase stream), wire snapshots | M |
| C33 | `feat(openai): Mistral thinking replay, per-request effort, tiers and cache keys` | adk-model | C32, A1, A5 | — | Replay with `signature`, effort refusal | M |
| C25 | Wave C review fixes; S5 recorded | as found | C1–C24, C26–C33 | — | S5 | S–M |

### Wave D — GPT-Live

| PR | Title | Crates | Depends on | Feature-coverage pair | Tests | Size |
|---|---|---|---|---|---|---|
| D1 | `feat(realtime): add GPT-Live behind openai-live with the client fixes` | adk-realtime | — | `adk-realtime openai-live` (new) | Append guard, nonfatal errors, close reason | M |
| D2 | `feat(realtime): complete GPT-Live session configuration` | adk-realtime | D1 | — | Recorded | M |
| D3 | `feat(realtime): add GPT-Live WebRTC creation and data-channel policy` | adk-realtime | D1 | — | Recorded, policy default | M |
| D4 | `feat(realtime): add the GPT-Live sideband and standby` | adk-realtime | D3 | — | Dedupe property test | M |
| D5 | `feat(realtime): add the delegation bridge into a governed Runner` | adk-realtime, adk-runner | D1 | — | Held call, barge-in to steer | M |
| D6 | `feat(realtime): add the Responses delegation driver` | adk-realtime | D5, C5 | — | Client-actioned items governed | M |
| D7 | `feat(realtime): add Decisions delegation and transcript triggers` | adk-realtime | D5, B1 | — | Trigger to `DecisionResponse`; S1 recorded | M |
| D8 | `feat(realtime): add GPT-Live SIP telephony with DTMF` | adk-realtime | D1 | — | Call-trait conformance | M |
| D9 | `feat(realtime): add store, fork and reconnect` | adk-realtime | D1 | — | Reconnect with late results | M |
| D10 | `feat(realtime): pass camera frames and images to delegated runs` | adk-realtime | D5 | — | Frame reassembly property test | S |
| D11 | `feat(realtime): meter GPT-Live by active and standby duration` | adk-realtime | D1, A4 | — | Micro-dollar equality | M |
| D12 | `feat(realtime): implement RealtimeSession for GPT-Live` | adk-realtime | D1 | — | Session-trait conformance | M |
| D13 | `docs(realtime): GPT-Live guide, telephony corrections, umbrella feature` | adk-realtime, adk-rust, docs | D1–D12 | `adk-rust openai-live` (new) | S2 recorded | S |
| D15 | `feat(realtime): add GPT-Live 1.2 speech eagerness, caller audio and voices` | adk-realtime | D2, D6 | — | `session.start` snapshot, fork-override refusal | M |
| D16 | `feat(realtime): add GPT-Live 1.2 video pass-through, sharing sync and metering` | adk-realtime, adk-model, adk-core | D3, D6, D11 | — | H.264 SDP fixture and warning, $0.12 worked example, image tokens counted | M |
| D17 | `feat(realtime): add Muse Realtime Voice behind muse-voice` | adk-realtime, docs | D5, D11, D12 | `adk-realtime muse-voice` (new) | Recorded sessions for both delegation types | M |
| D14 | Wave D review fixes | as found | D1–D13, D15–D17 | — | S1, S2 | S–M |

### Wave E — journal, budgets, governance, computer use

| PR | Title | Crates | Depends on | Feature-coverage pair | Tests | Size |
|---|---|---|---|---|---|---|
| E1 | `feat(core): add the TurnJournal and exactly-once DecisionTurn` | adk-core | B8 | — | Claim states, digest mismatch | M |
| E2 | `feat(session): add SQLite and PostgreSQL turn journals` | adk-session | E1 | `adk-session postgres` | Crash tests | M |
| E3 | `feat(core): add the hierarchical BudgetLedger on SpendLedger` | adk-core | A4 | — | Concurrency property test | M |
| E4 | `feat(session): durable budget ledgers with create-only claims and reconciliation` | adk-session | E3 | `adk-session postgres` | Crash tests, S3 recorded | M |
| E5 | `feat(core): promote EffectClass to adk-core with raise-only declared effects` | adk-core, adk-kernel, adk-tool | — | — | Raise-only property test | M |
| E6 | `feat(core): add PolicyVerdict, ToolGateOutcome and expiring approvals` | adk-core, adk-agent, adk-realtime | E5 | — | Fake-clock expiry; both agents in step | M |
| E7 | `feat(core): add standing grants and pause per task` | adk-core, adk-runner | E6 | — | Two-task pause | M |
| E8 | `feat(tool): add IntentTool with intent and hidden arguments` | adk-tool | E5 | — | Hidden-argument refusal | S |
| E9 | `feat(runner): add exclusive resource lanes` | adk-core, adk-runner | — | — | Two-session lane, approval wait excluded | M |
| E10 | `feat(core): extend ComputerAction, add perform_batch and accessibility targets` | adk-core, adk-computer-use | — | — | Actuator conformance | M |
| E11 | `feat(computer-use): add the OpenAI computer tool` | adk-computer-use | E10, C5 | `adk-computer-use openai-computer` (new) | Batch halt; S8 recorded | M |
| E12 | `feat(agent): add post-condition checks on governed actions` | adk-core, adk-agent | B1, E6 | — | Failed check returns unmade | S |
| E13 | `docs(security): governance, journal and budget reference` | docs | E1–E12 | — | `check-doc-examples.sh` | S |
| E14 | Wave E review fixes | as found | E1–E13 | — | S3, S7, S8 | S–M |

### Wave F — downstream, documentation and release

| PR | Title | Crates | Depends on | Feature-coverage pair | Tests | Size |
|---|---|---|---|---|---|---|
| F1 | `feat(tool): add delegated MCP OAuth with discovery and refresh` | adk-tool | — | existing MCP pair | Mock issuer, discovery, refresh | M |
| F2 | `feat(payments): add auctions` | adk-payments | — | — | Property tests | S |
| F3 | `feat(creative): add adk-creative as an Experimental crate` | adk-creative | — | — | Unit; stability and consistency gates | M |
| F4 | `docs: porting notes for 3.1` | docs | A13, E14 | — | `check-doc-examples.sh` | S |
| F5 | `test: release scenarios and live suites in the nightly tier` | examples, CI | B15, C25, D14, E14 | — | S1–S8 live | M |
| F6 | `docs: ROADMAP, STABILITY carve-outs and AGENTS.md for 3.1` | docs | F1–F5 | — | `check-stability-labels.sh` | S |
| F7 | `chore(release): open the 3.1.0 release candidate` | workspace | F6 | — | `check-release-consistency.sh`, examples gate | M |
| F8 | `chore(release): release 3.1.0` | workspace | F7 | — | `check-publish-order.sh`, `cargo xtask publish --dry-run` | S |

Waves C and D start when A merges; B and E share the dependency on A4 and run beside them, inside the limit of six open PRs. The critical path is A4 → B1 → B8 → E1 → E2 → F5 → F7 → F8; GPT-Live (A → D1 → D5 → D6) is the longest provider chain. Muse Realtime Voice (D17) follows D5, D11 and D12, whose types it reuses; the GPT-Live 1.2 additions (D15, D16) follow the steps they extend.

---

## 13. Open questions

| # | Question | Options | Recommendation |
|---|---|---|---|
| Q1 | Do Bedrock, Vertex and Foundry for Claude go through the official SDK? | (a) Not in 3.1; (b) an off-by-default experimental feature pinning the SDK, with a recorded feature decision; (c) adopt the SDK for those platforms only | (a) for 3.1.0; (b) as a 3.1.x spike if a user asks, since the SDK is 0.x and 0.2.0 already broke 0.1.0 |
| Q2 | AN-1 changes error codes callers may match (`client_error` → specific codes) | (a) A `changed` changelog entry only; (b) keep the old code in `details.metadata["previous_code"]` for one minor release; (c) defer to 4.0 | (b): callers get a transition, and the categories become correct now |
| Q3 | The pre-GA Skills methods do not match the GA API | (a) Fix in place, changing behaviour; (b) add GA methods and deprecate the old ones | (b) |
| Q4 | Naming of DeepSeek's hosted tools beside `DeepSeekWebSearchTool` | (a) Reuse the existing type; (b) a distinct type for the hosted tools | (b): the existing type means something else and keeps its meaning |
| Q5 | Does the client send `user_id` automatically? | (a) Always, from the session; (b) only through `EndUser` when the application opts in | (b), per V-I8 |
| Q6 | A `deepseek-pro` alias in the catalog | (a) Add it now; (b) add it when DeepSeek announces it | (b): no primary source names it |
| Q7 | OpenAI roles | (a) General default `gpt-6.3-astra`; (b) general default `gpt-6.2-sol`, flagship `gpt-6.3-astra`, fast and computer use `gpt-6.1-terra`, economy and decisions `gpt-6-luna`, live `gpt-live-1.2` (`gpt-live-1.1` for residency) | (b): OpenAI names 6.2 Sol its everyday default and Astra for the hardest work [P]; Astra as the default would quadruple the default's price |
| Q8 | Does `adk-creative` ship in 3.1.0? | (a) Ship at Experimental; (b) keep it unpublished in the repository; (c) leave it downstream | (a) only if F3 passes every gate by the end of wave F; otherwise (b) |
| Q9 | Does a `fast` request echo `priority`, and how is it metered? [N] | (a) Meter by the echoed tier, with `fast` and `priority` as one price key; (b) meter by the requested tier | (a): the receipt records what was served |
| Q10 | The OpenAI cache lookup rule [N] | (a) Depend on a documented rule; (b) depend on none: prefix-stable ordering and diagnostics as the truth | (b) |
| Q11 | Does OpenAI's code-execution recommendation cover 6.3? [N] | (a) Default it on for Astra; (b) an opt-in pattern | (b) |
| Q12 | Cost of the Gemini default switch | (a) Switch in 3.1.0; (b) switch after 2026-12-31, when the prices meet | (a): Helium, like Hydrogen, is twice 3.8 Flash's price until 2026-12-31, then equal on input and output with cached input at half; the 2027-01-12 cache-write charge Google states for Gemini 4 does not name Helium [P]; the `changed` fragment states both |
| Q13 | Gemini Live and `gemini-transcribe-1` have no price in the research | (a) Change the defaults unpriced; (b) change each only with a priced catalog entry | (b): every default has a priced entry (D-5) |
| Q14 | GPT-Live video | (a) Consume frames on delegations only; (b) browser video through SDP pass-through, frames to Responses delegations, no video sent from Rust; (c) (b) plus native H.264 send from Rust | Settled 2026-12-19: (b). `gpt-live-1.2` documents video as a WebRTC track [P]; native send is N11 |
| Q15 | Decision models in the catalog | (a) `ModelRole::Decision` now (breaking); (b) provider keys `openai-decisions` and `gemini-decisions`, the role in 4.0 | (b) |
| Q16 | Tier of `openai-live` | (a) Stable with `openai`; (b) Experimental carve-out | (b): the API is weeks old and its event names have already changed once (R2) |
| Q17 | Gemini 4 rejects explicit caching; 3.8 Flash accepted it | (a) Keep the pre-send refusal with a changelog note; (b) silently drop the cache reference | (a) |
| Q18 | Async-tool limits on OpenAI are undocumented [N] | (a) No limit; (b) a conservative, configurable cap on pending calls per turn | (b) |
| Q19 | `ModelRole` has no video role before 4.0 | (a) The `muse-video-2.0` row enters as `Image` now; (b) it stays out of the catalog until 4.0 | (a), as the Muse report proposes; the row moves to a video role in 4.0 ([§3.1](#31-deferred-to-40)) |
| Q20 | The Muse Images client default (`MUSE_IMAGE_MODEL = "muse-image-1.0"`, [`muse/images.rs:19`](../../adk-model/src/muse/images.rs)) | (a) Keep `muse-image-1.0`; (b) move to `muse-image-2.0` with a `changed` fragment | (a): Image 2 has no Responses path and no built-in search [P], and a changed default changes behaviour for existing callers |
| Q21 | Muse role constants | (a) `MUSE_ECONOMY = muse-ember-1.1` now, `MUSE_FLAGSHIP = muse-wonder-1.0` once Wonder leaves Preview; (b) both now, with the §7.5 test relaxed for Preview rows; (c) neither | (a): §7.5's test requires a priced, active row for every role constant; template defaults stay on `MUSE_DEFAULT` |
| Q22 | The `adk-realtime` feature name for Muse Realtime Voice | (a) `muse-voice`; (b) `muse` | (a): `muse` in `adk-model` and `adk-audio` already names other Muse surfaces |
| Q23 | The Muse strict structured-output fix (MU-3) | (a) Send `strict: false`; (b) keep `strict: true`, list every property in `required` and make optional ones nullable | (a): Meta documents that output is constrained either way [P], and no caller schema changes |
| Q24 | `MuseApi::Messages` in 3.1 | (a) Add it; (b) defer | (b): it duplicates Responses features except Messages-shaped `code_execution`, `tool_search` and `thinking` |
| Q25 | Price rows of the retired Muse contributor IDs | (a) Keep them to price historical receipts; (b) remove them with the retirement | (b): the Mistral rule (`docs/official_docs/models/providers.md:980`) already keeps retired dated IDs unpriced |
| Q26 | The `code_interpreter` pilot, free until 2027-01-15 | (a) $0 recorded with its expiry date; (b) unpriced | (a), as the Muse report proposes; the recorded expiry marks when the price must be re-read |
| Q27 | A funded `MISTRAL_API_KEY` for the nightly secrets tier | (a) Provide one before the release candidate; (b) ship MI-1…MI-4 on schema evidence alone, named in the release notes | Settled 2026-12-19: (b). The available key reaches no chat model (HTTP 402 and 403), so MI-1…MI-4 ship on schema evidence and the release notes name them as not run live |
| Q28 | ThinkChunk replay for provider `mistral` | (a) On by default, with a `changed` fragment; (b) opt-in | (a): Mistral directs replay of the full assistant message and states that stripping it degrades output quality [P]; the fragment states the larger requests |
| Q29 | The replacement ADK records for Codestral 25.08, for which Mistral names none | (a) `mistral-small-latest`, since Small 4 unifies Devstral [P]; (b) `MISTRAL_DEFAULT` | (a) |
| Q30 | Third-party models hosted on the Mistral API (GLM, DeepSeek) | (a) Priced rows with no role constant; (b) left out | (a): pricing keeps cost caps working, and no row recommends them |
| Q31 | The Mistral economy recommendation when `mistral-5-nano` reaches GA | (a) Move it to `mistral-5-nano`; (b) keep `mistral-small-latest` | (a) at GA: $0.105 / $0.30 against $0.15 / $0.60 [P] |
| Q32 | May `ModelApprover`'s decision-model path approve a call the policy holds? With `with_decision_model`, an `approve` answer whose probability and confidence reach `min_confidence` approves the call (B12, [`review.rs:766`](../../adk-core/src/review.rs)); the path is opt-in, never decides a call the decision gate holds, and has a confidence floor. V-I1 says no decision answer authorizes anything, and T1 names that threat | (a) Keep approvals: carve the opt-in decision-model reviewer out of V-I1 and T1; (b) Deny or escalate only: a decision-model review never approves, and V-I1 stands as written | Open: owner decision |
| Q33 | Does a model refusal (`FinishReason::Refusal`) count as a policy stop for T10 and V-I12? `DecisionTurn` asks the model again after a refusal (it reads as a parse failure), and `RoutedLlm::escalate_on(FallbackTrigger::Refusal)` can send a refused request to the next route | (a) Yes: a refusal is final like a policy stop, so a typed turn ends on it and no fallback or route escalates on it; (b) No: T10 and V-I12 cover provider policy stops (`model.policy_stop`) only, and a refusal may be repaired or escalated where the caller opts in | Open: owner decision |

### Revisions

| Date | Change |
|---|---|
| 2026-12-18 | First draft from the eleven research reports, grounded at `77ec8a228` |
| 2026-12-19 | GPT-Live 1.2, Meta Muse and Mistral reports folded in: `gpt-live-1.2` the Live default with video, speech eagerness and caller audio; §7.13 Meta Muse and §7.14 Mistral; N10 and N11; register entries MU-1…6, MI-1…5, FT-1…6, DT-1, SB-1; PRs A18, A19, C26–C33, D15–D17; Q19–Q31; Q7 and Q14 updated |
| 2026-12-19 | Wave B gate (B15): §7.1, §7.2, §7.3, §7.4, §7.10, §7.11, §9.2 and §10.2 amended to what B1–B14 built — the B8 schema argument and synchronous validator, the B9 in-memory store and key, the B13 gate placement and scope, the B14 `keep` exception, the B10 record, the B5–B7 backend details, the names table, the error-code convention and the B11 routing rules; Q32 and Q33 added |

---

## 14. Appendix

### 14.1 Grounding

| Area | Code at `77ec8a228` | Research |
|---|---|---|
| Effort, request config, usage | [`adk-core/src/model.rs:721, 757, 801, 869, 873, 1006`](../../adk-core/src/model.rs) | Astra 6.3 report; Anthropic and Google report; DeepSeek report |
| Errors and retry | [`adk-core/src/error.rs:92, 191, 214, 230, 262`](../../adk-core/src/error.rs) | Astra 6.3 report (D4); Anthropic SDK report §2 |
| Prompted decisions | [`adk-core/src/decision.rs:151, 183, 214`](../../adk-core/src/decision.rs); [`adk-graph/src/decision.rs:59`](../../adk-graph/src/decision.rs); [`decision_agent.rs:56`](../../adk-agent/src/workflow/decision_agent.rs) | Decision-models report |
| Governed path | [`governance.rs:959, 1040, 2216, 2286`](../../adk-core/src/governance.rs); [`policy.rs:31, 230, 309`](../../adk-core/src/policy.rs); [`governance_state.rs:52`](../../adk-core/src/governance_state.rs) | Spec 3.1 (the governed path, standing approvals) |
| Effect classes | [`adk-kernel/src/drivers.rs:134`](../../adk-kernel/src/drivers.rs); [`adk-core/src/tool.rs:245, 668`](../../adk-core/src/tool.rs) | Spec 3.2 (drivers and their effect classes) |
| Spend and budgets | [`spend.rs:31, 105, 376–414`](../../adk-core/src/spend.rs); [`budget.rs:128, 214`](../../adk-core/src/budget.rs); [`metering.rs:79, 957, 1060`](../../adk-core/src/metering.rs) | Suave Art report gaps 3–4 |
| Action ledger | [`action_ledger.rs:136, 245`](../../adk-core/src/action_ledger.rs) | Suave Art report gap 1 |
| Computer use | [`computer.rs:45, 90, 170, 319`](../../adk-core/src/computer.rs); [`adk-computer-use/src/toolset.rs:1–10`](../../adk-computer-use/src/toolset.rs) | Astra 6.3 report (computer tool); spec 3.1 (the computer-use pack) |
| Steering and hooks | [`adk-runner/src/runner.rs:2604`](../../adk-runner/src/runner.rs); [`callbacks.rs:243, 255`](../../adk-core/src/callbacks.rs) | GPT-Live report (barge-in) |
| Catalog and prices | [`catalog.rs:21–95, 249–294, 446–551`](../../adk-model/src/catalog.rs); [`pricing.rs:247, 465, 1081–1217`](../../adk-model/src/pricing.rs); [`openai/pricing.rs:14, 410`](../../adk-model/src/openai/pricing.rs) | All provider reports |
| OpenAI Responses | §8 OA-D1…D15 | Astra 6.3 report §3 |
| Realtime and telephony | [`model.rs:37`](../../adk-realtime/src/model.rs), [`session.rs:76`](../../adk-realtime/src/session.rs), [`runner.rs:1460`](../../adk-realtime/src/runner.rs), [`telephony/mod.rs:257–397`](../../adk-realtime/src/telephony/mod.rs), [`metering.rs:55, 188`](../../adk-realtime/src/metering.rs), [`config.rs:248`](../../adk-realtime/src/config.rs); [`adk-core/src/usage.rs:53`](../../adk-core/src/usage.rs) | GPT-Live report; GPT-Live 1.2 report (2026-12-19) §5 |
| Meta Muse | [`muse/client.rs:18–49, 266, 296–300, 324, 345`](../../adk-model/src/muse/client.rs); [`muse/images.rs:19, 63, 73`](../../adk-model/src/muse/images.rs); [`catalog.rs:52, 300–310`](../../adk-model/src/catalog.rs); [`pricing.rs:1226–1241, 1637`](../../adk-model/src/pricing.rs); [`openai/responses_convert.rs:452–460`](../../adk-model/src/openai/responses_convert.rs); §8 MU-1…MU-6 | Muse report (2026-12-19) §5, §6 and its live verification |
| Mistral | [`openai_compatible.rs:33, 45, 614–643, 731, 759, 1037, 1305, 1337`](../../adk-model/src/openai_compatible.rs); [`openai/convert.rs:475`](../../adk-model/src/openai/convert.rs); [`openai/config.rs:85–120`](../../adk-model/src/openai/config.rs); [`catalog.rs:64, 317–320`](../../adk-model/src/catalog.rs); [`pricing.rs:1260–1282`](../../adk-model/src/pricing.rs); §8 MI-1…MI-5 | Mistral report (2026-12-19), gap table and proposed changes |
| Tests and tool results | The six test files of §8 FT-1…6; [`adk-devtools/src/workspace.rs:179`](../../adk-devtools/src/workspace.rs); [`tools/grep.rs:15`](../../adk-devtools/src/tools/grep.rs); [`tools/glob.rs:15`](../../adk-devtools/src/tools/glob.rs); [`tools/output.rs:20`](../../adk-devtools/src/tools/output.rs); [`adk-sandbox/src/sandbox/windows/msys2.rs:268`](../../adk-sandbox/src/sandbox/windows/msys2.rs) | CI runs on unrelated pull requests; a live run of a downstream desktop agent; PR #1604 |
| Anthropic | §8 AN-1…AN-12 | Anthropic SDK report |
| DeepSeek | §8 DS-1…DS-14 | DeepSeek report |
| Gemini | [`adk-gemini/src/client.rs:142, 660, 1099`](../../adk-gemini/src/client.rs); §8 GM-1…GM-6 | Gemini Decisions report; Anthropic and Google report |
| Release | [`semver.yml:20`](../../.github/workflows/semver.yml); [`ci-nightly.yml:192, 237, 521`](../../.github/workflows/ci-nightly.yml); `STABILITY.md`; `scripts/` | Workspace report §6 |
| Downstream | `adk-realtime/src/openai/live.rs`, `adk-tool/src/mcp/delegated.rs`, `adk-payments/src/domain/auction.rs`, `adk-creative/` (*not yet on main*) | Workspace report §2; Suave Art report |

### 14.2 Capability matrix

**today** — supported at `77ec8a228`; **3.1** — added by this spec; **—** — the provider does not offer it, per the research ([P] documented absent or [N] looked for and not found); **?** — not established by the research; **later** — the provider offers it and ADK-Rust defers it.

| Provider | Decisions | Effort scale | Async tools | Config change | Compaction | Cache control | Tiers | Computer use | Live voice | Delegation | Triggers | Video in |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| OpenAI Responses | 3.1 (Decisions API) | 3.1 (none…max per model) | 3.1 | 3.1 | today, fixed in 3.1 | 3.1 | 3.1 | 3.1 (GA `computer`) | — | — | — | 3.1 |
| GPT-Live | 3.1 (Decisions delegation) | 3.1 (delegated effort) | — | 3.1 | provider-managed | — | 3.1 (delegated tier) | via delegation | 3.1 | 3.1 | 3.1 | 3.1 (1.2: browser WebRTC track; up to 8 frames per Responses delegation) |
| OpenAI Realtime | — | ? | — | ? | ? | — | ? | — | today | — | — | ? |
| Anthropic | — (prompted adapter) | today (effort), 3.1 (neutral) | 3.1 | 3.1 (raw path) | later (`compact-2026-09-04`) | today | today (fast) | today (toolset) | — | — | — | ? |
| Gemini | 3.1 (Decisions API) | today (`thinking_level`) | ? | ? | — [N] | today; Gemini 4 implicit only, 3.1 opt-out | 3.1 (flex, priority) | later (`computer_use`, browser) | — | — | — | today |
| Gemini Live | — (side `DecisionModel`) | ? | today (non-blocking calls) | ? | provider (sliding window) | — | ? | — | today; `gemini-live-1` after Q13 | — [P] | — [P] | today |
| DeepSeek | — | today, fixed in 3.1 | ? | later | — | — (automatic) | — | 3.1 (recipe over MCP) | — | — | — | ? |
| System One, vLLM | 3.1 | — | — | — | — | — | — | — | — | — | — | — |
| Meta Muse | — [N] | 3.1 (`minimal`…`max` per model) | — [N] | — [N] | — (client-side) | today (Chat), 3.1 (Responses) | — [N] | 3.1 (Responses only) | — | — | — | today (Chat `video_url`) |
| Muse Realtime Voice | — [N] | 3.1 (delegated effort `low`…`max`) | ? | ? | ? | ? | ? | — [P] | 3.1 (Experimental) | 3.1 | ? | ? |
| Mistral (OpenAI-compatible preset) | — [N] | 3.1 (per-model levels) | later (Responses `async`) | ? | ? | 3.1 (`prompt_cache_key`) | 3.1 (`service_tier`) | — [N] | later (Voice Agents, N10) | — | — | ? |

---

## References

**OpenAI**

- GPT-6.3 Astra announcement — https://openai.com/index/introducing-gpt-6-3-astra/
- GPT-6.2 Astra and Sol announcement — https://openai.com/index/introducing-gpt-6-2-astra-sol/
- GPT-6.3 Astra deployment safety — https://deploymentsafety.openai.com/gpt-6-3-astra
- Models — https://developers.openai.com/api/docs/models
- Pricing — https://developers.openai.com/api/docs/pricing
- Changelog — https://developers.openai.com/api/docs/changelog
- Deprecations — https://developers.openai.com/api/docs/deprecations
- Decisions: create — https://developers.openai.com/api/reference/resources/decisions/methods/create.md
- Responses: create — https://developers.openai.com/api/reference/resources/responses/methods/create.md
- Time awareness and async input — https://developers.openai.com/blog/time-awareness-and-async-input-for-personal-agents
- Computer-use sample application — https://github.com/openai/openai-cua-sample-app
- Agents SDK releases — https://github.com/openai/openai-agents-python/releases

**GPT-Live**

- Announcement — https://openai.com/index/introducing-gpt-live-1-in-the-api/
- Continuous voice interaction — https://openai.com/index/continuous-voice-interaction-with-gpt-live/
- Deployment safety — https://deploymentsafety.openai.com/gpt-live
- Live API reference — https://developers.openai.com/api/reference/resources/live/
- `gpt-live-1.1` — https://developers.openai.com/api/docs/models/gpt-live-1.1
- `gpt-live-1.2` — https://developers.openai.com/api/docs/models/gpt-live-1.2
- Live conversations (speech eagerness, standby, visual context) — https://developers.openai.com/api/docs/guides/live-conversations
- Live delegation (frames and caller audio to Responses) — https://developers.openai.com/api/docs/guides/live-delegation
- WebRTC video — https://developers.openai.com/api/docs/guides/voice-webrtc?api=live#share-video
- Voice latency and cost (video surcharge, worked example) — https://developers.openai.com/api/docs/guides/voice-latency-cost?api=live
- Migration from GPT-Live-1.1 — https://developers.openai.com/api/docs/guides/live-migration
- Data residency — https://developers.openai.com/api/docs/guides/data-residency
- openai-python 3.74.0 (speech eagerness, audio delegation, WebRTC video) — https://github.com/openai/openai-python/releases/tag/v3.74.0
- Session-duration pricing — https://developers.openai.com/api/docs/pricing#live-session-duration
- Webhooks — https://developers.openai.com/api/reference/resources/webhooks
- LiveKit GPT-Live plugin — https://docs.livekit.io/agents/models/realtime/gpt-live

**Google**

- Decisions guide — https://aistudio.google.com/docs/decisions
- Decisions API reference — https://aistudio.google.com/api-reference/decisions/create-decision
- Gemini Decisions announcement — https://blog.google/innovation-and-ai/technology/developers-tools/gemini-decisions-api/
- Gemini 4 — https://aistudio.google.com/docs/gemini-4
- Models — https://aistudio.google.com/docs/models
- Pricing — https://aistudio.google.com/docs/pricing
- Deprecations — https://aistudio.google.com/docs/deprecations
- Changelog — https://aistudio.google.com/docs/changelog
- Live API — https://aistudio.google.com/docs/live
- Interactions API — https://ai.google.dev/api/interactions-api-v1
- Data residency on Cloud — https://docs.cloud.google.com/gemini-enterprise-agent-platform/resources/data-residency

**Anthropic**

- Models overview — https://platform.claude.com/docs/en/about-claude/models/overview
- Pricing — https://platform.claude.com/docs/en/about-claude/pricing
- Errors — https://platform.claude.com/docs/en/api/errors
- Versioning — https://platform.claude.com/docs/en/api/versioning
- Async tools — https://platform.claude.com/docs/en/agents-and-tools/tool-use/async-tools
- Files — https://platform.claude.com/docs/en/build-with-claude/files
- Skills — https://platform.claude.com/docs/en/build-with-claude/skills-guide
- Managed Agents memory — https://platform.claude.com/docs/en/managed-agents/memory
- Service tiers — https://platform.claude.com/docs/en/api/service-tiers
- Official Rust SDK — https://github.com/anthropics/anthropic-sdk-rust and https://crates.io/crates/anthropic

**DeepSeek**

- API reference — https://api-docs.deepseek.com/api/
- Pricing — https://api-docs.deepseek.com/quick_start/pricing
- V4.1-Flash-1214 release — https://api-docs.deepseek.com/news/news261214
- Hosted tools and application APIs — https://api-docs.deepseek.com/news/news261113
- Effort levels — https://api-docs.deepseek.com/news/news260813
- Updates — https://api-docs.deepseek.com/updates

**Meta Muse**

- Models — https://dev.meta.ai/docs/models
- Pricing and rate limits — https://dev.meta.ai/docs/pricing-rate-limits
- Choose a model — https://dev.meta.ai/docs/choose-a-model
- Muse Spark — https://dev.meta.ai/docs/muse-spark
- Muse Ember — https://dev.meta.ai/docs/muse-ember
- Muse Image — https://dev.meta.ai/docs/muse-image
- Muse Video — https://dev.meta.ai/docs/muse-video and https://dev.meta.ai/docs/api-reference/videos/schemas
- Muse Realtime Voice — https://dev.meta.ai/docs/muse-realtime-voice
- Reasoning — https://dev.meta.ai/docs/reasoning
- Chat Completions — https://dev.meta.ai/docs/protocols/chat-completions
- Responses — https://dev.meta.ai/docs/protocols/responses
- Tool calling — https://dev.meta.ai/docs/tool-calling
- Structured output — https://dev.meta.ai/docs/structured-output
- Prompt caching — https://dev.meta.ai/docs/prompt-caching
- Computer use — https://dev.meta.ai/docs/computer-use
- Code execution — https://dev.meta.ai/docs/code-execution
- Search grounding — https://dev.meta.ai/docs/search-grounding
- Speech to text — https://dev.meta.ai/docs/speech-to-text
- Error handling — https://dev.meta.ai/docs/error-handling
- Ember 1.1 — https://dev.meta.ai/resources/blog/build-with-muse-ember-1-1 and https://research.meta.ai/blog/muse-ember-1.1
- Image 2 and Video 2 — https://dev.meta.ai/resources/blog/build-with-muse-image-2-and-muse-video-2
- Realtime Voice — https://dev.meta.ai/resources/blog/introducing-muse-realtime-voice

**Mistral**

- Models overview and deprecations — https://docs.mistral.ai/getting-started/models/models_overview/
- Mistral 5 announcement — https://mistral.ai/news/mistral-5/
- Mistral 5 Public Preview release note — https://docs.mistral.ai/resources/release-notes/2026-12-17-mistral-5-nano-and-flash-public-preview
- Mistral 5 Flash — https://docs.mistral.ai/models/mistral-5-flash
- Mistral 5 Nano — https://docs.mistral.ai/models/mistral-5-nano
- Mistral Large 4 — https://docs.mistral.ai/models/mistral-large-4-0
- Mistral Small 4 — https://docs.mistral.ai/models/mistral-small-4-0-26-03
- Reasoning — https://docs.mistral.ai/inference/conversations/reasoning
- Large 4 reasoning-effort update — https://docs.mistral.ai/resources/release-notes/2026-10-29-mistral-large-4-reasoning-effort-update
- OpenAPI document — https://docs.mistral.ai/openapi.yaml
- Strict parameter validation — https://docs.mistral.ai/resources/release-notes/2024-01-11-strict-api-parameter-validation
- Pricing — https://docs.mistral.ai/inference/pricing
- Priority tier — https://docs.mistral.ai/inference/priority-tier
- Batch processing — https://docs.mistral.ai/inference/batch-processing
- Prompt caching — https://docs.mistral.ai/inference/conversations/advanced/prompt-caching
- Hosted third-party models — https://docs.mistral.ai/models/zai-glm-5-4, https://docs.mistral.ai/models/zai-glm-5-3, https://docs.mistral.ai/models/zai-glm-5-3-flash, https://docs.mistral.ai/models/deepseek-v4-flash-1017
- Deferred surfaces — Voxtral 3: https://docs.mistral.ai/resources/release-notes/2026-10-20-voxtral-3-audio-family-release; Voice Agents: https://docs.mistral.ai/studio/audio/voice-agents; OCR 4.1: https://docs.mistral.ai/models/ocr-4-1; Clipstral: https://docs.mistral.ai/resources/release-notes/2026-11-30-mistral-multimodal-embed-clipstral-release

**ADK-Rust**

- `CONTRIBUTING.md` "Release Process"; `STABILITY.md`; `docs/feature-surface.md`; `changelog.d/README.md`
- Specs 3.1, 3.2, 3.3 and 3.7 in `docs/design/`
