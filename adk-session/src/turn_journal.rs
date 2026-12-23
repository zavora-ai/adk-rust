//! SQL-backed [`TurnJournal`](adk_core::TurnJournal)s, so a model turn is made at most once across a restart and
//! across processes (spec 3.8 §7.4).
//!
//! | Backend | Feature | Table |
//! |---------|---------|-------|
//! | `SqliteTurnJournal` | `sqlite` | `adk_turn_journal` |
//! | `PostgresTurnJournal` | `postgres` | `adk_turn_journal` |
//!
//! A row holds a turn's scope, turn ID, input digest, state (`in_flight`, `uncertain` or
//! `completed`), the time it entered that state, and the [`TurnRecord`](adk_core::TurnRecord) once completed. A claim
//! is an `INSERT … ON CONFLICT DO NOTHING`, so exactly one caller gets
//! [`TurnClaim::Fresh`](adk_core::TurnClaim::Fresh); every later transition is a conditional `UPDATE` or `DELETE` that
//! never touches a completed row.

use std::sync::Arc;

use adk_core::turn_journal::{already_completed_error, digest_mismatch_error, not_claimed_error};
use adk_core::{
    AdkError, Clock, ErrorCategory, ErrorComponent, Result, SystemClock, TurnClaim, TurnKey,
    TurnRecord,
};
use chrono::{DateTime, Utc};

const IN_FLIGHT: &str = "in_flight";
const UNCERTAIN: &str = "uncertain";
const COMPLETED: &str = "completed";

/// How many times a claim retries when the row it lost to is released before it is read.
const CLAIM_ATTEMPTS: usize = 8;

fn storage_error(message: String) -> AdkError {
    AdkError::new(
        ErrorComponent::Session,
        ErrorCategory::Unavailable,
        "session.turn_journal.storage",
        message,
    )
}

fn corrupt(column: &str, error: impl std::fmt::Display) -> AdkError {
    storage_error(format!("turn journal column '{column}' is corrupt: {error}"))
}

/// A stored row, as every backend reads it.
struct Row {
    input_digest: String,
    state: String,
    since: DateTime<Utc>,
    record: Option<serde_json::Value>,
}

impl Row {
    /// The claim a caller holding `key` sees for this row.
    fn claim(self, key: &TurnKey) -> Result<TurnClaim> {
        if self.input_digest != key.input_digest {
            return Ok(TurnClaim::DigestMismatch);
        }
        match self.state.as_str() {
            IN_FLIGHT => Ok(TurnClaim::InFlight { since: self.since }),
            UNCERTAIN => Ok(TurnClaim::Uncertain { since: self.since }),
            COMPLETED => {
                let record = self.record.ok_or_else(|| corrupt("record", "missing"))?;
                let record: TurnRecord =
                    serde_json::from_value(record).map_err(|error| corrupt("record", error))?;
                Ok(TurnClaim::Completed(record))
            }
            other => Err(corrupt("state", format!("unknown state `{other}`"))),
        }
    }

    /// The error a write that changed nothing reports, given the row it found.
    fn refusal(&self, key: &TurnKey) -> AdkError {
        if self.input_digest != key.input_digest {
            digest_mismatch_error(key)
        } else {
            already_completed_error(key)
        }
    }
}

fn record_json(record: &TurnRecord) -> Result<serde_json::Value> {
    serde_json::to_value(record)
        .map_err(|error| storage_error(format!("turn journal serialize failed: {error}")))
}

#[cfg(feature = "sqlite")]
pub use sqlite::SqliteTurnJournal;

#[cfg(feature = "sqlite")]
mod sqlite {
    use super::*;
    use adk_core::TurnJournal;
    use async_trait::async_trait;
    use sqlx::Row as _;
    use sqlx::sqlite::SqlitePool;

    /// SQLite-backed [`TurnJournal`], so a model turn is made at most once across a process
    /// restart.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    /// use adk_core::TurnJournal;
    /// use adk_session::SqliteTurnJournal;
    ///
    /// # async fn example() -> adk_core::Result<()> {
    /// let journal = SqliteTurnJournal::new("sqlite:turns.db?mode=rwc").await?;
    /// journal.migrate().await?;
    /// let journal: Arc<dyn TurnJournal> = Arc::new(journal);
    /// # let _ = journal;
    /// # Ok(())
    /// # }
    /// ```
    #[derive(Debug, Clone)]
    pub struct SqliteTurnJournal {
        pool: SqlitePool,
        clock: Arc<dyn Clock>,
    }

    impl SqliteTurnJournal {
        const REGISTRY_TABLE: &'static str = "_adk_turn_journal_migrations";

        const MIGRATIONS: &'static [(i64, &'static str, &'static str)] = &[(
            1,
            "create turn journal table",
            "\
CREATE TABLE IF NOT EXISTS adk_turn_journal (\
    scope TEXT NOT NULL, \
    turn TEXT NOT NULL, \
    input_digest TEXT NOT NULL, \
    state TEXT NOT NULL, \
    since TEXT NOT NULL, \
    record TEXT, \
    PRIMARY KEY (scope, turn)\
);",
        )];

        /// Connects to SQLite and creates a connection pool.
        ///
        /// Call [`migrate`](Self::migrate) before first use.
        ///
        /// # Errors
        ///
        /// Returns an error when the database cannot be opened.
        pub async fn new(database_url: &str) -> Result<Self> {
            let pool = SqlitePool::connect(database_url).await.map_err(|error| {
                storage_error(format!("turn journal database connection failed: {error}"))
            })?;
            Ok(Self::from_pool(pool))
        }

        /// Creates a journal from an existing connection pool, such as the one a
        /// [`SqliteSessionService`](crate::SqliteSessionService) uses.
        pub fn from_pool(pool: SqlitePool) -> Self {
            Self { pool, clock: Arc::new(SystemClock) }
        }

        /// Sets the clock that stamps when a turn was claimed or marked uncertain.
        #[must_use]
        pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
            self.clock = clock;
            self
        }

        /// Creates the journal table if it does not exist.
        ///
        /// # Errors
        ///
        /// Returns an error when a migration step fails.
        pub async fn migrate(&self) -> Result<()> {
            let pool = &self.pool;
            crate::migration::sqlite_runner::run_sql_migrations(
                pool,
                Self::REGISTRY_TABLE,
                Self::MIGRATIONS,
                || async {
                    let row = sqlx::query(
                        "SELECT COUNT(*) AS cnt FROM sqlite_master \
                         WHERE type='table' AND name='adk_turn_journal'",
                    )
                    .fetch_one(pool)
                    .await
                    .map_err(|error| {
                        storage_error(format!("baseline detection failed: {error}"))
                    })?;
                    let count: i64 = row.try_get("cnt").unwrap_or(0);
                    Ok(count > 0)
                },
            )
            .await
        }

        async fn read(&self, key: &TurnKey) -> Result<Option<Row>> {
            let row = sqlx::query(
                "SELECT input_digest, state, since, record FROM adk_turn_journal \
                 WHERE scope = ? AND turn = ?",
            )
            .bind(&key.scope)
            .bind(&key.turn)
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| storage_error(format!("turn journal read failed: {error}")))?;
            let Some(row) = row else {
                return Ok(None);
            };
            let since: String = row.try_get("since").map_err(|error| corrupt("since", error))?;
            let record: Option<String> =
                row.try_get("record").map_err(|error| corrupt("record", error))?;
            Ok(Some(Row {
                input_digest: row
                    .try_get("input_digest")
                    .map_err(|error| corrupt("input_digest", error))?,
                state: row.try_get("state").map_err(|error| corrupt("state", error))?,
                since: DateTime::parse_from_rfc3339(&since)
                    .map(|time| time.with_timezone(&Utc))
                    .map_err(|error| corrupt("since", error))?,
                record: record
                    .map(|json| serde_json::from_str(&json))
                    .transpose()
                    .map_err(|error| corrupt("record", error))?,
            }))
        }

        async fn execute(
            &self,
            query: sqlx::query::Query<
                '_,
                sqlx::Sqlite,
                <sqlx::Sqlite as sqlx::Database>::Arguments,
            >,
        ) -> Result<u64> {
            query
                .execute(&self.pool)
                .await
                .map(|done| done.rows_affected())
                .map_err(|error| storage_error(format!("turn journal write failed: {error}")))
        }
    }

    #[async_trait]
    impl TurnJournal for SqliteTurnJournal {
        async fn claim(&self, key: &TurnKey) -> Result<TurnClaim> {
            let (store, key) = (self.clone(), key.clone());
            adk_core::run_on_own_task(async move {
                for _ in 0..CLAIM_ATTEMPTS {
                    let inserted = store
                        .execute(
                            sqlx::query(
                                "INSERT INTO adk_turn_journal \
                                 (scope, turn, input_digest, state, since, record) \
                                 VALUES (?, ?, ?, ?, ?, NULL) \
                                 ON CONFLICT(scope, turn) DO NOTHING",
                            )
                            .bind(&key.scope)
                            .bind(&key.turn)
                            .bind(&key.input_digest)
                            .bind(IN_FLIGHT)
                            .bind(store.clock.now().to_rfc3339()),
                        )
                        .await?;
                    if inserted == 1 {
                        return Ok(TurnClaim::Fresh);
                    }
                    if let Some(row) = store.read(&key).await? {
                        return row.claim(&key);
                    }
                }
                Err(storage_error(format!(
                    "turn '{}' in scope '{}' was claimed and released {CLAIM_ATTEMPTS} times while \
                     claiming it; retry the claim",
                    key.turn, key.scope
                )))
            })
            .await
        }

        async fn complete(&self, key: &TurnKey, record: TurnRecord) -> Result<()> {
            let (store, key) = (self.clone(), key.clone());
            adk_core::run_on_own_task(async move {
                let record = record_json(&record)?.to_string();
                let updated = store
                    .execute(
                        sqlx::query(
                            "UPDATE adk_turn_journal SET state = ?, since = ?, record = ? \
                             WHERE scope = ? AND turn = ? AND input_digest = ? AND state <> ?",
                        )
                        .bind(COMPLETED)
                        .bind(store.clock.now().to_rfc3339())
                        .bind(record)
                        .bind(&key.scope)
                        .bind(&key.turn)
                        .bind(&key.input_digest)
                        .bind(COMPLETED),
                    )
                    .await?;
                if updated == 1 {
                    return Ok(());
                }
                match store.read(&key).await? {
                    None => Err(not_claimed_error(&key)),
                    Some(row) => Err(row.refusal(&key)),
                }
            })
            .await
        }

        async fn mark_uncertain(&self, key: &TurnKey) -> Result<()> {
            let (store, key) = (self.clone(), key.clone());
            adk_core::run_on_own_task(async move {
                let updated = store
                    .execute(
                        sqlx::query(
                            "UPDATE adk_turn_journal SET state = ?, since = ? \
                             WHERE scope = ? AND turn = ? AND input_digest = ? AND state = ?",
                        )
                        .bind(UNCERTAIN)
                        .bind(store.clock.now().to_rfc3339())
                        .bind(&key.scope)
                        .bind(&key.turn)
                        .bind(&key.input_digest)
                        .bind(IN_FLIGHT),
                    )
                    .await?;
                if updated == 1 {
                    return Ok(());
                }
                match store.read(&key).await? {
                    None => Err(not_claimed_error(&key)),
                    Some(row) if row.input_digest == key.input_digest && row.state == UNCERTAIN => {
                        Ok(())
                    }
                    Some(row) => Err(row.refusal(&key)),
                }
            })
            .await
        }

        async fn release(&self, key: &TurnKey) -> Result<()> {
            let (store, key) = (self.clone(), key.clone());
            adk_core::run_on_own_task(async move {
                let deleted = store
                    .execute(
                        sqlx::query(
                            "DELETE FROM adk_turn_journal \
                             WHERE scope = ? AND turn = ? AND input_digest = ? AND state <> ?",
                        )
                        .bind(&key.scope)
                        .bind(&key.turn)
                        .bind(&key.input_digest)
                        .bind(COMPLETED),
                    )
                    .await?;
                if deleted == 1 {
                    return Ok(());
                }
                match store.read(&key).await? {
                    None => Ok(()),
                    Some(row) => Err(row.refusal(&key)),
                }
            })
            .await
        }
    }
}

#[cfg(feature = "postgres")]
pub use postgres::PostgresTurnJournal;

#[cfg(feature = "postgres")]
mod postgres {
    use super::*;
    use adk_core::TurnJournal;
    use async_trait::async_trait;
    use sqlx::Row as _;
    use sqlx::postgres::PgPool;

    /// PostgreSQL-backed [`TurnJournal`], so a model turn is made at most once across
    /// processes and restarts.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use std::sync::Arc;
    /// use adk_core::TurnJournal;
    /// use adk_session::PostgresTurnJournal;
    ///
    /// # async fn example() -> adk_core::Result<()> {
    /// let journal = PostgresTurnJournal::new("postgres://localhost/adk").await?;
    /// journal.migrate().await?;
    /// let journal: Arc<dyn TurnJournal> = Arc::new(journal);
    /// # let _ = journal;
    /// # Ok(())
    /// # }
    /// ```
    #[derive(Debug, Clone)]
    pub struct PostgresTurnJournal {
        pool: PgPool,
        clock: Arc<dyn Clock>,
    }

    impl PostgresTurnJournal {
        const REGISTRY_TABLE: &'static str = "_adk_turn_journal_migrations";

        const MIGRATIONS: &'static [(i64, &'static str, &'static str)] = &[(
            1,
            "create turn journal table",
            "\
CREATE TABLE IF NOT EXISTS adk_turn_journal (\
    scope TEXT NOT NULL, \
    turn TEXT NOT NULL, \
    input_digest TEXT NOT NULL, \
    state TEXT NOT NULL, \
    since TIMESTAMPTZ NOT NULL, \
    record JSONB, \
    PRIMARY KEY (scope, turn)\
);",
        )];

        /// Connects to PostgreSQL and creates a connection pool.
        ///
        /// Call [`migrate`](Self::migrate) before first use.
        ///
        /// # Errors
        ///
        /// Returns an error when the database cannot be reached.
        pub async fn new(database_url: &str) -> Result<Self> {
            let pool = PgPool::connect(database_url).await.map_err(|error| {
                storage_error(format!("turn journal database connection failed: {error}"))
            })?;
            Ok(Self::from_pool(pool))
        }

        /// Creates a journal from an existing connection pool.
        pub fn from_pool(pool: PgPool) -> Self {
            Self { pool, clock: Arc::new(SystemClock) }
        }

        /// Sets the clock that stamps when a turn was claimed or marked uncertain.
        #[must_use]
        pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
            self.clock = clock;
            self
        }

        /// Creates the journal table if it does not exist.
        ///
        /// # Errors
        ///
        /// Returns an error when a migration step fails.
        pub async fn migrate(&self) -> Result<()> {
            crate::migration::run_pg_migrations_locked(
                &self.pool,
                Self::REGISTRY_TABLE,
                Self::MIGRATIONS,
            )
            .await
        }

        async fn read(&self, key: &TurnKey) -> Result<Option<Row>> {
            let row = sqlx::query(
                "SELECT input_digest, state, since, record FROM adk_turn_journal \
                 WHERE scope = $1 AND turn = $2",
            )
            .bind(&key.scope)
            .bind(&key.turn)
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| storage_error(format!("turn journal read failed: {error}")))?;
            let Some(row) = row else {
                return Ok(None);
            };
            Ok(Some(Row {
                input_digest: row
                    .try_get("input_digest")
                    .map_err(|error| corrupt("input_digest", error))?,
                state: row.try_get("state").map_err(|error| corrupt("state", error))?,
                since: row
                    .try_get::<DateTime<Utc>, _>("since")
                    .map_err(|error| corrupt("since", error))?,
                record: row.try_get("record").map_err(|error| corrupt("record", error))?,
            }))
        }

        async fn execute(
            &self,
            query: sqlx::query::Query<
                '_,
                sqlx::Postgres,
                <sqlx::Postgres as sqlx::Database>::Arguments,
            >,
        ) -> Result<u64> {
            query
                .execute(&self.pool)
                .await
                .map(|done| done.rows_affected())
                .map_err(|error| storage_error(format!("turn journal write failed: {error}")))
        }
    }

    #[async_trait]
    impl TurnJournal for PostgresTurnJournal {
        async fn claim(&self, key: &TurnKey) -> Result<TurnClaim> {
            let (store, key) = (self.clone(), key.clone());
            adk_core::run_on_own_task(async move {
                for _ in 0..CLAIM_ATTEMPTS {
                    let inserted = store
                        .execute(
                            sqlx::query(
                                "INSERT INTO adk_turn_journal \
                                 (scope, turn, input_digest, state, since, record) \
                                 VALUES ($1, $2, $3, $4, $5, NULL) \
                                 ON CONFLICT (scope, turn) DO NOTHING",
                            )
                            .bind(&key.scope)
                            .bind(&key.turn)
                            .bind(&key.input_digest)
                            .bind(IN_FLIGHT)
                            .bind(store.clock.now()),
                        )
                        .await?;
                    if inserted == 1 {
                        return Ok(TurnClaim::Fresh);
                    }
                    if let Some(row) = store.read(&key).await? {
                        return row.claim(&key);
                    }
                }
                Err(storage_error(format!(
                    "turn '{}' in scope '{}' was claimed and released {CLAIM_ATTEMPTS} times while \
                     claiming it; retry the claim",
                    key.turn, key.scope
                )))
            })
            .await
        }

        async fn complete(&self, key: &TurnKey, record: TurnRecord) -> Result<()> {
            let (store, key) = (self.clone(), key.clone());
            adk_core::run_on_own_task(async move {
                let updated = store
                    .execute(
                        sqlx::query(
                            "UPDATE adk_turn_journal SET state = $1, since = $2, record = $3 \
                             WHERE scope = $4 AND turn = $5 AND input_digest = $6 AND state <> $1",
                        )
                        .bind(COMPLETED)
                        .bind(store.clock.now())
                        .bind(record_json(&record)?)
                        .bind(&key.scope)
                        .bind(&key.turn)
                        .bind(&key.input_digest),
                    )
                    .await?;
                if updated == 1 {
                    return Ok(());
                }
                match store.read(&key).await? {
                    None => Err(not_claimed_error(&key)),
                    Some(row) => Err(row.refusal(&key)),
                }
            })
            .await
        }

        async fn mark_uncertain(&self, key: &TurnKey) -> Result<()> {
            let (store, key) = (self.clone(), key.clone());
            adk_core::run_on_own_task(async move {
                let updated = store
                    .execute(
                        sqlx::query(
                            "UPDATE adk_turn_journal SET state = $1, since = $2 \
                             WHERE scope = $3 AND turn = $4 AND input_digest = $5 AND state = $6",
                        )
                        .bind(UNCERTAIN)
                        .bind(store.clock.now())
                        .bind(&key.scope)
                        .bind(&key.turn)
                        .bind(&key.input_digest)
                        .bind(IN_FLIGHT),
                    )
                    .await?;
                if updated == 1 {
                    return Ok(());
                }
                match store.read(&key).await? {
                    None => Err(not_claimed_error(&key)),
                    Some(row) if row.input_digest == key.input_digest && row.state == UNCERTAIN => {
                        Ok(())
                    }
                    Some(row) => Err(row.refusal(&key)),
                }
            })
            .await
        }

        async fn release(&self, key: &TurnKey) -> Result<()> {
            let (store, key) = (self.clone(), key.clone());
            adk_core::run_on_own_task(async move {
                let deleted = store
                    .execute(
                        sqlx::query(
                            "DELETE FROM adk_turn_journal \
                             WHERE scope = $1 AND turn = $2 AND input_digest = $3 AND state <> $4",
                        )
                        .bind(&key.scope)
                        .bind(&key.turn)
                        .bind(&key.input_digest)
                        .bind(COMPLETED),
                    )
                    .await?;
                if deleted == 1 {
                    return Ok(());
                }
                match store.read(&key).await? {
                    None => Ok(()),
                    Some(row) => Err(row.refusal(&key)),
                }
            })
            .await
        }
    }
}
