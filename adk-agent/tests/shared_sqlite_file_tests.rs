//! Parallel agents and the runner write to one SQLite file.
//!
//! A `ParallelAgent` stops polling all its members at each event it yields, and the runner saves
//! that event before it asks for the next. A member that was inside a store's transaction then
//! kept the write lock, and the run failed with `database is locked` after the busy timeout.

use std::collections::HashMap;
use std::sync::Arc;

use adk_agent::{LlmAgentBuilder, ParallelAgent};
use adk_auth::signed_audit::{AuditLog, Ed25519Signer};
use adk_core::{
    Agent, ApprovalScope, ApprovalStore, BudgetLedger, BudgetPath, BudgetWindow, Charge, Content,
    Event, InMemoryReceiptSink, SpendKey, SpendLedger, SpendPeriod, ToolApproval,
    ToolConfirmationRequest, ToolEffect, TurnClaim, TurnJournal, TurnKey, TurnRecord,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{
    CreateRequest, SessionService, SqliteActionLedger, SqliteApprovalStore, SqliteAuditLogStore,
    SqliteBudgetLedger, SqliteSessionService, SqliteSpendLedger, SqliteTurnJournal,
};
use adk_tool::FunctionTool;
use futures::StreamExt;
use serde_json::{Value, json};

const MEMBERS: usize = 4;
/// Ledgered calls each member makes before and after the call a person approves.
const CALLS: usize = 12;

/// Runs one turn and returns its events; an error of any member fails the test.
async fn run(runner: &Runner, text: &str) -> Vec<Event> {
    let events: Vec<_> = runner
        .run_str("user", "session", Content::new("user").with_text(text))
        .await
        .unwrap()
        .collect()
        .await;
    events.into_iter().map(|event| event.expect("no run error")).collect()
}

/// Charges the budget of the member that calls it, and records the call as a finished turn.
fn record(budgets: Arc<SqliteBudgetLedger>, turns: Arc<SqliteTurnJournal>) -> FunctionTool {
    FunctionTool::new("record", "Records one paid step", move |_ctx, args: Value| {
        let (budgets, turns) = (budgets.clone(), turns.clone());
        async move {
            let step = args["step"].as_str().unwrap().to_string();
            let turn = TurnKey::new("team", &step, "digest");
            assert_eq!(turns.claim(&turn).await?, TurnClaim::Fresh);
            let hold = budgets.reserve(&BudgetPath::new(["team"])?, &step, 5).await?;
            budgets.charge(hold, Charge::Known(1)).await?;
            turns
                .complete(&turn, TurnRecord::answered(json!({ "step": step }), Vec::new()))
                .await?;
            Ok(json!({ "recorded": step }))
        }
    })
    .with_effect(ToolEffect::Idempotent)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_agents_share_one_file_with_the_session_and_every_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.path().join("agent.db").display());
    let sessions = SqliteSessionService::new(&url).await.unwrap();
    sessions.migrate().await.unwrap();
    let pool = sessions.pool().clone();
    let spend = Arc::new(SqliteSpendLedger::from_pool(pool.clone()));
    spend.migrate().await.unwrap();
    let budgets = Arc::new(SqliteBudgetLedger::from_pool(pool.clone()));
    budgets.migrate().await.unwrap();
    let actions = Arc::new(SqliteActionLedger::from_pool(pool.clone()));
    actions.migrate().await.unwrap();
    let approvals = Arc::new(SqliteApprovalStore::from_pool(pool.clone()));
    approvals.migrate().await.unwrap();
    let turns = Arc::new(SqliteTurnJournal::from_pool(pool.clone()));
    turns.migrate().await.unwrap();
    let audit_store = Arc::new(SqliteAuditLogStore::from_pool(pool.clone()));
    audit_store.migrate().await.unwrap();
    let signer = Arc::new(Ed25519Signer::generate("audit.team.test").unwrap());
    let audit = AuditLog::builder(audit_store, "team", signer).open().await.unwrap();
    let audit = Arc::new(audit);
    let receipts = Arc::new(InMemoryReceiptSink::default());

    let members = (0..MEMBERS)
        .map(|member| {
            let step = |call: usize| {
                let step = format!("{member}-{call}");
                ScriptedResponse::function_call("record", json!({ "step": step }))
            };
            let mut script: Vec<_> = (0..CALLS).map(step).collect();
            script.push(ScriptedResponse::function_call("publish", json!({ "member": member })));
            script.extend((CALLS..2 * CALLS).map(step));
            script.push(ScriptedResponse::text("done"));
            let publish =
                FunctionTool::new("publish", "Publishes the work", |_ctx, args| async { Ok(args) });
            let agent = LlmAgentBuilder::new(format!("member-{member}"))
                .model(Arc::new(ScriptedLlm::new("scripted", script)))
                .tool(Arc::new(record(budgets.clone(), turns.clone())))
                .tool(Arc::new(publish))
                .require_tool_confirmation("publish")
                .build()
                .unwrap();
            Arc::new(agent) as Arc<dyn Agent>
        })
        .collect();
    let sessions: Arc<dyn SessionService> = Arc::new(sessions);
    let runner = Runner::builder()
        .app_name("acme")
        .agent(Arc::new(ParallelAgent::new("team", members)) as Arc<dyn Agent>)
        .session_service(sessions.clone())
        .spend_ledger(spend.clone())
        .action_ledger(actions)
        .approval_store(approvals.clone())
        .audit_log(audit.clone())
        .receipt_sink(receipts.clone())
        .build()
        .unwrap();
    sessions
        .create(CreateRequest {
            app_name: "acme".into(),
            user_id: "user".into(),
            session_id: Some("session".into()),
            state: HashMap::new(),
        })
        .await
        .unwrap();

    let held: Vec<ToolConfirmationRequest> = run(&runner, "go")
        .await
        .into_iter()
        .filter_map(|event| event.actions.tool_confirmation)
        .collect();
    assert_eq!(held.len(), MEMBERS, "{held:?}");
    let scope = ApprovalScope::new("acme", "user", "session");
    for request in &held {
        approvals.decide(&scope, &request.fingerprint(), ToolApproval::approve()).await.unwrap();
    }

    let done = run(&runner, "")
        .await
        .iter()
        .filter_map(|event| event.llm_response.content.as_ref())
        .filter(|content| content.parts.iter().any(|part| part.text() == Some("done")))
        .count();
    assert_eq!(done, MEMBERS);
    let team = BudgetPath::new(["team"]).unwrap();
    let usage = budgets.usage(&team, &BudgetWindow::Lifetime).await.unwrap();
    assert_eq!(usage.charged_micro_usd, (MEMBERS * 2 * CALLS) as u64);
    assert!(audit.size().await >= (MEMBERS * (2 * CALLS + 1)) as u64);
    assert!(spend.spent(&SpendKey::org("acme"), SpendPeriod::Lifetime).await.unwrap() > 0);
    assert!(!receipts.receipts().await.is_empty());
}
