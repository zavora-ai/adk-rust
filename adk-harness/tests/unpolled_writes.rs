//! No store of `harness.db` keeps a database lock or its pool's connection while the agent's
//! stream is not polled.

#![cfg(all(feature = "memory", feature = "sqlite"))]

use std::path::Path;
use std::time::Duration;

use adk_core::conformance::paused_caller::holds_nobody_up;
use adk_core::principal::{SubjectKind, SubjectRef};
use adk_devtools::{ReadLedger, ReadScope};
use adk_harness::snapshot::{SnapshotKind, SnapshotRecord, SnapshotStore, SqliteSnapshotStore};
use adk_harness::{
    FactEmbedding, FactFilter, FactKind, FactScope, FactSource, FactStatus, FactStore, GoalRecord,
    GoalSpec, GoalStore, HarnessMode, MemoryFact, ModeRecord, ModeSource, ModeStore, OriginPin,
    Provenance, RuleScope, ShellLedger, ShellLedgerEntry, ShellPidRecord, ShellPidRegistry,
    SqliteFactStore, SqliteGoalStore, SqliteModeStore, SqliteReadRecords, SqliteShellLedger,
    SqliteShellPidRegistry, SqliteStandingRuleStore, StandingDecision, StandingRule,
    StandingRuleStore,
};
use chrono::Utc;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

/// Opens `path` as `harness.db` is opened, with at most `connections` connections.
async fn pool(path: &Path, connections: u32) -> SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(30));
    SqlitePoolOptions::new().max_connections(connections).connect_with(options).await.unwrap()
}

fn fact(digest: &str) -> MemoryFact {
    MemoryFact::new(
        FactScope::new("app", "alice", None),
        FactKind::Preference,
        digest,
        FactStatus::Known,
        Provenance::new(FactSource::UserStated, "s1", "inv-1"),
    )
}

/// Two changes of one row of read records both count, also when the first one's caller is gone
/// before it wrote the row.
#[tokio::test]
async fn a_dropped_read_record_is_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("harness.db");
    let records = SqliteReadRecords::new(pool(&path, 10).await);
    records.migrate().await.unwrap();
    let scope = ReadScope::new("app", "alice", "s1", "coder");
    let lock = pool(&path, 1).await.begin_with("BEGIN IMMEDIATE").await.unwrap();

    let dropped = records.record(&scope, "a.rs", "1");
    let dropped = tokio::time::timeout(Duration::from_millis(50), dropped).await;
    assert!(dropped.is_err(), "the record waits for the write lock");
    let next = {
        let (records, scope) = (records.clone(), scope.clone());
        tokio::spawn(async move { records.record(&scope, "b.rs", "2").await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    lock.rollback().await.unwrap();
    next.await.unwrap().unwrap();
    // Takes its turn after the dropped change.
    records.forget(&scope, "c.rs").await.unwrap();

    let digests = [
        records.digest(&scope, "a.rs").await.unwrap(),
        records.digest(&scope, "b.rs").await.unwrap(),
    ];
    assert_eq!(digests, [Some("1".to_string()), Some("2".to_string())]);
}

#[tokio::test]
async fn fact_writes_hold_nobody_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("facts.db");
    let one = SqliteFactStore::new(pool(&path, 10).await);
    let two = SqliteFactStore::new(pool(&path, 10).await);
    one.migrate().await.unwrap();
    let id = one.put(fact("Use pnpm, not npm")).await.unwrap().id;
    let ids = [id.clone()];
    let by = SubjectRef::human("alice");
    let other = || async { two.put(fact("Prefers tea")).await.unwrap() };

    let put = || async { one.put(fact("Use pnpm, not npm")).await.unwrap() };
    holds_nobody_up("put", put, other).await;
    let set = || async { one.set_status(&id, FactStatus::Known, &by).await.unwrap() };
    holds_nobody_up("set_status", set, other).await;
    let recall = || async { one.record_recall(&ids, Utc::now()).await.unwrap() };
    holds_nobody_up("record_recall", recall, other).await;
    // Refused for a fact nobody demoted, inside the transaction.
    let restore = || async { one.restore_assumed(&id, &by).await };
    holds_nobody_up("restore_assumed", restore, other).await;
}

fn rule() -> StandingRule {
    StandingRule {
        id: "rule".into(),
        scope: RuleScope::User {
            app_name: "app".into(),
            user_id: "alice".into(),
            subject_kind: SubjectKind::Human,
        },
        tool: "bash".into(),
        origin: OriginPin::Exact { source: "static".into(), declaration_digest: "sha256:0".into() },
        agent: None,
        predicates: Vec::new(),
        decision: StandingDecision::Allow,
        created_by: SubjectRef::human("alice"),
        created_at: Utc::now(),
        expires_at: None,
        label: "label".into(),
        source_fingerprint: None,
    }
}

fn snapshot() -> SnapshotRecord {
    SnapshotRecord {
        id: "snap-1".into(),
        app_name: "app".into(),
        user_id: "alice".into(),
        session_id: "s1".into(),
        root: "root".into(),
        created_at: Utc::now(),
        kind: SnapshotKind::Turn,
        invocation_id: "inv-1".into(),
        step: None,
        files_object: "object".into(),
        file_count: 0,
        total_bytes: 0,
        bytes_new: 0,
        partial: false,
        not_covered: Vec::new(),
        not_covered_more: 0,
        plan: None,
        transcript: None,
        rewound: None,
    }
}

/// Each operation paused with the pool's only connection, or first in line for it, must leave the
/// connection to the next one.
#[tokio::test]
async fn stores_share_one_connection() {
    let dir = tempfile::tempdir().unwrap();
    let pool = pool(&dir.path().join("harness.db"), 1).await;
    let (app, user, session) = ("app", "alice", "s1");
    let modes = SqliteModeStore::new(pool.clone());
    modes.migrate().await.unwrap();
    let mode = || async {
        let record = ModeRecord::new(HarnessMode::Auto, ModeSource::User);
        modes.set(app, user, session, record).await.unwrap();
        modes.get(app, user, session).await.unwrap();
    };
    holds_nobody_up("modes", mode, mode).await;

    let rules = SqliteStandingRuleStore::new(pool.clone());
    rules.migrate().await.unwrap();
    let grant = || async {
        rules.grant(rule()).await.unwrap();
        rules.replace(rule()).await.unwrap();
        rules.rules_for(app, user, session).await.unwrap();
        rules.list(app, user).await.unwrap();
        rules.revoke(app, "rule").await.unwrap();
    };
    holds_nobody_up("standing rules", grant, mode).await;

    let goals = SqliteGoalStore::new(pool.clone());
    goals.migrate().await.unwrap();
    let goal = || async {
        goals.set(app, user, session, GoalRecord::start(GoalSpec::new("goal"))).await.unwrap();
        goals.get(app, user, session).await.unwrap();
    };
    holds_nobody_up("goals", goal, mode).await;

    let reads = SqliteReadRecords::new(pool.clone());
    reads.migrate().await.unwrap();
    let scope = ReadScope::new(app, user, session, "harness");
    let read = || async {
        reads.record(&scope, "notes.md", "digest").await.unwrap();
        reads.digest(&scope, "notes.md").await.unwrap();
        reads.forget(&scope, "notes.md").await.unwrap();
    };
    holds_nobody_up("read records", read, mode).await;

    let ledger = SqliteShellLedger::new(pool.clone());
    ledger.migrate().await.unwrap();
    let command = || async {
        let entry = ShellLedgerEntry::new("call", "ls", true, Some(0));
        ledger.record(app, user, session, entry).await.unwrap();
        ledger.get(app, user, session, "call").await.unwrap();
        ledger.mark_retried(app, user, session, "call", "retry").await.unwrap();
    };
    holds_nobody_up("shell ledger", command, mode).await;

    let shells = SqliteShellPidRegistry::new(pool.clone());
    shells.migrate().await.unwrap();
    let process =
        ShellPidRecord { pid: 7, started: "1".into(), owner_pid: 1, owner_started: "0".into() };
    let shell = || async {
        shells.register(&process).await.unwrap();
        shells.list().await.unwrap();
        shells.remove(&process).await.unwrap();
    };
    holds_nobody_up("shell processes", shell, mode).await;

    let snapshots = SqliteSnapshotStore::new(pool.clone());
    snapshots.migrate().await.unwrap();
    let snap = || async {
        snapshots.put(&snapshot()).await.unwrap();
        snapshots.get("snap-1").await.unwrap();
        snapshots.delete(&["snap-1".to_string()]).await.unwrap();
    };
    holds_nobody_up("snapshots", snap, mode).await;

    let facts = SqliteFactStore::new(pool.clone());
    facts.migrate().await.unwrap();
    let scope = FactScope::new(app, user, None);
    let fact = || async {
        let id = facts.put(fact("Use pnpm, not npm")).await.unwrap().id;
        facts.put_embedding(&id, FactEmbedding::new("embedder", vec![1.0])).await.unwrap();
        facts.get(&id).await.unwrap();
        facts.list(FactFilter::user(app, user)).await.unwrap();
        facts.embeddings(&scope).await.unwrap();
    };
    holds_nobody_up("facts", fact, mode).await;
}
