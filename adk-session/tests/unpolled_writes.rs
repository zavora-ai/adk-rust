//! No store operation of a run keeps a database lock or a pool connection while its caller is not
//! polled, and a write whose caller is dropped still ends.
//!
//! An agent's stream stops polling its work at each event it yields, and the runner saves that
//! event before it asks for the next. A transaction left open there kept SQLite's write lock, so
//! the save failed with `database is locked`; on PostgreSQL it kept a row or an advisory lock,
//! and the next writer of the row waited without a limit.
//!
//! Each case pauses one operation at each of its suspension points while a second pool writes,
//! as a second process would: the session's next event on SQLite, which has one write lock, and
//! the same operation on the same rows on PostgreSQL, whose cases need a server at
//! `DATABASE_URL`. The `one_connection` cases use one pool of a single connection for both: a
//! statement paused with the connection, or first in line for it, kept every other member of the
//! run and the runner out of the pool until `pool timed out while waiting for an open connection`.

#![cfg(any(feature = "sqlite", feature = "postgres"))]

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_auth::signed_audit::{AuditExport, AuditLog, AuditSigner, Ed25519Signer, NoteVerifier};
use adk_core::audit_log::{
    AuditAppend, AuditCheckpoint, AuditHash, AuditLogEntry, AuditLogStore, AuditRecordDraft,
    AuditRecordKind,
};
use adk_core::conformance::paused_caller::{dropped_at_each_pause, holds_nobody_up};
use adk_core::identity::{AdkIdentity, AppName, SessionId, UserId};
use adk_core::principal::SubjectRef;
use adk_core::{
    ActionLedger, ActionOutcome, ActionRecord, ApprovalPolicy, ApprovalRequest,
    ApprovalRequestQuery, ApprovalScope, ApprovalStore, ApproverSelector, BudgetHoldState,
    BudgetLedger, BudgetPath, BudgetWindow, Charge, DurableRunStore, NewRun, OnConflict, SpendKey,
    SpendLedger, SpendLimits, SpendPeriod, ToolApproval, ToolConfirmationRequest, ToolEffect,
    TurnJournal, TurnKey, TurnRecord,
};
use adk_session::{AppendEventRequest, CreateRequest, Event, GetRequest, SessionService};
use serde_json::json;

/// One handle over each store of one database.
#[derive(Clone)]
struct Stores {
    sessions: Arc<dyn SessionService>,
    spend: Arc<dyn SpendLedger>,
    budgets: Arc<dyn BudgetLedger>,
    approvals: Arc<dyn ApprovalStore>,
    runs: Arc<dyn DurableRunStore>,
    audit: Arc<dyn AuditLogStore>,
    actions: Arc<dyn ActionLedger>,
    turns: Arc<dyn TurnJournal>,
    /// The organization whose lifetime spend is limited to one micro-USD.
    limited: SpendKey,
}

/// Two handles over one database, and the session the runner saves events to.
struct Database {
    one: Stores,
    two: Stores,
    session: AdkIdentity,
    /// The database lets one transaction write at a time.
    one_writer: bool,
    _dir: Option<tempfile::TempDir>,
}

fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4())
}

async fn create(stores: &Stores, app: &str, session: &str) {
    let state = HashMap::from([("user:theme".to_string(), json!("dark"))]);
    stores
        .sessions
        .create(CreateRequest {
            app_name: app.into(),
            user_id: "user".into(),
            session_id: Some(session.into()),
            state,
        })
        .await
        .unwrap();
}

/// An event that writes the user's state, a row every session of the user shares.
fn event() -> Event {
    let mut event = Event::new("invocation");
    event.actions.state_delta.insert("user:theme".into(), json!("dark"));
    event
}

/// Saves the session's next event, as the runner does.
async fn save(stores: &Stores, session: &AdkIdentity) {
    let request = AppendEventRequest { identity: session.clone(), event: event() };
    stores.sessions.append_event_for_identity(request).await.unwrap();
}

impl Database {
    async fn new(one: Stores, two: Stores, dir: Option<tempfile::TempDir>) -> Self {
        let (app, session) = (unique("app"), unique("session"));
        create(&one, &app, &session).await;
        let session = AdkIdentity::new(
            AppName::new(app).unwrap(),
            UserId::new("user").unwrap(),
            SessionId::new(session).unwrap(),
        );
        Self { one, two, session, one_writer: dir.is_some(), _dir: dir }
    }

    /// Checks that `write`, paused anywhere, does not hold up the other handle's write.
    async fn check<F: Future>(&self, name: &str, write: impl Fn(&Stores) -> F) {
        if self.one_writer {
            holds_nobody_up(name, || write(&self.one), || save(&self.two, &self.session)).await;
        } else {
            holds_nobody_up(name, || write(&self.one), || write(&self.two)).await;
        }
    }
}

/// Waits until `done` returns `true`.
async fn eventually(what: &str, done: impl AsyncFn() -> bool) {
    for _ in 0..500 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} did not happen within five seconds");
}

async fn session(database: Database) {
    let app = database.session.app_name.to_string();
    database
        .check("create", |stores| {
            let (sessions, app) = (stores.sessions.clone(), app.clone());
            async move {
                let state = HashMap::from([("user:theme".to_string(), json!("dark"))]);
                let request = CreateRequest {
                    app_name: app,
                    user_id: "user".into(),
                    session_id: None,
                    state,
                };
                sessions.create(request).await.map(|_| ()).unwrap();
            }
        })
        .await;
    database
        .check("append_event_for_identity", |stores| {
            let sessions = stores.sessions.clone();
            let request = AppendEventRequest { identity: database.session.clone(), event: event() };
            async move { sessions.append_event_for_identity(request).await.unwrap() }
        })
        .await;
    database
        .check("append_event", |stores| {
            let (sessions, id) = (stores.sessions.clone(), database.session.session_id.to_string());
            async move { sessions.append_event(&id, event()).await.unwrap() }
        })
        .await;
    let request = || GetRequest {
        app_name: app.clone(),
        user_id: "user".into(),
        session_id: database.session.session_id.to_string(),
        num_recent_events: Some(1),
        after: None,
    };
    database
        .check("get", |stores| {
            let (sessions, request) = (stores.sessions.clone(), request());
            async move { sessions.get(request).await.map(|_| ()).unwrap() }
        })
        .await;

    // An event whose save was cancelled is in the session once.
    let saved = async |id: &str| {
        let request = GetRequest { num_recent_events: None, ..request() };
        let session = database.two.sessions.get(request).await.unwrap();
        session.events().all().iter().filter(|event| event.id == id).count()
    };
    let last = Mutex::new(String::new());
    dropped_at_each_pause(
        || {
            let event = event();
            *last.lock().unwrap() = event.id.clone();
            let request = AppendEventRequest { identity: database.session.clone(), event };
            async { database.one.sessions.append_event_for_identity(request).await.unwrap() }
        },
        async |_| {
            let id = last.lock().unwrap().clone();
            eventually("the cancelled save", async || saved(&id).await == 1).await;
        },
    )
    .await;
}

async fn spend(database: Database) {
    let key = SpendKey::org(unique("org"));
    database
        .check("spend reserve", |stores| {
            let (spend, key) = (stores.spend.clone(), key.clone());
            async move { spend.reserve(&key, 1).await.unwrap() }
        })
        .await;
    database
        .check("spend reserve, settle and read", |stores| {
            let (spend, key) = (stores.spend.clone(), key.clone());
            async move {
                let hold = spend.reserve(&key, 1).await.unwrap();
                spend.commit(hold, 1).await.unwrap();
                spend.commit_unreserved(&key, 1).await.unwrap();
                let hold = spend.reserve(&key, 1).await.unwrap();
                spend.release(hold).await.unwrap();
                spend.spent(&key, SpendPeriod::Day).await.unwrap();
            }
        })
        .await;

    // The limit has room for one hold, so a hold nobody settles refuses the next reservation.
    let limited = &database.one.limited;
    let finished = Mutex::new(None);
    dropped_at_each_pause(
        || async {
            let hold = database.one.spend.reserve(limited, 1).await.unwrap();
            *finished.lock().unwrap() = Some(hold);
        },
        async |pauses| {
            // The cancelled reservation may still be on its way; it is over once two in a row
            // succeed a moment apart.
            for _ in 0..2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                eventually(&format!("release after suspension {pauses}"), async || match database
                    .two
                    .spend
                    .reserve(limited, 1)
                    .await
                {
                    Ok(hold) => database.two.spend.release(hold).await.is_ok(),
                    Err(_) => false,
                })
                .await;
            }
        },
    )
    .await;
    let hold = finished.lock().unwrap().take().unwrap();
    database.one.spend.commit(hold, 1).await.unwrap();
    assert_eq!(database.two.spend.spent(limited, SpendPeriod::Lifetime).await.unwrap(), 1);

    // A cancelled settlement is recorded, because the call was paid for.
    let paid = SpendKey::org(unique("paid"));
    let mut holds = Vec::new();
    for _ in 0..40 {
        holds.push(database.one.spend.reserve(&paid, 0).await.unwrap());
    }
    let holds = Mutex::new(holds);
    dropped_at_each_pause(
        || {
            let hold = holds.lock().unwrap().pop().unwrap();
            async { database.one.spend.commit(hold, 1).await.unwrap() }
        },
        async |pauses| {
            eventually("the cancelled settlement", async || {
                let spent = database.two.spend.spent(&paid, SpendPeriod::Lifetime).await.unwrap();
                spent == pauses as u64
            })
            .await;
        },
    )
    .await;
}

async fn budgets(database: Database) {
    let node = BudgetPath::new([unique("programme")]).unwrap();
    let reserve = |stores: &Stores| {
        let (budgets, node, claim) = (stores.budgets.clone(), node.clone(), unique("claim"));
        async move { budgets.reserve(&node, &claim, 1).await.unwrap() }
    };
    database.check("budget reserve", reserve).await;
    let hold = reserve(&database.one).await;
    database
        .check("budget charge", |stores| {
            let (budgets, hold) = (stores.budgets.clone(), hold.clone());
            async move { budgets.charge(hold, Charge::Uncertain).await.unwrap() }
        })
        .await;
    database
        .check("budget reads", |stores| {
            let (budgets, node, claim) = (stores.budgets.clone(), node.clone(), hold.claim.clone());
            async move {
                budgets.hold(&claim).await.unwrap();
                budgets.usage(&node, &BudgetWindow::Lifetime).await.unwrap();
            }
        })
        .await;

    let (one, two) = (&database.one.budgets, &database.two.budgets);
    // A cancelled reservation is recorded under its claim, where a retry finds it, and a
    // cancelled charge is recorded, because the call was paid for.
    let claim = Mutex::new(String::new());
    dropped_at_each_pause(
        || {
            let next = unique("claim");
            *claim.lock().unwrap() = next.clone();
            let node = node.clone();
            async move { one.reserve(&node, &next, 1).await.unwrap() }
        },
        async |_| {
            let claim = claim.lock().unwrap().clone();
            eventually("the cancelled reservation", async || {
                two.hold(&claim).await.unwrap().is_some()
            })
            .await;
        },
    )
    .await;
    let mut holds = Vec::new();
    for _ in 0..40 {
        holds.push(reserve(&database.one).await);
    }
    let next = AtomicUsize::new(0);
    dropped_at_each_pause(
        || {
            let hold = holds[next.fetch_add(1, Ordering::Relaxed)].clone();
            async { one.charge(hold, Charge::Known(1)).await.unwrap() }
        },
        async |pauses| {
            eventually("the cancelled charge", async || {
                let hold = two.hold(&holds[pauses - 1].claim).await.unwrap();
                !matches!(hold.unwrap().state, BudgetHoldState::Held { .. })
            })
            .await;
        },
    )
    .await;
}

async fn actions(database: Database) {
    database
        .check("action ledger", |stores| {
            let actions = stores.actions.clone();
            async move {
                let effect = ToolEffect::Idempotent;
                let record = ActionRecord::new(unique("key"), "write_file", &json!({}), effect);
                actions.begin(&record).await.unwrap();
                let outcome = ActionOutcome::Failed { error: "failed".into() };
                actions.complete(&record.key, outcome).await.unwrap();
                actions.get(&record.key).await.unwrap();
            }
        })
        .await;

    // The outcome of a call is recorded when the run is cancelled as the call ends.
    let (one, two) = (&database.one.actions, &database.two.actions);
    let mut keys = Vec::new();
    for _ in 0..40 {
        let effect = ToolEffect::Idempotent;
        let record = ActionRecord::new(unique("key"), "write_file", &json!({}), effect);
        one.begin(&record).await.unwrap();
        keys.push(record.key);
    }
    let next = AtomicUsize::new(0);
    dropped_at_each_pause(
        || {
            let key = &keys[next.fetch_add(1, Ordering::Relaxed)];
            let outcome = ActionOutcome::Failed { error: "failed".into() };
            async move { one.complete(key, outcome).await.unwrap() }
        },
        async |pauses| {
            eventually("the cancelled outcome", async || {
                two.get(&keys[pauses - 1]).await.unwrap().unwrap().outcome.is_some()
            })
            .await;
        },
    )
    .await;
}

async fn turns(database: Database) {
    database
        .check("turn journal", |stores| {
            let turns = stores.turns.clone();
            async move {
                let turn = TurnKey::new("scope", unique("turn"), "digest");
                turns.claim(&turn).await.unwrap();
                let record = TurnRecord::answered(json!("yes"), Vec::new());
                turns.complete(&turn, record).await.unwrap();
                let turn = TurnKey::new("scope", unique("turn"), "digest");
                turns.claim(&turn).await.unwrap();
                turns.mark_uncertain(&turn).await.unwrap();
                let turn = TurnKey::new("scope", unique("turn"), "digest");
                turns.claim(&turn).await.unwrap();
                turns.release(&turn).await.unwrap();
            }
        })
        .await;
}

async fn approvals(database: Database) {
    let scope = ApprovalScope::new(unique("app"), "user", unique("session"));
    let request = ToolConfirmationRequest {
        tool_name: "write_file".into(),
        function_call_id: Some("call".into()),
        args: json!({ "path": "notes.md" }),
        origin: None,
        acting: None,
        evidence: Vec::new(),
    };
    let approve = |stores: &Stores| {
        let (approvals, scope, request) =
            (stores.approvals.clone(), scope.clone(), request.clone());
        async move {
            let fingerprint = request.fingerprint();
            approvals.record_pending(&scope, &request).await.unwrap();
            approvals.decide(&scope, &fingerprint, ToolApproval::approve()).await.unwrap();
        }
    };
    database.check("approval decide", approve).await;
    database
        .check("approval reads and take_decision", |stores| {
            let (approve, approvals) = (approve(stores), stores.approvals.clone());
            let (scope, fingerprint) = (scope.clone(), request.fingerprint());
            async move {
                approve.await;
                approvals.pending(&scope).await.unwrap();
                approvals.has_decision(&scope, &fingerprint).await.unwrap();
                approvals.take_decision(&scope, &fingerprint).await.unwrap();
            }
        })
        .await;
    database
        .check("approval requests", |stores| {
            let approvals = stores.approvals.clone();
            let policy = ApprovalPolicy::new([ApproverSelector::group("approvers")]);
            let request = ApprovalRequest::new(unique("id"), scope.clone(), &request, policy);
            async move {
                let mut request = approvals.create_request(&request).await.unwrap();
                let version = request.version;
                request.version += 1;
                assert!(approvals.replace_request(&request, version).await.unwrap());
                approvals.get_request(&request.id).await.unwrap();
                approvals.list_requests(&ApprovalRequestQuery::default()).await.unwrap();
                approvals.delegations_to(&SubjectRef::human("alice")).await.unwrap();
            }
        })
        .await;

    let (one, two) = (&database.one.approvals, &database.two.approvals);
    let fingerprint = request.fingerprint();
    dropped_at_each_pause(
        || async { one.decide(&scope, &fingerprint, ToolApproval::approve()).await.unwrap() },
        async |_| {
            eventually("the cancelled decision", async || {
                two.take_decision(&scope, &fingerprint).await.unwrap().is_some()
            })
            .await;
        },
    )
    .await;
}

async fn runs(database: Database) {
    let queue = unique("queue");
    database
        .check("run enqueue", |stores| {
            let runs = stores.runs.clone();
            let run = NewRun::new(&queue, "app", "user", "agent", json!({}))
                .with_concurrency_key("one-at-a-time", OnConflict::Enqueue)
                .with_idempotency_key(unique("key"));
            async move { runs.enqueue(run).await.unwrap() }
        })
        .await;
}

async fn audit(database: Database) {
    let log = unique("audit");
    let next = |seq: u64| {
        let record = Some("{}".to_string());
        let entry = AuditLogEntry { seq, leaf_hash: AuditHash([7; 32]), record };
        AuditAppend { log_id: log.clone(), entries: vec![entry], nodes: Vec::new() }
    };
    database
        .check("audit append", |stores| {
            let (audit, log) = (stores.audit.clone(), log.clone());
            async move {
                let seq = audit.size(&log).await.unwrap();
                // Two appends at one position race on PostgreSQL, and the later one is refused.
                if let Err(error) = audit.append(next(seq)).await {
                    assert_eq!(error.code, "audit_log.seq_conflict", "{error}");
                }
            }
        })
        .await;
    database
        .check("audit put_checkpoint", |stores| {
            let audit = stores.audit.clone();
            let checkpoint = AuditCheckpoint {
                log_id: log.clone(),
                size: 1,
                root_hash: AuditHash([9; 32]),
                note: "note".into(),
                created_at: chrono::Utc::now(),
            };
            async move { audit.put_checkpoint(checkpoint).await.unwrap() }
        })
        .await;
    database
        .check("audit reads", |stores| {
            let (audit, log) = (stores.audit.clone(), log.clone());
            async move {
                audit.read(&log, 0..1).await.unwrap();
                audit.hash_at(&log, 0, 0).await.unwrap();
                audit.latest_checkpoint(&log).await.unwrap();
            }
        })
        .await;

    let (one, two) = (&database.one.audit, &database.two.audit);
    let size = AtomicU64::new(two.size(&log).await.unwrap());
    dropped_at_each_pause(
        || {
            let batch = next(size.load(Ordering::Relaxed));
            async { one.append(batch).await.unwrap() }
        },
        async |_| {
            let grown = size.fetch_add(1, Ordering::Relaxed) + 1;
            eventually("the cancelled append", async || two.size(&log).await.unwrap() == grown)
                .await;
        },
    )
    .await;
}

macro_rules! case {
    ($(#[$attr:meta])* $open:ident, $case:ident, $check:ident) => {
        $(#[$attr])*
        #[tokio::test]
        async fn $case() {
            $check($open().await).await;
        }
    };
}

/// Generates one test per store, over two pools of one database.
macro_rules! every_store {
    ($(#[$attr:meta])* $open:ident) => {
        case!($(#[$attr])* $open, session_writes_hold_nobody_up, session);
        case!($(#[$attr])* $open, spend_ledger_writes_hold_nobody_up, spend);
        case!($(#[$attr])* $open, budget_ledger_writes_hold_nobody_up, budgets);
        case!($(#[$attr])* $open, action_ledger_writes_hold_nobody_up, actions);
        case!($(#[$attr])* $open, turn_journal_writes_hold_nobody_up, turns);
        case!($(#[$attr])* $open, approval_writes_hold_nobody_up, approvals);
        case!($(#[$attr])* $open, run_store_writes_hold_nobody_up, runs);
        case!($(#[$attr])* $open, audit_log_writes_hold_nobody_up, audit);
    };
}

/// Builds [`Stores`] over one migrated pool.
macro_rules! stores {
    ($pool:expr, $limited:expr; $spend:ident, $($field:ident: $store:ident),+ $(,)?) => {{
        let (pool, limited) = ($pool, $limited);
        $(
            let $field = adk_session::$store::from_pool(pool.clone());
            $field.migrate().await.unwrap();
        )+
        let limits = SpendLimits::new().limit(limited.clone().per(SpendPeriod::Lifetime), 1);
        let spend = adk_session::$spend::from_pool(pool.clone()).with_limits(limits);
        spend.migrate().await.unwrap();
        Stores { spend: Arc::new(spend), limited, $($field: Arc::new($field)),+ }
    }};
}

fn record(action: &str) -> AuditRecordDraft {
    AuditRecordDraft::new(AuditRecordKind::ToolCall, action)
}

/// A signed log over `stores` that holds one record, and the key that verifies it.
async fn signed_log(stores: &Stores) -> (Arc<AuditLog>, NoteVerifier) {
    let signer = Arc::new(Ed25519Signer::generate("audit.example.com").unwrap());
    let key = signer.verifier_key().parse().unwrap();
    let log = AuditLog::builder(stores.audit.clone(), unique("log"), signer).open().await.unwrap();
    log.append(record("first")).await.unwrap();
    (Arc::new(log), key)
}

/// Drops an append that waits for a lock, starts the next one, and frees the lock with `release`.
///
/// The store finishes the dropped append without its caller, before the next one or after it. The
/// log goes on either way, and its chain has no gap and no record twice.
async fn appends_after_a_dropped_one(
    (log, key): (Arc<AuditLog>, NoteVerifier),
    release: impl Future<Output = Result<(), sqlx::Error>>,
) {
    let dropped = log.append(record("dropped"));
    let dropped = tokio::time::timeout(Duration::from_millis(50), dropped).await;
    assert!(dropped.is_err(), "the append waits for the lock");
    let next = {
        let log = log.clone();
        tokio::spawn(async move { log.append(record("next")).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    release.await.unwrap();
    next.await.unwrap().unwrap();
    let last = log.append(record("last")).await.unwrap();
    log.checkpoint().await.unwrap();

    let entries = log.store().read(log.log_id(), 0..last.seq + 1).await.unwrap();
    let actions: Vec<String> = entries
        .into_iter()
        .map(|entry| {
            let record: serde_json::Value = serde_json::from_str(&entry.record.unwrap()).unwrap();
            record["action"].as_str().unwrap().to_string()
        })
        .collect();
    let expected: &[&str] = match last.seq {
        2 => &["first", "next", "last"],
        _ => &["first", "dropped", "next", "last"],
    };
    assert_eq!(actions, expected);
    let export = AuditExport::from_store(log.store().as_ref(), log.log_id()).await.unwrap();
    let report = export.verify(&[key]);
    assert!(report.is_valid(), "{report}");
    assert_eq!(report.verified_size, last.seq + 1);
}

#[cfg(feature = "sqlite")]
mod sqlite {
    use super::*;

    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

    async fn stores_in(dir: &tempfile::TempDir, connections: u32, limited: SpendKey) -> Stores {
        let options = SqliteConnectOptions::new()
            .filename(dir.path().join("stores.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(30));
        let pool = SqlitePoolOptions::new().max_connections(connections);
        stores! { pool.connect_with(options).await.unwrap(), limited;
            SqliteSpendLedger,
            sessions: SqliteSessionService,
            budgets: SqliteBudgetLedger,
            approvals: SqliteApprovalStore,
            runs: SqliteRunStore,
            audit: SqliteAuditLogStore,
            actions: SqliteActionLedger,
            turns: SqliteTurnJournal,
        }
    }

    async fn open() -> Database {
        let dir = tempfile::tempdir().unwrap();
        let limited = SpendKey::org(unique("limited"));
        let one = stores_in(&dir, 10, limited.clone()).await;
        let two = stores_in(&dir, 10, limited).await;
        Database::new(one, two, Some(dir)).await
    }

    every_store!(open);

    #[tokio::test(flavor = "multi_thread")]
    async fn a_dropped_audit_append_does_not_block_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let stores = stores_in(&dir, 10, SpendKey::org(unique("limited"))).await;
        let options = SqliteConnectOptions::new().filename(dir.path().join("stores.db"));
        let other = SqlitePoolOptions::new().connect_with(options).await.unwrap();
        // SQLite does not say which of the two waiting appends goes first.
        for _ in 0..10 {
            let log = signed_log(&stores).await;
            let lock = other.begin_with("BEGIN IMMEDIATE").await.unwrap();
            appends_after_a_dropped_one(log, lock.rollback()).await;
        }
    }

    mod one_connection {
        use super::*;

        async fn open() -> Database {
            let dir = tempfile::tempdir().unwrap();
            let stores = stores_in(&dir, 1, SpendKey::org(unique("limited"))).await;
            Database::new(stores.clone(), stores, Some(dir)).await
        }

        every_store!(open);
    }
}

#[cfg(feature = "postgres")]
mod postgres {
    use super::*;

    use sqlx::postgres::PgPoolOptions;

    fn url() -> String {
        std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres@localhost:5432/postgres".to_string())
    }

    async fn connect(connections: u32, limited: SpendKey) -> Stores {
        let pool = PgPoolOptions::new().max_connections(connections);
        stores! { pool.connect(&url()).await.unwrap(), limited;
            PostgresSpendLedger,
            sessions: PostgresSessionService,
            budgets: PostgresBudgetLedger,
            approvals: PostgresApprovalStore,
            runs: PostgresRunStore,
            audit: PostgresAuditLogStore,
            actions: PostgresActionLedger,
            turns: PostgresTurnJournal,
        }
    }

    async fn open() -> Database {
        let limited = SpendKey::org(unique("limited"));
        let one = connect(4, limited.clone()).await;
        let two = connect(4, limited).await;
        Database::new(one, two, None).await
    }

    every_store!(
        #[ignore = "requires a PostgreSQL server at DATABASE_URL"]
        open
    );

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires a PostgreSQL server at DATABASE_URL"]
    async fn a_dropped_audit_append_does_not_block_the_log() {
        let log = signed_log(&connect(4, SpendKey::org(unique("limited"))).await).await;
        let other = PgPoolOptions::new().connect(&url()).await.unwrap();
        let mut lock = other.begin().await.unwrap();
        sqlx::query("SELECT size FROM adk_audit_logs WHERE log_id = $1 FOR UPDATE")
            .bind(log.0.log_id())
            .execute(&mut *lock)
            .await
            .unwrap();
        appends_after_a_dropped_one(log, lock.rollback()).await;
    }

    mod one_connection {
        use super::*;

        async fn open() -> Database {
            let stores = connect(1, SpendKey::org(unique("limited"))).await;
            Database::new(stores.clone(), stores, None).await
        }

        every_store!(
            #[ignore = "requires a PostgreSQL server at DATABASE_URL"]
            open
        );
    }
}
