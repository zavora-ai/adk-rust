//! A fact a memory tool writes keeps no database lock while the agent's stream is not polled.

#![cfg(all(feature = "memory", feature = "sqlite"))]

use std::path::Path;
use std::time::Duration;

use adk_core::conformance::paused_caller::holds_nobody_up;
use adk_core::principal::SubjectRef;
use adk_harness::{
    FactKind, FactScope, FactSource, FactStatus, FactStore, MemoryFact, Provenance, SqliteFactStore,
};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool};

/// Opens `path` as `harness.db` is opened.
async fn store(path: &Path) -> SqliteFactStore {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(30));
    SqliteFactStore::new(SqlitePool::connect_with(options).await.unwrap())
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

#[tokio::test]
async fn fact_writes_hold_nobody_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("facts.db");
    let (one, two) = (store(&path).await, store(&path).await);
    one.migrate().await.unwrap();
    let id = one.put(fact("Use pnpm, not npm")).await.unwrap().id;
    let ids = [id.clone()];
    let by = SubjectRef::human("alice");
    let other = || async { two.put(fact("Prefers tea")).await.unwrap() };

    let put = || async { one.put(fact("Use pnpm, not npm")).await.unwrap() };
    holds_nobody_up("put", put, other).await;
    let set = || async { one.set_status(&id, FactStatus::Known, &by).await.unwrap() };
    holds_nobody_up("set_status", set, other).await;
    let recall = || async { one.record_recall(&ids, chrono::Utc::now()).await.unwrap() };
    holds_nobody_up("record_recall", recall, other).await;
    // Refused for a fact nobody demoted, inside the transaction.
    let restore = || async { one.restore_assumed(&id, &by).await };
    holds_nobody_up("restore_assumed", restore, other).await;
}
