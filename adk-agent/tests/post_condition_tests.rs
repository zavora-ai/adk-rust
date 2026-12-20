//! Post-condition checks on governed actions through a runner (spec 3.8 §7.11): a call the
//! check does not confirm is returned unmade when repeating it is safe, and answered with an
//! unknown outcome when it could repeat its effect; an ordered batch stops at it, a repeat of an
//! unconfirmed call waits for a person, and a met check, or a call with no expectation, keeps
//! the tool's result.

use adk_agent::LlmAgentBuilder;
use adk_core::{
    ActionLedger, ActionOutcome, ActionRecord, AdkError, BatchGroup, CallIntent, Content, Event,
    InMemoryActionLedger, Llm, Part, PostCondition, PostConditionOutcome, Result, RunConfig,
    Screenshot, SessionId, Tool, ToolContext, ToolEffect, ToolResultStatus, UserId,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A desktop action of the ordered `desktop` batch; `expect` in its arguments is the state it
/// should leave.
struct Press {
    name: &'static str,
    effect: ToolEffect,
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

    fn effect(&self) -> ToolEffect {
        self.effect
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

/// Sees only the states it is told are on screen, and records what it was asked; `broken`
/// makes every check fail to run.
#[derive(Debug, Default)]
struct Screen {
    shows: Vec<&'static str>,
    broken: bool,
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl PostCondition for Screen {
    async fn check(
        &self,
        _screenshot: Option<&Screenshot>,
        expectation: &str,
    ) -> Result<PostConditionOutcome> {
        self.asked.lock().unwrap().push(expectation.to_string());
        if self.broken {
            return Err(AdkError::tool("the checker is offline"));
        }
        Ok(if self.shows.contains(&expectation) {
            PostConditionOutcome::Met
        } else {
            PostConditionOutcome::unmet(format!("the screen does not show that {expectation}"))
        })
    }
}

/// An in-memory ledger that keeps every outcome it records.
#[derive(Debug, Default)]
struct RecordingLedger {
    inner: InMemoryActionLedger,
    completed: Mutex<Vec<ActionOutcome>>,
}

#[async_trait]
impl ActionLedger for RecordingLedger {
    async fn begin(&self, record: &ActionRecord) -> Result<()> {
        self.inner.begin(record).await
    }

    async fn complete(&self, key: &str, outcome: ActionOutcome) -> Result<()> {
        self.completed.lock().unwrap().push(outcome.clone());
        self.inner.complete(key, outcome).await
    }

    async fn get(&self, key: &str) -> Result<Option<ActionRecord>> {
        self.inner.get(key).await
    }
}

/// Runs one run whose model makes each turn's calls at once, with `check` on the agent and
/// both tools of `effect`.
async fn run_turns(
    turns: Vec<Vec<(&'static str, Value)>>,
    effect: ToolEffect,
    check: Arc<Screen>,
    config: RunConfig,
) -> (Vec<Event>, usize) {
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
    let responses = turns
        .into_iter()
        .map(ScriptedResponse::function_calls)
        .chain([ScriptedResponse::text("done")])
        .collect::<Vec<_>>();
    let model = ScriptedLlm::new("scripted", responses);
    let runs = Arc::new(AtomicUsize::new(0));
    let agent = LlmAgentBuilder::new("desk")
        .model(Arc::new(model) as Arc<dyn Llm>)
        .tool(Arc::new(Press { name: "save", effect, runs: runs.clone() }))
        .tool(Arc::new(Press { name: "close", effect, runs: runs.clone() }))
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
        .run_with_config(
            UserId::new("ana").unwrap(),
            SessionId::new("s").unwrap(),
            Content::new("user").with_text("go"),
            Some(config),
        )
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.expect("the run must not fail"));
    }
    (events, runs.load(Ordering::SeqCst))
}

/// Runs one turn whose model makes `calls` at once.
async fn run(
    calls: Vec<(&'static str, Value)>,
    effect: ToolEffect,
    check: Arc<Screen>,
) -> (Vec<Event>, usize) {
    run_turns(vec![calls], effect, check, RunConfig::default()).await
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
async fn an_unmet_check_returns_an_idempotent_step_unmade_and_stops_the_batch() {
    let check = Arc::new(Screen::default());
    let (events, runs) = run(
        vec![
            ("save", json!({ "expect": "the file is saved" })),
            ("close", json!({ "expect": "the window is closed" })),
        ],
        ToolEffect::Idempotent,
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

/// E-AGENT-1: a non-idempotent call that ran is never reported as not done when its check is
/// unmet; its ledger record says it ran, and the batch stops.
#[tokio::test]
async fn an_unmet_check_on_a_non_idempotent_call_is_an_unknown_outcome() {
    let ledger = Arc::new(RecordingLedger::default());
    let config = RunConfig::builder().action_ledger(ledger.clone()).build();
    let (events, runs) = run_turns(
        vec![vec![
            ("save", json!({ "expect": "the file is saved" })),
            ("close", json!({ "expect": "the window is closed" })),
        ]],
        ToolEffect::NonIdempotent,
        Arc::new(Screen::default()),
        config,
    )
    .await;

    assert_eq!(runs, 1);
    let answers = answers(&events);
    assert_eq!(answers[0].2, Some(ToolResultStatus::OutcomeUnknown));
    assert!(adk_core::is_outcome_unknown(&answers[0].1), "{:?}", answers[0].1);
    let detail = answers[0].1["detail"].as_str().unwrap();
    assert!(detail.contains("the file is saved"), "{detail}");
    assert!(detail.contains("may have taken effect"), "{detail}");
    assert!(!detail.contains("not done"), "{detail}");
    assert_eq!(answers[1].2, Some(ToolResultStatus::NotRun), "the batch stops");
    let completed = ledger.completed.lock().unwrap().clone();
    assert!(
        matches!(completed.as_slice(), [ActionOutcome::Succeeded { .. }]),
        "the ledger records that the call ran: {completed:?}"
    );
}

/// E-AGENT-1: a check that cannot run after a non-idempotent call leaves its outcome unknown
/// and its ledger record begun, so a replay is answered with an unknown outcome.
#[tokio::test]
async fn a_check_that_cannot_run_leaves_a_non_idempotent_outcome_unknown() {
    let ledger = Arc::new(RecordingLedger::default());
    let config = RunConfig::builder().action_ledger(ledger.clone()).build();
    let check = Arc::new(Screen { broken: true, ..Screen::default() });
    let (events, runs) = run_turns(
        vec![vec![("save", json!({ "expect": "the file is saved" }))]],
        ToolEffect::NonIdempotent,
        check,
        config,
    )
    .await;

    assert_eq!(runs, 1);
    let answers = answers(&events);
    assert_eq!(answers[0].2, Some(ToolResultStatus::OutcomeUnknown));
    let detail = answers[0].1["detail"].as_str().unwrap();
    assert!(detail.contains("could not be checked: the checker is offline"), "{detail}");
    assert!(detail.contains("may have taken effect"), "{detail}");
    assert!(ledger.completed.lock().unwrap().is_empty(), "the record stays begun");
}

/// E-AGENT-1: the model's repeat of an unconfirmed non-idempotent call in the same run waits
/// for a person instead of running again.
#[tokio::test]
async fn a_repeat_of_an_unconfirmed_call_waits_for_a_person() {
    let save = || vec![("save", json!({ "expect": "the file is saved" }))];
    let (events, runs) = run_turns(
        vec![save(), save()],
        ToolEffect::NonIdempotent,
        Arc::new(Screen::default()),
        RunConfig::default(),
    )
    .await;

    assert_eq!(runs, 1, "the repeat did not run");
    let held = events.iter().filter(|event| event.actions.tool_confirmation.is_some()).count();
    assert_eq!(held, 1, "the repeat waits for a person");
    let statuses = answers(&events).into_iter().map(|(_, _, status)| status).collect::<Vec<_>>();
    assert_eq!(statuses, [Some(ToolResultStatus::OutcomeUnknown), Some(ToolResultStatus::Held)]);
}

#[tokio::test]
async fn a_met_check_and_a_call_without_an_expectation_keep_the_result() {
    let check = Arc::new(Screen { shows: vec!["the file is saved"], ..Screen::default() });
    let (events, runs) = run(
        vec![("save", json!({ "expect": "the file is saved" })), ("close", json!({}))],
        ToolEffect::NonIdempotent,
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
