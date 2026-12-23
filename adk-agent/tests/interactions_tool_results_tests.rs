//! The Interactions transport's default mode, `store` and `stateful`, gives the model the
//! result of every tool it called: each request of the tool loop carries what the server does
//! not hold yet. A scripted server plays the model and records what it was sent.

use std::sync::{Arc, Mutex};

use adk_agent::LlmAgentBuilder;
use adk_core::{Content, RunConfig, SessionId, StreamingMode, ToolExecutionStrategy, UserId};
use adk_model::GeminiModel;
use adk_model::retry::RetryConfig;
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use adk_tool::FunctionTool;
use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const MODEL: &str = "gemini-3.8-flash";

/// Answers each request with the next scripted turn, as JSON or as the SSE stream asked for.
struct Script {
    turns: Mutex<std::vec::IntoIter<(&'static str, Vec<Value>)>>,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl Respond for Script {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = request.body_json().expect("a JSON request");
        let streamed = body["stream"] == json!(true);
        self.sent.lock().unwrap().push(body);
        let (id, steps) = self.turns.lock().unwrap().next().expect("a scripted turn");
        let calls = steps.iter().any(|step| step["type"] == "function_call");
        let status = if calls { "requires_action" } else { "completed" };
        if !streamed {
            return ResponseTemplate::new(200)
                .set_body_json(json!({ "id": id, "status": status, "steps": steps }));
        }
        let mut events = vec![json!({
            "event_type": "interaction.created",
            "interaction": { "id": id, "status": "in_progress" },
        })];
        for (index, step) in steps.iter().enumerate() {
            events.push(json!({ "event_type": "step.start", "index": index, "step": step }));
            events.push(json!({ "event_type": "step.stop", "index": index }));
        }
        events.push(json!({
            "event_type": "interaction.completed",
            "interaction": { "id": id, "status": status },
        }));
        let body: String = events
            .iter()
            .map(|event| {
                format!("event: {}\ndata: {event}\n\n", event["event_type"].as_str().unwrap())
            })
            .collect();
        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
    }
}

fn text(text: &str) -> Value {
    json!({ "type": "model_output", "content": [{ "type": "text", "text": text }] })
}

fn thought(signature: &str) -> Value {
    json!({ "type": "thought", "signature": signature })
}

fn call(id: &str, city: &str) -> Value {
    json!({
        "type": "function_call", "id": id, "name": "get_weather", "arguments": { "city": city },
    })
}

fn result(id: &str, temperature: i64) -> Value {
    json!({
        "type": "function_result", "call_id": id, "name": "get_weather",
        "result": { "temperature": temperature },
    })
}

fn user_input(text: &str) -> Value {
    json!({ "type": "user_input", "content": [{ "type": "text", "text": text }] })
}

/// Runs `prompts`, one run each on one session, against the scripted `turns`; returns the
/// text of the last run and every request body the server received.
async fn converse(
    mode: StreamingMode,
    prompts: &[&str],
    turns: Vec<(&'static str, Vec<Value>)>,
) -> (String, Vec<Value>) {
    let server = MockServer::start().await;
    let sent = Arc::new(Mutex::new(Vec::new()));
    Mock::given(wiremock::matchers::method("POST"))
        .respond_with(Script { turns: Mutex::new(turns.into_iter()), sent: Arc::clone(&sent) })
        .mount(&server)
        .await;

    let sessions: Arc<dyn SessionService> = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "weather".into(),
            user_id: "user".into(),
            session_id: Some("session".into()),
            state: Default::default(),
        })
        .await
        .unwrap();

    let mut answer = String::new();
    for prompt in prompts {
        // Each run has its own model, as after a restart.
        let model =
            GeminiModel::new_with_base_url("test-key", MODEL, format!("{}/v1beta/", server.uri()))
                .unwrap()
                .with_retry_config(RetryConfig::disabled())
                .use_interactions_api(true)
                .unwrap();
        let tool = FunctionTool::new(
            "get_weather",
            "The temperature in a city.",
            |_ctx, args: Value| async move {
                match args["city"].as_str() {
                    Some("Nairobi") => Ok(json!({ "temperature": 24 })),
                    Some("Oslo") => Ok(json!({ "temperature": -3 })),
                    _ => Err(adk_core::AdkError::tool("no such city")),
                }
            },
        );
        let agent = LlmAgentBuilder::new("weather")
            .model(Arc::new(model))
            .instruction("Answer briefly.")
            .tool(Arc::new(tool))
            .tool_execution_strategy(ToolExecutionStrategy::Parallel)
            .build()
            .unwrap();
        let runner = Runner::builder()
            .app_name("weather")
            .agent(Arc::new(agent))
            .session_service(Arc::clone(&sessions))
            .run_config(RunConfig::builder().streaming_mode(mode).build())
            .build()
            .unwrap();
        let mut events = runner
            .run(
                UserId::new("user").unwrap(),
                SessionId::new("session").unwrap(),
                Content::new("user").with_text(*prompt),
            )
            .await
            .unwrap();
        answer.clear();
        while let Some(event) = events.next().await {
            let event = event.unwrap();
            // A streamed turn ends with one event that repeats it whole.
            if event.llm_response.partial {
                continue;
            }
            for part in event.llm_response.content.iter().flat_map(|content| &content.parts) {
                answer.push_str(part.text().unwrap_or_default());
            }
        }
    }
    let sent = sent.lock().unwrap().clone();
    (answer, sent)
}

/// Two calls in one turn, one of which fails: the next request continues the interaction with
/// both results, in call order, and nothing the server already has.
#[tokio::test]
async fn parallel_tool_results_reach_the_model() {
    for mode in [StreamingMode::None, StreamingMode::SSE] {
        let (answer, sent) = converse(
            mode,
            &["Compare Nairobi and Atlantis."],
            vec![
                (
                    "v1_first",
                    vec![thought("sig-1"), call("call-1", "Nairobi"), call("call-2", "Atlantis")],
                ),
                ("v1_second", vec![call("call-3", "Oslo")]),
                ("v1_third", vec![text("Nairobi 24, Oslo -3; no Atlantis.")]),
            ],
        )
        .await;

        assert_eq!(answer, "Nairobi 24, Oslo -3; no Atlantis.", "{mode:?}");
        assert_eq!(sent.len(), 3, "{mode:?}");
        assert_eq!(sent[0].get("previous_interaction_id"), None, "{mode:?}");

        assert_eq!(sent[1]["previous_interaction_id"], "v1_first", "{mode:?}");
        let input = sent[1]["input"].as_array().expect("a list of steps");
        assert_eq!(input.len(), 2, "both results and nothing else: {input:?}");
        assert_eq!(input[0], result("call-1", 24), "{mode:?}");
        assert_eq!(
            (&input[1]["type"], &input[1]["call_id"], &input[1]["is_error"]),
            (&json!("function_result"), &json!("call-2"), &json!(true)),
            "the failed call is answered as an error: {input:?}"
        );

        assert_eq!(sent[2]["previous_interaction_id"], "v1_second", "{mode:?}");
        assert_eq!(sent[2]["input"], json!([result("call-3", -3)]), "{mode:?}");
        // The API keeps the conversation only, so these go out every time.
        for request in &sent {
            assert_eq!(request["tools"], sent[0]["tools"]);
            assert_eq!(request["system_instruction"], sent[0]["system_instruction"]);
        }
    }
}

/// A later run of the session starts without an interaction to continue: its first request
/// carries the whole conversation — calls, results and signed thoughts — and its tool loop
/// continues from there.
#[tokio::test]
async fn a_resumed_session_sends_the_conversation_then_continues_it() {
    for mode in [StreamingMode::None, StreamingMode::SSE] {
        let (answer, sent) = converse(
            mode,
            &["Weather in Nairobi?", "And in Oslo?"],
            vec![
                ("v1_first", vec![thought("sig-1"), call("call-1", "Nairobi")]),
                ("v1_second", vec![text("24 degrees.")]),
                ("v1_third", vec![call("call-2", "Oslo")]),
                ("v1_fourth", vec![text("-3 degrees.")]),
            ],
        )
        .await;

        assert_eq!(answer, "-3 degrees.", "{mode:?}");
        assert_eq!(sent.len(), 4, "{mode:?}");
        assert_eq!(sent[2].get("previous_interaction_id"), None, "{mode:?}");
        assert_eq!(
            sent[2]["input"],
            json!([
                user_input("Weather in Nairobi?"),
                thought("sig-1"),
                call("call-1", "Nairobi"),
                result("call-1", 24),
                text("24 degrees."),
                user_input("And in Oslo?"),
            ]),
            "{mode:?}"
        );
        assert_eq!(sent[3]["previous_interaction_id"], "v1_third", "{mode:?}");
        assert_eq!(sent[3]["input"], json!([result("call-2", -3)]), "{mode:?}");
    }
}
