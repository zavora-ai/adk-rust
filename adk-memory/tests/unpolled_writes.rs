//! No memory operation keeps SQLite's write lock or a pool connection while its caller is not
//! polled.
//!
//! A memory tool runs inside an agent's stream, which stops polling it at each event it yields.

#![cfg(any(feature = "graph-memory", feature = "database-memory"))]

use adk_core::Content;
use adk_core::conformance::paused_caller::holds_nobody_up;
use adk_memory::{MemoryEntry, MemoryService, SearchRequest};

fn entries() -> Vec<MemoryEntry> {
    vec![MemoryEntry::new(Content::new("user").with_text("likes tea"), "user")]
}

/// Checks a service over a pool of one connection: an operation paused with the connection, or
/// first in line for it, leaves it to the next operation.
async fn shares_one_connection(memory: &dyn MemoryService) {
    let user = uuid::Uuid::new_v4().to_string();
    let request = || SearchRequest {
        query: "tea".into(),
        user_id: user.clone(),
        app_name: "app".into(),
        limit: Some(5),
        min_score: None,
        project_id: None,
    };
    let search = || async { memory.search(request()).await.map(|_| ()).unwrap() };
    let everything = || async {
        memory.add_session("app", &user, "s1", entries()).await.unwrap();
        let found = memory.search(request()).await.unwrap().memories;
        let id = found[0].id.as_deref().unwrap();
        memory.delete_memory("app", &user, id).await.unwrap();
    };
    holds_nobody_up("memory", everything, search).await;
}

/// The services over one SQLite file.
#[cfg(feature = "graph-memory")]
mod sqlite {
    use super::*;

    use std::path::PathBuf;
    use std::time::Duration;

    use adk_memory::SqliteMemoryService;
    use adk_memory::graph::{CreateEntityInput, CreateRelationInput, GraphMemoryService};
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

    /// A database file, so two pools contend for the write lock as two processes would. Removed
    /// when the test ends.
    struct FileDatabase(PathBuf);

    impl FileDatabase {
        fn new() -> Self {
            let name = format!("adk-memory-unpolled-{}.db", uuid::Uuid::new_v4());
            Self(std::env::temp_dir().join(name))
        }

        async fn pool(&self, connections: u32) -> SqlitePool {
            let options = SqliteConnectOptions::new()
                .filename(&self.0)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .busy_timeout(Duration::from_secs(30));
            SqlitePoolOptions::new()
                .max_connections(connections)
                .connect_with(options)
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

    #[tokio::test]
    async fn keyword_memory_writes_hold_nobody_up() {
        let database = FileDatabase::new();
        let one = SqliteMemoryService::from_pool(database.pool(10).await);
        let two = SqliteMemoryService::from_pool(database.pool(10).await);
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
        let one = GraphMemoryService::from_pool(database.pool(10).await);
        let two = GraphMemoryService::from_pool(database.pool(10).await);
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

    #[tokio::test]
    async fn keyword_memory_shares_one_connection() {
        let database = FileDatabase::new();
        let memory = SqliteMemoryService::from_pool(database.pool(1).await);
        memory.migrate().await.unwrap();
        shares_one_connection(&memory).await;
    }

    #[tokio::test]
    async fn graph_memory_shares_one_connection() {
        let database = FileDatabase::new();
        let memory = GraphMemoryService::from_pool(database.pool(1).await);
        memory.migrate().await.unwrap();
        let tea = || {
            vec![CreateEntityInput {
                name: "tea".into(),
                entity_type: "drink".into(),
                observations: vec!["hot".into()],
            }]
        };
        let read = || async { memory.read_graph("app", "alice").await.map(|_| ()).unwrap() };
        let everything = || async {
            memory.create_entities("app", "alice", tea()).await.unwrap();
            memory.search_nodes("app", "alice", "tea", 5).await.unwrap();
            memory.open_nodes("app", "alice", vec!["tea".into()]).await.unwrap();
            memory.profile_card("app", "alice").await.unwrap();
            memory.invalidate_observation(1).await.unwrap();
            memory.invalidate_relation(1).await.unwrap();
        };
        holds_nobody_up("graph", everything, read).await;

        memory.add_session("app", "bob", "s1", entries()).await.unwrap();
        let request = || SearchRequest {
            query: "tea".into(),
            user_id: "bob".into(),
            app_name: "app".into(),
            limit: Some(5),
            min_score: None,
            project_id: None,
        };
        let search = || async { memory.search(request()).await.map(|_| ()).unwrap() };
        holds_nobody_up("graph recall", search, read).await;
        let delete =
            || async { memory.delete_memory("app", "bob", "none").await.map(|_| ()).unwrap() };
        holds_nobody_up("graph delete_memory", delete, read).await;
    }
}

/// The service over PostgreSQL with pgvector, at `DATABASE_URL`.
#[cfg(feature = "database-memory")]
mod postgres {
    use super::*;

    use adk_memory::PostgresMemoryService;
    use sqlx::postgres::PgPoolOptions;

    #[tokio::test]
    #[ignore = "requires a PostgreSQL server with pgvector at DATABASE_URL"]
    async fn memory_shares_one_connection() {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres@localhost:5432/postgres".to_string());
        let pool = PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        PostgresMemoryService::from_pool(pool, None).migrate().await.unwrap();
        let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.unwrap();
        shares_one_connection(&PostgresMemoryService::from_pool(pool, None)).await;
    }
}
