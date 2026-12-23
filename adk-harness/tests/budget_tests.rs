//! A run budget set on the builder bounds each run on its own (spec 3.1 §7.13): a runner
//! built with `HarnessAgent::configure_runner` starts every run with fresh counters, so a
//! limit one run used is not charged to the next.

#![cfg(feature = "runner")]

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    ApprovalScope, ApprovalStore, BudgetTracker, DurableRunStore, InMemoryApprovalStore,
    InMemoryRunStore, NewRun, RunBudget, RunCheckpointRef, RunConfig, RunState, ToolApproval,
};
use adk_harness::HarnessMode;
use adk_model::ScriptedResponse;
use adk_runner::Runner;
use adk_server::background::{DurableWorker, DurableWorkerConfig};
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use common::{Outcome, fixture, outcome, response_of};
use serde_json::json;

fn read_readme() -> ScriptedResponse {
    ScriptedResponse::function_call("read_file", json!({ "path": "README.md" }))
}

#[tokio::test]
async fn each_run_of_a_configured_runner_gets_its_own_budget() {
    let script = vec![
        read_readme(),
        ScriptedResponse::text("read"),
        read_readme(),
        ScriptedResponse::text("read again"),
    ];
    let f = fixture(script, |b| b.budget(RunBudget::new().max_tool_calls(1))).await;
    std::fs::write(f.path("README.md"), "a project\n").unwrap();

    let first = f.send("read the readme").await;
    assert_eq!(outcome(&response_of(&first, "read_file")), Outcome::Executed);

    // The second run starts with its own tool-call budget: the one call of the first run
    // is not charged to it.
    let second = f.send("read it again").await;
    assert_eq!(outcome(&response_of(&second, "read_file")), Outcome::Executed);
}

#[tokio::test]
async fn a_run_still_stops_at_its_own_limit() {
    let script = vec![
        ScriptedResponse::function_calls([
            ("read_file", json!({ "path": "README.md" })),
            ("read_file", json!({ "path": "README.md" })),
        ]),
        ScriptedResponse::text("read twice"),
    ];
    let f = fixture(script, |b| b.budget(RunBudget::new().max_tool_calls(1))).await;
    std::fs::write(f.path("README.md"), "a project\n").unwrap();

    let stream = f.harness.send(&f.user, &f.session, "read the readme twice").await.unwrap();
    let results: Vec<_> = futures::StreamExt::collect(stream).await;

    let error = results.iter().find_map(|result| result.as_ref().err()).expect("the run stops");
    assert_eq!(error.category, adk_core::ErrorCategory::ResourceExhausted, "{error}");
}

/// A runner that knows nothing of the harness but its agent.
fn plain_runner(
    f: &common::Fixture,
    sessions: &Arc<InMemorySessionService>,
    approvals: &Arc<InMemoryApprovalStore>,
) -> Runner {
    Runner::builder()
        .app_name(common::APP)
        .agent(f.harness.agent().clone())
        .session_service(Arc::clone(sessions) as Arc<dyn SessionService>)
        .approval_store(Arc::clone(approvals) as Arc<dyn ApprovalStore>)
        .build()
        .unwrap()
}

/// A tracker the caller brings counts the run; it does not lift the harness's own budget.
#[tokio::test]
async fn a_tracker_without_a_budget_does_not_lift_the_harness_budget() {
    let script = vec![read_readme(), read_readme(), ScriptedResponse::text("read")];
    let f = fixture(script, |b| b.budget(RunBudget::new().max_model_calls(1))).await;
    std::fs::write(f.path("README.md"), "a project\n").unwrap();
    let (sessions, approvals) = (Arc::default(), Arc::default());
    let runner = plain_runner(&f, &sessions, &approvals);
    sessions
        .create(CreateRequest {
            app_name: common::APP.into(),
            user_id: f.user.to_string(),
            session_id: Some("s1".into()),
            state: Default::default(),
        })
        .await
        .unwrap();
    let shared = Arc::new(BudgetTracker::new(RunBudget::new()));
    let config = RunConfig { budget_tracker: Some(shared.clone()), ..RunConfig::default() };
    let stream = runner
        .run_with_config(
            f.user.clone(),
            f.session.clone(),
            adk_core::Content::new("user").with_text("read"),
            Some(config),
        )
        .await
        .unwrap();
    let results: Vec<_> = futures::StreamExt::collect(stream).await;
    let error = results.iter().find_map(|result| result.as_ref().err()).expect("the run stops");
    assert_eq!(error.code, "budget.model_calls", "{error}");
    assert_eq!((f.model.requests().len(), shared.usage().model_calls), (1, 1));
}

/// The harness sets its budget when a plain runner starts the run, and a durable worker holds
/// the run to it across an approval.
#[tokio::test]
async fn a_plain_durable_worker_holds_a_harness_to_its_budget_across_an_approval() {
    let write = |path: &str| {
        ScriptedResponse::function_call("write_file", json!({ "path": path, "content": "x" }))
    };
    let script = vec![write("a.txt"), write("b.txt"), write("c.txt"), write("d.txt")];
    let f =
        fixture(script, |b| b.mode(HarnessMode::Ask).budget(RunBudget::new().max_model_calls(2)))
            .await;
    let (sessions, approvals): (_, Arc<InMemoryApprovalStore>) = (Arc::default(), Arc::default());
    let runner = plain_runner(&f, &sessions, &approvals);
    let runs: Arc<dyn DurableRunStore> = Arc::new(InMemoryRunStore::new());
    let worker = DurableWorker::new(Arc::clone(&runs))
        .with_agent("harness", Arc::new(runner))
        .with_config(DurableWorkerConfig::default().with_poll_interval(Duration::from_millis(10)))
        .spawn();
    let run =
        NewRun::new("default", common::APP, "alice", "harness", json!("go")).with_session_id("s1");
    let pid = runs.enqueue(run).await.unwrap().record().unwrap().run_id.clone();
    let scope = ApprovalScope::new(common::APP, "alice", "s1");
    let ended = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let run = runs.get(&pid).await.unwrap().unwrap();
            if run.state.is_terminal() {
                return run;
            }
            if run.state == RunState::Waiting
                && let Some(RunCheckpointRef::AwaitingApproval { fingerprints, .. }) =
                    &run.checkpoint
            {
                for fingerprint in fingerprints {
                    approvals.decide(&scope, fingerprint, ToolApproval::approve()).await.unwrap();
                }
                runs.wake(&pid).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the run ends");
    worker.shutdown().await;
    assert_eq!(ended.state, RunState::Failed, "{ended:?}");
    assert!(ended.error.as_deref().unwrap_or_default().contains("2 of 2 model calls used"));
    assert_eq!(f.model.requests().len(), 2);
    assert!(f.path("b.txt").exists() && !f.path("c.txt").exists());
}
