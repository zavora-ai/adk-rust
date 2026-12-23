# LlmAgent

The `LlmAgent` is the core agent type in ADK-Rust that uses a Large Language Model for reasoning and decision-making.

## Quick Start

Create a new project:

```bash
cargo new llm_agent
cd llm_agent
```

Add dependencies to `Cargo.toml`:

```toml
[dependencies]
adk-rust = "3.1.0"
tokio = { version = "1.40", features = ["full"] }
dotenvy = "0.15"
serde_json = "1.0"
```

Create `.env` with your API key:

```bash
echo 'GOOGLE_API_KEY=your-api-key' > .env
```

Replace `src/main.rs`:

```rust
use adk_rust::prelude::*;
use adk_rust::Launcher;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();

    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-helium")?;

    let agent = LlmAgentBuilder::new("my_agent")
        .instruction("You are a helpful assistant.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

Run it:

```bash
cargo run
```

### Interacting with Your Agent

`Launcher` opens a console session: it streams the agent's answer after each `You >` prompt,
and `exit` or `quit` ends it.

```
  ADK-Rust — my_agent
  Type a message to chat. Type 'exit' to quit.

You > Hello! What can you help me with?
I can assist you with answering questions, writing, brainstorming, and solving problems.
Just let me know what you need help with today!

You > exit

Goodbye.
```

---

## Shaping Agent Behavior with Instructions

The `instruction()` method defines your agent's personality and behavior. It is the **system prompt**: `LlmAgent` sends it as a `system`-role content at the start of every request, and each provider places it in its native system prompt:

```rust
let model = Arc::new(model);

// A formal business assistant
let formal_agent = LlmAgentBuilder::new("formal_assistant")
    .instruction("You are a professional business consultant. \
                 Use formal language. Be concise and data-driven.")
    .model(model.clone())
    .build()?;

// A friendly coding tutor
let tutor_agent = LlmAgentBuilder::new("code_tutor")
    .instruction("You are a friendly coding tutor for beginners. \
                 Explain concepts simply. Use examples. \
                 Encourage questions. Never make the user feel bad for not knowing.")
    .model(model.clone())
    .build()?;

// A creative storyteller
let story_agent = LlmAgentBuilder::new("storyteller")
    .instruction("You are a creative storyteller. \
                 Craft engaging narratives with vivid descriptions. \
                 Use plot twists and memorable characters.")
    .model(model.clone())
    .build()?;
```

### Example Outputs

**User prompt:** "What is Rust?"

**Formal Business Assistant:**
```
Rust is a systems programming language focused on performance, memory safety, 
and concurrency. Key metrics: 0 runtime overhead, 0 garbage collection. 
Adoption growing 30% YoY in enterprise. Recommended for performance-critical 
applications where reliability is paramount.
```

**Friendly Coding Tutor:**
```
Great question! 🎉 Rust is a programming language that helps you write fast 
and safe code. Think of it like a helpful friend who stops you from making 
mistakes before they happen!

Here's a simple example:
  let name = "Alice";  // This creates a variable

What makes Rust special is that it catches bugs at compile time, not when 
your program is running. Pretty cool, right? Want me to explain more?
```

**Creative Storyteller:**
```
In the twilight of 2010, in a secret Mozilla laboratory, a lone developer 
named Graydon Hoare breathed life into something extraordinary—a language 
that would challenge the old gods of C and C++.

They called it Rust, named for a fungus that survives against all odds. 
Like a phoenix rising from the ashes of segmentation faults and memory 
leaks, Rust promised a new era: speed without sacrifice, power without peril.

And so, the revolution began...
```

### Instruction Templating

Instructions support variable injection using `{var}` syntax. Variables are resolved from session state at runtime:

```rust
let agent = LlmAgentBuilder::new("personalized")
    .instruction("You are helping {user_name}. Their role is {user_role}. \
                 Tailor your responses to their expertise level.")
    .model(Arc::new(model))
    .build()?;
```

**Step-by-step guide to use templating:**

1. **Create the agent** with template variables in the instruction
2. **Set up Runner and SessionService** to manage state
3. **Create session with state variables** that match your template
4. **Run the agent** - templates get replaced automatically

Here's a complete working example:

```rust
use adk_rust::prelude::*;
use adk_rust::{EventTextDeltas, SessionId, UserId};
use adk_rust::session::{CreateRequest, SessionService};
use adk_rust::futures::StreamExt;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-helium")?;

    // 1. Agent with templated instruction
    let agent = LlmAgentBuilder::new("personalized")
        .instruction("You are helping {user_name}. Their role is {user_role}. \
                     Tailor your responses to their expertise level.")
        .model(Arc::new(model))
        .build()?;

    // 2. Create session service and runner
    let session_service = Arc::new(InMemorySessionService::new());
    let runner = Runner::builder()
        .app_name("templating_demo")
        .agent(Arc::new(agent))
        .session_service(session_service.clone())
        .build()?;

    // 3. Create session with state variables
    let mut state = HashMap::new();
    state.insert("user_name".to_string(), json!("Alice"));
    state.insert("user_role".to_string(), json!("Senior Developer"));

    let session = session_service.create(CreateRequest {
        app_name: "templating_demo".to_string(),
        user_id: "user123".to_string(),
        session_id: None,
        state,
    }).await?;

    // 4. Run the agent - instruction becomes:
    // "You are helping Alice. Their role is Senior Developer..."
    let mut response_stream = runner.run(
        UserId::new("user123")?,
        SessionId::new(session.id())?,
        Content::new("user").with_text("Explain async/await in Rust"),
    ).await?;

    // Print the response. Streamed deltas end with a snapshot of the whole answer;
    // EventTextDeltas turns that snapshot into the text not yet printed.
    let mut text_deltas = EventTextDeltas::default();
    while let Some(event) = response_stream.next().await {
        let event = event?;
        let event = text_deltas.push(&event);
        if let Some(content) = event.content() {
            for part in &content.parts {
                if let Part::Text { text } = part {
                    print!("{text}");
                }
            }
        }
    }
    println!();

    Ok(())
}
```

**Template Variable Types:**

| Pattern | Example | Source |
|---------|---------|--------|
| `{var}` | `{user_name}` | Session state |
| `{prefix:var}` | `{user:name}`, `{app:config}` | Prefixed state |
| `{var?}` | `{user_name?}` | Optional (empty if missing) |
| `{artifact.file}` | `{artifact.resume.pdf}` | Artifact content |

A required `{var}` that is missing from state fails the turn with an `InvalidInput` error, code
`agent.instruction.state_missing`, whose message begins `State variable 'var' not found`; use
`{var?}` when the value may be absent.

Text that is not a placeholder stays as written, so an instruction can quote code:

| Text | Sent to the model |
|------|-------------------|
| `${HOME}`, `` `${name}` `` | Unchanged — a brace after `$` opens no placeholder |
| `\{name}` | Unchanged — a brace after `\` opens no placeholder |
| `{{name}}`, `{{ name }}` | Unchanged — doubled braces open no placeholder |
| `{"key": 1}`, `{1}` | Unchanged — the content is not a variable name |

The escapes reach the model as written, backslash and doubled braces included. Text you do not
control, such as a skill file that quotes a tool call as `set_target {window_id}`, has no
escapes, so `instruction()` reads `{window_id}` as a placeholder. Send it with
`static_instruction`, which reads no placeholders:

```rust
use adk_rust::prelude::*;
use adk_rust::Launcher;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();

    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-helium")?;
    let skill = std::fs::read_to_string("skills/blender-direct/SKILL.md")?;

    let agent = LlmAgentBuilder::new("trainer")
        // Sent as written: `{window_id}` in the skill stays `{window_id}`.
        .static_instruction(skill)
        // Templated: `{learner_name?}` reads session state.
        .instruction("Teach at the learner's pace. The learner is {learner_name?}.")
        .model(Arc::new(model))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

The agent sends its instructions as `system` contents in this order:

| Order | Source | Templated |
|-------|--------|-----------|
| 1 | `static_instruction` | No |
| 2 | `global_instruction`, or `global_instruction_provider` | The template is; a provider's text is not |
| 3 | `instruction`, or `instruction_provider` | The template is; a provider's text is not |

`static_instruction` is the same in every request, so it stays in a provider's prompt cache. A
skill selected by `with_skills` is added to the user message, not the instruction, and is not
templated either. `CodeActAgentBuilder::static_instruction` places the text after any selected
skill and before the global instruction.

**Output Example:**

Template: `"You are helping {user_name}. Their role is {user_role}."`  
Becomes: `"You are helping Alice. Their role is Senior Developer."`

The agent will then respond with personalized content based on the user's name and expertise level!

---

## Adding Tools

Tools give your agent abilities beyond conversation—they can fetch data, perform calculations, search the web, or call external APIs. The LLM decides when to use a tool based on the user's request.

### How Tools Work

1. **Agent receives user message** → "What's the weather in Tokyo?"
2. **LLM decides to call tool** → Selects `get_weather` with `{"city": "Tokyo"}`
3. **Tool executes** → Returns `{"temperature": "22°C", "condition": "sunny"}`
4. **LLM formats response** → "The weather in Tokyo is sunny at 22°C."

### Creating a Tool with FunctionTool

`FunctionTool` is the simplest way to create a tool—wrap any async Rust function and the LLM can call it. You provide a name, description, and handler function that receives JSON arguments and returns a JSON result.

```rust
let weather_tool = FunctionTool::new(
    "get_weather",                              // Tool name (used by LLM)
    "Get the current weather for a city",       // Description (helps LLM decide when to use it)
    |_ctx, args| async move {                   // Handler function
        let city = args.get("city")             // Extract arguments from JSON
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        Ok(json!({ "city": city, "temperature": "22°C" }))  // Return JSON result
    },
);
```
A `FunctionTool` built with `new` alone declares no parameters, so the examples on this page
name them in the description. To declare them, and have each call's arguments checked against
them, add `.with_parameters_schema::<Args>()` with a `schemars::JsonSchema` type; see
[Function Tools](../tools/function-tools.md).

Provider-native tools, such as `GoogleSearchTool`, can be mixed with `FunctionTool` instances in the same agent. ADK forwards the native tool declarations to the provider and executes the function tools locally. See [Built-in Tools](../tools/built-in-tools.md).

### Build a Multi-Tool Agent

Create a new project:

```bash
cargo new tool_agent
cd tool_agent
```

Add dependencies to `Cargo.toml`:

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["tools"] }
tokio = { version = "1.40", features = ["full"] }
dotenvy = "0.15"
serde_json = "1.0"
```

Create `.env`:

```bash
echo 'GOOGLE_API_KEY=your-api-key' > .env
```

Replace `src/main.rs` with an agent that has two tools:

```rust
use adk_rust::prelude::*;
use adk_rust::Launcher;
use serde_json::json;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-helium")?;

    // Tool 1: Weather lookup
    let weather_tool = FunctionTool::new(
        "get_weather",
        "Get the current weather for a city. Parameters: city (string)",
        |_ctx, args| async move {
            let city = args.get("city").and_then(|v| v.as_str()).unwrap_or("unknown");
            Ok(json!({ "city": city, "temperature": "22°C", "condition": "sunny" }))
        },
    );

    // Tool 2: Calculator
    let calculator = FunctionTool::new(
        "calculate",
        "Perform arithmetic. Parameters: a (number), b (number), operation (add/subtract/multiply/divide)",
        |_ctx, args| async move {
            let a = args.get("a").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let b = args.get("b").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let op = args.get("operation").and_then(|v| v.as_str()).unwrap_or("add");
            let result = match op {
                "add" => a + b,
                "subtract" => a - b,
                "multiply" => a * b,
                "divide" => if b != 0.0 { a / b } else { 0.0 },
                _ => 0.0,
            };
            Ok(json!({ "result": result }))
        },
    );

    // Build agent with weather and calculator tools
    let agent = LlmAgentBuilder::new("multi_tool_agent")
        .instruction("You are a helpful assistant. Use tools when needed: \
                     - get_weather for weather questions \
                     - calculate for math")
        .model(Arc::new(model))
        .tool(Arc::new(weather_tool))
        .tool(Arc::new(calculator))
        .build()?;

    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

Run your agent:

```bash
cargo run
```

### Example Interaction

The launcher prints each tool call as `[tool] name(args)` before the answer:

```
You > What's 15% of 250? Use the calculator.

[tool] calculate({"a":0.15,"b":250,"operation":"multiply"})15% of 250 is **37.5**.

You > What's the weather in Tokyo?

[tool] get_weather({"city":"Tokyo"})The current weather in Tokyo is sunny with a temperature of 22°C.
```

---

## Structured Output with JSON Schema

For applications that need structured data, use `output_schema()`. This program extracts
entities from one sentence and deserializes the validated answer:

```rust
use adk_rust::agent::extract_typed;
use adk_rust::futures::StreamExt;
use adk_rust::prelude::*;
use adk_rust::session::{CreateRequest, SessionService};
use adk_rust::{SessionId, UserId};
use serde_json::json;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-helium")?;

    let extractor = LlmAgentBuilder::new("entity_extractor")
        .instruction("Extract entities from the given text.")
        .model(Arc::new(model))
        .output_schema(json!({
            "type": "object",
            "properties": {
                "people": {
                    "type": "array",
                    "items": { "type": "string" }
                },
                "locations": {
                    "type": "array",
                    "items": { "type": "string" }
                },
                "dates": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            },
            "required": ["people", "locations", "dates"]
        }))
        .output_key("entities") // the validated JSON is also saved to state["entities"]
        .build()?;

    let sessions = Arc::new(InMemorySessionService::new());
    let runner = Runner::builder()
        .app_name("extractor")
        .agent(Arc::new(extractor))
        .session_service(sessions.clone())
        .build()?;
    let session = sessions
        .create(CreateRequest {
            app_name: "extractor".to_string(),
            user_id: "user".to_string(),
            session_id: None,
            state: Default::default(),
        })
        .await?;

    let mut stream = runner
        .run(
            UserId::new("user")?,
            SessionId::new(session.id())?,
            Content::new("user").with_text("John met Sarah in Paris on December 25th"),
        )
        .await?;
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event?);
    }

    let entities: serde_json::Value = extract_typed(&events)?;
    println!("{entities:#}");
    Ok(())
}
```

### How Providers Enforce the Schema

`output_schema` reaches the provider as `GenerateContentConfig::response_schema`.
What the provider does with it differs, and the agent validates the result either
way:

| Provider | Native enforcement |
|----------|--------------------|
| Gemini | The schema, sent as the response schema in the same OpenAPI subset as tool parameters: the Gemini `SchemaAdapter` strips `additionalProperties`, `$schema` and the other keywords Gemini rejects with HTTP 400 |
| OpenAI and OpenAI-compatible | Full schema, sent as a strict `json_schema` response format |
| OpenRouter | Full schema |
| Ollama | Full schema, sent as the request's `format` |
| DeepSeek | JSON **syntax** only — DeepSeek's JSON Output mode has no `json_schema` variant, so the schema is enforced by the agent's validation |
| Anthropic, Groq, Bedrock | None — the agent's instruction and validation enforce it |

Whatever the provider does, the agent adds the schema to the request as a `system`
instruction and validates the reply. A reply that fails validation is answered with a
correction prompt, up to `output_max_retries` times (default 3), so a non-conforming
answer costs a retry rather than returning bad data. Use `output_type::<T>()` to derive
the schema from a type that implements `schemars::JsonSchema`, and
`adk_rust::agent::extract_typed::<T>(&events)` to deserialize the validated answer.

A reply wrapped in one Markdown code fence (```` ```json ... ``` ````), which models
sometimes produce when tools are configured beside the schema, is unwrapped before
validation. `output_key` then stores the JSON without the fence, and `extract_typed`
unwraps it the same way.

### Model Turns Without an Answer

A model turn that ends with no tool call and no answer — no parts, only thinking, or only
whitespace — fails the run with a `Model` error coded `model.empty_response` instead of
finishing silently; its `details.metadata.finish_reason` names the provider's finish reason.
`output_key` is not written. The run is not retried automatically: retry the run, or check the
model's output limit and safety settings. A response a `before_model_callback` returned in place
of the model is not checked.

### Replacing a Streamed Response

An `after_model_callback` that returns a new `LlmResponse` replaces the chunk's content and
metadata, but the chunk keeps its place in the stream: `partial` and `turn_complete` stay set
when the original had them, and `finish_reason` and `usage_metadata` carry over unless the
replacement sets them. A callback that returns `LlmResponse { content, ..Default::default() }`
for each streamed delta therefore still produces one persisted event per response, with its
usage. A stream that ends on a partial chunk gets one closing event with the whole response,
so the session keeps it.

> **Note:** DeepSeek requires the word "json" to appear in the prompt whenever JSON
> Output is on, otherwise the API can return empty content. The adapter adds that
> mention itself when your prompt does not already contain it.

### JSON Output Example

The program above prints:

```json
{
  "dates": [
    "December 25th"
  ],
  "locations": [
    "Paris"
  ],
  "people": [
    "John",
    "Sarah"
  ]
}
```

---

## Advanced Features

### Include Contents

Control conversation history visibility:

```rust
use adk_rust::IncludeContents;

// Full history (default)
.include_contents(IncludeContents::Default)

// Stateless - sees only its instructions plus the current user turn
.include_contents(IncludeContents::None)
```

A stateless agent's run that resumes a held call begins its turn at the message that led to
the call, so the model sees the call its result answers. A call still waiting for a decision
does not widen the turn: every other run sends the current user turn alone.

### Output Key

Save agent responses to session state:

```rust
.output_key("summary")  // Response saved to state["summary"]
```

`state["summary"]` holds the text of the agent's final answer: the last model turn, the one
without tool calls. Text the model writes beside a tool call in an earlier turn is not
included, and each run replaces the value. When a `before_agent` callback answers for the
agent, its content is the answer stored. Structured output (`output_schema`) is stored as
the JSON it validated as.

### Dynamic Instructions

Compute instructions at runtime. A provider replaces `instruction()`, and its result is sent
as written, without `{var}` substitution:

```rust
.instruction_provider(Box::new(|ctx| {
    Box::pin(async move {
        let user_id = ctx.user_id();
        Ok(format!("You are assisting user {user_id}."))
    })
}))
```

### Callbacks

Intercept agent behavior. See [Callbacks](../callbacks/callbacks.md) for every callback type:

```rust
.before_model_callback(Box::new(|_ctx, request| {
    Box::pin(async move {
        println!("About to call the model with {} contents", request.contents.len());
        Ok(BeforeModelResult::Continue(request))
    })
}))
```

---

## Builder Reference

Every `LlmAgentBuilder` method. Methods marked with a feature exist, or take effect, only with that
`adk-agent` feature; `adk-rust`'s `standard` tier turns on `guardrails`, `enhanced-plugins` and
`skills`.

| Method | Description |
|--------|-------------|
| `new(name)` | Creates builder with agent name |
| `model(Arc<dyn Llm>)` | Sets the LLM (required) |
| `description(text)` | Agent description |
| `instruction(text)` | System prompt, with `{var}` templating |
| `static_instruction(text)` | System prompt sent as written, before the global instruction; no templating |
| `instruction_provider(provider)` | Computes the system prompt per request; sent as written, without templating |
| `global_instruction(text)` | Instruction sent before `instruction`, for this agent only |
| `global_instruction_provider(provider)` | Computes the global instruction per request |
| `with_skills(index)` | Injects the best-matching skill of a `SkillIndex` into each user message (`skills`; see [Agent Skills](../skills/agent-skills.md)) |
| `with_skills_from_root(root)`, `with_auto_skills()` | Loads the skill index from `root`, or from `.` (`skills`) |
| `with_skill_policy(SelectionPolicy)` | Skill selection (`skills`; default: the top skill scoring at least 1.0) |
| `with_skill_budget(chars)` | Cuts an injected skill body at `chars` characters (`skills`; default: 2,000) |
| `sub_agent(Arc<dyn Agent>)` | Adds a transfer target (see [Multi-Agent Systems](multi-agent.md)) |
| `disallow_transfer_to_parent(bool)`, `disallow_transfer_to_peers(bool)` | Removes the parent, or the parent's other sub-agents, from the transfer targets; the runner refuses such a transfer (see [Transfer Restrictions](multi-agent.md#transfer-restrictions)) |
| `tool(Arc<dyn Tool>)` | Adds a static tool |
| `toolset(Arc<dyn Toolset>)` | Adds a dynamic toolset resolved per invocation |
| `strict_toolsets(bool)` | Fails the turn when a toolset cannot resolve its tools (default: skip it) |
| `input_schema(json)` | Records a JSON Schema for the agent's input; `LlmAgent` does not check messages against it |
| `output_schema(json)` | JSON schema for structured output |
| `output_type::<T>()` | Derives `output_schema` from a `schemars::JsonSchema` type |
| `output_max_retries(n)` | Correction retries after a reply fails the schema (default: 3) |
| `output_key(key)` | Saves response to state |
| `include_contents(mode)` | History visibility |
| `generate_content_config(GenerateContentConfig)` | Default generation settings for every request, merged with the request's own |
| `temperature(f32)`, `top_p(f32)`, `top_k(i32)`, `max_output_tokens(i32)` | Set one field of the default `GenerateContentConfig`; Gemini Helium and Gemini 4 refuse the three sampling fields |
| `max_iterations(n)` | Maximum LLM round-trips (default: 100) |
| `history_processor(processor)` | Rewrites the agent's history before each model request; the turn continues from the result (see [History Processors](../callbacks/callbacks.md#history-processors)) |
| `before_callback(callback)`, `after_callback(callback)` | Agent callbacks, around the agent's run (see [Agent Callbacks](../callbacks/callbacks.md#agent-callbacks)) |
| `before_model_callback(callback)`, `after_model_callback(callback)` | Model callbacks, around each model request (see [Model Callbacks](../callbacks/callbacks.md#model-callbacks)) |
| `before_tool_callback(callback)`, `after_tool_callback(callback)` | Tool callbacks, around each tool call (see [Tool Callbacks](../callbacks/callbacks.md#tool-callbacks)) |
| `after_tool_callback_full(callback)` | V2 rich after-tool callback with tool, args, and response |
| `on_tool_error(callback)` | Register fallback handler for tool failures |
| `tool_timeout(Duration)` | Per-call tool timeout (default: 5 minutes) |
| `tool_confirmation_policy(ToolConfirmationPolicy)` | Sets which calls are held for approval: `Never` (default), `Always`, or `PerTool(names)` (see [Tool Authorization](../security/tool-authorization.md#tool-confirmation-policy)) |
| `require_tool_confirmation(name)` | Holds calls to the tool for approval (see [Tool Authorization](../security/tool-authorization.md)) |
| `require_tool_confirmation_for_all()` | Holds every call for approval (`ToolConfirmationPolicy::Always`) |
| `tool_execution_strategy(strategy)` | Tool dispatch mode: `Sequential`, `Parallel`, or `Auto` |
| `parallelize_agent_delegations(bool)` | Overlap consecutive agent-delegation calls without parallelizing ordinary tools |
| `default_retry_budget(RetryBudget)` | Retry failed read-only and idempotent tools up to N times with exponential backoff |
| `tool_retry_budget(name, RetryBudget)` | Per-tool retry override |
| `circuit_breaker_threshold(u32)` | Disable tool after N consecutive failures |
| `expose_tool_error_messages(bool)` | Send every tool and tool-callback error message to the model (default: component, category, and code, plus the message of a rejection) |
| `input_guardrails(GuardrailSet)` | Screens each user message before it is saved, [except in graphs](graph-agents.md#which-guardrails-see-the-users-message) (`guardrails`; see [Guardrails](../security/guardrails.md#integration-with-agents)) |
| `output_guardrails(GuardrailSet)` | Screens each model turn before the client or the session sees it (`guardrails`) |
| `tool_guardrails(ToolGuardrailSet)` | Screens each tool call's arguments and result (`guardrails`; see [Tool Guardrails](../security/guardrails.md#tool-guardrails)) |
| `enhanced_plugin(plugin)`, `enhanced_plugins(plugins)` | Plugins that inspect and change tool calls, tool results, model requests and responses (`enhanced-plugins`; see [Enhanced plugins](../core/plugins.md#enhanced-plugins)) |
| `sandbox_config(SandboxConfig)` | Attaches a workspace configuration that a `SandboxRunner` provisions; it adds no tools itself (`sandbox`) |
| `build()` | Creates the agent |

### Iteration Control

The `max_iterations()` method limits how many LLM round-trips an agent can make before stopping. This is useful for:
- Preventing runaway tool-calling loops
- Controlling costs in production
- Setting reasonable bounds for complex tasks

```rust
let agent = LlmAgentBuilder::new("bounded_agent")
    .model(Arc::new(model))
    .instruction("You are a helpful assistant.")
    .tool(Arc::new(my_tool))
    .max_iterations(10)  // Stop after 10 LLM calls
    .build()?;
```

The default is 100 iterations, which is sufficient for most use cases. Lower values (5-20) are recommended for simple Q&A agents, while higher values may be needed for complex multi-step reasoning tasks.

### Steering a Running Agent

A long tool loop can run for minutes. `Runner::steer` lets a user correct it while it runs
("skip the tests, just fix the build") instead of waiting for the turn to end. The runner
screens the message as it screens the run's own message and queues it on the run; see
[Runner: Steering a Running Agent](../core/runner.md#steering-a-running-agent) for the call, the
receipt and its outcomes.

The agent takes the queued messages at a safe point of its loop: after a tool step's results
are in its history and the toolsets are resolved again, and before the next model request is
built. For each message it yields a user-authored event carrying an
`EventActions::steering` marker, which the runner saves, and adds the message to its history, so
the next request, its history processors and its `before_model` callbacks see it after the
step's tool results.

| Rule | Effect |
|------|--------|
| A turn that ends with a direct answer | Takes no message; the run ends and returns what is queued |
| The checks before a model call fail | Cancellation, a freeze or `max_iterations` end the run before the safe point, so the message is returned, not saved |
| Later agents and turns | The saved event is a user turn in their history, in the order it was said |
| The run's own message | Stays where it is; an agent never stands it in for a steering message |
| `SequentialAgent`, `LoopAgent`, transfer targets | Share the run's queue, so the agent running at the next safe point takes the message |
| `ParallelAgent` branches | Take none; the message waits for the first safe point after the join |
| Agent tools and graph nodes | Run their own conversation and take none |

`CodeActAgent` takes steering messages the same way, after a script turn hands control back and
before its next model request.

```rust
use adk_core::{AdkIdentity, Content, SteerOutcome};
use adk_runner::Runner;
use futures::StreamExt;

/// Sends a correction to the running turn, or as the next turn when no turn takes it.
async fn correct(runner: &Runner, identity: &AdkIdentity, text: &str) -> adk_core::Result<()> {
    let message = Content::new("user").with_text(text);
    let returned = match runner.steer(identity, message.clone()).await {
        Ok(receipt) => match receipt.outcome().await? {
            SteerOutcome::Delivered { .. } => return Ok(()),
            SteerOutcome::Returned(sent) => sent,
        },
        // No run is in flight for this session.
        Err(error) if error.is_not_found() => message,
        Err(error) => return Err(error),
    };
    let mut next_turn =
        runner.run(identity.user_id.clone(), identity.session_id.clone(), returned).await?;
    while let Some(event) = next_turn.next().await {
        event?;
    }
    Ok(())
}
```

---

## Dynamic Toolsets

For tools that depend on invocation context (e.g., per-user browser sessions), use `.toolset()` instead of `.tool()`. Toolsets are resolved at the start of each `run()` call, and again after each round of tool calls:

```rust
use adk_browser::{BrowserSessionPool, BrowserToolset, BrowserConfig};
use adk_agent::LlmAgentBuilder;
use std::sync::Arc;

let pool = Arc::new(BrowserSessionPool::new(BrowserConfig::new(), 10));
let toolset = Arc::new(BrowserToolset::with_pool(pool));

let agent = LlmAgentBuilder::new("web_agent")
    .model(model)
    .instruction("You are a web automation assistant.")
    .toolset(toolset)  // Resolved per-user at runtime
    .build()?;
```

You can mix static `.tool()` and dynamic `.toolset()` on the same agent. Two static tools with one name fail `build()` with code `agent.duplicate_tool_name` (`adk_core::DUPLICATE_TOOL_NAME_CODE`); a name shared between a static tool and a toolset, or between two toolsets, fails the turn when the toolsets resolve.

A toolset whose `tools()` call fails, such as an MCP server that is down, is skipped for that resolution: the agent logs a `warn` naming the toolset and the error, and the model runs with the tools that did resolve. The toolset is tried again at the next resolution. Enable strict mode when the agent must not run without every toolset:

```rust
let agent = LlmAgentBuilder::new("operator")
    .model(model)
    .toolset(Arc::new(mcp_toolset))
    .strict_toolsets(true) // a failing toolset fails the turn
    .build()?;
```

Strict mode covers toolsets added with `.toolset()` and `RunConfig::runtime_toolsets`. Duplicate tool names fail the turn in both modes.

`RealtimeAgentBuilder` also supports `.toolset()` with the same semantics, so realtime voice agents get dynamic tool resolution too.

### Closing Toolsets

`Runner::close` releases what an agent tree holds: it calls `Agent::close` on the root agent,
then closes the runner's plugins. `LlmAgent::close` closes each of its toolsets through
`Toolset::close`, then its enhanced plugins, then its sub-agents. `McpToolset` stops its
server process or ends its HTTP session there, and `FilteredToolset`, `MergedToolset` and
`PrefixedToolset` forward the call; the default `Toolset::close` does nothing, so implement it
for a toolset of your own that holds a connection or a subprocess. Call `runner.close().await`
once the application stops running the agent.

### Toolset Composition

Use `FilteredToolset`, `MergedToolset`, and `PrefixedToolset` from `adk-tool` to compose complex toolset configurations:

```rust
use adk_tool::{BasicToolset, FilteredToolset, MergedToolset, PrefixedToolset, string_predicate};

// Prefix weather tools to avoid name collisions
let weather = Arc::new(PrefixedToolset::new(weather_toolset, "wx"));

// Filter utility tools to only expose search and calculate
let utils = Arc::new(FilteredToolset::new(
    utility_toolset,
    string_predicate(vec!["search".into(), "calculate".into()]),
));

// Merge into a single toolset
let composed = MergedToolset::new("all", vec![weather, utils]);

let agent = LlmAgentBuilder::new("agent")
    .model(model)
    .toolset(Arc::new(composed))
    .build()?;
```

All composition utilities work with any `Toolset` implementation including `McpToolset` and `BrowserToolset`.

## Parallel Tool Execution

When an LLM returns multiple tool calls in a single response, you can control how they're dispatched:

```rust
use adk_core::ToolExecutionStrategy;

let agent = LlmAgentBuilder::new("fast_agent")
    .model(Arc::new(model))
    .instruction("You are a research assistant. Use multiple tools in parallel.")
    // Auto requires both safety signals for concurrent inclusion
    .tool_execution_strategy(ToolExecutionStrategy::Auto)
    .tool(Arc::new(
        search_tool
            .with_read_only(true)
            .with_concurrency_safe(true),
    ))
    .tool(Arc::new(
        lookup_tool
            .with_read_only(true)
            .with_concurrency_safe(true),
    ))
    .tool(Arc::new(save_tool)) // runs alone, in the model's order
    .build()?;
```

Three strategies are available:

- `Sequential` (default) — tools execute one at a time in LLM order
- `Parallel` — all tools execute concurrently; this explicit override bypasses safety metadata, so the caller owns safety
- `Auto` — tools execute in LLM order; only a run of adjacent calls whose tools are both read-only and concurrency-safe overlaps, and every other call runs alone in its place

Results are always returned in the original LLM order regardless of strategy. A tool that fails produces a JSON error response without aborting the batch; an error from the tool confirmation handler ends the run.

The strategy is set per-agent via `LlmAgentBuilder::tool_execution_strategy()`. If not set, the default is `Sequential`.
Use `LlmAgentBuilder::parallelize_agent_delegations(true)` when only consecutive agent-delegation calls should overlap. Ordinary tools run one at a time, in the model's order.

## Tool Resilience

Configure retry budgets and circuit breakers for production agents:

```rust
use adk_core::RetryBudget;
use std::time::Duration;

let agent = LlmAgentBuilder::new("resilient_agent")
    .model(model)
    .tool(Arc::new(my_tool))
    // Retry read-only and idempotent tools up to 2 times, starting at 500ms
    .default_retry_budget(RetryBudget::new(2, Duration::from_millis(500)))
    // Override for a specific tool
    .tool_retry_budget("flaky_api", RetryBudget::new(4, Duration::from_secs(1)))
    // Disable a tool after 3 consecutive failures in one invocation
    .circuit_breaker_threshold(3)
    // Provide a fallback when a tool fails
    .on_tool_error(Box::new(|_ctx, tool, _args, error| {
        Box::pin(async move {
            tracing::warn!(tool = tool.name(), %error, "tool failed");
            Ok(None) // None = the default error response; Some(value) = use as fallback
        })
    }))
    .build()?;
```

A retry budget applies only to tools whose `effect()` is `ReadOnly` or `Idempotent`, and only after a retryable error (rate limited, unavailable, timed out). A `NonIdempotent` tool — the default for any tool not marked read-only — runs once. The delay doubles on each retry up to `RetryBudget::max_delay`, with jitter. A `NonIdempotent` call that times out is answered with `{"status": "outcome_unknown"}` rather than an error, and an `AgentTool` delegation is bounded by its own `timeout` rather than `tool_timeout`. See [Tool Effects and the Action Ledger](../tools/tool-effects.md).

### What the model is told

Every function call gets exactly one function response, which is sent to the model provider and
stored in the session. An error message can quote credentials, internal hosts, or upstream bodies,
so by default the model sees an error's component, category, and code
(`AdkError::redacted()`), not its message. A rejection — a tool that refused the call or could
not use it as made (`ErrorCategory::is_rejection`: `InvalidInput`, `Forbidden`, `NotFound`,
`Unsupported`, `Conflict`, `ResourceExhausted`) — keeps its message, cut at
`TOOL_ERROR_MESSAGE_LIMIT` (500) characters, since that message is what the model acts on:

| Outcome | Function response | Status |
|---------|-------------------|--------|
| Tool returns `Err(AdkError)` with an upstream or internal category | `{"error": "tool 'lookup_order' failed: tool.unavailable (tool.orders_db.unavailable)"}` | `failed` |
| Tool returns `Err(AdkError)` with a rejection category | `{"error": "tool 'bash' failed: tool.forbidden (harness.shell.protected): .git/hooks is a protected path"}` — the message, cut at 500 characters | `failed`; `refused` for `tool.permission_denied` |
| Error with code `adk_core::TOOL_INVALID_ARGUMENTS_CODE` (the `#[tool]` macro's argument errors) | `{"error": "tool.invalid_input: invalid arguments for 'lookup_order': missing field `id`"}` — the message tells the model what to fix | `failed` |
| Timeout | `{"error": "Tool 'slow_report' timed out after 50ms"}`; a `NonIdempotent` call gets `{"status": "outcome_unknown", ...}` | `failed`; `outcome_unknown` for a `NonIdempotent` call |
| Before-tool callback or plugin returns `Err` | `{"error": "tool 'lookup_order' was not run: a before-tool callback failed with agent.internal (agent.legacy)"}` | `not_run` |
| After-tool hook, callback, or plugin returns `Err` | `{"status": "result_withheld", "error": "tool 'charge_card' ran, but its after-tool pipeline failed with ..., so its result is withheld; do not call it again for this request."}` | `withheld` |
| The provider could not decode the model's arguments into a JSON object | `{"error": "tool 'get_weather' was not run: arguments are not valid JSON: ... Call it again with arguments that are one JSON object matching its parameters."}` — the tool does not run and the turn continues | `not_run` |

The status is the function response's `ToolResultStatus` annotation, beside the code and
category of the error behind it; see
[Tool Result Status](../tools/function-tools.md#tool-result-status).

- **Full messages**: `expose_tool_error_messages(true)` sends `component.category: message`
  instead. Enable it only when every tool's error messages are safe to send to the provider.
- **Where the message goes**: `on_tool_error` receives the full message, and
  `ToolOutcome::error` carries the structured `AdkError`. Tracing records the message when
  `RunConfig::record_payloads` is set.
- **After-tool failures**: the first failing stage ends the after-tool pipeline, since a later stage
  may be handed the unscreened result. The tool's side effect stands and its action-ledger record
  says it completed; the model is told not to repeat the call, because a new call has a new
  idempotency key.
- **Errors the model should read**: a tool returns `Ok(json!({"error": "..."}))` for a failure
  whose text is meant for the model, or an `on_tool_error` callback supplies that text.
  `McpToolset` does this for an MCP result with `isError: true`, whose text the server wrote
  for the model.

After-tool callbacks can inspect structured `ToolOutcome` metadata via `CallbackContext::tool_outcome()`:

```rust
.after_tool_callback(Box::new(|ctx| {
    Box::pin(async move {
        if let Some(outcome) = ctx.tool_outcome() {
            println!(
                "Tool '{}' {} in {:?} (attempt {})",
                outcome.tool_name,
                if outcome.success { "succeeded" } else { "failed" },
                outcome.duration,
                outcome.attempt,
            );
        }
        Ok(None)
    })
}))
```

---

## Complete Example

An agent with weather and calculator tools whose final answer is saved to session state. It needs the `tools` feature, as in [Build a Multi-Tool Agent](#build-a-multi-tool-agent):

```rust
use adk_rust::prelude::*;
use adk_rust::Launcher;
use serde_json::json;
use std::sync::Arc;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let api_key = std::env::var("GOOGLE_API_KEY")?;
    let model = GeminiModel::new(&api_key, "gemini-helium")?;

    // Weather tool
    let weather = FunctionTool::new(
        "get_weather",
        "Get weather for a city. Parameters: city (string)",
        |_ctx, args| async move {
            let city = args.get("city").and_then(|v| v.as_str()).unwrap_or("unknown");
            Ok(json!({
                "city": city,
                "temperature": "22°C",
                "humidity": "65%",
                "condition": "partly cloudy"
            }))
        },
    );

    // Calculator tool
    let calc = FunctionTool::new(
        "calculate",
        "Math operations. Parameters: expression (string like '2 + 2')",
        |_ctx, args| async move {
            let expr = args.get("expression").and_then(|v| v.as_str()).unwrap_or("0");
            Ok(json!({ "expression": expr, "result": "computed" }))
        },
    );

    // Build the full agent
    let agent = LlmAgentBuilder::new("assistant")
        .description("A helpful assistant with weather and calculation abilities")
        .instruction("You are a helpful assistant. \
                     Use the weather tool for weather questions. \
                     Use the calculator for math. \
                     Be concise and friendly.")
        .model(Arc::new(model))
        .tool(Arc::new(weather))
        .tool(Arc::new(calc))
        .output_key("last_response")
        .build()?;

    println!("Agent '{}' ready", agent.name());
    Launcher::new(Arc::new(agent)).run().await?;
    Ok(())
}
```

Try a prompt such as "How's the weather in New York?".

---

## Related

- [Workflow Agents](workflow-agents.md) - Sequential, Parallel, and Loop agents
- [Multi-Agent Systems](multi-agent.md) - Building agent hierarchies
- [Function Tools](../tools/function-tools.md) - Creating custom tools
- [Callbacks](../callbacks/callbacks.md) - Intercepting agent behavior

---

**Previous**: [Quickstart](../quickstart.md) | **Next**: [Workflow Agents →](workflow-agents.md)
