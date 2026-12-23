# Test Your Agent

`ScriptedLlm` stands in for the model in a test: it answers each model call with the next reply
you scripted and keeps every request the agent sent. The agent, its tools, the runner and the
session are the real ones, so the test covers your code without an API key, a network call or a
varying answer.

## Set up

The example needs the `tools` feature for its tool:

```toml
[dependencies]
adk-rust = { version = "3.1.0", features = ["tools"] }
anyhow = "1"
dotenvy = "0.15"
serde_json = "1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

## Pass the model in

Build the agent in a function that takes its model, so `main` passes a real one and a test passes a
script. This is a whole `src/main.rs`:

```rust
use std::sync::Arc;

use adk_rust::Launcher;
use adk_rust::prelude::*;
use serde_json::json;

fn weather_agent(model: Arc<dyn Llm>) -> adk_rust::Result<LlmAgent> {
    let get_weather = FunctionTool::new(
        "get_weather",
        "Current weather for a city. Parameters: city (string)",
        |_ctx, args| async move { Ok(json!({ "city": args["city"], "condition": "sunny" })) },
    );
    LlmAgentBuilder::new("weather")
        .instruction("Answer weather questions with get_weather.")
        .model(model)
        .tool(Arc::new(get_weather))
        .build()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    let model = GeminiModel::new(std::env::var("GOOGLE_API_KEY")?, "gemini-helium")?;
    Launcher::new(Arc::new(weather_agent(Arc::new(model))?)).run().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_rust::futures::StreamExt;
    use adk_rust::model::{SCRIPT_EXHAUSTED_CODE, ScriptedLlm, ScriptedResponse};
    use adk_rust::session::{CreateRequest, SessionService};

    /// Runs one turn in a new session and returns the agent's answer.
    async fn ask(model: Arc<ScriptedLlm>, question: &str) -> adk_rust::Result<String> {
        let sessions = Arc::new(InMemorySessionService::new());
        let session = sessions
            .create(CreateRequest {
                app_name: "test".to_string(),
                user_id: "user".to_string(),
                session_id: None,
                state: Default::default(),
            })
            .await?;
        let runner = Runner::builder()
            .app_name("test")
            .agent(Arc::new(weather_agent(model)?))
            .session_service(sessions)
            .build()?;

        let question = Content::new("user").with_text(question);
        let mut events = runner.run_str("user", session.id(), question).await?;
        let mut answer = String::new();
        while let Some(event) = events.next().await {
            let event = event?;
            // Streamed deltas arrive as partial events; the final event carries the whole answer.
            if event.llm_response.partial {
                continue;
            }
            for part in event.content().iter().flat_map(|content| &content.parts) {
                answer.push_str(part.text().unwrap_or_default());
            }
        }
        Ok(answer)
    }

    #[tokio::test]
    async fn answers_from_the_tool_result() -> adk_rust::Result<()> {
        let model = Arc::new(ScriptedLlm::new(
            "scripted",
            [
                // The first model call asks for the tool, the second answers from its result.
                ScriptedResponse::function_call("get_weather", json!({ "city": "Nairobi" })),
                ScriptedResponse::text("It is sunny in Nairobi."),
            ],
        ));

        assert_eq!(ask(model.clone(), "Weather in Nairobi?").await?, "It is sunny in Nairobi.");

        // What the agent sent: the tool's declaration first, then the tool's result.
        let requests = model.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].tools.contains_key("get_weather"));
        let result = requests[1].contents.iter().flat_map(|content| &content.parts).find_map(
            |part| match part {
                Part::FunctionResponse { function_response, .. } => {
                    Some(function_response.response.clone())
                }
                _ => None,
            },
        );
        assert_eq!(result, Some(json!({ "city": "Nairobi", "condition": "sunny" })));
        Ok(())
    }

    #[tokio::test]
    async fn a_model_failure_reaches_the_caller() {
        let outage = ScriptedResponse::error(AdkError::model("overloaded"));
        let model = Arc::new(ScriptedLlm::new("scripted", [outage]));

        let error = ask(model, "Weather in Nairobi?").await.unwrap_err();
        assert!(error.message.contains("overloaded"), "{error}");
    }

    #[tokio::test]
    async fn a_model_call_the_script_does_not_expect_fails_the_test() {
        let call = ScriptedResponse::function_call("get_weather", json!({ "city": "Nairobi" }));
        let model = Arc::new(ScriptedLlm::new("scripted", [call]));

        let error = ask(model, "Weather in Nairobi?").await.unwrap_err();
        assert_eq!(error.code, SCRIPT_EXHAUSTED_CODE);
    }
}
```

Run the tests; none of them reads an API key:

```bash
cargo test
```

## Script what the model does

A script holds one reply per model call. A tool loop is one call that asks for the tool and one that
answers, so it takes two replies.

| Reply | The model |
|-------|-----------|
| `ScriptedResponse::text("..")` | Answers |
| `ScriptedResponse::function_call("name", json!({..}))` | Calls one tool |
| `ScriptedResponse::function_calls([("a", json!({..})), ("b", json!({..}))])` | Calls several tools in one reply |
| `ScriptedResponse::stream([..])` | Streams the `LlmResponse` chunks you give it |
| `ScriptedResponse::error(error)` | Refuses the call |
| `.then_error(error)` on a reply | Fails after what the reply sent |
| `.with_usage(usage)` on a reply | Reports token usage, for a test of budgets or spend |

`requests()` returns what the agent sent on each call, `last_request()` the latest, and
`remaining()` how many replies are left.

## Check the answers themselves

A script decides what the model says, so these tests cover your tools, instructions and control
flow, not whether a real model answers well. Measure that against a live model with an eval set:
see [Agent Evaluation](evaluation/evaluation.md) and `cargo adk eval`.

---

**Previous**: [Quickstart](quickstart.md) | **Next**: [LlmAgent](agents/llm-agent.md)
