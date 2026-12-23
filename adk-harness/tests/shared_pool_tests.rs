//! More agents run side by side than their connection pool has connections.
//!
//! A `ParallelAgent` stops polling all its members at each event it yields, and the runner saves
//! that event before it asks for the next. Members that were waiting for a connection, or had one,
//! then kept the save out of the pool, and the run failed with
//! `pool timed out while waiting for an open connection`.
//!
//! The PostgreSQL tests are `#[ignore]`d because they need a server; CI's postgres job runs them
//! (`scripts/test-postgres.sh`).

#![cfg(all(feature = "runner", feature = "team"))]

use std::sync::Arc;
use std::time::Duration;

use adk_agent::{LlmAgentBuilder, ParallelAgent};
use adk_core::{
    ActionLedger, Agent, ApprovalStore, Content, Event, SpendKey, SpendLedger, SpendPeriod,
    ToolEffect,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{CreateRequest, SessionService};
use adk_tool::FunctionTool;
use futures::StreamExt;
use serde_json::json;

/// Ledgered calls each member makes.
const CALLS: usize = 4;

/// The stores of a run, all over one pool.
struct Stores {
    sessions: Arc<dyn SessionService>,
    spend: Arc<dyn SpendLedger>,
    actions: Arc<dyn ActionLedger>,
    approvals: Arc<dyn ApprovalStore>,
}

/// Runs `members` agents side by side over `stores`; an error of any member fails the test.
async fn agents_run_side_by_side(stores: Stores, members: usize) {
    let app = format!("app-{}", uuid::Uuid::new_v4());
    let agents = (0..members)
        .map(|member| {
            let call = |call| ScriptedResponse::function_call("note", json!({ "call": call }));
            let mut script: Vec<_> = (0..CALLS).map(call).collect();
            script.push(ScriptedResponse::text("done"));
            let note = FunctionTool::new("note", "Notes a call", |_ctx, args| async { Ok(args) })
                .with_effect(ToolEffect::Idempotent);
            let agent = LlmAgentBuilder::new(format!("member-{member}"))
                .model(Arc::new(ScriptedLlm::new("scripted", script)))
                .tool(Arc::new(note))
                .build()
                .unwrap();
            Arc::new(agent) as Arc<dyn Agent>
        })
        .collect();
    let runner = Runner::builder()
        .app_name(&app)
        .agent(Arc::new(ParallelAgent::new("team", agents)) as Arc<dyn Agent>)
        .session_service(stores.sessions.clone())
        .spend_ledger(stores.spend.clone())
        .action_ledger(stores.actions)
        .approval_store(stores.approvals)
        .build()
        .unwrap();
    stores
        .sessions
        .create(CreateRequest {
            app_name: app.clone(),
            user_id: "user".into(),
            session_id: Some("session".into()),
            state: Default::default(),
        })
        .await
        .unwrap();

    let events: Vec<Event> = runner
        .run_str("user", "session", Content::new("user").with_text("go"))
        .await
        .unwrap()
        .map(|event| event.expect("no run error"))
        .collect()
        .await;
    let done = events
        .iter()
        .filter_map(|event| event.llm_response.content.as_ref())
        .filter(|content| content.parts.iter().any(|part| part.text() == Some("done")))
        .count();
    assert_eq!(done, members);
    let spent = stores.spend.spent(&SpendKey::org(app), SpendPeriod::Lifetime).await.unwrap();
    assert!(spent > 0);
}

/// Builds [`Stores`] over one pool, migrated.
macro_rules! stores {
    ($pool:expr; $sessions:ident, $spend:ident, $actions:ident, $approvals:ident) => {{
        let pool = $pool;
        let sessions = adk_session::$sessions::from_pool(pool.clone());
        let spend = adk_session::$spend::from_pool(pool.clone());
        let actions = adk_session::$actions::from_pool(pool.clone());
        let approvals = adk_session::$approvals::from_pool(pool);
        sessions.migrate().await.unwrap();
        spend.migrate().await.unwrap();
        actions.migrate().await.unwrap();
        approvals.migrate().await.unwrap();
        Stores {
            sessions: Arc::new(sessions),
            spend: Arc::new(spend),
            actions: Arc::new(actions),
            approvals: Arc::new(approvals),
        }
    }};
}

mod sqlite {
    use super::*;

    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

    async fn run(members: usize, connections: u32) {
        let dir = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(dir.path().join("agents.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(30));
        let pool = SqlitePoolOptions::new()
            .max_connections(connections)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options)
            .await
            .unwrap();
        let stores = stores!(
            pool;
            SqliteSessionService, SqliteSpendLedger, SqliteActionLedger, SqliteApprovalStore
        );
        agents_run_side_by_side(stores, members).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn twenty_four_agents_share_ten_connections() {
        run(24, 10).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn four_agents_share_two_connections() {
        run(4, 2).await;
    }
}

#[cfg(feature = "postgres")]
mod postgres {
    use super::*;

    use sqlx::postgres::PgPoolOptions;

    async fn run(members: usize, connections: u32) {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres@localhost:5432/postgres".to_string());
        let pool = PgPoolOptions::new()
            .max_connections(connections)
            .acquire_timeout(Duration::from_secs(10))
            .connect(&url)
            .await
            .unwrap();
        let stores = stores!(
            pool;
            PostgresSessionService, PostgresSpendLedger, PostgresActionLedger,
            PostgresApprovalStore
        );
        agents_run_side_by_side(stores, members).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs DATABASE_URL; CI's postgres job runs it"]
    async fn twenty_four_agents_share_ten_connections() {
        run(24, 10).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs DATABASE_URL; CI's postgres job runs it"]
    async fn four_agents_share_two_connections() {
        run(4, 2).await;
    }
}
