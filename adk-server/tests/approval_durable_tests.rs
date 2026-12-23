//! The approval service and the durable worker together: a run that holds a call parks,
//! its approval request carries the run id, and the decision that meets the quorum wakes
//! exactly that run, which resumes and executes the call once.

#![cfg(feature = "background")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::principal::SubjectRef;
use adk_core::run_store::RunCheckpointRef;
use adk_core::{
    ApprovalDecision, ApprovalPolicy, ApprovalService, ApprovalState, ApproverSelector, Content,
    DurableRunStore, Event, InMemoryActionLedger, InMemoryApprovalStore, InMemoryRunStore,
    InboxQuery, Llm, LlmRequest, LlmResponse, LlmResponseStream, NewRun, Part, Result, RunConfig,
    RunRecord, RunState, StoreApprovalService, Tool, ToolContext, ToolEffect,
};
use adk_runner::Runner;
use adk_server::background::{DurableWorker, DurableWorkerConfig, WorkerHooks};
use adk_session::{InMemorySessionService, SessionService};
use async_trait::async_trait;
use serde_json::{Value, json};

/// Issues `transfer` until it has a real (not pending) response, then reports it.
struct TransferModel;

#[async_trait]
impl Llm for TransferModel {
    fn name(&self) -> &str {
        "transfer-script"
    }

    async fn generate_content(&self, req: LlmRequest, _stream: bool) -> Result<LlmResponseStream> {
        let answered = req.contents.iter().flat_map(|c| &c.parts).find_map(|part| match part {
            Part::FunctionResponse { function_response, .. }
                if function_response.name == "transfer"
                    && !adk_core::is_confirmation_pending(&function_response.response) =>
            {
                Some(function_response.response.clone())
            }
            _ => None,
        });
        let content = match answered {
            Some(response) => Content::new("model").with_text(format!("transfer: {response}")),
            None => Content {
                role: "model".to_string(),
                parts: vec![Part::FunctionCall {
                    name: "transfer".to_string(),
                    args: json!({ "amountCents": 5000 }),
                    id: Some("call-transfer-1".to_string()),
                    thought_signature: None,
                }],
            },
        };
        let response =
            LlmResponse { content: Some(content), turn_complete: true, ..Default::default() };
        Ok(Box::pin(futures::stream::iter([Ok(response)])))
    }
}

struct TransferTool {
    executions: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for TransferTool {
    fn name(&self) -> &str {
        "transfer"
    }

    fn description(&self) -> &str {
        "moves money"
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::NonIdempotent
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        self.executions.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "status": "sent" }))
    }
}

async fn wait_for_run(
    runs: &Arc<dyn DurableRunStore>,
    run_id: &str,
    done: impl Fn(&RunRecord) -> bool,
) -> RunRecord {
    let started = tokio::time::Instant::now();
    loop {
        let run = runs.get(run_id).await.unwrap().unwrap();
        if done(&run) {
            return run;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "run never got there: {run:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn finance(name: &str) -> ApprovalDecision {
    ApprovalDecision::approve(SubjectRef::human(name)).with_groups(["finance"])
}

#[tokio::test]
async fn a_quorum_decision_wakes_the_parked_run_and_the_call_executes_once() {
    let runs: Arc<dyn DurableRunStore> = Arc::new(InMemoryRunStore::new());
    let approvals = Arc::new(InMemoryApprovalStore::new());
    let service = Arc::new(
        StoreApprovalService::new(approvals.clone())
            .with_run_store(Arc::clone(&runs))
            .with_router(ApprovalPolicy::new([ApproverSelector::group("finance")]).with_quorum(2)),
    );
    let executions = Arc::new(AtomicUsize::new(0));
    let agent = LlmAgentBuilder::new("ops")
        .model(Arc::new(TransferModel) as Arc<dyn Llm>)
        .tool(Arc::new(TransferTool { executions: Arc::clone(&executions) }))
        .require_tool_confirmation("transfer")
        .build()
        .unwrap();
    let runner = Arc::new(
        Runner::builder()
            .app_name("ops")
            .agent(Arc::new(agent))
            .session_service(Arc::new(InMemorySessionService::new()) as Arc<dyn SessionService>)
            .run_config(RunConfig::builder().approval_service(service.clone()).build())
            .action_ledger(Arc::new(InMemoryActionLedger::new()))
            .build()
            .unwrap(),
    );
    let worker = DurableWorker::new(Arc::clone(&runs))
        .with_agent("ops", runner)
        .with_config(
            DurableWorkerConfig::default()
                .with_worker_id("w")
                .with_lease_ttl(Duration::from_millis(300))
                .with_poll_interval(Duration::from_millis(20)),
        )
        .spawn();
    let run_id = runs
        .enqueue(
            NewRun::new("default", "ops", "alice", "ops", json!("send 50 USD"))
                .with_session_id("pay-1"),
        )
        .await
        .unwrap()
        .record()
        .unwrap()
        .run_id
        .clone();

    // 1. The run holds the call and parks; its request carries the run id.
    let parked = wait_for_run(&runs, &run_id, |run| run.state == RunState::Waiting).await;
    assert!(matches!(parked.checkpoint, Some(RunCheckpointRef::AwaitingApproval { .. })));
    let inbox = service.inbox(InboxQuery::for_group("finance")).await.unwrap();
    let [request] = inbox.items.as_slice() else {
        panic!("expected one approval request: {inbox:?}");
    };
    assert_eq!(request.run_id.as_deref(), Some(run_id.as_str()));
    assert_eq!(executions.load(Ordering::SeqCst), 0);

    // 2. One of two approvals: the run stays parked.
    let half = service.decide(&request.id, request.version, finance("ana")).await.unwrap();
    assert_eq!(half.state, ApprovalState::Pending);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(runs.get(&run_id).await.unwrap().unwrap().state, RunState::Waiting);
    assert_eq!(executions.load(Ordering::SeqCst), 0);

    // 3. The quorum is met: the decision wakes the run, which resumes and executes once.
    let resolved = service.decide(&half.id, half.version, finance("bo")).await.unwrap();
    assert_eq!(resolved.state, ApprovalState::Approved);
    let finished = wait_for_run(&runs, &run_id, |run| run.state.is_terminal()).await;
    worker.shutdown().await;
    assert_eq!(finished.state, RunState::Completed, "{finished:?}");
    assert_eq!(finished.attempt, 1, "the wake resumes the same attempt");
    assert_eq!(executions.load(Ordering::SeqCst), 1, "the approved call executes once");
    assert_eq!(
        finished.result.as_ref().unwrap()["text"],
        format!("transfer: {}", json!({ "status": "sent" }))
    );
}

/// Approves the open request of a held call the moment the run says it holds it, which is
/// before the worker parks the run, and then cancels the run when `cancel_on` has its store.
struct DecideBeforePark {
    service: Arc<StoreApprovalService>,
    armed: AtomicBool,
    cancel_on: Option<Arc<dyn DurableRunStore>>,
}

#[async_trait]
impl WorkerHooks for DecideBeforePark {
    async fn on_event(&self, run: &RunRecord, event: &Event) {
        if event.actions.tool_confirmation.is_none() || !self.armed.load(Ordering::SeqCst) {
            return;
        }
        let inbox = self.service.inbox(InboxQuery::for_group("finance")).await.unwrap();
        let request = inbox.items.first().expect("the held call has an open request");
        self.service.decide(&request.id, request.version, finance("ana")).await.unwrap();
        if let Some(runs) = &self.cancel_on {
            runs.request_cancel(&run.run_id).await.unwrap();
        }
    }
}

/// The agent `ops`, whose `transfer` needs an approval `service` files.
fn ops(service: Arc<StoreApprovalService>, executions: &Arc<AtomicUsize>) -> Arc<Runner> {
    let agent = LlmAgentBuilder::new("ops")
        .model(Arc::new(TransferModel) as Arc<dyn Llm>)
        .tool(Arc::new(TransferTool { executions: Arc::clone(executions) }))
        .require_tool_confirmation("transfer")
        .build()
        .unwrap();
    Arc::new(
        Runner::builder()
            .app_name("ops")
            .agent(Arc::new(agent))
            .session_service(Arc::new(InMemorySessionService::new()) as Arc<dyn SessionService>)
            .run_config(RunConfig::builder().approval_service(service).build())
            .action_ledger(Arc::new(InMemoryActionLedger::new()))
            .build()
            .unwrap(),
    )
}

/// A run that holds a call again while the request of an earlier, cancelled run is open gets
/// that request back, which names the earlier run. A decision made before the later run parks
/// still resumes it: it does not wait for a wake that went to the earlier one.
#[tokio::test]
async fn a_decision_made_before_a_later_run_parks_on_the_call_resumes_it() {
    let runs: Arc<dyn DurableRunStore> = Arc::new(InMemoryRunStore::new());
    let service = Arc::new(
        StoreApprovalService::new(Arc::new(InMemoryApprovalStore::new()))
            .with_run_store(Arc::clone(&runs))
            .with_router(ApprovalPolicy::new([ApproverSelector::group("finance")])),
    );
    let executions = Arc::new(AtomicUsize::new(0));
    let hooks = Arc::new(DecideBeforePark {
        service: service.clone(),
        armed: AtomicBool::new(false),
        cancel_on: None,
    });
    let worker = DurableWorker::new(Arc::clone(&runs))
        .with_agent("ops", ops(service.clone(), &executions))
        .with_hooks(hooks.clone())
        .with_config(
            DurableWorkerConfig::default()
                .with_worker_id("w")
                .with_poll_interval(Duration::from_millis(20)),
        )
        .spawn();
    let enqueue = |text: &str| {
        let run = NewRun::new("default", "ops", "alice", "ops", json!(text));
        let runs = Arc::clone(&runs);
        async move {
            let enqueued = runs.enqueue(run.with_session_id("pay-2")).await.unwrap();
            enqueued.record().unwrap().run_id.clone()
        }
    };

    let first = enqueue("send 50 USD").await;
    wait_for_run(&runs, &first, |run| run.state == RunState::Waiting).await;
    runs.request_cancel(&first).await.unwrap();

    hooks.armed.store(true, Ordering::SeqCst);
    let second = enqueue("send it now").await;
    let finished = wait_for_run(&runs, &second, |run| run.state.is_terminal()).await;
    worker.shutdown().await;
    assert_eq!(finished.state, RunState::Completed, "{finished:?}");
    assert_eq!(executions.load(Ordering::SeqCst), 1, "the approved call executes once");
    let decided = service.inbox(InboxQuery::for_group("finance")).await.unwrap();
    assert!(decided.items.is_empty(), "no second request was opened: {decided:?}");
}

/// The state of a run cancelled between the approval of its call and its park, and how often
/// it made the call; a run that holds the call of an earlier, cancelled run with `later`.
async fn cancelled_before_it_parks(later: bool) -> (RunState, usize) {
    let runs: Arc<dyn DurableRunStore> = Arc::new(InMemoryRunStore::new());
    let service = Arc::new(
        StoreApprovalService::new(Arc::new(InMemoryApprovalStore::new()))
            .with_run_store(Arc::clone(&runs))
            .with_router(ApprovalPolicy::new([ApproverSelector::group("finance")])),
    );
    let executions = Arc::new(AtomicUsize::new(0));
    let hooks = Arc::new(DecideBeforePark {
        service: service.clone(),
        armed: AtomicBool::new(!later),
        cancel_on: Some(Arc::clone(&runs)),
    });
    let worker = DurableWorker::new(Arc::clone(&runs))
        .with_agent("ops", ops(service, &executions))
        .with_hooks(hooks.clone())
        .with_config(
            DurableWorkerConfig::default()
                .with_worker_id("w")
                .with_poll_interval(Duration::from_millis(20)),
        )
        .spawn();
    let enqueue = |text: &str| {
        let run = NewRun::new("default", "ops", "alice", "ops", json!(text));
        let runs = Arc::clone(&runs);
        async move {
            let enqueued = runs.enqueue(run.with_session_id("pay-3")).await.unwrap();
            enqueued.record().unwrap().run_id.clone()
        }
    };
    let mut run = enqueue("send 50 USD").await;
    if later {
        wait_for_run(&runs, &run, |run| run.state == RunState::Waiting).await;
        runs.request_cancel(&run).await.unwrap();
        hooks.armed.store(true, Ordering::SeqCst);
        run = enqueue("send it now").await;
    }
    let finished = wait_for_run(&runs, &run, |run| run.state.is_terminal()).await;
    worker.shutdown().await;
    (finished.state, executions.load(Ordering::SeqCst))
}

/// A run cancelled after its call was approved and before it parked on it is cancelled, and
/// the approved call is not made.
#[tokio::test]
async fn a_run_cancelled_before_it_parks_on_an_approved_call_does_not_make_it() {
    let named = cancelled_before_it_parks(false).await;
    let later = cancelled_before_it_parks(true).await;
    assert_eq!([named, later], [(RunState::Cancelled, 0); 2]);
}
