//! No SQLite memory write keeps the write lock while its caller is not polled.
//!
//! A memory tool runs inside an agent's stream, which stops polling it at each event it yields.

#![cfg(feature = "graph-memory")]

use std::path::PathBuf;
use std::time::Duration;

use adk_core::Content;
use adk_core::conformance::paused_caller::holds_nobody_up;
use adk_memory::graph::{CreateEntityInput, CreateRelationInput, GraphMemoryService};
use adk_memory::{MemoryEntry, MemoryService, SqliteMemoryService};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool};

/// A database file, so two pools contend for the write lock as two processes would. Removed
/// when the test ends.
struct FileDatabase(PathBuf);

impl FileDatabase {
    fn new() -> Self {
        let name = format!("adk-memory-unpolled-{}.db", uuid::Uuid::new_v4());
        Self(std::env::temp_dir().join(name))
    }

    async fn pool(&self) -> SqlitePool {
        SqlitePool::connect_with(
            SqliteConnectOptions::new()
                .filename(&self.0)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .busy_timeout(Duration::from_secs(30)),
        )
        .await
        .unwrap()
    }
}

impl Drop for FileDatabase {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

fn entries() -> Vec<MemoryEntry> {
    vec![MemoryEntry::new(Content::new("user").with_text("likes tea"), "user")]
}

#[tokio::test]
async fn keyword_memory_writes_hold_nobody_up() {
    let database = FileDatabase::new();
    let one = SqliteMemoryService::from_pool(database.pool().await);
    let two = SqliteMemoryService::from_pool(database.pool().await);
    one.migrate().await.unwrap();
    holds_nobody_up(
        "add_session",
        || async { one.add_session("app", "alice", "s1", entries()).await.unwrap() },
        || async { two.add_session("app", "alice", "s2", entries()).await.unwrap() },
    )
    .await;
}

#[tokio::test]
async fn graph_memory_writes_hold_nobody_up() {
    let database = FileDatabase::new();
    let one = GraphMemoryService::from_pool(database.pool().await);
    let two = GraphMemoryService::from_pool(database.pool().await);
    one.migrate().await.unwrap();

    let entity = || {
        vec![CreateEntityInput {
            name: "tea".into(),
            entity_type: "drink".into(),
            observations: vec!["hot".into()],
        }]
    };
    let relation = || {
        vec![CreateRelationInput {
            source: "alice".into(),
            relation_type: "likes".into(),
            target: "tea".into(),
        }]
    };
    let other = || async { two.create_entities("app", "alice", entity()).await.unwrap() };
    holds_nobody_up(
        "create_entities",
        || async { one.create_entities("app", "alice", entity()).await.unwrap() },
        other,
    )
    .await;
    holds_nobody_up(
        "create_relations",
        || async { one.create_relations("app", "alice", relation()).await.unwrap() },
        other,
    )
    .await;
    holds_nobody_up(
        "add_observations",
        || async {
            one.add_observations("app", "alice", "tea", vec!["green".into()]).await.unwrap()
        },
        other,
    )
    .await;
    holds_nobody_up(
        "delete_entities",
        || async { one.delete_entities("app", "alice", vec!["tea".into()]).await.unwrap() },
        other,
    )
    .await;
    holds_nobody_up(
        "add_session",
        || async { one.add_session("app", "alice", "s1", entries()).await.unwrap() },
        other,
    )
    .await;
    holds_nobody_up(
        "delete_user",
        || async { one.delete_user("app", "alice").await.unwrap() },
        other,
    )
    .await;
}
