# Multi-Agent Systems

Build sophisticated applications by composing specialized agents into teams.

### Agent Hierarchy Overview

```mermaid
graph TB
    User((User)) --> Coordinator

    subgraph "Multi-Agent System"
        Coordinator["Coordinator Agent<br/>(Routes requests)"]
        Coordinator -->|transfer_to_agent| Billing["Billing Agent"]
        Coordinator -->|transfer_to_agent| Support["Support Agent"]
        Coordinator -->|transfer_to_agent| Sales["Sales Agent"]
        
        Support -->|transfer_to_agent| L2["L2 Specialist"]
    end

    Billing --> LLM1["LLM"]
    Support --> LLM2["LLM"]
    Sales --> LLM3["LLM"]
    L2 --> LLM4["LLM"]
```

## What You'll Build

In this guide, you'll create a **Customer Service System** where a coordinator routes queries to specialists:

```
                        ┌─────────────────────┐
       User Query       │                     │
      ────────────────▶ │    COORDINATOR      │
                        │  "Route to expert"  │
                        └──────────┬──────────┘
                                   │
                   ┌───────────────┴───────────────┐
                   │                               │
                   ▼                               ▼
        ┌──────────────────┐            ┌──────────────────┐
        │  BILLING AGENT   │            │  SUPPORT AGENT   │
        │                  │            │                  │
        │  💰 Payments     │            │  🔧 Tech Issues  │
        │  📄 Invoices     │            │  🐛 Bug Reports  │
        │  💳 Subscriptions│            │  ❓ How-To       │
        └──────────────────┘            └──────────────────┘
```

**Key Concepts:**
- **Coordinator** - Receives all requests, decides who handles them
- **Specialists** - Focused agents that excel at specific domains
- **Transfer** - Seamless handoff from coordinator to specialist

## Portable TeamSpec

Use `TeamSpec` when the same team must execute identically in generated
projects, the CLI, and Enterprise deployments. The spec is
serializable data; `compile` binds each declared name to any existing `Agent`
implementation and returns an executable `CompiledTeam` root. It does not add a
new atomic agent kind.

```rust
use adk_agent::{
    Agent, RelationshipKind, TeamMemberSpec, TeamRelationship, TeamSpec,
};
use std::sync::Arc;

let spec = TeamSpec {
    name: "support_team".into(),
    description: "Customer support routing".into(),
    coordinator: "coordinator".into(),
    members: vec![
        TeamMemberSpec::new("coordinator"),
        TeamMemberSpec::new("billing_agent"),
        TeamMemberSpec::new("research_agent"),
    ],
    relationships: vec![
        TeamRelationship::new(
            "coordinator", "billing_agent", RelationshipKind::Handoff,
        ),
        TeamRelationship::new(
            "coordinator", "research_agent", RelationshipKind::Delegate,
        ),
    ],
    policy: Default::default(),
};

let root = spec.compile(vec![
    Arc::new(coordinator) as Arc<dyn Agent>,
    Arc::new(billing_agent),
    Arc::new(research_agent),
])?;
```

For direct crate use, enable `adk-agent`'s `team-tools` feature when the spec
contains `Delegate`. With the umbrella crate, enable `tools` (or the `standard`
tier). Handoff-only specs compile with the base `adk-agent` feature set.

| Relationship | Control behavior | Lowered mechanism |
|---|---|---|
| `Handoff` | Caller transfers control and does not resume | Runner `transfer_to_agent` |
| `Delegate` | Caller invokes a member, receives its result, and resumes | `AgentTool` |

Targets are exact per member. The compiler rejects duplicate members and
edges, missing endpoints, cycles, unreachable members, invalid bounds, missing
agent bindings, and extra bindings. Delegate edges can carry input/output JSON
Schemas, context and history projection, exact state keys, timeout and approval
requirements, retry/fallback behavior, and a circuit breaker. Handoff edges
support bounded startup retry/fallback; delegate-only fields are rejected rather
than silently ignored. Fallbacks must be separately declared edges; validation
never widens their authority.

Team-wide policy bounds handoff/delegation depth, concurrency, events, model and
tool calls, tokens, cost, relationship counts, and wall time. Termination rules
can stop on escalation, an exact final author, or a text marker. Every event
carries a serializable execution receipt in its `state_delta` under
`__adk_team_execution_v1` (`TEAM_EXECUTION_STATE_KEY`), including
the frozen roster, causal delegation/handoff edges, aggregate usage, and terminal
status. Use `CompiledTeam::execution_snapshot` to inspect it and
`restore_execution_snapshot` before resuming with the same invocation ID.
An active handoff resumes at its frozen target. An unresolved delegation is not
automatically replayed because the generic `Agent` contract cannot prove that a
tool call is idempotent; the runtime returns an actionable error instead. Resume
that delegate through its own checkpoint mechanism or explicitly fail/restart
the operation.

For reusable architectures, `TeamArchitectureTemplate` lowers supervisor,
router, and hierarchical presets to explicit `TeamSpec` data.
`WorkflowArchitectureTemplate` compiles sequential, parallel, fan-out/fan-in,
and bounded review-loop presets from existing workflow agents. Capability-based
resolution is available through `TeamAgentRegistry`; selection is deterministic,
can require health, version, digest, and trust labels, and the chosen roster is
frozen in the execution receipt.

### Execution-plane capabilities

Compilation checks the source agent's declared `AgentCapabilities`. A delegate
source must consume invocation-scoped runtime tools, a handoff source must emit
transfers, and an approved delegate must support exact-call confirmation.
`LlmAgent` and `CodeActAgent` declare their supported runtime capabilities;
custom agents retain conservative defaults and can override `capabilities()`.

Teams retain standard ADK behavior: Runner plugins, agent/model/tool callbacks,
guardrails, cancellation, request identity, memory, artifacts, sessions, and
event persistence still wrap the existing member agents. `compile_with_hooks`
adds ordered async `TeamLifecycleHook` callbacks for the team, member, and exact
relationship boundaries. Hooks can observe success/failure or deny a pending
operation without widening its target. Runner also calls the root's async
`govern_transfer` hook immediately before a validated handoff.

`TeamPolicy::budget` caps a root invocation and its delegates. Model calls,
tokens, cost (`maxCostMicrousd`), tool calls and wall time are enforced by a
`BudgetTracker` that every member shares and that counts against the run's
`RunBudget` too, so a member stops before the call that would start past either
limit. Events, delegations and handoffs are counted from non-partial team events.
Under a cost cap, a response with no known cost stops the team unless
`allowUnpricedModels` is set. The runtime retains the receipts of the 64 most
recently finished invocations for `execution_snapshot`; every receipt is also
persisted to session state under `TEAM_EXECUTION_STATE_KEY`.

Native `team.run`, `team.member.run`, and `team.relationship.execute` tracing
spans carry team/member/edge identity, status, and relationship duration through
the normal `adk-telemetry` exporter. Runtime failures use stable structured
codes such as `agent.team.policy_denied`, `agent.team.budget_exceeded`,
`budget.cost`, and `agent.team.resume_unsafe`.

Delegate contracts distinguish state reads (`stateKeys`) from writes
(`stateWriteKeys`). `stateMerge: rejectConflicts` rejects a child write when the
parent value changed during delegation, and `artifactPrefixes` limits artifact
names. Standalone `AgentTool` exposes the same controls. Its default remains
last-writer-wins for compatibility; Team relationships default to conflict
rejection.

`CompiledTeam::resume_plan` describes the only safe next action after restoring
a receipt: coordinator, handoff target, checkpoint-aware delegate, or unsafe
fail-closed delegation. `validate_team_replay` verifies causal receipt integrity,
while `analyze_execution` reports provider-free topology coverage, failures, and
maximum causal depth for tests and evaluation pipelines.

`BlackboardSpec` covers governed round-robin and selector-driven group chat. It
bounds rounds and transcript projection, and selector transitions use exact
allowlists. A speaker's call held for confirmation stops the round, and the run
that carries the decision resumes at that speaker (see
[Held Tool Calls](workflow-agents.md#held-tool-calls)). Existing
`sub_agent` composition remains supported for backward compatibility, but it is
an in-memory tree rather than a portable team definition.

---

## Quick Start

### 1. Create Your Project

```bash
cargo new multi_agent_demo
cd multi_agent_demo
```

Add dependencies to `Cargo.toml`:

```toml
[dependencies]
adk-rust = "3.1.0"
tokio = { version = "1", features = ["full"] }
dotenvy = "0.15"
```

Create `.env` with your API key:

```bash
echo 'GOOGLE_API_KEY=your-api-key' > .env
```

### 2. Customer Service Example

Here's a complete working example:

```rust
use adk_rust::prelude::*;
use adk_rust::Launcher;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = Arc::new(GeminiModel::new(&api_key, "gemini-3.8-flash")?);

    // Specialist: Billing Agent
    let billing_agent = LlmAgentBuilder::new("billing_agent")
        .description("Handles billing questions: payments, invoices, subscriptions, refunds")
        .instruction("You are a billing specialist. Help customers with:\n\
                     - Invoice questions and payment history\n\
                     - Subscription plans and upgrades\n\
                     - Refund requests\n\
                     - Payment method updates\n\
                     Be professional and provide clear information about billing matters.")
        .model(model.clone())
        .build()?;

    // Specialist: Technical Support Agent
    let support_agent = LlmAgentBuilder::new("support_agent")
        .description("Handles technical support: bugs, errors, troubleshooting, how-to questions")
        .instruction("You are a technical support specialist. Help customers with:\n\
                     - Troubleshooting errors and bugs\n\
                     - How-to questions about using the product\n\
                     - Configuration and setup issues\n\
                     - Performance problems\n\
                     Be patient and provide step-by-step guidance.")
        .model(model.clone())
        .build()?;

    // Coordinator: Routes to appropriate specialist
    let coordinator = LlmAgentBuilder::new("coordinator")
        .description("Main customer service coordinator")
        .instruction("You are a customer service coordinator. Analyze each customer request:\n\n\
                     - For BILLING questions (payments, invoices, subscriptions, refunds):\n\
                       Transfer to billing_agent\n\n\
                     - For TECHNICAL questions (errors, bugs, how-to, troubleshooting):\n\
                       Transfer to support_agent\n\n\
                     - For GENERAL greetings or unclear requests:\n\
                       Respond yourself and ask clarifying questions\n\n\
                     When transferring, briefly acknowledge the customer and explain the handoff.")
        .model(model.clone())
        .sub_agent(Arc::new(billing_agent))
        .sub_agent(Arc::new(support_agent))
        .build()?;

    println!("🏢 Customer Service Center");
    println!("   Coordinator → Billing Agent | Support Agent");
    println!();

    Launcher::new(Arc::new(coordinator)).run().await?;
    Ok(())
}
```

**Example Interaction:**

The launcher prints the coordinator's `transfer_to_agent` call, then the billing agent's answer
in the same turn. The next message goes straight to `billing_agent`, the agent that answered
last (abridged):

```
You > I have a question about my last invoice

[tool] transfer_to_agent({"agent_name":"billing_agent"})I would be happy to help you with your invoice!

To get started, could you please provide a few details?
...

You > Why was I charged twice?
I completely understand your concern, and I apologize for the double charge. ...
```

## How Multi-Agent Transfer Works

### The Big Picture

When you add sub-agents to a parent agent, the LLM gains the ability to **hand off** control:

```
                    ┌─────────────────────┐
    User Message    │                     │
   ─────────────────▶    COORDINATOR      │
                    │                     │
                    └──────────┬──────────┘
                               │
           "This is a billing question..."
                               │
              ┌────────────────┴────────────────┐
              │                                 │
              ▼                                 ▼
   ┌──────────────────┐              ┌──────────────────┐
   │  billing_agent   │              │  support_agent   │
   │  💰 Payments     │              │  🔧 Tech Issues  │
   │  📄 Invoices     │              │  🐛 Bug Reports  │
   └──────────────────┘              └──────────────────┘
```

### Step-by-Step Transfer Flow

Here's exactly what happens when a user asks a billing question:

```
┌──────────────────────────────────────────────────────────────────────┐
│ STEP 1: User sends message                                           │
├──────────────────────────────────────────────────────────────────────┤
│                                                                      │
│   User: "Why was I charged twice on my invoice?"                     │
│                                                                      │
│                              ↓                                       │
│                                                                      │
│   ┌──────────────────────────────────────┐                          │
│   │         COORDINATOR AGENT            │                          │
│   │  Receives message first              │                          │
│   └──────────────────────────────────────┘                          │
│                                                                      │
└──────────────────────────────────────────────────────────────────────┘
                              ↓
┌──────────────────────────────────────────────────────────────────────┐
│ STEP 2: LLM analyzes and decides to transfer                         │
├──────────────────────────────────────────────────────────────────────┤
│                                                                      │
│   🧠 LLM thinks: "This is about an invoice charge..."                │
│                  "Invoice = billing topic..."                        │
│                  "I should transfer to billing_agent"                │
│                                                                      │
│   📞 LLM calls: transfer_to_agent(agent_name="billing_agent")        │
│                                                                      │
└──────────────────────────────────────────────────────────────────────┘
                              ↓
┌──────────────────────────────────────────────────────────────────────┐
│ STEP 3: Runner detects transfer and invokes target                   │
├──────────────────────────────────────────────────────────────────────┤
│                                                                      │
│   ┌─────────┐     transfer event      ┌─────────────────┐           │
│   │ Runner  │ ─────────────────────▶  │  billing_agent  │           │
│   └─────────┘   (same user message)   └─────────────────┘           │
│                                                                      │
│   • Runner finds "billing_agent" in agent tree                       │
│   • Checks the source agent may transfer to it                       │
│   • Creates new context with SAME user message                       │
│   • Invokes billing_agent immediately                                │
│                                                                      │
└──────────────────────────────────────────────────────────────────────┘
                              ↓
┌──────────────────────────────────────────────────────────────────────┐
│ STEP 4: Target agent responds                                        │
├──────────────────────────────────────────────────────────────────────┤
│                                                                      │
│   ┌─────────────────────────────────────────┐                       │
│   │           billing_agent responds        │                       │
│   │                                         │                       │
│   │  "I can help with your duplicate        │                       │
│   │   charge. Let me investigate..."        │                       │
│   └─────────────────────────────────────────┘                       │
│                                                                      │
│   ✅ User sees seamless response - no interruption!                  │
│                                                                      │
└──────────────────────────────────────────────────────────────────────┘
```

### What Makes It Work

| Component | Role |
|-----------|------|
| `.sub_agent()` | Registers specialists under parent |
| `transfer_to_agent` tool | Auto-injected when sub-agents exist |
| Agent descriptions | Help LLM decide which agent handles what |
| Runner | Checks each transfer against the source agent's restrictions and invokes the target |
| Shared session | State is shared across transfers; the target sees the user's messages and its own turns, not the other agents' answers |

### Before vs After Adding Sub-Agents

**Without sub-agents** - One agent does everything:
```
User ──▶ coordinator ──▶ Response (handles billing AND support)
```

**With sub-agents** - Specialists handle their domain:
```
User ──▶ coordinator ──▶ billing_agent ──▶ Response (billing expert)
                    ──▶ support_agent ──▶ Response (tech expert)
```

---

## Hierarchical Multi-Agent Systems

For complex scenarios, you can create **multi-level hierarchies**. Each agent can have its own sub-agents, forming a tree:

### Visual: 3-Level Content Team

```
                    ┌─────────────────────┐
                    │  PROJECT MANAGER    │  ← Level 1: Top-level coordinator
                    │  "Manage projects"  │
                    └──────────┬──────────┘
                               │
                               ▼
                    ┌─────────────────────┐
                    │  CONTENT CREATOR    │  ← Level 2: Mid-level coordinator  
                    │  "Coordinate R&W"   │
                    └──────────┬──────────┘
                               │
              ┌────────────────┴────────────────┐
              │                                 │
              ▼                                 ▼
   ┌──────────────────┐              ┌──────────────────┐
   │   RESEARCHER     │              │     WRITER       │  ← Level 3: Specialists
   │                  │              │                  │
   │  📚 Gather facts │              │  ✍️ Write content │
   │  🔍 Analyze data │              │  📝 Polish text  │
   │  📊 Find sources │              │  🎨 Style & tone │
   └──────────────────┘              └──────────────────┘
```

### How Requests Flow Down

```
User: "Create a blog post about electric vehicles"
                        │
                        ▼
┌─────────────────────────────────────────────────────────────┐
│  PROJECT MANAGER: "This is a content task"                  │
│  → transfers to content_creator                             │
└─────────────────────────────────────────────────────────────┘
                        │
                        ▼
┌─────────────────────────────────────────────────────────────┐
│  CONTENT CREATOR: "Need research first, then writing"       │
│  → transfers to researcher                                  │
└─────────────────────────────────────────────────────────────┘
                        │
                        ▼
┌─────────────────────────────────────────────────────────────┐
│  RESEARCHER: "Here's what I found about EVs..."             │
│  → provides research summary                                │
└─────────────────────────────────────────────────────────────┘
```

### Complete Example Code

```rust
use adk_rust::prelude::*;
use adk_rust::Launcher;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = Arc::new(GeminiModel::new(&api_key, "gemini-3.8-flash")?);

    // Level 3: Leaf specialists
    let researcher = LlmAgentBuilder::new("researcher")
        .description("Researches topics and gathers comprehensive information")
        .instruction("You are a research specialist. When asked to research a topic:\n\
                     - Gather key facts and data\n\
                     - Identify main themes and subtopics\n\
                     - Note important sources or references\n\
                     Provide thorough, well-organized research summaries.")
        .model(model.clone())
        .build()?;

    let writer = LlmAgentBuilder::new("writer")
        .description("Writes polished content based on research")
        .instruction("You are a content writer. When asked to write:\n\
                     - Create engaging, clear content\n\
                     - Use appropriate tone for the audience\n\
                     - Structure content logically\n\
                     - Polish for grammar and style\n\
                     Produce professional, publication-ready content.")
        .model(model.clone())
        .build()?;

    // Level 2: Content coordinator
    let content_creator = LlmAgentBuilder::new("content_creator")
        .description("Coordinates content creation by delegating research and writing")
        .instruction("You are a content creation lead. For content requests:\n\n\
                     - If RESEARCH is needed: Transfer to researcher\n\
                     - If WRITING is needed: Transfer to writer\n\
                     - For PLANNING or overview: Handle yourself\n\n\
                     Coordinate between research and writing phases.")
        .model(model.clone())
        .sub_agent(Arc::new(researcher))
        .sub_agent(Arc::new(writer))
        .build()?;

    // Level 1: Top-level manager
    let project_manager = LlmAgentBuilder::new("project_manager")
        .description("Manages projects and coordinates with content team")
        .instruction("You are a project manager. For incoming requests:\n\n\
                     - For CONTENT creation tasks: Transfer to content_creator\n\
                     - For PROJECT STATUS or general questions: Handle yourself\n\n\
                     Keep track of overall project goals and deadlines.")
        .model(model.clone())
        .sub_agent(Arc::new(content_creator))
        .build()?;

    println!("📊 Hierarchical Multi-Agent System");
    println!();
    println!("   project_manager");
    println!("       └── content_creator");
    println!("               ├── researcher");
    println!("               └── writer");
    println!();

    Launcher::new(Arc::new(project_manager)).run().await?;
    Ok(())
}
```

**Agent Hierarchy:**
```
project_manager
└── content_creator
    ├── researcher
    └── writer
```

**Example prompts:**
- "Create a blog post about AI in healthcare" → PM → Content Creator → Writer
- "Research electric vehicles" → PM → Content Creator → Researcher

## Sub-Agent Configuration

Add sub-agents to any `LlmAgent` using the `sub_agent()` builder method:

```rust
let parent = LlmAgentBuilder::new("parent")
    .description("Coordinates specialized tasks")
    .instruction("Route requests to appropriate specialists.")
    .model(model.clone())
    .sub_agent(Arc::new(specialist_a))
    .sub_agent(Arc::new(specialist_b))
    .build()?;
```

**Key Points:**
- Each agent can have multiple sub-agents
- Sub-agents can have their own sub-agents (multi-level hierarchies)
- Agent names must be unique within the hierarchy, since the runner resolves a transfer target by name
- A transfer chain is bounded by `RunConfig::max_transfer_depth` (default 10)
- The next user message goes to the agent that answered last, unless a workflow agent sits between it and the root
- Descriptions help the LLM decide which agent to transfer to

### Transfer Restrictions

`disallow_transfer_to_parent(true)` and `disallow_transfer_to_peers(true)` limit where an
agent may hand control. The runner enforces them on every transfer the agent requests:

| Requested by | Checked |
|--------------|---------|
| The model's `transfer_to_agent` call | The tool only offers allowed targets, and the runner checks again |
| A tool that sets `transfer_to_agent` on its actions | The runner checks the target |
| A custom agent's event | The runner checks the target |

An agent may transfer to its sub-agents, to its parent unless it disallows that, and to its
parent's other sub-agents unless it disallows that. The runner logs a refused transfer and
keeps control with the requesting agent.

```rust
let specialist = LlmAgentBuilder::new("refunds")
    .description("Handles refunds")
    .model(model.clone())
    .tool(escalate_tool) // its transfer to "parent" is refused
    .disallow_transfer_to_parent(true)
    .disallow_transfer_to_peers(true)
    .build()?;
```

## Writing Effective Transfer Instructions

For successful agent transfers, provide clear instructions and descriptions:

### Parent Agent Instructions

```rust
let coordinator = LlmAgentBuilder::new("coordinator")
    .description("Main customer service coordinator")
    .instruction("You are a customer service coordinator. Analyze each request:\n\n\
                 - For BILLING questions (payments, invoices, subscriptions):\n\
                   Transfer to billing_agent\n\n\
                 - For TECHNICAL questions (errors, bugs, troubleshooting):\n\
                   Transfer to support_agent\n\n\
                 - For GENERAL greetings or unclear requests:\n\
                   Respond yourself and ask clarifying questions")
    .model(model.clone())
    .sub_agent(Arc::new(billing_agent))
    .sub_agent(Arc::new(support_agent))
    .build()?;
```

### Sub-Agent Descriptions

```rust
let billing_agent = LlmAgentBuilder::new("billing_agent")
    .description("Handles billing questions: payments, invoices, subscriptions, refunds")
    .instruction("You are a billing specialist. Help with payment and subscription issues.")
    .model(model.clone())
    .build()?;

let support_agent = LlmAgentBuilder::new("support_agent")
    .description("Handles technical support: bugs, errors, troubleshooting, how-to questions")
    .instruction("You are a technical support specialist. Provide step-by-step guidance.")
    .model(model.clone())
    .build()?;
```

**Best Practices:**
- Use **descriptive agent names** that clearly indicate their purpose
- Write **detailed descriptions** - the LLM uses these to decide transfers
- Include **specific keywords** in descriptions that match likely user requests
- Give **clear delegation rules** in parent agent instructions
- Use **consistent terminology** across agent descriptions

## Testing Your Multi-Agent System

### Running Examples

```bash
cargo run --manifest-path examples/tier_examples/enterprise/Cargo.toml --bin 14-enterprise-multi-agent
```

### Example Test Prompts

**Customer Service:**
- "I have a question about my last invoice" → Should route to `billing_agent`
- "The app keeps crashing" → Should route to `support_agent`
- "How do I upgrade my plan?" → Should route to `billing_agent`
- "Hello, I need help" → Should stay with `coordinator` for clarification

**Hierarchical:**
- "Create a blog post about AI in healthcare" → PM → Content Creator → Writer
- "Research the history of electric vehicles" → PM → Content Creator → Researcher
- "What's the status of our current projects?" → Should stay with `project_manager`

### Debugging Transfer Issues

If transfers aren't working as expected:

1. **Check agent names** - Must match exactly in transfer calls
2. **Review descriptions** - Make them more specific and keyword-rich
3. **Clarify instructions** - Be explicit about when to transfer
4. **Test edge cases** - Try ambiguous requests to see routing behavior
5. **Read the events** - `event.author` names the agent that answered, and `event.actions.transfer_to_agent` marks a handoff

## Global Instruction

### Basic Usage

```rust
let agent = LlmAgentBuilder::new("assistant")
    .description("A helpful assistant")
    .global_instruction(
        "You are a professional assistant for Acme Corp. \
         Always maintain a friendly but professional tone. \
         Our company values are: customer-first, innovation, and integrity."
    )
    .instruction("Help users with their questions and tasks.")
    .model(model.clone())
    .build()?;
```

### Global vs Agent Instruction

- **Global Instruction**: Shared personality or context. It applies to the agent that sets it; sub-agents do not inherit it, so set it on each agent that needs it
- **Agent Instruction**: Specific to each agent, defines its particular role and behavior

Both are sent as `system`-role contents at the start of each request, the global instruction first.

### Dynamic Global Instructions

For more advanced scenarios, you can use a global instruction provider that computes the instruction dynamically:

```rust
use adk_rust::GlobalInstructionProvider;

let provider: GlobalInstructionProvider = Box::new(|ctx| {
    Box::pin(async move {
        // Access context information
        let user_id = ctx.user_id();

        // Compute dynamic instruction
        let instruction = format!(
            "You are assisting user {user_id}. Tailor your responses to their preferences."
        );

        Ok(instruction)
    })
});

let agent = LlmAgentBuilder::new("assistant")
    .description("A personalized assistant")
    .global_instruction_provider(provider)
    .model(model.clone())
    .build()?;
```

### State Variable Injection

Both global and agent instructions support state variable injection using `{variable}` syntax:

```rust
// Set state in a previous agent or tool
// state["company_name"] = "Acme Corp"
// state["user_role"] = "manager"

let agent = LlmAgentBuilder::new("assistant")
    .global_instruction(
        "You are an assistant for {company_name}. \
         The user is a {user_role}."
    )
    .instruction("Help with {user_role}-level tasks.")
    .model(model.clone())
    .build()?;
```

The framework injects values from the session state into the instruction templates. A missing
`{variable}` fails the turn; write `{variable?}` for a value that may not be set yet. See
[Instruction Templating](llm-agent.md#instruction-templating).

## Common Multi-Agent Patterns

### Coordinator/Dispatcher Pattern

A central agent routes requests to specialized sub-agents:

```rust
let billing = LlmAgentBuilder::new("billing")
    .description("Handles billing and payment questions")
    .model(model.clone())
    .build()?;

let support = LlmAgentBuilder::new("support")
    .description("Provides technical support")
    .model(model.clone())
    .build()?;

let coordinator = LlmAgentBuilder::new("coordinator")
    .instruction("Route requests to billing or support agents as appropriate.")
    .sub_agent(Arc::new(billing))
    .sub_agent(Arc::new(support))
    .model(model.clone())
    .build()?;
```

**Key Points:**
- The coordinator analyzes the request and calls `transfer_to_agent` with `billing`
- The billing agent responds **immediately** in the same turn
- Subsequent messages continue with the billing agent
- The transfer event carries `actions.transfer_to_agent`, and each answer's `event.author` names the agent that wrote it

### Hierarchical Task Decomposition

Multi-level hierarchies for breaking down complex tasks:

```rust
// Low-level specialists
let researcher = LlmAgentBuilder::new("researcher")
    .description("Researches topics and gathers information")
    .model(model.clone())
    .build()?;

let writer = LlmAgentBuilder::new("writer")
    .description("Writes content based on research")
    .model(model.clone())
    .build()?;

// Mid-level coordinator
let content_creator = LlmAgentBuilder::new("content_creator")
    .description("Creates content by coordinating research and writing")
    .sub_agent(Arc::new(researcher))
    .sub_agent(Arc::new(writer))
    .model(model.clone())
    .build()?;

// Top-level manager
let project_manager = LlmAgentBuilder::new("project_manager")
    .description("Manages content creation projects")
    .sub_agent(Arc::new(content_creator))
    .model(model.clone())
    .build()?;
```

### Combining with Workflow Agents

Multi-agent systems work well with workflow agents (Sequential, Parallel, Loop):

```rust
use adk_rust::prelude::*;

// Create specialized agents
let validator = LlmAgentBuilder::new("validator")
    .instruction("Validate the input data.")
    .output_key("validation_result")
    .model(model.clone())
    .build()?;

let processor = LlmAgentBuilder::new("processor")
    .instruction("Process data if {validation_result} is valid.")
    .output_key("processed_data")
    .model(model.clone())
    .build()?;

// Combine in a sequential workflow
let pipeline = SequentialAgent::new(
    "validation_pipeline",
    vec![Arc::new(validator), Arc::new(processor)]
);

// Use the pipeline as a sub-agent
let coordinator = LlmAgentBuilder::new("coordinator")
    .description("Coordinates data processing")
    .sub_agent(Arc::new(pipeline))
    .model(model.clone())
    .build()?;
```

## Communication Between Agents

Agents in a hierarchy communicate through shared session state:

```rust
// Agent A saves data to state
let agent_a = LlmAgentBuilder::new("agent_a")
    .instruction("Analyze the topic and save key points.")
    .output_key("key_points")  // Automatically saves output to state
    .model(model.clone())
    .build()?;

// Agent B reads data from state
let agent_b = LlmAgentBuilder::new("agent_b")
    .instruction("Expand on the key points: {key_points}")
    .model(model.clone())
    .build()?;
```

The `output_key` configuration automatically saves an agent's final response to the session state, making it available to subsequent agents.

### AgentTool State and Artifact Forwarding

When using `AgentTool` to wrap agents as tools, state changes and artifacts from sub-agents are automatically forwarded to the parent context:

```rust
use adk_rust::tool::AgentTool; // `tools` feature

// Create a sub-agent that modifies state
let data_processor = LlmAgentBuilder::new("data_processor")
    .instruction("Process the data and save results.")
    .output_key("processed_data")
    .model(model.clone())
    .build()?;

// Wrap as a tool - state_delta and artifact_delta are forwarded
let processor_tool = AgentTool::new(Arc::new(data_processor));

// Parent agent can use the tool and see state changes
let coordinator = LlmAgentBuilder::new("coordinator")
    .instruction("Use the data_processor tool, then report {processed_data?}.")
    .model(model.clone())
    .tool(Arc::new(processor_tool))
    .build()?;
```

AgentTool runs sub-agents in non-streaming mode (`StreamingMode::None`) internally, so the sub-agent accumulates its full response before returning it to the parent. This prevents issues where partial streaming chunks could produce empty results.

This enables seamless data flow between parent and child agents when using the AgentTool pattern.

`LlmAgent` runs each call to an agent-delegation tool (`AgentTool`, and any tool whose
`is_agent_delegation()` is `true`) on a Tokio task of its own. Each level of nesting starts on
a fresh stack, so agent tools nest to any depth within a runtime worker thread's 2 MiB stack.
Dropping the run, or the call's timeout, aborts the task; a panic in it fails the call as
`tool.panicked`, as it does for any tool.

## Background Sub-Agents

Every pattern above waits: a transfer hands the turn over, and an `AgentTool` or a `TeamSpec`
delegation returns the member's answer in the same turn. A
[background sub-agent](background-subagents.md) does not: `start_subagent` runs another agent
as a durable run and returns at once, the parent keeps working, and it is told when the
sub-agent finishes — in its running turn, or by a new turn. The parent can check on it with
`subagent_status`, send it follow-ups with `message_subagent`, and stop it with
`cancel_subagent`. A sub-agent runs on a budget slice carved from the parent's run, can call
only tools its parent has, and survives a crash of its host.

| Choose | When |
|---|---|
| Transfer | Another agent should own the conversation from here |
| `AgentTool`, `TeamSpec` delegation | The parent needs the answer before its next step |
| Background sub-agent | The work is long, independent, or many-at-once, and the parent has other work meanwhile |

## Running Multi-Agent Systems

### Using the Launcher

The `Launcher` provides an easy way to run and test multi-agent systems:

```rust
use adk_rust::Launcher;
use adk_rust::prelude::*;

async fn launch(coordinator: LlmAgent) -> Result<()> {
    Launcher::new(Arc::new(coordinator)).run().await
}
```

**Run Modes:**

```bash
# Interactive console mode
cargo run --manifest-path examples/tier_examples/enterprise/Cargo.toml --bin 14-enterprise-multi-agent

# Use a generated API project when you need HTTP serving
cargo adk new multi_agent_api --template api
```

The console launcher prints each tool call, including `transfer_to_agent`, as
`[tool] name(args)`, followed by the answer of the agent that took over. To label each answer
with its agent, run the system with a `Runner` and read `event.author` (see
[Observing Workflow Execution](workflow-agents.md#observing-workflow-execution)).

### Testing Transfers

To verify your multi-agent system works correctly:

1. **Look for the `transfer_to_agent` call** when an agent hands off
2. **Verify immediate responses** from target agents without re-prompting
3. **Test different request types** to ensure proper routing
4. **Check edge cases** such as a request no sub-agent covers

### Debugging Transfer Issues

If transfers aren't working:

- **Verify sub-agents are added** via `.sub_agent()` 
- **Check agent descriptions** - the LLM uses these to decide transfers
- **Review instructions** - parent should mention when to transfer
- **Check agent names** - must match exactly in transfer calls
- **Enable logging** to see transfer actions in event stream

## Best Practices

1. **Clear Descriptions**: Write descriptive agent names and descriptions to help the LLM make good transfer decisions
2. **Specific Instructions**: Give each agent clear, focused instructions for its role
3. **Use Global Instruction**: Set consistent personality and context across all agents
4. **State Management**: Use `output_key` and state variables for agent communication
5. **Limit Hierarchy Depth**: Keep hierarchies shallow (2-3 levels) for better maintainability
6. **Test Transfer Logic**: Verify that agents transfer to the correct sub-agents for different requests

## Related

- [LLM Agent](llm-agent.md) - Core agent configuration
- [Workflow Agents](workflow-agents.md) - Sequential, Parallel, and Loop agents
- [Sessions](../sessions/sessions.md) - Session state management

---

**Previous**: [← Workflow Agents](./workflow-agents.md) | **Next**: [Graph Agents →](./graph-agents.md)
