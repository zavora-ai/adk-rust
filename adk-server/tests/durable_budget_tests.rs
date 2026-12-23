//! A durable run has one budget: a run that parks on an approval or a freeze, or that
//! another worker recovers after a crash, continues from what it has already used.
//!
//! Each limit is driven past a park, and a run already at its limit stops with the
//! `budget.*` outcome without another model call. One test kills its worker processes with
//! `SIGKILL`.

#![cfg(feature = "background")]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{
    Agent, ApprovalScope, ApprovalStore, Content, DurableRunStore, GovernanceControl,
    InMemoryActionLedger, InMemoryApprovalStore, InMemoryRunStore, Llm, LlmRequest, LlmResponse,
    LlmResponseStream, MeteredUsage, NewRun, Part, Result, RunBudget, RunCheckpointRef, RunRecord,
    RunState, Tool, ToolApproval, ToolContext, ToolEffect, UsageCall, UsageMetadata, UsageUnit,
    UsageVector, meter_usage,
};
use adk_runner::Runner;
use adk_server::background::{DurableWorker, DurableWorkerConfig, WorkerHandle};
use adk_session::{
    InMemorySessionService, SessionService, SqliteActionLedger, SqliteRunStore,
    SqliteSessionService,
};
use async_trait::async_trait;
use serde_json::{Value, json};

const TTL: Duration = Duration::from_millis(300);

/// Tokens and cost every model call of [`Worker`] reports.
const TOKENS_PER_CALL: u64 = 100;
const COST_PER_CALL: u64 = 1_000;

/// A model that never finishes: every turn calls `act` with a new argument, so every turn
/// needs its own approval.
#[derive(Default)]
struct Restless {
    calls: AtomicU64,
}

#[async_trait]
impl Llm for Restless {
    fn name(&self) -> &str {
        "restless"
    }

    async fn generate_content(&self, _req: LlmRequest, _stream: bool) -> Result<LlmResponseStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Box::pin(futures::stream::iter([Ok(asks_to_act(call))])))
    }
}

/// The answer to model call number `call`: a call of `act` with an argument of its own.
fn asks_to_act(call: u64) -> LlmResponse {
    let content = Content {
        role: "model".to_string(),
        parts: vec![Part::FunctionCall {
            name: "act".to_string(),
            args: json!({ "step": call }),
            id: Some(format!("call-{call}")),
            thought_signature: None,
        }],
    };
    LlmResponse {
        content: Some(content),
        turn_complete: true,
        usage_metadata: Some(UsageMetadata {
            prompt_token_count: 60,
            candidates_token_count: 40,
            total_token_count: TOKENS_PER_CALL as i32,
            cost: Some(COST_PER_CALL as f64 / 1_000_000.0),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Renders one image per call after `takes`, and freezes `freeze` inside the call when set.
struct Act {
    executions: Arc<AtomicU64>,
    takes: Duration,
    freeze: Arc<Mutex<Option<GovernanceControl>>>,
}

#[async_trait]
impl Tool for Act {
    fn name(&self) -> &str {
        "act"
    }

    fn description(&self) -> &str {
        "acts once"
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::NonIdempotent
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        let images = UsageVector::new().with(UsageUnit::Images, 1);
        let call = UsageCall::new("test", "image-model")
            .with_max_cost_micro_usd(0)
            .with_units(images.clone());
        let mut usage = MeteredUsage::default();
        usage.cost_micro_usd = Some(0);
        usage.units = images;
        meter_usage(call, async { Ok(((), usage)) }).await?;
        tokio::time::sleep(self.takes).await;
        self.executions.fetch_add(1, Ordering::SeqCst);
        if let Some(control) = self.freeze.lock().unwrap().take() {
            control.freeze("incident 7");
        }
        Ok(json!({ "status": "acted" }))
    }
}

/// One run's stores and counters, shared by every worker that serves it as separate
/// processes over shared backends would share them.
struct World {
    runs: Arc<dyn DurableRunStore>,
    sessions: Arc<InMemorySessionService>,
    approvals: Arc<InMemoryApprovalStore>,
    ledger: Arc<InMemoryActionLedger>,
    model: Arc<Restless>,
    executions: Arc<AtomicU64>,
    takes: Duration,
    approved: bool,
    freeze: Arc<Mutex<Option<GovernanceControl>>>,
    control: Option<GovernanceControl>,
}

impl World {
    fn new() -> Self {
        Self {
            runs: Arc::new(InMemoryRunStore::new()),
            sessions: Arc::new(InMemorySessionService::new()),
            approvals: Arc::new(InMemoryApprovalStore::new()),
            ledger: Arc::new(InMemoryActionLedger::new()),
            model: Arc::default(),
            executions: Arc::default(),
            takes: Duration::ZERO,
            approved: true,
            freeze: Arc::default(),
            control: None,
        }
    }

    /// Tool calls run without a person's approval.
    fn unapproved(mut self) -> Self {
        self.approved = false;
        self
    }

    fn agent(&self) -> Arc<dyn Agent> {
        let mut agent = LlmAgentBuilder::new("ops")
            .model(Arc::clone(&self.model) as Arc<dyn Llm>)
            .tool(Arc::new(Act {
                executions: Arc::clone(&self.executions),
                takes: self.takes,
                freeze: Arc::clone(&self.freeze),
            }));
        if self.approved {
            agent = agent.require_tool_confirmation("act");
        }
        Arc::new(agent.build().unwrap())
    }

    /// A worker of its own over the shared stores, whose runner holds runs to `budget`.
    fn worker(&self, id: &str, budget: Option<RunBudget>) -> WorkerHandle {
        self.worker_over(id, budget, Arc::clone(&self.sessions) as Arc<dyn SessionService>)
    }

    /// [`worker`](Self::worker) with sessions of its own.
    fn worker_over(
        &self,
        id: &str,
        budget: Option<RunBudget>,
        sessions: Arc<dyn SessionService>,
    ) -> WorkerHandle {
        let mut runner = Runner::builder()
            .app_name("ops")
            .agent(self.agent())
            .session_service(sessions)
            .approval_store(Arc::clone(&self.approvals) as Arc<dyn ApprovalStore>)
            .action_ledger(Arc::clone(&self.ledger) as Arc<dyn adk_core::ActionLedger>);
        if let Some(budget) = budget {
            runner = runner.budget(budget);
        }
        if let Some(control) = &self.control {
            runner = runner.governance(control.clone());
        }
        let mut worker = DurableWorker::new(Arc::clone(&self.runs))
            .with_agent("ops", Arc::new(runner.build().unwrap()))
            .with_config(
                DurableWorkerConfig::default()
                    .with_worker_id(id)
                    .with_lease_ttl(TTL)
                    .with_poll_interval(Duration::from_millis(10)),
            );
        if let Some(control) = &self.control {
            worker = worker.with_governance(control.clone());
        }
        worker.spawn()
    }

    async fn enqueue(&self, input: Value) -> RunRecord {
        let run = NewRun::new("default", "ops", "ana", "ops", input).with_session_id("s-1");
        self.runs.enqueue(run).await.unwrap().record().cloned().unwrap()
    }

    async fn run(&self, id: &str) -> RunRecord {
        self.runs.get(id).await.unwrap().unwrap()
    }

    /// Waits until `until` holds for the run, for at most ten seconds.
    async fn until(&self, id: &str, until: impl Fn(&RunRecord) -> bool) -> RunRecord {
        let started = tokio::time::Instant::now();
        loop {
            let run = self.run(id).await;
            if until(&run) {
                return run;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "timed out on {run:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Waits until a run seen `parked` has been claimed again and has stopped running.
    async fn settled_after(&self, parked: &RunRecord) -> RunRecord {
        self.until(&parked.run_id, |run| {
            run.lease_epoch > parked.lease_epoch
                && (run.state.is_terminal() || run.state == RunState::Waiting)
        })
        .await
    }

    /// Approves the calls a parked run holds and wakes it.
    async fn approve(&self, parked: &RunRecord) {
        let Some(RunCheckpointRef::AwaitingApproval { fingerprints, .. }) = &parked.checkpoint
        else {
            panic!("the run waits for no approval: {parked:?}");
        };
        let scope = ApprovalScope::new("ops", "ana", "s-1");
        for fingerprint in fingerprints {
            self.approvals.decide(&scope, fingerprint, ToolApproval::approve()).await.unwrap();
        }
        self.runs.wake(&parked.run_id).await.unwrap();
    }

    /// Approves every call the run holds until it ends, at most `most` times, and returns the
    /// ended run with the number of approvals.
    async fn approve_until_done(&self, id: &str, most: usize) -> (RunRecord, usize) {
        let mut run =
            self.until(id, |run| run.state.is_terminal() || run.state == RunState::Waiting).await;
        for approvals in 0..most {
            if run.state.is_terminal() {
                return (run, approvals);
            }
            self.approve(&run).await;
            run = self.settled_after(&run).await;
        }
        (run, most)
    }

    fn model_calls(&self) -> u64 {
        self.model.calls.load(Ordering::SeqCst)
    }
}

/// Drives an approval-gated run under `budget`, approving every call, and returns the ended
/// run with its model calls and tool executions.
async fn approve_through(budget: RunBudget, takes: Duration) -> (RunRecord, u64, u64) {
    let mut world = World::new();
    world.takes = takes;
    let worker = world.worker("w", Some(budget));
    let run = world.enqueue(json!("go")).await;
    let (ended, _) = world.approve_until_done(&run.run_id, 12).await;
    worker.shutdown().await;
    (ended, world.model_calls(), world.executions.load(Ordering::SeqCst))
}

fn assert_stopped_by_budget(run: &RunRecord, message: &str) {
    assert_eq!(run.state, RunState::Failed, "the budget ends the run: {run:?}");
    let error = run.error.as_deref().unwrap_or_default();
    assert!(error.contains(message), "expected '{message}' in '{error}'");
    assert_eq!(run.attempt, 1, "an exhausted budget is not retried");
}

#[tokio::test]
async fn an_approval_does_not_reset_the_model_call_limit() {
    let (run, calls, executions) =
        approve_through(RunBudget::new().max_model_calls(3), Duration::ZERO).await;
    assert_stopped_by_budget(&run, "3 of 3 model calls used");
    assert_eq!((calls, executions), (3, 3));
}

#[tokio::test]
async fn an_approval_does_not_reset_the_token_limit() {
    let (run, calls, _) =
        approve_through(RunBudget::new().max_total_tokens(2 * TOKENS_PER_CALL + 1), Duration::ZERO)
            .await;
    assert_stopped_by_budget(&run, "300 of 201 tokens used");
    assert_eq!(calls, 3);
}

#[tokio::test]
async fn an_approval_does_not_reset_the_cost_limit() {
    let (run, calls, _) =
        approve_through(RunBudget::new().max_cost_micro_usd(2 * COST_PER_CALL), Duration::ZERO)
            .await;
    assert_stopped_by_budget(&run, "budget exhausted: $0.002");
    assert_eq!(calls, 2);
}

#[tokio::test]
async fn an_approval_does_not_reset_the_tool_call_limit() {
    let (run, _, executions) =
        approve_through(RunBudget::new().max_tool_calls(2), Duration::ZERO).await;
    assert_stopped_by_budget(&run, "tool calls");
    // A held call is reserved again when its approval resumes it and counts once.
    assert_eq!(executions, 2);
}

#[tokio::test]
async fn an_approval_does_not_reset_a_unit_cap() {
    let mut world = World::new();
    world.takes = Duration::ZERO;
    let worker = world.worker("w", Some(RunBudget::new().max_units(UsageUnit::Images, 2)));
    let run = world.enqueue(json!("go")).await;
    let (_, approvals) = world.approve_until_done(&run.run_id, 5).await;
    worker.shutdown().await;
    assert_eq!(approvals, 5);
    // The capped call is refused as a tool error, so the run goes on without images.
    assert_eq!(world.executions.load(Ordering::SeqCst), 2, "two images across five approvals");
}

#[tokio::test]
async fn an_approval_does_not_reset_the_time_limit_and_parked_time_is_free() {
    let mut world = World::new();
    world.takes = Duration::from_millis(120);
    let worker =
        world.worker("w", Some(RunBudget::new().max_wall_time(Duration::from_millis(300))));
    let run = world.enqueue(json!("go")).await;
    // Longer than the whole limit: waiting for a person uses none of it.
    let parked = world.until(&run.run_id, |run| run.state == RunState::Waiting).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    world.approve(&parked).await;
    world.settled_after(&parked).await;
    let (ended, _) = world.approve_until_done(&run.run_id, 12).await;
    worker.shutdown().await;
    assert_stopped_by_budget(&ended, "of 300ms wall time elapsed");
    let executions = world.executions.load(Ordering::SeqCst);
    assert!((1..=3).contains(&executions), "{executions} calls of 120 ms fit in 300 ms");
}

#[tokio::test]
async fn a_budget_in_the_runs_input_holds_across_approvals() {
    let world = World::new();
    let worker = world.worker("w", None);
    let run = world
        .enqueue(json!({ "text": "go", "runLimits": { "budget": { "maxModelCalls": 2 } } }))
        .await;
    let (ended, _) = world.approve_until_done(&run.run_id, 12).await;
    worker.shutdown().await;
    assert_stopped_by_budget(&ended, "2 of 2 model calls used");
    assert_eq!(world.model_calls(), 2);
}

#[tokio::test]
async fn an_unfreeze_does_not_reset_the_budget() {
    let control = GovernanceControl::new();
    let mut world = World::new().unapproved();
    world.control = Some(control.clone());
    let worker = world.worker("w", Some(RunBudget::new().max_model_calls(3)));
    *world.freeze.lock().unwrap() = Some(control.clone());
    let run = world.enqueue(json!("go")).await;
    let mut run = world.until(&run.run_id, |run| run.state == RunState::Waiting).await;
    // Every turn acts once and then meets a freeze, so each lift buys one more turn.
    for _ in 0..5 {
        if run.state.is_terminal() {
            break;
        }
        *world.freeze.lock().unwrap() = Some(control.clone());
        control.unfreeze();
        run = world.settled_after(&run).await;
    }
    worker.shutdown().await;
    assert_stopped_by_budget(&run, "3 of 3 model calls used");
    assert_eq!(world.model_calls(), 3);
}

#[tokio::test]
async fn a_recovered_run_continues_its_budget() {
    let mut world = World::new().unapproved();
    world.takes = Duration::from_millis(60);
    let budget = RunBudget::new().max_model_calls(6);
    let first = world.worker("a", Some(budget.clone()));
    let run = world.enqueue(json!("go")).await;
    while world.model_calls() < 4 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    first.abort();
    assert_eq!(world.run(&run.run_id).await.state, RunState::Running, "no outcome written");

    let second = world.worker("b", Some(budget));
    let ended = world.until(&run.run_id, |run| run.state.is_terminal()).await;
    second.shutdown().await;
    assert_eq!((ended.state, ended.attempt), (RunState::Failed, 2), "{ended:?}");
    assert!(ended.error.as_deref().unwrap_or_default().contains("6 of 6 model calls used"));
    assert_eq!(world.model_calls(), 6, "both attempts share one limit");
}

#[tokio::test]
async fn a_run_over_a_lowered_limit_stops_without_another_model_call() {
    let world = World::new();
    let first = world.worker("a", None);
    let run = world.enqueue(json!("go")).await;
    let (parked, approvals) = world.approve_until_done(&run.run_id, 3).await;
    assert_eq!((parked.state, approvals), (RunState::Waiting, 3));
    first.shutdown().await;
    assert_eq!(world.model_calls(), 4);

    // The process restarts with a limit the run has already passed.
    let second = world.worker("b", Some(RunBudget::new().max_model_calls(2)));
    world.approve(&parked).await;
    let ended = world.until(&run.run_id, |run| run.state.is_terminal()).await;
    second.shutdown().await;
    assert_stopped_by_budget(&ended, "4 of 2 model calls used");
    assert_eq!(world.model_calls(), 4);
    let session = world
        .sessions
        .get(adk_session::GetRequest {
            app_name: "ops".into(),
            user_id: "ana".into(),
            session_id: "s-1".into(),
            num_recent_events: None,
            after: None,
        })
        .await
        .unwrap();
    let last = session.events().all().pop().unwrap();
    assert_eq!(last.llm_response.error_code.as_deref(), Some("budget.model_calls"));
}

#[tokio::test]
async fn runs_of_one_session_do_not_share_a_budget() {
    let world = World::new();
    let worker = world.worker("w", Some(RunBudget::new().max_model_calls(2)));
    for expected in [2, 4] {
        let run = world.enqueue(json!("go")).await;
        let (ended, _) = world.approve_until_done(&run.run_id, 12).await;
        assert_stopped_by_budget(&ended, "2 of 2 model calls used");
        assert_eq!(world.model_calls(), expected);
    }
    worker.shutdown().await;
}

/// The run's processes share nothing but a database file, as after a restart.
#[tokio::test]
async fn a_restarted_process_reads_the_spend_from_its_session_store() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.path().join("sessions.db").display());
    let world = World::new();
    let mut parked = None;
    for id in ["a", "b", "c", "d"] {
        let sessions = SqliteSessionService::new(&url).await.unwrap();
        sessions.migrate().await.unwrap();
        let worker = world.worker_over(
            id,
            Some(RunBudget::new().max_model_calls(2)),
            Arc::new(sessions) as Arc<dyn SessionService>,
        );
        let run = match &parked {
            None => {
                let run = world.enqueue(json!("go")).await;
                world.until(&run.run_id, |run| run.state == RunState::Waiting).await
            }
            Some(run) => {
                world.approve(run).await;
                world.settled_after(run).await
            }
        };
        worker.shutdown().await;
        if run.state.is_terminal() {
            assert_stopped_by_budget(&run, "2 of 2 model calls used");
            assert_eq!(world.model_calls(), 2);
            return;
        }
        parked = Some(run);
    }
    panic!("four processes made {} model calls", world.model_calls());
}

const KILL_DIR: &str = "ADK_BUDGET_KILL_DIR";
const KILL_STALL_AT: &str = "ADK_BUDGET_KILL_STALL_AT";
const KILL_LIMIT: u64 = 5;

/// What the run's processes did, one line each, on disk before the next step begins.
struct Journal(PathBuf);

impl Journal {
    fn of(dir: &Path) -> Self {
        Self(dir.join("journal.log"))
    }

    fn write(&self, line: &str) {
        let mut file = std::fs::File::options().create(true).append(true).open(&self.0).unwrap();
        writeln!(file, "{line}").unwrap();
        file.sync_all().unwrap();
    }

    fn lines(&self) -> Vec<String> {
        let text = std::fs::read_to_string(&self.0).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    fn model_calls(&self) -> u64 {
        self.lines().iter().filter(|line| line.starts_with("model")).count() as u64
    }
}

/// [`Restless`], numbering its calls across the processes that share its journal.
struct JournaledModel(Journal);

#[async_trait]
impl Llm for JournaledModel {
    fn name(&self) -> &str {
        "restless"
    }

    async fn generate_content(&self, _req: LlmRequest, _stream: bool) -> Result<LlmResponseStream> {
        let call = self.0.model_calls() + 1;
        self.0.write(&format!("model {call}"));
        Ok(Box::pin(futures::stream::iter([Ok(asks_to_act(call))])))
    }
}

/// Journals each call as it starts; the call of step `stall_at` never returns.
struct JournaledAct {
    journal: Journal,
    stall_at: u64,
}

#[async_trait]
impl Tool for JournaledAct {
    fn name(&self) -> &str {
        "act"
    }

    fn description(&self) -> &str {
        "acts once"
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::NonIdempotent
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        let step = args["step"].as_u64().unwrap_or_default();
        self.journal.write(&format!("act {step}"));
        if step == self.stall_at {
            // The parent kills this process here.
            std::future::pending::<()>().await;
        }
        Ok(json!({ "status": "acted" }))
    }
}

async fn run_store(dir: &Path) -> Arc<dyn DurableRunStore> {
    let store = SqliteRunStore::new(&database(dir, "runs")).await.unwrap();
    store.migrate().await.unwrap();
    Arc::new(store)
}

fn database(dir: &Path, name: &str) -> String {
    format!("sqlite://{}?mode=rwc", dir.join(format!("{name}.db")).display())
}

/// Serves the run in `ADK_BUDGET_KILL_DIR` from its database files until the run ends.
#[tokio::test]
#[ignore = "the worker process of a_killed_worker_process_does_not_reset_the_budget; does nothing alone"]
async fn worker_process() {
    let Ok(dir) = std::env::var(KILL_DIR) else { return };
    let dir = PathBuf::from(dir);
    let stall_at = std::env::var(KILL_STALL_AT).unwrap().parse().unwrap();
    let sessions = SqliteSessionService::new(&database(&dir, "sessions")).await.unwrap();
    sessions.migrate().await.unwrap();
    let ledger = SqliteActionLedger::new(&database(&dir, "ledger")).await.unwrap();
    ledger.migrate().await.unwrap();
    let agent = LlmAgentBuilder::new("ops")
        .model(Arc::new(JournaledModel(Journal::of(&dir))))
        .tool(Arc::new(JournaledAct { journal: Journal::of(&dir), stall_at }))
        .build()
        .unwrap();
    let runner = Runner::builder()
        .app_name("ops")
        .agent(Arc::new(agent) as Arc<dyn Agent>)
        .session_service(Arc::new(sessions) as Arc<dyn SessionService>)
        .action_ledger(Arc::new(ledger) as Arc<dyn adk_core::ActionLedger>)
        .budget(RunBudget::new().max_model_calls(KILL_LIMIT))
        .build()
        .unwrap();
    let runs = run_store(&dir).await;
    let worker = DurableWorker::new(Arc::clone(&runs))
        .with_agent("ops", Arc::new(runner))
        .with_config(
            DurableWorkerConfig::default()
                .with_worker_id(format!("process-{}", std::process::id()))
                .with_lease_ttl(Duration::from_secs(1))
                .with_poll_interval(Duration::from_millis(20)),
        )
        .spawn();
    while !runs.list(Default::default()).await.unwrap().iter().all(|run| run.state.is_terminal()) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    worker.shutdown().await;
}

/// Starts this test binary as a worker process over `dir`.
fn start_worker_process(dir: &Path, stall_at: u64) -> tokio::process::Child {
    tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["worker_process", "--exact", "--ignored", "--nocapture"])
        .env(KILL_DIR, dir)
        .env(KILL_STALL_AT, stall_at.to_string())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

/// Two worker processes die by `SIGKILL` while a tool runs, with no chance to write anything
/// down, and a third finishes the run within what the first two left of its limit.
#[tokio::test]
async fn a_killed_worker_process_does_not_reset_the_budget() {
    let dir = tempfile::tempdir().unwrap();
    let runs = run_store(dir.path()).await;
    let run = NewRun::new("default", "ops", "ana", "ops", json!("go")).with_session_id("s-1");
    let run = runs.enqueue(run).await.unwrap().record().cloned().unwrap();
    let journal = Journal::of(dir.path());
    let patience = Duration::from_secs(60);

    for stall_at in [2, 4] {
        let mut process = start_worker_process(dir.path(), stall_at);
        let stalled = format!("act {stall_at}");
        let started = tokio::time::Instant::now();
        while !journal.lines().contains(&stalled) {
            assert!(started.elapsed() < patience, "no '{stalled}' in {:?}", journal.lines());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        process.kill().await.unwrap();
        let killed = runs.get(&run.run_id).await.unwrap().unwrap();
        assert_eq!(killed.state, RunState::Running, "no outcome written: {killed:?}");
    }
    let mut process = start_worker_process(dir.path(), u64::MAX);
    let status = tokio::time::timeout(patience, process.wait()).await.unwrap().unwrap();
    assert!(status.success(), "{status}");

    assert_eq!(journal.model_calls(), KILL_LIMIT, "{:?}", journal.lines());
    let ended = runs.get(&run.run_id).await.unwrap().unwrap();
    assert_eq!((ended.state, ended.attempt), (RunState::Failed, 3), "{ended:?}");
    assert!(ended.error.as_deref().unwrap_or_default().contains("5 of 5 model calls used"));
}
