# Stability

This document defines the stability contract for every public `adk-*` crate in the ADK-Rust workspace. It helps consumers assess upgrade risk before adopting a crate.

## Tiers

ADK-Rust uses three stability tiers. Every public crate is assigned exactly one tier.

| Tier | Contract |
|------|----------|
| **Stable** | Follows [semantic versioning](https://semver.org/). No unannounced breaking changes. Public API removals go through the deprecation lifecycle below. |
| **Beta** | Breaking changes may occur in minor releases. Each breaking change is accompanied by a migration guide in the release notes. |
| **Experimental** | API may change without notice. These crates are under active exploration and should not be relied upon for production workloads without pinning an exact version. |

## Crate Tiers

The table below assigns one stability tier to every public `adk-*` crate in the workspace.

| Crate | Tier | Notes |
|-------|------|-------|
| `adk-core` | **Stable** | Core traits: Agent, Tool, Llm, Session, Event, Content, State |
| `adk-agent` | **Stable** | Agent implementations: LlmAgent, workflows |
| `adk-model` | **Stable** | LLM provider facade (Gemini, OpenAI, Anthropic, etc.); the `gemini-decisions` Google Cloud path is Experimental ([Feature Carve-Outs](#feature-carve-outs)) |
| `adk-gemini` | **Stable** | Dedicated Gemini client with Studio + Vertex AI backends; the `decisions` Google Cloud path is Experimental ([Feature Carve-Outs](#feature-carve-outs)) |
| `adk-tool` | **Stable** | Tool system: FunctionTool, MCP integration; `mcp-server` and `code-embedded-python` are Experimental ([Feature Carve-Outs](#feature-carve-outs)) |
| `adk-runner` | **Stable** | Agent execution runtime with event streaming |
| `adk-session` | **Stable** | Session management and state persistence |
| `adk-rust` | **Stable** | Umbrella crate re-exporting the workspace; each re-exported crate keeps its own tier ([Re-exports and Scaffolds](#re-exports-and-scaffolds)) |
| `adk-server` | **Stable** | HTTP server (Axum) and A2A protocol |
| `adk-graph` | **Stable** | Graph-based workflow orchestration with checkpoints |
| `adk-memory` | **Stable** | Semantic memory and RAG search; the `redis-memory`, `mongodb-memory` and `neo4j-memory` backends are Alpha ([Alpha Backends](#alpha-backends)) |
| `adk-anthropic` | **Stable** | Dedicated Anthropic client and tool search |
| `adk-artifact` | **Stable** | Binary artifact storage for agents |
| `adk-auth` | **Stable** | Authentication: API keys, JWT, OAuth2, OIDC, SSO |
| `adk-telemetry` | **Stable** | OpenTelemetry integration for agent observability |
| `adk-guardrail` | **Stable** | Input/output guardrails: validation, content filtering, PII redaction |
| `adk-plugin` | **Stable** | Plugin system for agent lifecycle hooks |
| `adk-skill` | **Stable** | Skill discovery, parsing, and convention-based agent capabilities |
| `adk-cli` | **Stable** | Command-line launcher for agents; each crate behind a command keeps its own tier ([Re-exports and Scaffolds](#re-exports-and-scaffolds)) |
| `adk-rag` | **Stable** | Retrieval-augmented generation pipelines |
| `adk-action` | **Stable** | Action node execution for deterministic workflow operations |
| `adk-deploy` | **Stable** | Deployment utilities |
| `adk-rust-macros` | **Stable** | Procedural macros for ADK-Rust |
| `cargo-adk` | **Stable** | Cargo subcommand for ADK project management; each scaffolded crate keeps its own tier ([Re-exports and Scaffolds](#re-exports-and-scaffolds)) |
| `adk-realtime` | **Stable** | Real-time bidirectional audio/video streaming; `openai-live`, `muse-voice`, `recovery` and `gemini-interactions` are Experimental ([Feature Carve-Outs](#feature-carve-outs)) |
| `adk-retry-reflect` | **Stable** | Retry & Reflect plugin — failure interception, reflection prompts, circuit breaker |
| `adk-browser` | **Stable** | Browser automation tools via WebDriver |
| `adk-eval` | **Stable** | Evaluation framework: trajectory, semantic, rubric, LLM-judge |
| `adk-code` | **Stable** | Code generation and execution; `embedded-python` is Experimental and `vertex-sandbox` Beta ([Feature Carve-Outs](#feature-carve-outs)) |
| `adk-sandbox` | **Stable** | Sandboxed execution environments; `sandbox-windows` and the `remote-e2b`, `remote-daytona` and `remote-modal` backends are Beta ([Feature Carve-Outs](#feature-carve-outs)) |
| `adk-acp` | **Beta** | Agent Client Protocol client and server (tracks the upstream ACP spec) |
| `adk-awp` | **Beta** | Agentic Web Protocol implementation: the AWP 2.0 routes, signing, verifier and conformance kit (spec 3.5); the AWP 1.x routes behind `awp-v1` for one release line |
| `awp-types` | **Beta** | AWP 1.x and 2.0 protocol types and the 2.0 JSON Schemas, zero `adk-*` dependencies |
| `adk-devtools` | **Stable** | Coding-agent dev tools scoped to a `Workspace` |
| `adk-computer-use` | **Beta** | Governed orchestration for the `computer-use-mcp` server (new in 2.0.0) |
| `adk-gcp` | **Stable** | Shared Google Cloud REST plumbing for Vertex AI backends |
| `adk-harness` | **Beta** | Governed harness agent: modes, standing approvals, shell, todos, instructions, skills (new in 3.0.0) |
| `adk-kernel` | **Beta** | Agent kernel: supervisor, process model, wake sources, event bus, control plane (spec 3.2) |
| `adk-surface` | **Beta** | Agent surfaces: the engine every surface runs on, and the web home with its HTTP API (spec 3.3) |
| `adk-audio` | **Beta** | Audio processing and STT/TTS providers; moved from Stable in 3.0.0 |
| `adk-mistralrs` | **Beta** | Native local LLM inference via mistral.rs; moved from Stable in 3.0.0 |
| `adk-payments` | **Beta** | Agentic commerce (ACP, AP2) and the owner-funded wallet; moved from Stable in 3.0.0 |
| `adk-enterprise` | **Experimental** | Enterprise client SDK for ADK-Rust Managed Agent Service |
| `adk-managed` | **Experimental** | Managed agent runtime engine |
| `adk-codeact-monty` | **Experimental** | Python CodeRuntime for the CodeActAgent via the Monty interpreter |
| `adk-site` | **Experimental** | Site pipeline for AWP 2.0 websites: content, generator, launch gate, signed releases, site log, hosts (spec 3.5) |
| `adk-drivers` | **Experimental** | Service drivers: DNS and registrar, email, analytics and search console, social and advertising, as kernel driver manifests with conformance suites (spec 3.5 §7.13) |
| `adk-vision` | **Experimental** | Local-first perception: media by digest, regions in source pixels with their transform chains, model manifests pinned by revision and SHA-256, the perception traits with conformance suites, the runtime and the egress gate (spec 3.7) |
| `adk-vision-sam-codec` | **Experimental** | Meta `sam-3.1` mask codec, ported from `@meta-sam/parser` and distributed under the SAM License, not Apache-2.0 (spec 3.7 §7.7) |
| `adk-website` | **Experimental** | The prebuilt AWP 2.0 website: site kinds, the team of eight agents, onboarding, themes, capability packs, playbooks, incidents, alarms and the weekly review (spec 3.5 Part C) |
| `adk-bench` | **Experimental** | Benchmarking framework for framework performance measurement; moved from Stable in 3.0.0 |

### Beta Crate Rationale

The crates listed as Beta in the table above are functional, but their public API may
change in a minor release: each tracks an external specification that is still moving, is
new in a recent release, or lacks the proof the Stable contract needs. `adk-audio`,
`adk-mistralrs` and `adk-payments` moved from Stable to Beta in 3.0.0.

| Crate | Reason for Beta | Path to Stable |
|-------|----------------|----------------|
| `adk-acp` | Agent Client Protocol is evolving upstream; capability negotiation follows the SDK | Stabilize once the ACP wire spec settles past v1 |
| `adk-awp` | Agentic Web Protocol is a young specification; AWP 2.0's normative text is not yet published (spec 3.5 §13 Q1) | Stabilize when the AWP 2.0 text is published at a domain the project controls |
| `awp-types` | Mirrors the AWP wire format, so it moves with the spec | Stabilize alongside `adk-awp` |
| `adk-computer-use` | New in 2.0.0; tracks the `computer-use-mcp` wire contracts | Stabilize when the upstream contracts are versioned |
| `adk-harness` | New in 3.0.0 (spec 3.1); the team, plan-graph, goal and pack layers are implemented and still taking shape in use | Review for Stable in 3.2.0 (spec 3.1 §12 phase 6) |
| `adk-kernel` | New in 3.0.0 (spec 3.2); the process model, wake sources, the agenda and consolidation tick, drivers, partitions, `/proc` and service installation ship, and their API is still taking shape in use | Review for Stable once the 3.0 line ships them without breaking changes |
| `adk-surface` | New in 3.0.0 (spec 3.3); the engine, the web home (`web`), the terminal (`tui`), chat channels (`channels`), the phone (`mobile`), voice (`voice`), the workflow observer (`workflow`) and agent-drawn UI (`genui`) ship, and their API is still taking shape in use. The desktop tray is the exception: a separate, unpublished, **Experimental** app in `adk-surface/desktop/` with its own workspace, not a feature of the crate. Its Experimental features are listed under [Feature Carve-Outs](#feature-carve-outs) | Review for Stable once the 3.0 line ships them without breaking changes; the desktop app leaves Experimental with signed installers |
| `adk-audio` | Moved from Stable in 3.0.0: the local ONNX TTS backends (`kokoro`, `chatterbox`) have no tests, `MlxTtsProvider` loads a model but does not synthesize, and the Metal Whisper STT behind `mlx` is new in this release | Tests for each local TTS backend, MLX TTS inference or its removal, and one release of `mlx` STT without breaking changes |
| `adk-mistralrs` | Moved from Stable in 3.0.0: real-inference tests run only in the nightly `mistralrs-inference` job, on CPU with one small GGUF model; no pull request runs them, and GPU and multi-device loading are unverified | The nightly job passing across a release cycle, and a recorded GPU run |
| `adk-payments` | Moved from Stable in 3.0.0: `ap2` implements AP2 `v0.1-alpha`, `acp-experimental` tracks a draft, and `wallet` with its stores is Experimental | AP2 reaches a versioned release, and `wallet` and its stores leave Experimental |

### Experimental Crate Rationale

The crates listed as Experimental in the table above may change without notice. The ones new
in 3.0.0 are listed under the [3.0 Milestone](#30-milestone); the crate below moved down to
Experimental.

| Crate | Reason for Experimental | Path out of Experimental |
|-------|-------------------------|--------------------------|
| `adk-bench` | Moved from Stable in 3.0.0: the `tau2` and `bfcl` adapters are placeholders (`Tau2Adapter` returns an empty action list, `BfclAdapter` scores an empty output), and the `vision` features build on Experimental `adk-vision` | Real `tau2` and `bfcl` execution, or the adapters' removal; the `vision` features then carry `adk-vision`'s tier |

### Feature Carve-Outs

A feature can carry a lower tier than its crate. The crate's tier covers everything else in
it, and a carve-out takes the crate's tier when its path below is met.

A feature that exists to reach a Beta or Experimental crate carries that crate's tier without
a row here: `adk-harness`'s and `adk-kernel`'s `managed` features are as Experimental as
`adk-managed`, and their `vision` features as `adk-vision`. The table lists the other
carve-outs.

| Crate | Crate tier | Features | Feature tier | Reason | Path to the crate's tier |
|-------|------------|----------|--------------|--------|--------------------------|
| `adk-tool` | Stable | `mcp-server` | **Experimental** | Publishes the MCP Server Card extension, which is experimental upstream | The Server Card extension is final upstream |
| `adk-tool` | Stable | `code-embedded-python` | **Experimental** | `MontyPythonCodeTool` runs on `adk-code`'s `embedded-python` | Follows `embedded-python` |
| `adk-gemini` | Stable | `decisions` with `vertex` (the Google Cloud path) | **Experimental** | Gemini Decisions on Google Cloud is in Preview under Pre-GA terms | The Google Cloud Decisions API leaves Preview |
| `adk-model` | Stable | `gemini-decisions` on Google Cloud (`GeminiDecisionModel::from_google_cloud_client`) | **Experimental** | Runs on `adk-gemini`'s Experimental Google Cloud Decisions path | Follows that path |
| `adk-code` | Stable | `embedded-python` | **Experimental** | Runs on the Monty interpreter at `0.0.21`, the base of Experimental `adk-codeact-monty` | Monty reaches a stable release and the executors hold their API for a release |
| `adk-code` | Stable | `vertex-sandbox` | **Beta** | Calls the Agent Engine `sandboxEnvironments` API at `v1beta1` | The upstream API reaches `v1` |
| `adk-sandbox` | Stable | `sandbox-windows` | **Beta** | The restricted-token enforcer confines only through `WindowsEnforcer::run_confined` and `spawn_contained`, enforces no network policy, and `probe` reports the generic `sandboxed_command` path unavailable | Network enforcement and the generic path, or one release without breaking changes to the enforcer |
| `adk-sandbox` | Stable | `remote-e2b`, `remote-daytona`, `remote-modal` | **Beta** | Clients of third-party sandbox APIs whose live tests run in no CI job; Modal states no compatibility guarantee for its gRPC API | Each provider's live tests run in CI |
| `adk-realtime` | Stable | `openai-live` | **Experimental** | GPT-Live's API is weeks old and its event names have already changed once | The GPT-Live API holds stable for two releases |
| `adk-realtime` | Stable | `muse-voice` | **Experimental** | Meta labels no status for `muse-realtime-voice-1.0` and publishes no event schema; the wire shapes are read from recorded sessions | Meta labels the model's status and publishes the Realtime Voice event schema |
| `adk-realtime` | Stable | `recovery` | **Experimental** | `RecoverySupervisor` and the `RealtimeRecovery` hook are new in 3.1, and the Gemini Interactions transport's hook is still to come | The hook holds its shape across the Interactions transport and one release |
| `adk-realtime` | Stable | `gemini-interactions` | **Experimental** | The Gemini Live Interactions API is in Preview at `v1beta`, and its documentation and wire already disagree (`speech_config`, `usage_update`) | The API reaches `v1` and holds stable for a release |
| `adk-payments` | Beta | `wallet`, `sqlite`, `postgres`, `redis` | **Experimental** | The owner-funded wallet and its durable stores track spec 3.5 | Spec 3.5's wallet design is final |
| `adk-surface` | Beta | `verb-ui` | **Experimental** | The screen-action catalogue holds only Snooze | Reviewed once the catalogue grows past Snooze |
| `adk-surface` | Beta | `whatsapp`, `slack`, `discord`, `matrix`, `teams` | **Experimental** | Chat adapters added in 3.0.0 (spec 3.5 §10 X12) | Reviewed when the crate is reviewed for Stable |

### Alpha Backends

A backend inside a Beta or Stable crate can be **Alpha**: its store's conformance suite has
not yet passed against a live server in CI, so its storage layout may change in a minor
release without a migration, and part of its store's contract may still be missing. A
backend leaves Alpha when it implements its store's whole contract and that suite passes
against a live server in CI, and then carries its crate's tier.

| Crate | Features | Backends | Gap | Leaves Alpha when |
|-------|----------|----------|-----|-------------------|
| `adk-memory` | `redis-memory`, `mongodb-memory`, `neo4j-memory` | `RedisMemoryService`, `MongoMemoryService`, `Neo4jMemoryService` | The user-wide `add_entry`, `delete_entries` and `list_recent` return an error, while the project-scoped `add_entry_to_project` and `delete_entries_in_project` work; `memory_conformance_tests` runs against none of the three servers in CI | The three calls are implemented and `memory_conformance_tests` passes against each server in the nightly `durable-stores` job |

Backends that have left Alpha:

| Crate | Features | Backends | Left Alpha | Tier |
|-------|----------|----------|------------|------|
| `adk-kernel` | `mongodb`, `firestore`, `neo4j` | `ProcessStore`, `AgendaStore`, `DriverStore`, `LedgerStore`, `PartitionStore` and `CronWatermarkStore` on MongoDB, Firestore and Neo4j (`Mongo*`, `Firestore*`, `Neo4j*`) | 2026-10-25, once each store's conformance suite had passed on the backend in the nightly `durable-stores` job (spec 3.2 §13 Q8) | **Beta** |

### Re-exports and Scaffolds

`adk-rust`, `adk-cli` and `cargo-adk` are Stable for their own API. Each crate they re-export,
run or scaffold keeps its own tier, so a Stable umbrella feature or command can reach a Beta
or Experimental crate.

| Crate | Stable for | Beta or Experimental crates it reaches |
|-------|------------|----------------------------------------|
| `adk-rust` | Its features, the four presets, `prelude` and the re-exported module names | `standard`: `adk-computer-use` (Beta). `enterprise`: `adk-payments`, `adk-awp`, `adk-harness`, `adk-kernel` (Beta). `full`: `adk-audio` (Beta), `adk-website`, `adk-site`, `adk-vision` (Experimental) |
| `adk-cli` | The `adk-rust` binary's commands and flags, and `Launcher` | By default `adk-harness`, `adk-kernel` and `adk-surface` (Beta) and the Experimental `slack`, `discord`, `matrix` and `teams` chat adapters; the `website` and `vision` features run Experimental crates |
| `cargo-adk` | `cargo adk`'s commands, flags and template names | `--template harness` and `--template autonomous` scaffold projects on Beta crates; `--template website` and `--template vision` on Experimental ones |

### Excluded from Workspace

The following crates are not part of the main workspace and are not covered by the tier system above:

| Crate | Reason |
|-------|--------|
| `adk-studio` | Separate [repository](https://github.com/zavora-ai/adk-studio). Studio 3 designs, checks and runs agents, and is published on crates.io from there; 3.1 runs on ADK-Rust 3.1 ([ADK Studio](docs/official_docs/studio/studio.md)); 1.x stays at the `v1.0.1` tag. |
| `adk-ui` | Separate repository. 3.x adds extension catalogs (charts, metrics, pages, scenes) to `adk-surface`'s `genui`, which keeps drawing, provenance and approvals; 2.2.x serves ADK-Rust 2 only. |

## Deprecation Policy

ADK-Rust follows a predictable deprecation lifecycle so that consumers have time to migrate away from removed APIs.

1. **Announcement.** When a public item is deprecated, the crate annotates it with `#[deprecated(since = "X.Y.Z", note = "Use <replacement> instead. Will be removed in <next major>.0.0.")]`. The `since` field records the version that introduced the deprecation. The `note` field provides migration instructions.

2. **Grace period.** Deprecated public items remain available and functional for at least **N+2 minor releases** after the release in which the deprecation is announced. For example, an item deprecated in `3.1.0` will not be removed before `3.3.0`.

3. **Removal.** After the grace period, the item may be removed in the next minor (pre-1.0) or major (post-1.0) release. Removal is documented in the `CHANGELOG.md` with a reference to the original deprecation notice.

### Example

```rust
/// Replaced by [`new_function`].
#[deprecated(since = "3.1.0", note = "Use `new_function` instead. Will be removed in 4.0.0.")]
pub fn old_function() {
    new_function()
}

/// The replacement.
pub fn new_function() {}
```

## Non-Breaking Field Addition Policy

Public structs in Stable-tier crates that are constructed by downstream consumers (e.g., `RunnerConfig`, `RunConfig`, session service request structs) follow strict rules to prevent compilation failures when new fields are introduced.

1. **Optional fields only.** New fields added to public structs in Stable-tier crates MUST be `Option<T>` with a default value, or the struct MUST use a builder pattern that assigns defaults for all new fields. Existing call sites — whether struct literals using `..Default::default()` or builder chains — MUST continue to compile without modification.

2. **Required fields are breaking.** Adding a required field (one that has no default and must be explicitly provided) to a Stable-tier public struct is a **breaking change**. It follows the same deprecation lifecycle defined above: announce in version N, remove the old API no earlier than version N+2.

3. **Applies to.** This policy applies to all public structs in Stable-tier crates that downstream consumers construct directly, including but not limited to:
   - `RunnerConfig` and `RunConfig` in `adk-runner` / `adk-core`
   - Session service request structs in `adk-session`
   - Any future configuration or request structs added to Stable-tier crates

4. **Struct literal construction.** Public configuration and request structs that downstream code constructs, such as `RunConfig`, `EventActions`, and `LlmResponse`, implement `Default`, so a struct literal that ends with `..Default::default()` keeps compiling when a field is added. A few types are built only through constructors — `ToolApproval` (`approve()` / `deny()`) and `adk_graph::node::ExecutionConfig` (`ExecutionConfig::new`); `RunnerConfig` is best built with `Runner::builder()`.

## Public Dependency Policy

A dependency whose types appear in a public signature is part of the crate's API: callers construct those types with their own copy of the dependency, and two semver-incompatible versions are distinct Rust types.

1. **SQLx is a public dependency** of the crates below, through their SQL backends.

   | Crate | Features | SQLx types in the public API |
   |-------|----------|------------------------------|
   | `adk-session` | `sqlite`, `postgres` | `from_pool` on every SQL store and session service, `SqliteSessionService::pool`, the `migration` runners (`run_sql_migrations`, `run_sql_migrations_on_connection`, `sql_schema_version`) |
   | `adk-memory` | `sqlite-memory`, `graph-memory`, `database-memory` | `from_pool` on `SqliteMemoryService`, `GraphMemoryService`, and `PostgresMemoryService`, the `migration` runners |
   | `adk-graph` | `sqlite`, `postgres` | `SqliteCheckpointer::from_pool`, `PostgresCheckpointer::from_pool` |
   | `adk-auth` | `postgres-audit` | `PostgresAuditSink::from_pool`, `PostgresAuditSink::pool` |
   | `adk-rag` | `pgvector` | `PgVectorStore::from_pool` |
   | `adk-payments` | `sqlite`, `postgres` | `SqliteWalletStore::new` and `pool`, `PostgresWalletStore::new` and `pool` |

2. **Breaking SQLx upgrades are breaking releases.** Moving these crates to a semver-incompatible SQLx release (0.8 → 0.9, 0.9 → 0.10) is a breaking change and ships only in a major ADK-Rust release, with a migration guide. A semver-compatible SQLx update is not breaking.

3. **CI coverage.** The `semver` gate checks these crates with the features above enabled, in addition to their default features (`SEMVER_EXTRA_FEATURES` in `.github/workflows/semver.yml`).

## 1.0 Milestone

ADK-Rust 1.0.0 was released on June 7, 2026. All Stable-tier crates commit to long-term API stability under semantic versioning.

### Criteria Status

| Criterion | Status | Notes |
|-----------|--------|-------|
| **Semver compliance** | ✅ Met | `cargo semver-checks` passes for Stable-tier crates. The 0.10.0 → 1.0.0 bump is a major version change under pre-1.0 semver rules. |
| **Test coverage** | ✅ Met | All Stable-tier crates have unit tests, integration tests, and/or property-based tests. CI runs 3000+ tests. |
| **Deprecation cleanup** | ✅ Met | Only active deprecations remain (Gemini model variants with shutdown dates). No legacy items pending removal. |
| **Beta documentation** | ✅ Met | All 7 Beta crates have documented rationale for remaining Beta with path-to-Stable criteria. |
| **CI enforcement** | ✅ Met | `cargo fmt`, `cargo clippy -D warnings`, `cargo nextest run`, and doc-example validation run on every PR. `cargo semver-checks` to be added as a CI gate. |
| **Documentation coverage** | 🔲 In progress | Public API coverage is high; formal 90% audit pending tooling automation. |

### Post-1.0 Contract

- Breaking changes to Stable-tier crates require a 2.0.0 release
- Beta crates may have breaking changes in 1.x minor releases (with migration guides)
- Experimental crates may change without notice

## 2.0 Milestone

ADK-Rust 2.0.0 is the second major release. It keeps the Stable-tier commitment and
spends the major version on the breakage that had accumulated since 1.0.0.

### What the major version bought

| Area | Change |
|---|---|
| MCP | Official `rmcp 3.1` SDK, advertises protocol `2025-11-25` |
| ACP | Official `agent-client-protocol` 1.2; `PermissionDecision::Allow` split into `AllowOnce`/`AllowAlways`/`Select` |
| Tool authorization | `RunConfig` gained an async `ToolConfirmationHandler`; decisions key on function-call ID |
| Realtime | `ClientEvent`/`ServerEvent` became `#[non_exhaustive]` so future protocol events are additive |
| New crates | `adk-devtools`, `adk-computer-use` (both Beta) |

The complete breaking-change list, generated with `cargo semver-checks`, is in
[`CHANGELOG.md`](CHANGELOG.md) and the
[1.0 → 2.0 migration guide](docs/official_docs/migration/1.0-to-2.0.md).

### Criteria Status

| Criterion | Status | Notes |
|-----------|--------|-------|
| **Semver compliance** | ✅ Met | `cargo semver-checks check-release` accepts the 1.0.0 → 2.0.0 bump for every published crate. Because a major bump permits any change, the breaking-change inventory is generated separately with `--release-type minor` and recorded in the changelog. |
| **Migration guide** | ✅ Met | [docs/official_docs/migration/1.0-to-2.0.md](docs/official_docs/migration/1.0-to-2.0.md) covers every breakage with before/after code. |
| **Test coverage** | ✅ Met | 3700+ workspace tests plus 300+ doctests, all gated in CI. |
| **CI enforcement** | ✅ Met | `fmt`, `clippy --all-targets -D warnings`, `nextest --workspace`, doctests, doc build, template scaffolding, and semver run per PR; supply-chain (`cargo audit` + `cargo deny`) and standalone-example compilation run nightly. |
| **Supply chain** | ✅ Met | `cargo audit` and `cargo deny check` both pass. Accepted advisories and non-OSI dependency licenses are documented in [docs/security/DEPENDENCY-ADVISORIES.md](docs/security/DEPENDENCY-ADVISORIES.md). |
| **Documentation coverage** | 🔲 In progress | Public API coverage is high; formal 90% audit pending tooling automation. |

### Post-2.0 Contract

- Breaking changes to Stable-tier crates require a 3.0.0 release
- Beta crates may have breaking changes in 2.x minor releases (with migration guides)
- Experimental crates may change without notice

## 3.0 Milestone

ADK-Rust 3.0.0 is the third major release. It keeps the Stable-tier commitment and spends
the major version on the breaking changes listed in the
[2.x → 3.0 migration guide](docs/official_docs/migration/2.x-to-3.0.md).

### What the major version bought

| Area | Change |
|---|---|
| Tool authorization | One governed path (`authorize_tool_call`): kill switch, `ToolPolicy`, tool guardrails, and confirmation, after plugin and callback rewrites; fingerprints name the acting agent and the tool's origin |
| Agent identity | Every run has an acting agent (`ActingContext`), and a run acts for its session's user unless a subject delegation policy allows another |
| Retries and side effects | `ToolEffect` governs retries; an `ActionLedger` keeps `NonIdempotent` calls at most once, answering unknown outcomes as `outcome_unknown` |
| Budgets and spend | `RunBudget`, `SpendLedger`, and `ModelCallScope` meter every model call of a run |
| Durable runtime | `LeaseStore`, `DurableRunStore`, `ScheduleStore`, `GovernanceStateStore`, approval and audit log stores, with backends for every `adk-session` database |
| Server exposure | `adk-server` binds `127.0.0.1` through the launchers, refuses unlisted hosts, and allows no cross-origin access by default |
| Errors | `ErrorCategory` gains `Conflict` and `ResourceExhausted`; guardrail blocks and tool argument errors carry stable codes |
| Dependencies | SQLx 0.9 for every SQL backend; see the [Public Dependency Policy](#public-dependency-policy) |
| New crates | `adk-harness`, `adk-kernel` and `adk-surface` (Beta); `adk-site`, `adk-drivers`, `adk-website`, `adk-vision` and `adk-vision-sam-codec` (Experimental) |

[What's new in 3.0](docs/official_docs/whats-new-3.0.md) lists what the release adds.

### Criteria Status

| Criterion | Status | Notes |
|-----------|--------|-------|
| **Semver inventory** | 🔲 Open | The `semver` gate runs with `SEMVER_RELEASE_TYPE: major` while the 3.0.0 release candidate is open, which accepts every change. The breaking-change inventory against 2.3.0 is generated with `--release-type minor`, as for 2.0.0. |
| **Migration guide** | 🔲 Open | [docs/official_docs/migration/2.x-to-3.0.md](docs/official_docs/migration/2.x-to-3.0.md), checked against the semver inventory and the `breaking` changelog fragments. |
| **CI enforcement** | ✅ Met | `fmt`, `clippy --all-targets -D warnings`, `nextest --workspace`, feature coverage, doctests, doc build, template scaffolding and the standalone examples run per PR; macOS and Windows test suites run after merge. |
| **Supply chain** | 🔲 Open | `cargo audit` and `cargo deny check` run nightly (`ci-nightly.yml`); both pass on the release commit. |
| **Release bookkeeping** | 🔲 Open | `SECURITY.md`'s supported versions and the milestone text here are current; `SEMVER_RELEASE_TYPE` returns to `minor` after the tag (CONTRIBUTING.md, "Release Process"). |

### Post-3.0 Contract

- Breaking changes to Stable-tier crates require a 4.0.0 release
- Beta crates may have breaking changes in 3.x minor releases (with migration guides)
- Experimental crates may change without notice

### 3.1.0

3.1.0 is a minor release under that contract: every public change to a Stable crate is additive,
and the `semver` check holds each one to it. One Beta type changes shape:
`adk_kernel::drivers::EffectClass` is `adk_core::EffectClass`, whose `ALL` is a slice of ten
classes and whose parse error is `UnknownEffectClass`. 3.1.0 adds no crate and moves none between tiers. The
`openai-live`, `muse-voice`, `gemini-interactions` and `recovery` features of `adk-realtime` are
Experimental feature carve-outs. [What's new in 3.1](docs/official_docs/whats-new-3.1.md) lists
what the release adds.
