# Graph Agents

Build complex, stateful workflows using LangGraph-style orchestration with native ADK-Rust integration.

## Overview

GraphAgent allows you to define workflows as directed graphs with nodes and edges, supporting:

- **AgentNode**: Wrap LLM agents as graph nodes with custom input/output mappers
- **Cyclic Workflows**: Native support for loops and iterative reasoning (ReAct pattern)
- **Conditional Routing**: Dynamic edge routing based on state
- **State Management**: Typed state with reducers (overwrite, append, sum, custom)
- **Checkpointing**: Persistent state for fault tolerance and human-in-the-loop
- **Streaming**: Multiple stream modes (values, updates, messages, custom, debug)
- **Workflow files**: the same graph declared in YAML or JSON and built against a registry — see
  [YAML Workflows](./graph-workflows-yaml.md)

The `adk-graph` crate provides LangGraph-style workflow orchestration for building complex, stateful agent workflows. It brings graph-based workflow capabilities to the ADK-Rust ecosystem while maintaining full compatibility with ADK's agent system.

**Key Benefits:**
- **Visual Workflow Design**: Define complex logic as intuitive node-and-edge graphs
- **Parallel Execution**: Multiple nodes can run simultaneously for better performance
- **State Persistence**: Built-in checkpointing for fault tolerance and human-in-the-loop
- **LLM Integration**: Native support for wrapping ADK agents as graph nodes
- **Flexible Routing**: Static edges, conditional routing, and dynamic decision making

## Choosing Between the Workflow Agents and the Graph

ADK-Rust supports two ways to orchestrate. Neither replaces the other, and both
are maintained.

| You need | Use | Why |
|----------|-----|-----|
| A fixed order of steps | `SequentialAgent` | The topology is the list. Nothing to declare. |
| Several agents on the same input | `ParallelAgent` | Fan-out with no join to configure. |
| Repeat until a condition holds | `LoopAgent` | The exit condition is a callback, not an edge. |
| A branch chosen at run time | Graph | Conditional edges, or a node that names its own successor. |
| Cycles with a step budget | Graph | `recursion_limit` bounds the super-steps. |
| A pause a person answers later | Graph | Interrupts checkpoint the run and resume it. |
| Survival across a process restart | Graph | `SqliteCheckpointer` persists each super-step. |
| Rewinding to an earlier step | Graph | Time travel forks a checkpoint. |

Prefer the workflow agents when the shape of the work is known and linear: they
are shorter to write and there is no state schema to maintain. Reach for the graph
when control flow depends on results, or when a run has to outlive the process.

### They compose

The three workflow agents implement `Agent`, and `AgentNode` wraps any `Agent`, so
a workflow agent is a graph node:

```rust
use adk_agent::SequentialAgent;
use adk_graph::node::AgentNode;
use std::sync::Arc;

let pipeline = Arc::new(SequentialAgent::new("pipeline", vec![extract, validate]));
let node = AgentNode::new(pipeline as Arc<dyn adk_core::Agent>);
// `node` now goes into a StateGraph like any other node.
```

`GraphAgent` also implements `Agent`, so the reverse holds: a graph can be a
sub-agent of a `SequentialAgent`. Use the graph for the part that needs branching
or durability, and the workflow agents for the parts that do not.

## What You'll Build

In this guide, you'll create a **Text Processing Pipeline** that runs translation and summarization in parallel:

```
                        ┌─────────────────────┐
       User Input       │                     │
      ────────────────▶ │       START         │
                        │                     │
                        └──────────┬──────────┘
                                   │
                   ┌───────────────┴───────────────┐
                   │                               │
                   ▼                               ▼
        ┌──────────────────┐            ┌──────────────────┐
        │   TRANSLATOR     │            │   SUMMARIZER     │
        │                  │            │                  │
        │  🇫🇷 French       │            │  📝 One sentence │
        │     Translation  │            │     Summary      │
        └─────────┬────────┘            └─────────┬────────┘
                  │                               │
                  └───────────────┬───────────────┘
                                  │
                                  ▼
                        ┌─────────────────────┐
                        │      COMBINE        │
                        │                     │
                        │  📋 Merge Results   │
                        └──────────┬──────────┘
                                   │
                                   ▼
                        ┌─────────────────────┐
                        │        END          │
                        │                     │
                        │   ✅ Complete       │
                        └─────────────────────┘
```

**Key Concepts:**
- **Nodes** - Processing units that perform work (LLM agents, functions, or custom logic)
- **Edges** - Control flow between nodes (static connections or conditional routing)
- **State** - Shared data that flows through the graph and persists between nodes
- **Parallel Execution** - Multiple nodes can run simultaneously for better performance

### Understanding the Core Components

**🔧 Nodes: The Workers**
Nodes are where the actual work happens. Each node can:
- **AgentNode**: Wrap an LLM agent to process natural language
- **Function Node**: Execute custom Rust code for data processing
- **Action Nodes**: Deterministic node types from `adk-action` (the `action` feature), such as set, transform, switch and HTTP

Think of nodes as specialized workers in an assembly line - each has a specific job and expertise.

**🔀 Edges: The Flow Control**
Edges determine how execution moves through your graph:
- **Static Edges**: Direct connections (`A → B → C`)
- **Conditional Edges**: Dynamic routing based on state (`if sentiment == "positive" → positive_handler`)
- **Parallel Edges**: Multiple paths from one node (`START → [translator, summarizer]`)

Edges are like traffic signals and road signs that direct the flow of work.

**💾 State: The Shared Memory**
State is a key-value store that all nodes can read from and write to:
- **Input Data**: Initial information fed into the graph
- **Intermediate Results**: Output from one node becomes input for another
- **Final Output**: The completed result after all processing

State acts like a shared whiteboard where nodes can leave information for others to use.

**⚡ Parallel Execution: The Speed Boost**
When multiple edges leave a node, those target nodes run simultaneously:
- **Faster Processing**: Independent tasks run at the same time
- **Resource Efficiency**: Better utilization of CPU and I/O
- **Scalability**: Handle more complex workflows without linear slowdown

This is like having multiple workers tackle different parts of a job simultaneously instead of waiting in line.

---

## Quick Start

### 1. Create Your Project

```bash
cargo new graph_demo
cd graph_demo
```

Add dependencies to `Cargo.toml`:

```toml
[dependencies]
adk-graph = { version = "3.1.0", features = ["sqlite"] }
adk-agent = "3.1.0"
adk-model = "3.1.0"
adk-core = "3.1.0"
adk-tool = "3.1.0"
tokio = { version = "1", features = ["full"] }
dotenvy = "0.15"
serde_json = "1.0"
anyhow = "1"
```

`adk-tool` is used by the ReAct example, and the `sqlite` feature by `SqliteCheckpointer`.

Create `.env` with your API key:

```bash
echo 'GOOGLE_API_KEY=your-api-key' > .env
```

### 2. Parallel Processing Example

Here's a complete working example that processes text in parallel:

```rust
use adk_agent::LlmAgentBuilder;
use adk_graph::{
    agent::GraphAgent,
    edge::{END, START},
    node::{AgentNode, ExecutionConfig, NodeOutput},
    state::State,
};
use adk_model::GeminiModel;
use serde_json::json;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = Arc::new(GeminiModel::new(&api_key, "gemini-helium")?);

    // Create specialized LLM agents
    let translator_agent = Arc::new(
        LlmAgentBuilder::new("translator")
            .description("Translates text to French")
            .model(model.clone())
            .instruction("Translate the input text to French. Only output the translation.")
            .build()?,
    );

    let summarizer_agent = Arc::new(
        LlmAgentBuilder::new("summarizer")
            .description("Summarizes text")
            .model(model.clone())
            .instruction("Summarize the input text in one sentence.")
            .build()?,
    );

    // Wrap agents as graph nodes with input/output mappers
    let translator_node = AgentNode::new(translator_agent)
        .with_input_mapper(|state| {
            let text = state.get("input").and_then(|v| v.as_str()).unwrap_or("");
            adk_core::Content::new("user").with_text(text)
        })
        .with_output_mapper(|events| {
            let mut updates = std::collections::HashMap::new();
            for event in events {
                if let Some(content) = event.content() {
                    let text: String = content.parts.iter()
                        .filter_map(|p| p.text())
                        .collect::<Vec<_>>()
                        .join("");
                    if !text.is_empty() {
                        updates.insert("translation".to_string(), json!(text));
                    }
                }
            }
            updates
        });

    let summarizer_node = AgentNode::new(summarizer_agent)
        .with_input_mapper(|state| {
            let text = state.get("input").and_then(|v| v.as_str()).unwrap_or("");
            adk_core::Content::new("user").with_text(text)
        })
        .with_output_mapper(|events| {
            let mut updates = std::collections::HashMap::new();
            for event in events {
                if let Some(content) = event.content() {
                    let text: String = content.parts.iter()
                        .filter_map(|p| p.text())
                        .collect::<Vec<_>>()
                        .join("");
                    if !text.is_empty() {
                        updates.insert("summary".to_string(), json!(text));
                    }
                }
            }
            updates
        });

    // Build the graph with parallel execution
    let agent = GraphAgent::builder("text_processor")
        .description("Processes text with translation and summarization in parallel")
        .channels(&["input", "translation", "summary", "result"])
        .node(translator_node)
        .node(summarizer_node)
        .node_fn("combine", |ctx| async move {
            let translation = ctx.get("translation").and_then(|v| v.as_str()).unwrap_or("N/A");
            let summary = ctx.get("summary").and_then(|v| v.as_str()).unwrap_or("N/A");

            let result = format!(
                "=== Processing Complete ===\n\n\
                French Translation:\n{}\n\n\
                Summary:\n{}",
                translation, summary
            );

            Ok(NodeOutput::new().with_update("result", json!(result)))
        })
        // Parallel execution: both nodes start simultaneously
        .edge(START, "translator")
        .edge(START, "summarizer")
        .edge("translator", "combine")
        .edge("summarizer", "combine")
        .edge("combine", END)
        .build()?;

    // Execute the graph
    let mut input = State::new();
    input.insert("input".to_string(), json!("AI is transforming how we work and live."));

    let result = agent.invoke(input, ExecutionConfig::new("thread-1")).await?;
    println!("{}", result.get("result").and_then(|v| v.as_str()).unwrap_or(""));

    Ok(())
}
```

**Example Output:**
```
=== Processing Complete ===

French Translation:
L'IA transforme notre façon de travailler et de vivre.

Summary:
AI is revolutionizing work and daily life through technological transformation.
```

## How Graph Execution Works

### The Big Picture

Graph agents execute in **super-steps** - all ready nodes run in parallel, then the graph waits for all to complete before the next step:

```
Step 1: START ──┬──▶ translator (running)
                └──▶ summarizer (running)
                
                ⏳ Wait for both to complete...
                
Step 2: translator ──┬──▶ combine (running)
        summarizer ──┘
        
                ⏳ Wait for combine to complete...
                
Step 3: combine ──▶ END ✅
```

### State Flow Through Nodes

Each node can read from and write to the shared state:

```
┌─────────────────────────────────────────────────────────────────────┐
│ STEP 1: Initial state                                               │
├─────────────────────────────────────────────────────────────────────┤
│                                                                     │
│   State: { "input": "AI is transforming how we work" }             │
│                                                                     │
│                              ↓                                      │
│                                                                     │
│   ┌──────────────────┐              ┌──────────────────┐           │
│   │   translator     │              │   summarizer     │           │
│   │  reads "input"   │              │  reads "input"   │           │
│   └──────────────────┘              └──────────────────┘           │
│                                                                     │
└─────────────────────────────────────────────────────────────────────┘
                              ↓
┌─────────────────────────────────────────────────────────────────────┐
│ STEP 2: After parallel execution                                    │
├─────────────────────────────────────────────────────────────────────┤
│                                                                     │
│   State: {                                                          │
│     "input": "AI is transforming how we work",                     │
│     "translation": "L'IA transforme notre façon de travailler",    │
│     "summary": "AI is revolutionizing work through technology"     │
│   }                                                                 │
│                                                                     │
│                              ↓                                      │
│                                                                     │
│   ┌──────────────────────────────────────┐                         │
│   │           combine                    │                         │
│   │  reads "translation" + "summary"     │                         │
│   │  writes "result"                     │                         │
│   └──────────────────────────────────────┘                         │
│                                                                     │
└─────────────────────────────────────────────────────────────────────┘
                              ↓
┌─────────────────────────────────────────────────────────────────────┐
│ STEP 3: Final state                                                 │
├─────────────────────────────────────────────────────────────────────┤
│                                                                     │
│   State: {                                                          │
│     "input": "AI is transforming how we work",                     │
│     "translation": "L'IA transforme notre façon de travailler",    │
│     "summary": "AI is revolutionizing work through technology",    │
│     "result": "=== Processing Complete ===\n\nFrench..."          │
│   }                                                                 │
│                                                                     │
└─────────────────────────────────────────────────────────────────────┘
```

### What Makes It Work

| Component | Role |
|-----------|------|
| `AgentNode` | Wraps LLM agents with input/output mappers |
| `input_mapper` | Transforms state → agent input `Content` |
| `output_mapper` | Transforms agent events → state updates |
| `channels` | Declares state fields the graph will use |
| `edge()` | Defines execution flow between nodes |
| `ExecutionConfig` | Provides thread ID for checkpointing |

---

## Conditional Routing with LLM Classification

Build smart routing systems where LLMs decide the execution path:

### Visual: Sentiment-Based Routing

```
                        ┌─────────────────────┐
       User Feedback    │                     │
      ────────────────▶ │    CLASSIFIER       │
                        │  🧠 Analyze tone    │
                        └──────────┬──────────┘
                                   │
                   ┌───────────────┼───────────────┐
                   │               │               │
                   ▼               ▼               ▼
        ┌──────────────────┐ ┌──────────────────┐ ┌──────────────────┐
        │   POSITIVE       │ │    NEGATIVE      │ │    NEUTRAL       │
        │                  │ │                  │ │                  │
        │  😊 Thank you!   │ │  😔 Apologize    │ │  😐 Ask more     │
        │     Celebrate    │ │     Help fix     │ │     questions    │
        └──────────────────┘ └──────────────────┘ └──────────────────┘
```

### Complete Example Code

```rust
use adk_agent::LlmAgentBuilder;
use adk_core::Agent;
use adk_graph::{
    edge::{END, Router, START},
    graph::StateGraph,
    node::{AgentNode, ExecutionConfig},
    state::State,
};
use adk_model::GeminiModel;
use serde_json::json;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = Arc::new(GeminiModel::new(&api_key, "gemini-helium")?);

    // Create classifier agent
    let classifier_agent = Arc::new(
        LlmAgentBuilder::new("classifier")
            .description("Classifies text sentiment")
            .model(model.clone())
            .instruction(
                "You are a sentiment classifier. Analyze the input text and respond with \
                ONLY one word: 'positive', 'negative', or 'neutral'. Nothing else.",
            )
            .build()?,
    );

    // Create response agents for each sentiment
    let positive_agent = Arc::new(
        LlmAgentBuilder::new("positive")
            .description("Handles positive feedback")
            .model(model.clone())
            .instruction(
                "You are a customer success specialist. The customer has positive feedback. \
                Express gratitude, reinforce the positive experience, and suggest ways to \
                share their experience. Be warm and appreciative. Keep response under 3 sentences.",
            )
            .build()?,
    );

    let negative_agent = Arc::new(
        LlmAgentBuilder::new("negative")
            .description("Handles negative feedback")
            .model(model.clone())
            .instruction(
                "You are a customer support specialist. The customer has a complaint. \
                Acknowledge their frustration, apologize sincerely, and offer help. \
                Be empathetic. Keep response under 3 sentences.",
            )
            .build()?,
    );

    let neutral_agent = Arc::new(
        LlmAgentBuilder::new("neutral")
            .description("Handles neutral feedback")
            .model(model.clone())
            .instruction(
                "You are a customer service representative. The customer has neutral feedback. \
                Ask clarifying questions to better understand their needs. Be helpful and curious. \
                Keep response under 3 sentences.",
            )
            .build()?,
    );

    // Create AgentNodes with mappers
    let classifier_node = AgentNode::new(classifier_agent)
        .with_input_mapper(|state| {
            let text = state.get("feedback").and_then(|v| v.as_str()).unwrap_or("");
            adk_core::Content::new("user").with_text(text)
        })
        .with_output_mapper(|events| {
            let mut updates = std::collections::HashMap::new();
            for event in events {
                if let Some(content) = event.content() {
                    let text: String = content.parts.iter()
                        .filter_map(|p| p.text())
                        .collect::<Vec<_>>()
                        .join("")
                        .to_lowercase()
                        .trim()
                        .to_string();
                    
                    let sentiment = if text.contains("positive") { "positive" }
                        else if text.contains("negative") { "negative" }
                        else { "neutral" };
                    
                    updates.insert("sentiment".to_string(), json!(sentiment));
                }
            }
            updates
        });

    // Response nodes share one input and output mapping
    let response_node = |agent: Arc<dyn Agent>| {
        AgentNode::new(agent)
            .with_input_mapper(|state| {
                let text = state.get("feedback").and_then(|v| v.as_str()).unwrap_or("");
                adk_core::Content::new("user").with_text(text)
            })
            .with_output_mapper(|events| {
                let mut updates = std::collections::HashMap::new();
                // Streamed deltas end with one complete event; read only complete events.
                for event in events.iter().filter(|event| !event.llm_response.partial) {
                    if let Some(content) = event.content() {
                        let text: String = content.parts.iter()
                            .filter_map(|p| p.text())
                            .collect::<Vec<_>>()
                            .join("");
                        if !text.is_empty() {
                            updates.insert("response".to_string(), json!(text));
                        }
                    }
                }
                updates
            })
    };

    // Build graph with conditional routing
    let graph = StateGraph::with_channels(&["feedback", "sentiment", "response"])
        .add_node(classifier_node)
        .add_node(response_node(positive_agent))
        .add_node(response_node(negative_agent))
        .add_node(response_node(neutral_agent))
        .add_edge(START, "classifier")
        .add_conditional_edges(
            "classifier",
            Router::by_field("sentiment"),  // Route based on sentiment field
            [
                ("positive", "positive"),
                ("negative", "negative"),
                ("neutral", "neutral"),
            ],
        )
        .add_edge("positive", END)
        .add_edge("negative", END)
        .add_edge("neutral", END)
        .compile()?;

    // Test with different feedback
    let mut input = State::new();
    input.insert("feedback".to_string(), json!("Your product is amazing! I love it!"));

    let result = graph.invoke(input, ExecutionConfig::new("feedback-1")).await?;
    println!("Sentiment: {}", result.get("sentiment").and_then(|v| v.as_str()).unwrap_or(""));
    println!("Response: {}", result.get("response").and_then(|v| v.as_str()).unwrap_or(""));

    Ok(())
}
```

**Example Flow:**
```
Input: "Your product is amazing! I love it!"
       ↓
Classifier: "positive"
       ↓
Positive Agent: "Thank you so much for the wonderful feedback! 
                We're thrilled you love our product. 
                Would you consider leaving a review to help others?"
```

## ReAct Pattern: Reasoning + Acting

An `LlmAgent` with tools already runs the reason–act loop: it calls tools, reads their
results and asks the model again until the model answers without a tool call. Inside a
graph, that whole loop happens within one run of its `AgentNode`, and the node's output
mapper receives every event of it — the tool calls, their results and the final answer.

### Visual: ReAct Inside One Node

```
                        ┌──────────────────────────────────┐
       User Question    │            REASONER              │
      ────────────────▶ │  🧠 model → 🔧 tools → 🧠 model   │ ──▶ END
                        │  (repeats until it answers)      │
                        └──────────────────────────────────┘
```

### Complete ReAct Example

```rust
use adk_agent::LlmAgentBuilder;
use adk_core::{Part, Tool};
use adk_graph::{
    edge::{END, START},
    graph::StateGraph,
    node::{AgentNode, ExecutionConfig},
    state::State,
};
use adk_model::GeminiModel;
use adk_tool::FunctionTool;
use serde_json::json;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = Arc::new(GeminiModel::new(&api_key, "gemini-helium")?);

    // Create tools
    let weather_tool = Arc::new(FunctionTool::new(
        "get_weather",
        "Get the current weather for a location. Takes a 'location' parameter (city name).",
        |_ctx, args| async move {
            let location = args.get("location").and_then(|v| v.as_str()).unwrap_or("unknown");
            Ok(json!({
                "location": location,
                "temperature": "72°F",
                "condition": "Sunny",
                "humidity": "45%"
            }))
        },
    )) as Arc<dyn Tool>;

    let calculator_tool = Arc::new(FunctionTool::new(
        "calculator",
        "Add two numbers. Takes 'a' and 'b' parameters (numbers).",
        |_ctx, args| async move {
            let a = args.get("a").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let b = args.get("b").and_then(|v| v.as_f64()).unwrap_or(0.0);
            Ok(json!({ "result": a + b }))
        },
    )) as Arc<dyn Tool>;

    // Create reasoner agent with tools
    let reasoner_agent = Arc::new(
        LlmAgentBuilder::new("reasoner")
            .description("Reasoning agent with tools")
            .model(model.clone())
            .instruction(
                "You are a helpful assistant with access to tools. Use tools when needed to answer questions. \
                When you have enough information, provide a final answer without using more tools.",
            )
            .tool(weather_tool)
            .tool(calculator_tool)
            .build()?,
    );

    // Record the tools the agent called and its final answer
    let reasoner_node = AgentNode::new(reasoner_agent)
        .with_input_mapper(|state| {
            let question = state.get("question").and_then(|v| v.as_str()).unwrap_or("");
            adk_core::Content::new("user").with_text(question)
        })
        .with_output_mapper(|events| {
            let mut updates = std::collections::HashMap::new();
            let mut tools_used = Vec::new();
            let mut response = String::new();

            // Streamed deltas end with one complete event; read only complete events.
            for event in events.iter().filter(|event| !event.llm_response.partial) {
                if let Some(content) = event.content() {
                    for part in &content.parts {
                        match part {
                            Part::FunctionCall { name, .. } => tools_used.push(name.clone()),
                            Part::Text { text } => response.push_str(text),
                            _ => {}
                        }
                    }
                }
            }

            updates.insert("tools_used".to_string(), json!(tools_used));
            updates.insert("response".to_string(), json!(response));
            updates
        });

    let graph = StateGraph::with_channels(&["question", "tools_used", "response"])
        .add_node(reasoner_node)
        .add_edge(START, "reasoner")
        .add_edge("reasoner", END)
        .compile()?;

    let mut input = State::new();
    input.insert("question".to_string(), json!("What's the weather in Paris and what's 15 + 25?"));

    let result = graph.invoke(input, ExecutionConfig::new("react-1")).await?;
    println!("Tools used: {}", result.get("tools_used").cloned().unwrap_or_default());
    println!("Final answer: {}", result.get("response").and_then(|v| v.as_str()).unwrap_or(""));

    Ok(())
}
```

**Example Flow:**
```
Question: "What's the weather in Paris and what's 15 + 25?"

Reasoner (one node run):
  model  → calls get_weather(location="Paris") and calculator(a=15, b=25)
  tools  → {"temperature": "72°F", "condition": "Sunny", ...}, {"result": 40.0}
  model  → "The weather in Paris is 72°F and sunny, and 15 + 25 = 40."
```

Use a graph cycle when a step *outside* the agent decides whether to go again, as in
[Cyclic Graphs](#cyclic-graphs-review-loop).

### AgentNode

Wraps any ADK `Agent` (typically `LlmAgent`) as a graph node:

#### What the agent sees

An agent inside a graph runs under a context derived from the invocation that
started the graph, so it behaves the same as it does outside one. When a `Runner`
invokes a `GraphAgent`, the caller's identity and services are carried through
automatically:

| Carried through | Note |
|-----------------|------|
| `app_name`, `user_id`, `session_id` | The caller's, not a synthetic one |
| `invocation_id` | The caller's, so the node's events belong to the caller's invocation |
| Session state | The caller's session state, read live, with the graph's state layered on top, so an instruction template such as `{customer_name}` resolves from either; writes through `State::set` stay with the node |
| Scopes and request metadata | So scope checks see the caller's grants |
| Secret service, memory, artifacts, shared state | Available exactly as outside the graph |
| Cancellation | `Runner::interrupt` reaches an agent running as a node |
| `RunConfig` | Inherited from the caller |
| `branch` | **Derived**, as `{caller_branch}.{agent_name}`, so a node's events are attributable |

A graph invoked directly — `graph.invoke(state, ExecutionConfig::new("thread"))` —
has no invocation to inherit. That is **standalone mode**: the node gets
`user_id = "graph_user"`, `app_name = "graph_app"`, branch `main`, no secrets, and no
memory. It is a deliberate mode for running a graph outside a `Runner`, not a
fallback to reach for in production.

To bridge manually — for instance when driving a graph from your own executor — pass
the invocation explicitly:

```rust
use adk_graph::agent::session_thread_id;

let thread_id = session_thread_id(ctx.app_name(), ctx.user_id(), ctx.session_id());
let config = ExecutionConfig::new(&thread_id).with_parent_context(ctx.clone());
```

> **Note:** the node's conversation is its own: the agent's history is the input the
> node's mapper built and the agent's own turns, not the caller's conversation.

#### What the caller sees

Under a `GraphAgent`, each agent node forwards its agent's events as the agent
produces them, so a `Runner` streams them to its caller while the graph runs and
records them in the session. Each forwarded event carries the caller's invocation id
and the node's branch, `{caller_branch}.{agent_name}`, so events from nodes that run
in parallel stay attributable. A confirmation request is not forwarded on its own:
the graph reports the pause once, with the checkpoint to resume from. A transfer the
agent asks for names an agent of the node's own tree, so the forwarded event does
not carry it, and the runner does not act on it. The events the
output mapper builds from the final state follow, stamped with the turn's invocation
id and the graph agent's name.

#### When the agent fails

An error the agent yields — a model failure, a guardrail block, a budget stop —
fails the node with `GraphError::AgentFailed { node, source }`, in blocking and
streaming execution alike. `source` is the agent's own `AdkError`. A retry policy on
the node runs the agent again, and the nodes after it do not run on a missing answer.

Under a `GraphAgent`, the turn fails with that error: a rate-limited model is still
`ErrorCategory::RateLimited`, retryable, and HTTP 429, with the node named in the
message. An agent node inside a subgraph is named by its path, such as
`drafting.writer`.

#### Which guardrails see the user's message

An agent's input guardrails screen the text its node gives it, each time the node runs and
before its model sees it. A block fails the node, and the turn with it.

When the graph is the runner's root agent, a node that is certain to receive the user's message
also screens it before the runner saves it. The others may get other text or not run at all, so
their guardrails do not decide on it:

| Node | Screens the message | What the session holds |
|------|---------------------|------------------------|
| An edge from `START` leads to it, alone or in parallel | Before it is saved | What the guardrails let through; nothing when one blocks it |
| It runs behind a conditional edge or after another node | When it runs | The message as the user wrote it, also when the node then redacts or blocks it |
| It has `with_input_mapper`, or its agent has sub-agents | When it runs | The message as the user wrote it |
| It is in a subgraph | As above, when the subgraph shares the `messages` channel; else when it runs | As above |
| Any node of a graph with a checkpointer or its own `input_mapper` | When it runs | The message as the user wrote it |

A checkpointed graph is in the last row because a message can answer a pause: it goes to the
paused node, and the entry nodes do not run. Its checkpoints hold the message as written too.

To screen or redact every message before it is saved, whatever route it takes, use a plugin's
[`on_user_message`](../core/plugins.md) callback on the runner.

#### What the node writes

Without mappers, the node's input is the last `messages` entry, or else the `input`
channel, and its output is a `messages` update with one entry per response the agent
completes:

```json
[{"role": "assistant", "content": "Your refund is approved."}]
```

A streamed response arrives as partial chunks followed by one non-partial event that
carries its complete content. The default output mapper reads the non-partial events,
as the runner persists them, so a streamed and an unstreamed run write the same entry
and the next node's input is the whole reply, not its last chunk.

A custom output mapper receives every event the agent yielded, streamed chunks and
tool progress included. Skip the events whose `llm_response.partial` is set to read
each response once, whole:

```rust
let node = AgentNode::new(llm_agent)
    .with_input_mapper(|state| {
        // Transform graph state to agent input Content
        let text = state.get("input").and_then(|v| v.as_str()).unwrap_or("");
        adk_core::Content::new("user").with_text(text)
    })
    .with_output_mapper(|events| {
        // Transform agent events to state updates
        let mut updates = std::collections::HashMap::new();
        for event in events.iter().filter(|event| !event.llm_response.partial) {
            if let Some(content) = event.content() {
                let text: String = content.parts.iter()
                    .filter_map(|p| p.text())
                    .collect::<Vec<_>>()
                    .join("");
                updates.insert("output".to_string(), json!(text));
            }
        }
        updates
    });
```

### Function Nodes

Simple async functions that process state:

```rust
.node_fn("process", |ctx| async move {
    let input = ctx.state.get("input").unwrap();
    let output = process_data(input).await?;
    Ok(NodeOutput::new().with_update("output", output))
})
```

## Edge Types

### Static Edges

Direct connections between nodes:

```rust
.edge(START, "first_node")
.edge("first_node", "second_node")
.edge("second_node", END)
```

### Conditional Edges

Dynamic routing based on state:

```rust
.conditional_edge(
    "router",
    |state| {
        match state.get("next").and_then(|v| v.as_str()) {
            Some("research") => "research_node".to_string(),
            Some("write") => "write_node".to_string(),
            _ => END.to_string(),
        }
    },
    [
        ("research_node", "research_node"),
        ("write_node", "write_node"),
        (END, END),
    ],
)
```

### Routing From Inside a Node

A conditional edge fixes its targets when the graph is built. `NodeOutput::with_goto`
does not: a node writes state and names its successors in the same step, and it may
name any node in the graph, including one it has no edge to.

```rust
use adk_graph::node::NodeOutput;
use serde_json::json;

// The node decides where control goes, from what it just computed.
async fn triage(ctx: &adk_graph::node::NodeContext) -> adk_graph::error::Result<NodeOutput> {
    let amount = ctx.get("amount").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let next = if amount > 10_000.0 { "escalate" } else { "auto_approve" };
    Ok(NodeOutput::new().with_update("risk", json!(next)).with_goto([next]))
}
```

| Behaviour | Rule |
|-----------|------|
| Declared edges | A node that sets a goto does not also follow its outgoing edges. The goto replaces them. |
| Several targets | All named nodes run, admitted in sorted order. |
| `END` | Naming `END` stops that branch. |
| An unknown name | The run fails with `GraphError::UnknownRouteTarget`. |
| No goto | The declared edges decide, which is the default. |

The frontier a goto produces is checkpointed like any other, so a paused run
resumes into the node the goto chose.

> **Note:** use `add_conditional_edges` when the possible targets are known when
> you build the graph — the edges then appear in a rendered diagram. Use a goto
> when the choice belongs to the node.

### Router Helpers

Use built-in routers for common patterns:

```rust
use adk_graph::edge::Router;

// Route based on a state field value
.conditional_edge("classifier", Router::by_field("sentiment"), [
    ("positive", "positive_handler"),
    ("negative", "negative_handler"),
    ("neutral", "neutral_handler"),
])

// Route based on a boolean field: its true target, then its false target
.conditional_edge("check", Router::by_bool("approved", "execute", "reject"), [
    ("execute", "execute"),
    ("reject", "reject"),
])

// Limit iterations: "process" while count < 5, then END
.conditional_edge("loop", Router::max_iterations("count", 5, "process", END), [
    ("process", "process"),
    (END, END),
])
```

### Decision Nodes

`DecisionNode` is a router node a model decides: it reads its input from a state key, asks
for a typed decision with structured output (a `choice` among its options, a `rationale` and a
`confidence`), and writes the option's name to its output key for `Router::by_field`:

```rust,no_run
use std::sync::Arc;

use adk_graph::node::FunctionNode;
use adk_graph::{CompiledGraph, DecisionNode, END, NodeOutput, Router, START, StateGraph, StateSchema};

fn triage_graph(model: Arc<dyn adk_core::Llm>) -> adk_graph::Result<CompiledGraph> {
    let triage = DecisionNode::new("triage", model)
        .instruction("Route the support ticket.")
        .option("billing", "Invoices, refunds and payment problems")
        .option("technical", "Errors, outages and how-to questions")
        .input_key("ticket")
        .output_key("route");
    StateGraph::new(StateSchema::simple(&["ticket", "route"]))
        .add_node(triage)
        .add_node(FunctionNode::new("billing", |_| async { Ok(NodeOutput::new()) }))
        .add_node(FunctionNode::new("technical", |_| async { Ok(NodeOutput::new()) }))
        .add_edge(START, "triage")
        .add_conditional_edges(
            "triage",
            Router::by_field("route"),
            [("billing", "billing"), ("technical", "technical")],
        )
        .add_edge("billing", END)
        .add_edge("technical", END)
        .compile()
}
```

| Setting | Effect |
|---|---|
| `option(name, description)`, or `DecisionNode::for_choice::<T>` | The options the model sees |
| `input_key(key)` | The state key decided about (default `input`); a non-string value is sent as JSON |
| `output_key(key)` | The state key the option's name goes to (default `route`); `<key>_decision` holds `{option, rationale, confidence, followed}` |
| `min_confidence(x)`, `fallback(route)` | Below `x` the node writes `fallback`, or fails without one |
| `decision_model(model)` | Decides with an `Arc<dyn DecisionModel>` instead of a prompted call; `<key>_decision` also holds `readout` and `confidence_kind` |

With a `RunConfig` (a graph agent under a runner, or `invoke_with_run_config`), the call runs in
the run's `ModelCallScope` and counts against its budget and spend ledger. A model error, such
as a refused budget, fails the node as `GraphError::AgentFailed` with the model's code.

With `decision_model`, the route is the answer's most probable option and its confidence the
answer's `Confidence` value, held to `min_confidence` as before:

| Key in `<key>_decision` | Value |
|---|---|
| `readout` | The answer's `Readout`, such as `"native"` or `"prompted"`; `null` when a single option makes no call |
| `confidence_kind` | The answer's `ConfidenceKind`, such as `"max_probability"`; `null` when a single option makes no call |
| `unsure` | `true` when the answer was `Unsure`, below the threshold a `ThresholdedDecisionModel` stored for the question; absent otherwise |

An `Unsure` answer is routed as one below `min_confidence`, whatever its confidence: the node
writes `fallback`, or fails without one. A blocked, refused or unavailable answer fails the node
with `decision.blocked`, `decision.refused` or `decision.unavailable`. Without `decision_model`, `<key>_decision` keeps
its four keys.

## Parallel Execution

Multiple edges from a single node execute in parallel:

```rust
let agent = GraphAgent::builder("parallel_processor")
    .channels(&["input", "translation", "summary", "analysis"])
    .node(translator_node)
    .node(summarizer_node)
    .node(analyzer_node)
    .node(combiner_node)
    // All three start simultaneously
    .edge(START, "translator")
    .edge(START, "summarizer")
    .edge(START, "analyzer")
    // Wait for all to complete before combining
    .edge("translator", "combiner")
    .edge("summarizer", "combiner")
    .edge("analyzer", "combiner")
    .edge("combiner", END)
    .build()?;
```

`combiner` runs **once**, after all three branches arrive. Nothing in the code
above asks for that: a node with more than one incoming direct edge is deferred
automatically at compile time. Branches of unequal length therefore join
correctly without configuration.

A deferred node waits only for the predecessors that can still run in the current
pass:

| Case | Behaviour |
|------|-----------|
| Which predecessors arrive | Each one that routed to the node in this step, along a direct edge, a conditional edge, or a `goto`. A predecessor that ran but routed elsewhere has not arrived. |
| A merge after a conditional branch | Runs with the branch that was taken, because the untaken branch can no longer run. |
| A node re-entered by a loop's back edge | Runs on every pass. A predecessor reached only through the node itself belongs to the next pass, so it is not waited for. |
| A node reached from `START` and from another node | Waits like any join: `START` has arrived, and the node runs once, after its other predecessors that can still run. A loop's head reached from `START` starts at once, because its other predecessors run only after it. |
| A predecessor behind another waiting join | Waited for, because the other join still runs and its successors can still arrive. |
| Nothing else can run | Every waiting node is released, so a run never ends with a join that did not fire. |
| What `{node}_fan_in` holds | One entry per arrival: the value the predecessor wrote to a channel named after itself, or else every update it wrote. |
| A quorum instead of all | Set `min_predecessors` on `DeferredNodeConfig` and mark the node with `mark_deferred`. With a `fan_in_timeout`, the node releases once that many arrive and ignores the late arrival of a branch it was released without. A node whose remaining predecessors can no longer run fails with `GraphError::FanInIncomplete` when fewer arrived. |

Reachability follows declared edges, so a `goto` to a node no edge reaches is not
anticipated.

## Cyclic Graphs (Review Loop)

A back edge makes a cycle: here a writer drafts, a reviewer approves or asks for changes,
and the graph returns to the writer until the reviewer approves or the round limit is hit.

```rust
use adk_graph::edge::{END, START};

// Writer drafts from the task and the last review
let writer_node = AgentNode::new(writer)
    .with_input_mapper(|state| {
        let task = state.get("task").and_then(|v| v.as_str()).unwrap_or("");
        let review = state.get("review").and_then(|v| v.as_str()).unwrap_or("none yet");
        adk_core::Content::new("user").with_text(format!("Task: {task}\nLast review: {review}"))
    })
    .with_output_mapper(|events| {
        let mut updates = std::collections::HashMap::new();
        for event in events.iter().filter(|event| !event.llm_response.partial) {
            if let Some(text) = event.content().and_then(|c| c.parts.iter().find_map(|p| p.text())) {
                updates.insert("draft".to_string(), json!(text));
            }
        }
        updates
    });

// Reviewer answers APPROVED, or lists the changes it wants
let reviewer_node = AgentNode::new(reviewer)
    .with_input_mapper(|state| {
        let draft = state.get("draft").and_then(|v| v.as_str()).unwrap_or("");
        adk_core::Content::new("user").with_text(draft)
    })
    .with_output_mapper(|events| {
        let mut updates = std::collections::HashMap::new();
        for event in events.iter().filter(|event| !event.llm_response.partial) {
            if let Some(text) = event.content().and_then(|c| c.parts.iter().find_map(|p| p.text())) {
                updates.insert("approved".to_string(), json!(text.contains("APPROVED")));
                updates.insert("review".to_string(), json!(text));
            }
        }
        updates
    });

let review_loop = StateGraph::with_channels(&["task", "draft", "review", "approved", "round"])
    .add_node(writer_node)
    .add_node(reviewer_node)
    .add_node_fn("count", |ctx| async move {
        let round = ctx.get("round").and_then(|v| v.as_i64()).unwrap_or(0);
        Ok(NodeOutput::new().with_update("round", json!(round + 1)))
    })
    .add_edge(START, "writer")
    .add_edge("writer", "reviewer")
    .add_edge("reviewer", "count")
    .add_conditional_edges(
        "count",
        |state| {
            let approved = state.get("approved").and_then(|v| v.as_bool()).unwrap_or(false);
            let round = state.get("round").and_then(|v| v.as_i64()).unwrap_or(0);
            if approved || round >= 3 { END.to_string() } else { "writer".to_string() }
        },
        [("writer", "writer"), (END, END)],
    )
    .compile()?
    .with_recursion_limit(20);
```

`with_recursion_limit` bounds the super-steps a run may take, so a cycle whose exit
condition never holds still ends, with `GraphError::RecursionLimitExceeded`.

## Multi-Agent Supervisor

Route tasks to specialist agents:

```rust
// Create supervisor agent
let supervisor = Arc::new(
    LlmAgentBuilder::new("supervisor")
        .model(model.clone())
        .instruction("Route tasks to: researcher, writer, or coder. Reply with agent name only.")
        .build()?
);

let supervisor_node = AgentNode::new(supervisor)
    .with_output_mapper(|events| {
        let mut updates = std::collections::HashMap::new();
        for event in events {
            if let Some(content) = event.content() {
                let text: String = content.parts.iter()
                    .filter_map(|p| p.text())
                    .collect::<Vec<_>>()
                    .join("")
                    .to_lowercase();

                let next = if text.contains("researcher") { "researcher" }
                    else if text.contains("writer") { "writer" }
                    else if text.contains("coder") { "coder" }
                    else { "done" };

                updates.insert("next_agent".to_string(), json!(next));
            }
        }
        updates
    });

// Build supervisor graph
let graph = StateGraph::with_channels(&["task", "next_agent", "research", "content", "code"])
    .add_node(supervisor_node)
    .add_node(researcher_node)
    .add_node(writer_node)
    .add_node(coder_node)
    .add_edge(START, "supervisor")
    .add_conditional_edges(
        "supervisor",
        Router::by_field("next_agent"),
        [
            ("researcher", "researcher"),
            ("writer", "writer"),
            ("coder", "coder"),
            ("done", END),
        ],
    )
    // Agents report back to supervisor
    .add_edge("researcher", "supervisor")
    .add_edge("writer", "supervisor")
    .add_edge("coder", "supervisor")
    .compile()?;
```

## State Management

### State Schema with Reducers

Control how state updates are merged:

```rust
let schema = StateSchema::builder()
    .channel("current_step")                    // Overwrite (default)
    .list_channel("messages")                   // Append to list
    .channel_with_reducer("count", Reducer::Sum) // Sum values
    .channel_with_reducer("data", Reducer::Custom(Arc::new(|old, new| {
        // Custom merge logic
        merge_json(old, new)
    })))
    .build();

let agent = GraphAgent::builder("stateful")
    .state_schema(schema)
    // ... nodes and edges
    .build()?;
```

### Reducer Types

| Reducer | Behavior |
|---------|----------|
| `Overwrite` | Replace old value with new (default) |
| `Append` | Append to list |
| `Sum` | Add numeric values |
| `Custom` | Custom merge function |

### Update order

Nodes in one super-step run concurrently and finish in whatever order their work
takes. Their state updates are applied in **node-name order**, not in the order
the nodes finished.

The order matters whenever a reducer is not commutative. `Append` builds an
array, so the order is the result; a `Custom` reducer may be order-sensitive too.
Sorting by node name makes a run reproducible: the same graph and the same input
give the same state, whatever the timing of a slow dependency.

Where several channels are written by one node, they are applied in channel-name
order. Channels do not interact, so this matters only for reading a trace.

## Checkpointing

Enable persistent state for fault tolerance and human-in-the-loop:

### In-Memory (Development)

```rust
use adk_graph::checkpoint::MemoryCheckpointer;

let checkpointer = Arc::new(MemoryCheckpointer::new());

let graph = StateGraph::with_channels(&["task", "result"])
    // ... nodes and edges
    .compile()?
    .with_checkpointer_arc(checkpointer.clone());
```

### SQLite (Production)

```rust
use adk_graph::checkpoint::SqliteCheckpointer;

// `mode=rwc` creates the database file when it does not exist
let checkpointer = SqliteCheckpointer::new("sqlite:checkpoints.db?mode=rwc").await?;

let graph = StateGraph::with_channels(&["task", "result"])
    // ... nodes and edges
    .compile()?
    .with_checkpointer(checkpointer);
```

Every backend — memory, SQLite, PostgreSQL, Redis, MongoDB, Neo4j, and Firestore —
passes one conformance suite. See [Graph Checkpointing](graph-checkpointing.md) for the
backend matrix, the version rule that keeps two writers from interleaving, durability
modes, and pending writes.

### What a Checkpoint Records

A checkpoint stores the accumulated state, the step number, and the **frontier** —
the nodes that still have to run. It is written after the frontier advances, so
resuming an interrupted run does not re-execute a node whose step was checkpointed
and never double-applies its updates. A run that finishes checkpoints an empty
frontier, so resuming a completed thread with `invoke` returns the final state
rather than restarting the graph.

The frontier saved depends on how the step ended:

| Situation | Frontier saved |
|-----------|----------------|
| Super-step completed | The next nodes to run |
| Run finished | Empty |
| `interrupt_before` gate | The nodes that were executing; the gated node has not run |
| `interrupt_after` gate | The successors of the nodes that ran |
| Dynamic or tool-confirmation pause | The successors and `goto` targets of every node that completed in the step, plus each node that paused |

A checkpoint also records the arrivals a fan-in node is still waiting on, so a join
whose first predecessor finished before a pause or crash runs once the last one
arrives after the resume. `update_state` keeps those arrivals, the answered gate,
and the retry budget.

Streamed runs checkpoint on the same schedule as blocking runs, including when an
interrupt ends the stream, so a human-in-the-loop pause is resumable in either
execution mode.

### Execution Guarantees

Node execution is **at-least-once**. A super-step runs its nodes, applies their
updates, and only then saves its checkpoint, so:

| Event | Effect on resume |
|-------|------------------|
| Crash while a super-step is running | Every node of that step runs again, including nodes that had finished |
| A node of a super-step fails | No node still queued for the step starts, a sibling waiting to retry stops waiting, and the step is saved with the finished nodes' outputs as pending writes; a resume runs only the nodes that did not finish |
| Checkpoint save fails | The run fails; the last saved step is where a resume starts |
| Another writer advanced the thread | The save fails with `GraphError::CheckpointConflict` and the run stops |
| Pause or completed step | No node of a checkpointed step runs again |

Make a node with external side effects — a payment, an email, a write to another
system — idempotent, for example by deriving an idempotency key from the thread id
and step, so a repeated execution is harmless.

### Checkpoint History (Time Travel)

> **Reads only.** `TimeTravelHandle::state_history(from, to)` returns the state that
> was *stored* at each checkpointed step. It executes nothing — no node runs, no event
> is regenerated, and no side effect repeats. To re-run from a point in history, use
> `fork_at` to branch that checkpoint and invoke the graph on the forked thread.


Checkpoints also enable **durable resume** — if a graph execution crashes or the process restarts, execution resumes from the last persisted checkpoint rather than starting over. Use a durable backend — `SqliteCheckpointer`, `PostgresCheckpointer`, `RedisCheckpointer`, `MongoCheckpointer`, `Neo4jCheckpointer`, or `FirestoreCheckpointer` — for crash-safe persistence. `MemoryCheckpointer` holds checkpoints in the process, so they do not survive a restart. A custom backend implements the `Checkpointer` trait and runs the conformance suite; see [Graph Checkpointing](graph-checkpointing.md).

```rust
// List all checkpoints for a thread
let checkpoints = checkpointer.list("thread-id").await?;
for cp in checkpoints {
    println!("Step {}: {:?}", cp.step, cp.state.get("status"));
}

// Load a specific checkpoint
if let Some(checkpoint) = checkpointer.load_by_id(&checkpoint_id).await? {
    println!("State at step {}: {:?}", checkpoint.step, checkpoint.state);
}
```

## Human-in-the-Loop

Pause execution for human approval using dynamic interrupts:

```rust
use adk_graph::{error::GraphError, node::NodeOutput};

// Planner agent assesses risk
let planner_node = AgentNode::new(planner_agent)
    .with_output_mapper(|events| {
        let mut updates = std::collections::HashMap::new();
        for event in events {
            if let Some(content) = event.content() {
                let text: String = content.parts.iter()
                    .filter_map(|p| p.text())
                    .collect::<Vec<_>>()
                    .join("");

                // Extract risk level from LLM response
                let risk = if text.to_lowercase().contains("risk: high") { "high" }
                    else if text.to_lowercase().contains("risk: medium") { "medium" }
                    else { "low" };

                updates.insert("plan".to_string(), json!(text));
                updates.insert("risk_level".to_string(), json!(risk));
            }
        }
        updates
    });

// Review node with dynamic interrupt
let graph = StateGraph::with_channels(&["task", "plan", "risk_level", "approved", "result"])
    .add_node(planner_node)
    .add_node(executor_node)
    .add_node_fn("review", |ctx| async move {
        let risk = ctx.get("risk_level").and_then(|v| v.as_str()).unwrap_or("low");

        // Resuming this pause: the reviewer's answer
        match ctx.resume_value().and_then(|v| v.as_str()) {
            Some("approve") => return Ok(NodeOutput::new().with_update("approved", json!(true))),
            Some(_) => return Ok(NodeOutput::new().with_update("approved", json!(false)).with_goto([END])),
            None => {}
        }

        // High/medium risk - interrupt for approval
        if risk == "high" || risk == "medium" {
            return Ok(NodeOutput::interrupt_with_data(
                &format!("{} RISK: Human approval required", risk.to_uppercase()),
                json!({
                    "plan": ctx.get("plan"),
                    "risk_level": risk,
                    "action": "Resume with \"approve\" or \"reject\""
                })
            ));
        }

        // Low risk - auto-approve
        Ok(NodeOutput::new().with_update("approved", json!(true)))
    })
    .add_edge(START, "planner")
    .add_edge("planner", "review")
    .add_edge("review", "executor")
    .add_edge("executor", END)
    .compile()?
    .with_checkpointer_arc(checkpointer.clone());

// Execute - may pause for approval
let thread_id = "task-001";
let result = graph.invoke(input, ExecutionConfig::new(thread_id)).await;

match result {
    Err(GraphError::Interrupted(interrupt)) => {
        println!("*** EXECUTION PAUSED ***");
        println!("Reason: {}", interrupt.interrupt);
        println!("Plan awaiting approval: {:?}", interrupt.state.get("plan"));

        // Human reviews and approves; the answer goes to the node that paused
        let config = ExecutionConfig::new(thread_id).with_resume_value("review", json!("approve"));
        let final_result = graph.invoke(State::new(), config).await?;
        println!("Final result: {:?}", final_result.get("result"));
    }
    Ok(result) => {
        println!("Completed without interrupt: {:?}", result);
    }
    Err(e) => {
        println!("Error: {}", e);
    }
}
```

`ctx.resume_value()` holds the answer only in the step that resumes the node's own
pause, and the answer is not written to state, so the next pause — a later pass of
a loop, or the next turn of a `GraphAgent` — asks again. An answer written to state,
with `update_state` or through the next run's input, stays there: a node that reads
it treats every later pause as already answered.

When several nodes of one step pause, `InterruptedExecution::interrupts` holds
every pause in node-name order; `interrupt` is the first. Supply an answer under
each paused node's name, or each pause's id.

### Interrupt Ids, Typed Answers and Strict Resume

Every dynamic pause has an id, `Interrupt::id()`: `int_` and 32 hex characters of a
SHA-256 over the thread, the step, the node, the message, the data and the answer schema.
The same pause, re-raised because the run resumed without an answer, keeps its id; the
node's next pause — a later pass of a loop, or the same step asking about other data — gets
another. The id is on `InterruptedExecution::interrupts`, on `StreamEvent::Interrupted`
(`interrupt_id`) and on `GraphInterruptPayload` (`interrupt_id`), and the checkpoint keeps it
with the pause, so another process can resume it.

A node declares the shape of the answer with `NodeOutput::with_response_schema` (or
`Interrupt::with_response_schema`): a JSON Schema the answer must satisfy. The answer is
checked when the run resumes, before any node runs; one that does not fit is refused with
`GraphError::ResumeRejected` (`graph.resume_rejected`), the checkpoint is unchanged, and a
valid answer still resumes the pause.

```rust
use adk_graph::checkpoint::MemoryCheckpointer;
use adk_graph::edge::{END, START};
use adk_graph::error::GraphError;
use adk_graph::graph::StateGraph;
use adk_graph::node::{ExecutionConfig, NodeOutput};
use adk_graph::state::State;
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let graph = StateGraph::with_channels(&["decision"])
        .add_node_fn("review", |ctx| async move {
            match ctx.resume_value() {
                Some(answer) => Ok(NodeOutput::new().with_update("decision", answer.clone())),
                None => Ok(NodeOutput::interrupt("approve this refund?").with_response_schema(json!({
                    "type": "object",
                    "properties": { "approved": { "type": "boolean" } },
                    "required": ["approved"]
                }))),
            }
        })
        .add_edge(START, "review")
        .add_edge("review", END)
        .compile()?
        .with_checkpointer(MemoryCheckpointer::new());

    let Err(GraphError::Interrupted(paused)) =
        graph.invoke(State::new(), ExecutionConfig::new("refund-7")).await
    else {
        panic!("the review pauses");
    };
    let id = paused.interrupt.id().expect("a dynamic pause has an id").to_string();

    // Refused before anything runs: `approved` must be a boolean.
    let wrong = ExecutionConfig::new("refund-7").with_resume_value(&id, json!({ "approved": "yes" }));
    assert!(matches!(graph.invoke(State::new(), wrong).await, Err(GraphError::ResumeRejected { .. })));

    // Strict resume: only the id of a pending pause answers it.
    let config = ExecutionConfig::new("refund-7")
        .strict_resume()
        .with_resume_value(&id, json!({ "approved": true }));
    let state = graph.invoke(State::new(), config).await?;
    assert_eq!(state.get("decision"), Some(&json!({ "approved": true })));
    Ok(())
}
```

| Resume | An answer under the pause's id | An answer under the node's name | An answer under any other key |
|---|---|---|---|
| Default | Answers the pause | Answers the pause, when no id-keyed answer does | Ignored |
| `ExecutionConfig::strict_resume()` | Answers the pause | Refused: `ResumeRejected` | Refused: `ResumeRejected` — an id already answered, or the id of a question the node no longer asks, is stale |

Strict resume is LangGraph's: an answer binds to the pause it was given for, as an approval
binds to its call's fingerprint, so replaying an earlier approval cannot approve the next
request. It is opt-in per run.

### Static Interrupts

Use `interrupt_before` or `interrupt_after` for mandatory pause points:

```rust
let graph = StateGraph::with_channels(&["task", "plan", "result"])
    .add_node(planner_node)
    .add_node(executor_node)
    .add_edge(START, "planner")
    .add_edge("planner", "executor")
    .add_edge("executor", END)
    .compile()?
    .with_interrupt_before(&["executor"]);  // Always pause before execution
```

### Governed nodes

A node with a consequence — a payment, an email, an order — can opt into the governed
path. Its call then waits for a decision like any tool call, and runs at most once per
call in the thread's lineage, forks included. A graph that governs no node behaves as
before.

```rust
use adk_core::ToolEffect;
use adk_graph::agent::GraphAgent;
use adk_graph::checkpoint::MemoryCheckpointer;
use adk_graph::edge::{END, START};
use adk_graph::governed::GovernedNode;
use adk_graph::graph::StateGraph;
use adk_graph::node::NodeOutput;
use serde_json::json;

fn build() -> adk_graph::Result<GraphAgent> {
    let graph = StateGraph::with_channels(&["invoice", "charge"])
        .add_node_fn("draft", |_ctx| async {
            Ok(NodeOutput::new().with_update("invoice", json!({ "amountCents": 4200 })))
        })
        .add_node_fn("pay", |_ctx| async {
            Ok(NodeOutput::new().with_update("charge", json!({ "id": "ch_1" })))
        })
        .add_edge(START, "draft")
        .add_edge("draft", "pay")
        .add_edge("pay", END)
        .compile()?
        .with_checkpointer(MemoryCheckpointer::new())
        .with_node_effect("pay", ToolEffect::NonIdempotent)
        .with_governed_node("pay", GovernedNode::new().with_approval().spending_money());
    Ok(GraphAgent::from_graph("invoice-run", graph))
}
```

`GraphAgentBuilder::governed_node` does the same on a builder. Run the graph under a
`Runner` (or with `CompiledGraph::invoke_with_run_config`) whose `RunConfig` has an
approval store and an action ledger. Each dispatch of the node goes through one bracket:

| Order | Check | Outcome |
|-------|-------|---------|
| 0 | The gate: the parent invocation, or the `RunConfig` of `invoke_with_run_config` | Without one — plain `invoke`, or a subgraph or `NodeTool` that does not pass it on — the node is not run (`graph.not_run`) |
| 1 | The kill switch | Frozen: refused before anything is touched (`graph.frozen`) |
| 1a | `Node::will_act` | Does nothing here (an action node whose condition is false): done, no writes, no decision. Cannot act (an HTTP request that cannot be built): fails with that error, no decision |
| 1b | An action ledger and a checkpointer | Without either the node is not run (`graph.unavailable`): its call could not be kept to once |
| 2 | The action ledger, under `graph/{agent id}/{lineage root}/{node}/{occurrence}/{digest}` | Completed: answered from the effect log, not run, no decision (`recorded`). Failed: fails again (`graph.recorded_failure`). Begun without an outcome: fails closed (`graph.outcome_unknown`). Refused before: asks again |
| 3 | `adk_core::authorize_tool_call` | Waiting: the node pauses and the call is in the inbox. Refused: not run (`graph.refused`). Approved: begin, run, complete, append to the effect log |

- **The call.** `Node::call_args` describes the call, shown in full on the decision and
  bound by its digest; a node that does not describe one is bound to the whole state it
  reads, less the `session_id` a graph agent writes each turn. An HTTP action node
  describes its method, full URL, headers and body, with credentials as `sha256:`
  digests (keyed with `HttpActionPolicy::credential_key` when the host sets one).
- **Sent once.** An action node's `Retry`, `Continue` and `Fallback` error handling does
  not apply to a governed call: it is sent once and its failure is the node's. A timeout,
  or an HTTP answer that fails validation or cannot be read, leaves the outcome unknown
  (`graph.outcome_unknown`).
- **Edits.** An approver's edit runs through `Node::run_call`, which sends exactly the
  edited call. A node without it refuses the edit (`graph.edit_unsupported`) and nothing
  runs; the unedited call never runs after an edit.
- **Occurrences.** The occurrence counts the node's completed runs in the lineage, so
  each pass of a loop is a new call. Two graph agents in one session never share a
  record, because the key names the acting agent.
- **Failures.** Each is a `GraphError::NodeExecutionFailed` whose message starts with
  its code; `GovernedError::code_of` reads it back. The step is checkpointed with the
  node `refused`, `failed` or `notRun`.
- **Waiting.** A run that resumes the node before its call is decided pauses again with
  the same request, without asking anyone again. When the call's arguments changed
  while it waited, or another fork's record answers it, its waiting decision is
  withdrawn.
- **Subgraphs.** A governed node inside a `SubgraphNode` keys its record by the parent's
  lineage, so a fork of the parent finds the calls its source made.
- **Not a child.** A governed node runs only through its bracket: a node body cannot
  invoke it with `NodeContext::run_node`, and a node cache never answers it.
- **Names.** Governing a name that is not a node fails the run with
  `GraphError::InvalidGraph`, and `GraphAgentBuilder::build` refuses it.
- **Observers.** `CompiledGraph::governed_shapes` lists every governed node, inside
  subgraphs too, with its path; `Node::subgraph` exposes a subgraph's graph.

> **Note:** an `AgentNode` is not a governed node. A tool call held inside an
> `AgentNode` pauses the graph, and on resume the node runs its agent again, which asks
> its model again; the held call resumes only if the model makes the same call.

## Streaming Execution

Stream events as the graph executes:

```rust
use adk_graph::stream::{StreamEvent, StreamMode};
use futures::StreamExt;

let stream = agent.stream(input, config, StreamMode::Updates);
futures::pin_mut!(stream);

while let Some(event) = stream.next().await {
    match event? {
        StreamEvent::NodeStart { node, step } => println!("Starting: {node} (step {step})"),
        StreamEvent::Updates { node, updates } => {
            println!("{node} updated state: {updates:?}");
        }
        StreamEvent::NodeEnd { node, duration_ms, .. } => println!("Completed: {node} in {duration_ms} ms"),
        StreamEvent::Done { state, .. } => println!("Final state: {state:?}"),
        _ => {}
    }
}
```

### Stream Modes

| Mode | Description |
|------|-------------|
| `Values` | Stream the full state after each super-step (default) |
| `Updates` | Stream only state changes |
| `Messages` | Stream LLM tokens and messages as nodes produce them |
| `Custom` | Stream custom events nodes emit |
| `Debug` | Stream all internal events |

`Messages` mode reads tokens from `Node::execute_stream` as they are produced.
Each node runs **once** per super-step in this mode: the node reports its state
updates on the stream as a `StreamEvent::Updates` event, and the executor applies
those rather than executing the node a second time to collect them. This matters
most for `AgentNode`, where a second execution would mean a second billed model
call per node.

> **Important:** a custom `Node` that overrides `execute_stream` must yield a
> `StreamEvent::Updates` event carrying its state updates. Without it the node
> streams events but contributes no state in `Messages` mode. The default
> `execute_stream`, which wraps `execute`, does this for you.

Timeout policies apply to the streamed execution itself. For a stream,
`idle_timeout` means no event was produced within the limit.

A paused step ends the stream with one `StreamEvent::Interrupted { node, message }`
per pause, in node-name order, each tool-confirmation pause preceded by its
`tool_confirmation` custom event. In `Messages` mode a node's own pause does not
stop the step: the other nodes of the step run, as they do in the other modes.

## Subgraphs

A compiled graph runs as a node of another through `SubgraphNode`. The inner graph
keeps its own channels, edges and interrupt gates, and exchanges named channels
with its parent.

```rust
use adk_graph::subgraph::SubgraphNode;
use std::sync::Arc;

let outer = StateGraph::with_channels(&["document", "size"])
    .add_node(
        SubgraphNode::new("measure_doc", Arc::new(inner))
            .with_input("document", "text")
            .with_output("length", "size"),
    )
    .add_edge(START, "measure_doc")
    .add_edge("measure_doc", END)
    .compile()?;
```

| Rule | Behaviour |
|------|-----------|
| Shared names | A channel both schemas declare under one name passes through both ways. |
| `isolated()` | Nothing passes implicitly; every exchange must be named. Worth it when the two graphs are maintained apart, because adding a channel to one then cannot silently start feeding the other. |
| A pause inside | Pauses the parent, carrying the subgraph's name and the inner message. |
| Threads | Each activation runs on `<parent thread>/<node name>@<parent step>`, so a later pass of a loop or a later turn runs the subgraph again, and two subgraphs of one parent cannot collide. |
| A wrong channel name | Fails when the **parent compiles**, naming the channel and the side. |

That last row is the difference worth knowing: both schemas are available before
anything runs, so a mapping naming a channel neither side declares cannot reach a
run and surface as an absent value. A subgraph that exchanges nothing at all is
rejected the same way, because it could not affect its parent.

### Resuming a pause inside a subgraph

Nothing extra is needed. Invoking the parent again on the same thread re-enters
the subgraph in the step that paused, so it finds its own checkpoint on
`<parent thread>/<node name>@<parent step>` and continues from where it stopped. Work the subgraph finished before the pause is
not repeated, and a pause several levels down resumes the same way — the message
names each level it passed through.

A subgraph that declares an interrupt gate but holds no checkpointer is rejected
when the parent compiles: it would re-enter at its first node and pay for its
finished work a second time.

| Kind of pause | How the answer arrives |
|---------------|------------------------|
| `interrupt_before` / `interrupt_after` inside | Nothing to supply; the resume clears the gate that fired |
| A node inside deciding for itself | The decision arrives as state, projected in through the channel mapping |

Because both graphs hold real checkpointers, this survives a process restart: a
fresh set of graph objects sharing only the databases resumes the same run.

### Handing control back to the parent

A node inside a subgraph can end its own graph and name a node of the graph that
holds it:

```rust
Ok(NodeOutput::new()
    .with_update("reason", json!("no confident answer"))
    .with_goto_parent(["escalate"]))
```

The subgraph finishes and projects its output channels as usual, then the parent
continues at `escalate` rather than following the subgraph node's declared edges.
The parent validates the target, because it is the only side that knows its own
nodes.

## Reliability and Cost Controls

Each of these is off by default.

### Per-node retry

A transient failure — a rate limit, a dropped connection — otherwise ends the run.

```rust
use adk_graph::retry::{RetryOn, RetryPolicy};
use std::time::Duration;

let graph = graph.with_node_retry(
    "call_model",
    RetryPolicy::new(3)
        .with_initial_delay(Duration::from_millis(500))
        .with_max_delay(Duration::from_secs(8))
        .with_backoff_factor(2.0)
        .with_retry_on(RetryOn::Any),
);
```

The delay grows by `backoff_factor`, is capped at `max_delay / (1 + jitter)`, and
then varies by up to `jitter` of itself either way, so no delay exceeds `max_delay`.
A node with **no policy runs once**, so retry stays opt-in. A policy from
`RetryPolicy::default()` allows ten attempts with full jitter: its nine sleeps
total about 151 seconds on average and at most about 302 — lower `max_attempts`
where a caller is waiting on the answer.

An interrupt is never retried, whatever `retry_on` says: a pause is not a failure.
The attempt count is checkpointed, so a resumed run continues the budget rather
than restarting it.

A failure the node's error handler does not recover ends the step's retries: a
sibling sleeping before its next attempt stops waiting, so the run reports the
failure without waiting for the longest retry chain. An agent node's
`GraphError::AgentFailed` carries the model's `AdkError`, so a `RetryOn::Custom`
predicate can retry on its category:

```rust
use adk_graph::error::GraphError;
use adk_graph::retry::{RetryOn, RetryPolicy};
use std::sync::Arc;

let retry_on_transient = RetryOn::Custom(Arc::new(|error: &GraphError| match error {
    GraphError::AgentFailed { source, .. } => source.is_retryable(),
    _ => false,
}));
let graph = graph.with_node_retry("call_model", RetryPolicy::new(3).with_retry_on(retry_on_transient));
```

### Bounding concurrency

A wide fan-out dispatches its whole frontier at once, which can exhaust a
connection pool or trip a provider rate limit.

```rust
let graph = graph.with_max_concurrency(4);
```

Nodes beyond the cap wait for a slot. The admission order is the frontier sorted by
name, so it does not depend on timing. Once a node of the step fails without
recovery, a node still waiting for a slot does not start, so its side effects do
not run for a step that failed; it runs when the step resumes. Imperative child
invocations are outside this budget, because a parent awaits its children while
holding its own slot.

### Per-node timeouts

A `TimeoutPolicy` caps a single attempt and, with `idle_timeout`, how long a node
may go without reporting progress. Exceeding either gives
`GraphError::NodeTimedOut`, which a retry policy may then act on.

### Invoking a node directly

When the number of sub-tasks comes from state rather than from the graph's shape, a
node can invoke another node itself:

```rust
use adk_graph::child::RunNodeOptions;

let output = ctx
    .run_node_with("reviewer", json!({ "aspect": aspect }), RunNodeOptions::with_run_id(aspect))
    .await?;
```

The target needs no edge. Each completed child is recorded under
`<parent>@<step>/<child>@<run_id>` while the parent's step runs:

| Parent | Children |
|--------|----------|
| Retried by its retry policy | Those that finished are served from the record; the rest run |
| Resumed after a pause or a failed step | Those that finished are served from the record; the rest run |
| Re-entered by a loop in a later step | All run again, because the record is dropped once the step completes |
| Calls the same child under the same run id while that call runs | The second call waits for the first and is served its output, so concurrent calls run the child once |

The default run id counts calls to that child within one attempt of the parent, so
pass your own when the parent's order of calls can change between attempts. A child
with a policy set by `with_node_retry` is retried under it; the graph's default
policy does not apply to children, because the parent's own policy retries the
parent.

### Node caching

`cache_policy` on a node keys its result by node name and current state, with an
optional TTL, so an unchanged input skips the work. Requires the `node-cache`
feature; a Redis-backed store is available behind `redis-cache`.

The key is computed from the state at the start of the super-step, and a hit's
cached updates are applied with the step's other updates, so a hit is
indistinguishable from the node running: siblings in the same step never see it.
The in-memory store belongs to the compiled graph, so every run of that graph
shares it.

### Delta checkpoints

The `delta-checkpoint` feature stores the difference between super-steps rather than the whole
state, which matters when state is large and steps are many.

### Time travel

With the `time-travel` feature, `graph.time_travel(thread_id)?` returns a handle
over a thread's checkpoint history: list the steps, read the state at one,
`fork_at` a checkpoint to branch a new thread from it, or `fork` a checkpoint by id
with edited state. See [Graph Checkpointing](graph-checkpointing.md#forking-with-edits). The call returns `Result`
because every operation reads checkpoints, so a graph with no checkpointer reports
`GraphError::CheckpointError` rather than panicking.

### Graph-wide defaults

Repeating the same retry across twenty nodes is easy to get wrong by omission.

```rust
use adk_graph::graph::NodeDefaults;

let graph = graph
    .with_node_defaults(NodeDefaults::new().with_retry(RetryPolicy::new(3)))
    .with_node_retry("critical", RetryPolicy::new(10));
```

A per-node value always wins. `NodeDefaults` also carries a timeout and a failure
handler.

### Recovering from a node failure

Once a node's retry budget is spent, a handler may record what happened and name a
recovery node instead of ending the run:

```rust
let graph = graph.with_node_error_handler("charge", |node, error, _state| {
    Ok(NodeOutput::new()
        .with_update("status", json!(format!("{node} failed: {error}")))
        .with_goto(["compensate"]))
});
```

Returning `Err` ends the run as before. An interrupt never reaches a handler,
because a pause is not a failure.

### Bounding checkpoint growth

A thread accumulates one checkpoint per super-step. A run that lives for days
therefore grows without bound, which costs storage and slows `list`.

```rust
use adk_graph::checkpoint::RetentionPolicy;
use std::time::Duration;

let graph = graph
    .with_checkpoint_retention(
        RetentionPolicy::keep_last(50).with_max_age(Duration::from_secs(7 * 24 * 3600)),
    );
```

Pruning happens after each save, so the cost stays proportional to the run and no
external job is needed. **A checkpoint a resume still needs is never discarded**,
whatever the policy says: the newest, which a resume loads (`keep_last(0)` is raised
to one, and a thread whose every checkpoint is past the age limit keeps one); each
pause no run has resumed, whose ID a caller holds; and each effect-log entry.
Resuming from an ID retention has removed fails before any node runs. See
[Graph Checkpointing](graph-checkpointing.md#retention-and-deletion) for pins,
on-demand sweeps and whole-thread deletion.

Off by default, so an existing thread keeps its whole history and time travel can
still reach every step. Set a policy when a thread is long-lived and you do not
need to rewind far.

### Rejecting undeclared channels

A channel the schema does not declare takes the overwrite reducer, because that is
the fallback for an unknown name. A graph that declared a list channel and then
wrote a near-miss name keeps only the last value and reports nothing.

```rust
let graph = graph.with_strict_channels();
```

A node writing an undeclared channel then fails the run with
`GraphError::UndeclaredChannel`, naming the node and the channel. Off by default,
and inert when a graph declares no channels at all.

## ADK Integration

GraphAgent implements the ADK `Agent` trait, so it works with:

- **Runner**: Use with `adk-runner` for standard execution
- **Callbacks**: Full support for before/after callbacks
- **Sessions**: Works with `adk-session` for conversation history
- **Streaming**: Returns ADK `EventStream`

```rust
use adk_runner::Runner;

let graph_agent = GraphAgent::builder("workflow")
    .before_agent_callback(|ctx| async move {
        println!("Starting graph execution for session: {}", ctx.session_id());
        Ok(())
    })
    .after_agent_callback(|ctx, event| async move {
        if let Some(content) = event.content() {
            println!("Graph completed with content");
        }
        Ok(())
    })
    // ... graph definition
    .build()?;

// GraphAgent implements Agent trait - use with Launcher or Runner
// See adk-runner README for Runner configuration
```

### Turns on a Checkpointed Thread

Each `Agent::run` call is one turn on the session's thread. The thread id is
`adk_graph::agent::session_thread_id(app_name, user_id, session_id)`: the three parts
joined with `:`, with `%` and `:` percent-encoded inside each, so two users who choose
the same session id never share checkpoints. `NodeTool` runs each call on its own
thread, `adk_graph::agent::tool_call_thread_id(app_name, user_id, session_id, function_call_id)`,
so a second call runs the graph again, and the same call dispatched again — a held call
resuming — continues its own run. With a checkpointer configured:

| Thread's latest checkpoint | What the turn does |
|----------------------------|--------------------|
| None | Runs the graph from its entry nodes |
| Paused (non-empty frontier) | Resumes the paused run, with the turn's input merged into its state |
| Finished (empty frontier) | Runs the graph again from its entry nodes, starting from the previous turn's final state with the turn's input merged on top |

The recursion limit applies to each turn separately. `GraphAgent::invoke` and
`CompiledGraph::invoke` keep the direct-graph behaviour: re-invoking a finished
thread returns its final state without running anything.

A turn that resumes a paused node is that node's answer: the node reads the turn's
text with `ctx.resume_value()`, or the value `GraphAgentBuilder::resume_mapper`
returns. A turn whose step paused in several nodes yields one event per pause, each
carrying its `GraphInterruptPayload` and, for a tool-confirmation pause,
`actions.tool_confirmation`, so a caller can answer every request before the next
turn.

## Examples

Validated graph examples in this repository:

```bash
cargo run --manifest-path examples/tier_examples/standard/Cargo.toml --bin 11-standard-graph
cargo run --manifest-path examples/tier_examples/standard/Cargo.toml --bin 12-standard-sequential
cargo run --manifest-path examples/competitive_graph_resume/Cargo.toml
# Streaming node events, session state in templates, failed steps, retries and pauses
cargo run --manifest-path examples/graph_runtime/Cargo.toml -- --checkpointer sqlite
```

The full graph gallery with real LLM integration lives in [adk-playground](https://github.com/zavora-ai/adk-playground).

## Comparison with LangGraph

| Feature | LangGraph | adk-graph |
|---------|-----------|-----------|
| State management | TypedDict + reducers | `StateSchema` + reducers |
| Execution model | Pregel super-steps | Pregel super-steps |
| Checkpointing | Memory, SQLite, Postgres | Memory, SQLite, PostgreSQL, Redis, MongoDB, Neo4j, Firestore |
| Human-in-the-loop | `interrupt_before`/`after` | `interrupt_before`/`after` + dynamic |
| Streaming | Several modes | `Values`, `Updates`, `Messages`, `Custom`, `Debug` |
| Cycles | Native | Native |
| Type safety | Python typing | Rust type system |
| LLM integration | LangChain | `AgentNode` + ADK agents |
| Routing from a node | `Command(goto=...)` | `NodeOutput::with_goto`, `AgentNode::with_goto_mapper` |
| Fan-out sized by state | `Send("node", input)` | `ctx.run_node_with(name, input, options)` |
| Per-node retry | `RetryPolicy` | `RetryPolicy` with capped backoff and jitter |
| Concurrency cap | `max_concurrency` in config | `with_max_concurrency` on the graph |
| Node caching | `cache_policy` | `cache_policy` (`node-cache` feature) |
| Deferred join | `defer=True` | Automatic for multiple direct predecessors, plus an *n*-of-*m* quorum |
| Subgraph as a node | `add_node("sub", compiled)` | `SubgraphNode`, with channel mapping checked when the parent compiles |
| Subgraph to parent hop | `Command(graph=Command.PARENT)` | `NodeOutput::with_goto_parent` |
| Graph-wide node defaults | `set_node_defaults` | `with_node_defaults`, plus `default_timeout` |
| Node failure handlers | `error_handler` | `with_node_error_handler`, run once the retry budget is spent |

`run_node_with` returns the child's result inline and records it, so a resumed run
does not pay for a completed child again, whereas `Send` hands work to the scheduler
and collects it through a reducer.

---

**Previous**: [← Multi-Agent Systems](./multi-agent.md) | **Next**: [Realtime Agents →](./realtime-agents.md)
