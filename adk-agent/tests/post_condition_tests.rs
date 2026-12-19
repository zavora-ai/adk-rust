//! Post-condition checks on governed actions through a runner (spec 3.8 §7.11): a call whose
//! check is unmet is returned unmade, an ordered batch stops at it, and a met check, or a call
//! with no expectation, keeps the tool's result.

use adk_agent::LlmAgentBuilder;
use adk_core::{
    BatchGroup, CallIntent, Content, Event, Llm, Part, PostCondition, PostConditionOutcome, Result,
    Screenshot, SessionId, Tool, ToolContext, ToolResultStatus, UserId,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A desktop action of the ordered `desktop` batch; `expect` in its arguments is the state it
/// should leave.
struct Press {
    name: &'static str,
    runs: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for Press {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "presses a button on the desktop"
    }

    fn batch_group(&self) -> Option<BatchGroup> {
        Some(BatchGroup::new("desktop", "Not executed: an earlier action did not take effect."))
    }

    fn call_intent(&self, args: &Value) -> CallIntent {
        match args.get("expect").and_then(Value::as_str) {
            Some(expectation) => CallIntent::default().expecting(expectation),
            None => CallIntent::default(),
        }
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "pressed": self.name }))
    }
}

/// Sees only the states it is told are on screen, and records what it was asked.
#[derive(Debug, Default)]
struct Screen {
    shows: Vec<&'static str>,
    asked: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl PostCondition for Screen {
    async fn check(
        &self,
        _screenshot: Option<&Screenshot>,
        expectation: &str,
    ) -> Result<PostConditionOutcome> {
        self.asked.lock().unwrap().push(expectation.to_string());
        Ok(if self.shows.contains(&expectation) {
            PostConditionOutcome::Met
        } else {
            PostConditionOutcome::unmet(format!("the screen does not show that {expectation}"))
        })
    }
}

/// Runs one turn whose model makes `calls` at once, with `check` on the agent.
async fn run(calls: Vec<(&'static str, Value)>, check: Arc<Screen>) -> (Vec<Event>, usize) {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "desk".to_string(),
            user_id: "ana".to_string(),
            session_id: Some("s".to_string()),
            state: Default::default(),
        })
        .await
        .unwrap();
    let model = ScriptedLlm::new(
        "scripted",
        [ScriptedResponse::function_calls(calls), ScriptedResponse::text("done")],
    );
    let runs = Arc::new(AtomicUsize::new(0));
    let agent = LlmAgentBuilder::new("desk")
        .model(Arc::new(model) as Arc<dyn Llm>)
        .tool(Arc::new(Press { name: "save", runs: runs.clone() }))
        .tool(Arc::new(Press { name: "close", runs: runs.clone() }))
        .post_condition(check)
        .build()
        .unwrap();
    let runner = Runner::builder()
        .app_name("desk")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .build()
        .unwrap();
    let mut stream = runner
        .run(
            UserId::new("ana").unwrap(),
            SessionId::new("s").unwrap(),
            Content::new("user").with_text("go"),
        )
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.expect("the run must not fail"));
    }
    (events, runs.load(Ordering::SeqCst))
}

/// Each tool answer: the tool, what the model reads, and its status.
fn answers(events: &[Event]) -> Vec<(String, Value, Option<ToolResultStatus>)> {
    events
        .iter()
        .filter_map(|event| event.llm_response.content.as_ref())
        .flat_map(|content| content.parts.iter())
        .filter_map(|part| match part {
            Part::FunctionResponse { function_response, .. } => Some((
                function_response.name.clone(),
                function_response.response.clone(),
                part.tool_result_status(),
            )),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_failed_check_returns_the_step_unmade_and_stops_the_batch() {
    let check = Arc::new(Screen::default());
    let (events, runs) = run(
        vec![
            ("save", json!({ "expect": "the file is saved" })),
            ("close", json!({ "expect": "the window is closed" })),
        ],
        check.clone(),
    )
    .await;

    // The save ran, so it was checked; the close never ran.
    assert_eq!(runs, 1);
    assert_eq!(*check.asked.lock().unwrap(), ["the file is saved"]);
    let answers = answers(&events);
    assert_eq!(
        answers[0],
        (
            "save".to_string(),
            json!({ "status": "unmade", "note": "the screen does not show that the file is saved" }),
            Some(ToolResultStatus::Unmade),
        )
    );
    assert_eq!(answers[1].0, "close");
    assert_eq!(answers[1].2, Some(ToolResultStatus::NotRun));
    assert_eq!(answers.len(), 2);
}

#[tokio::test]
async fn a_met_check_and_a_call_without_an_expectation_keep_the_result() {
    let check = Arc::new(Screen { shows: vec!["the file is saved"], ..Screen::default() });
    let (events, runs) = run(
        vec![("save", json!({ "expect": "the file is saved" })), ("close", json!({}))],
        check.clone(),
    )
    .await;

    assert_eq!(runs, 2);
    assert_eq!(*check.asked.lock().unwrap(), ["the file is saved"]);
    assert_eq!(
        answers(&events),
        [
            ("save".to_string(), json!({ "pressed": "save" }), None),
            ("close".to_string(), json!({ "pressed": "close" }), None),
        ]
    );
}
