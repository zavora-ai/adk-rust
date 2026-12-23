//! `SqliteCheckpointer::new` keeps a file database in write-ahead-log mode, and opens
//! in-memory and read-only databases as they are.

#![cfg(feature = "sqlite")]

use adk_graph::checkpoint::{Checkpointer, SqliteCheckpointer};
use adk_graph::state::Checkpoint;
use sqlx::sqlite::SqlitePool;

struct FileDatabase(std::path::PathBuf);

impl FileDatabase {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("adk-graph-journal-{}.db", uuid::Uuid::new_v4())))
    }

    fn url(&self, mode: &str) -> String {
        format!("sqlite://{}?mode={mode}", self.0.display())
    }

    async fn journal_mode(&self) -> String {
        let pool = SqlitePool::connect(&self.url("ro")).await.unwrap();
        let mode = sqlx::query_scalar("PRAGMA journal_mode").fetch_one(&pool).await.unwrap();
        pool.close().await;
        mode
    }
}

impl Drop for FileDatabase {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

fn checkpoint(version: u64) -> Checkpoint {
    let mut checkpoint = Checkpoint::new("t-1", Default::default(), 1, vec!["next".to_string()]);
    checkpoint.version = version;
    checkpoint
}

async fn versions(checkpointer: &SqliteCheckpointer) -> Vec<u64> {
    checkpointer.list("t-1").await.unwrap().into_iter().map(|saved| saved.version).collect()
}

/// A rollback journal rewrites and syncs two files per checkpoint, three times the cost of
/// appending to the log.
#[tokio::test]
async fn a_file_database_is_switched_to_wal_and_keeps_its_checkpoints() {
    let file = FileDatabase::new();
    // As an earlier release left it: rollback mode, one checkpoint.
    let rollback = SqlitePool::connect(&file.url("rwc")).await.unwrap();
    let old = SqliteCheckpointer::from_pool(rollback.clone()).await.unwrap();
    old.save(&checkpoint(1)).await.unwrap();
    rollback.close().await;
    assert_eq!(file.journal_mode().await, "delete");

    let checkpointer = SqliteCheckpointer::new(&file.url("rwc")).await.unwrap();
    assert_eq!(file.journal_mode().await, "wal");
    checkpointer.save(&checkpoint(2)).await.unwrap();
    assert_eq!(versions(&checkpointer).await, [1, 2]);

    // A second process reads and writes the same file.
    let other = SqliteCheckpointer::new(&file.url("rw")).await.unwrap();
    other.save(&checkpoint(3)).await.unwrap();
    assert_eq!(versions(&checkpointer).await, [1, 2, 3]);
}

#[tokio::test]
async fn an_in_memory_database_opens_and_round_trips() {
    for url in [":memory:", "sqlite::memory:"] {
        let checkpointer = SqliteCheckpointer::new(url).await.unwrap();
        checkpointer.save(&checkpoint(1)).await.unwrap();
        assert_eq!(versions(&checkpointer).await, [1], "{url}");
    }
}

/// A read-only open neither switches the journal nor writes the schema, in either mode.
#[tokio::test]
async fn a_read_only_database_can_be_read() {
    let rollback = FileDatabase::new();
    let pool = SqlitePool::connect(&rollback.url("rwc")).await.unwrap();
    SqliteCheckpointer::from_pool(pool.clone()).await.unwrap().save(&checkpoint(1)).await.unwrap();
    pool.close().await;

    let wal = FileDatabase::new();
    SqliteCheckpointer::new(&wal.url("rwc")).await.unwrap().save(&checkpoint(1)).await.unwrap();

    for (file, mode) in [(rollback, "delete"), (wal, "wal")] {
        let checkpointer = SqliteCheckpointer::new(&file.url("ro")).await.unwrap();
        assert_eq!(versions(&checkpointer).await, [1], "{mode}");
        checkpointer.save(&checkpoint(2)).await.expect_err("a read-only database refuses a save");
        assert_eq!(file.journal_mode().await, mode);
    }
}
