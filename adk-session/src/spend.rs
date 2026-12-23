//! SQL-backed [`SpendLedger`](adk_core::SpendLedger) implementations.
//!
//! Every reservation, commit, and release is one row in `adk_spend_entries`, so spend
//! survives restarts and is shared by every process that points at the same database.
//! Limits are configuration, not data: give every process the same [`SpendLimits`](adk_core::SpendLimits).
//!
//! | Backend | Feature | How reservations serialize |
//! |---------|---------|----------------------------|
//! | [`SqliteSpendLedger`] | `sqlite` | `BEGIN IMMEDIATE` takes the write lock before the limit check |
//! | `PostgresSpendLedger` | `postgres` | `SELECT ... FOR UPDATE` on the organization's row in `adk_spend_orgs` |
//!
//! A reservation that is neither committed nor released stops counting once its
//! `expires_at` passes; its row stays for audit.
//!
//! A limit check reads the entries committed in its window and the holds still live, each a
//! range of a partial covering index, so spend outside the window costs it nothing.

use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    AdkError, Clock, DEFAULT_RESERVATION_TTL, ReservationId, Result, SpendError, SpendKey,
    SpendLedger, SpendLimits, SpendPeriod, SystemClock, run_on_own_task,
};
use chrono::{DateTime, Utc};

const STATE_RESERVED: &str = "reserved";
const STATE_COMMITTED: &str = "committed";
const STATE_RELEASED: &str = "released";

fn unavailable(error: impl std::fmt::Display) -> adk_core::AdkError {
    SpendError::Unavailable(error.to_string()).into()
}

/// A reservation on its way to its caller. It is released when the caller was dropped first:
/// nobody else settles it, and it would count against its limits until it expired.
struct Handover<L: SpendLedger + 'static> {
    ledger: Option<L>,
    id: ReservationId,
}

impl<L: SpendLedger + 'static> Handover<L> {
    fn new(ledger: L, id: ReservationId) -> Self {
        Self { ledger: Some(ledger), id }
    }

    fn take(mut self) -> ReservationId {
        self.ledger = None;
        self.id.clone()
    }
}

impl<L: SpendLedger + 'static> Drop for Handover<L> {
    fn drop(&mut self) {
        // Without a runtime the reservation expires by its time to live.
        if let Some(ledger) = self.ledger.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let id = self.id.clone();
            runtime.spawn(async move {
                if let Err(error) = ledger.release(id).await {
                    tracing::warn!(error = %error, "failed to release a cancelled reservation");
                }
            });
        }
    }
}

fn stored_amount(amount_micro_usd: u64) -> Result<i64> {
    i64::try_from(amount_micro_usd).map_err(|_| SpendError::AmountTooLarge(amount_micro_usd).into())
}

/// Microseconds since the epoch at the start of `period`'s current window.
fn window_start_micros(period: SpendPeriod, now: DateTime<Utc>) -> i64 {
    period.window_start(now).map_or(i64::MIN, |start| start.timestamp_micros())
}

fn expires_at_micros(now: DateTime<Utc>, ttl: Duration) -> i64 {
    let ttl = i64::try_from(ttl.as_micros()).unwrap_or(i64::MAX);
    now.timestamp_micros().saturating_add(ttl)
}

fn limit_exceeded(
    limit: &adk_core::SpendLimit,
    consumed: i64,
    requested: u64,
) -> Option<adk_core::AdkError> {
    let consumed = u64::try_from(consumed).unwrap_or(0);
    (consumed.saturating_add(requested) > limit.max_micro_usd).then(|| {
        SpendError::LimitExceeded {
            limit: limit.key.clone(),
            max_micro_usd: limit.max_micro_usd,
            consumed_micro_usd: consumed,
            requested_micro_usd: requested,
        }
        .into()
    })
}

/// The indexes a limit check reads, by name.
///
/// They are kept out of the versioned steps: `migrate` of an earlier release refuses a registry
/// newer than its own, and it must keep working on a database this release has opened, as in a
/// rolling deployment. The table and what the entries mean are unchanged.
const INDEXES: [(&str, &str); 2] = [
    (
        "adk_spend_entries_committed",
        "CREATE INDEX IF NOT EXISTS adk_spend_entries_committed ON adk_spend_entries \
         (org, settled_at_us, agent, vendor, committed_micro_usd) WHERE state = 'committed'",
    ),
    (
        "adk_spend_entries_reserved",
        "CREATE INDEX IF NOT EXISTS adk_spend_entries_reserved ON adk_spend_entries \
         (org, expires_at_us, agent, vendor, reserved_micro_usd) WHERE state = 'reserved'",
    ),
];

/// Reports an index `migrate` could not create. The ledger is correct without it, only slower,
/// so a role that may not alter the table can still use one that is there.
fn index_not_created(name: &str, error: &sqlx::Error) {
    tracing::warn!(index = name, %error, "failed to create a spend ledger index; limit checks read more rows");
}

#[cfg(feature = "sqlite")]
pub(crate) mod sqlite {
    use super::*;
    use sqlx::{Row, sqlite::SqlitePool};

    const REGISTRY_TABLE: &str = "_adk_spend_migrations";

    pub(crate) const MIGRATIONS: &[(i64, &str, &str)] = &[(
        1,
        "create spend ledger entries",
        "\
CREATE TABLE IF NOT EXISTS adk_spend_entries (\
    id TEXT PRIMARY KEY, \
    org TEXT NOT NULL, \
    agent TEXT, \
    vendor TEXT, \
    state TEXT NOT NULL, \
    reserved_micro_usd INTEGER NOT NULL, \
    committed_micro_usd INTEGER, \
    created_at_us INTEGER NOT NULL, \
    expires_at_us INTEGER NOT NULL, \
    settled_at_us INTEGER\
);\
CREATE INDEX IF NOT EXISTS adk_spend_entries_org_state ON adk_spend_entries (org, state);",
    )];

    /// Committed spend in the window plus live holds, for one limit's scope.
    pub(crate) const CONSUMED: &str = "\
SELECT (SELECT COALESCE(SUM(committed_micro_usd), 0) FROM adk_spend_entries \
    WHERE state = 'committed' AND org = ?3 AND settled_at_us >= ?1 \
    AND (?4 IS NULL OR agent = ?4) AND (?5 IS NULL OR vendor = ?5)) \
+ (SELECT COALESCE(SUM(reserved_micro_usd), 0) FROM adk_spend_entries \
    WHERE state = 'reserved' AND org = ?3 AND expires_at_us > ?2 \
    AND (?4 IS NULL OR agent = ?4) AND (?5 IS NULL OR vendor = ?5)) AS consumed";

    pub(crate) const SPENT: &str = "\
SELECT COALESCE(SUM(committed_micro_usd), 0) AS spent \
FROM adk_spend_entries \
WHERE state = 'committed' AND settled_at_us >= ?1 \
    AND org = ?2 AND (?3 IS NULL OR agent = ?3) AND (?4 IS NULL OR vendor = ?4)";

    /// SQLite-backed [`SpendLedger`].
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_core::{SpendKey, SpendLimits, SpendPeriod};
    /// use adk_session::SqliteSpendLedger;
    ///
    /// # async fn demo() -> adk_core::Result<()> {
    /// let ledger = SqliteSpendLedger::new("sqlite://spend.db?mode=rwc")
    ///     .await?
    ///     .with_limits(
    ///         SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), 50_000_000),
    ///     );
    /// ledger.migrate().await?;
    /// # Ok(())
    /// # }
    /// ```
    #[derive(Debug, Clone)]
    pub struct SqliteSpendLedger {
        pool: SqlitePool,
        limits: SpendLimits,
        ttl: Duration,
        clock: Arc<dyn Clock>,
    }

    impl SqliteSpendLedger {
        /// Connects to `database_url` with no limits and [`DEFAULT_RESERVATION_TTL`].
        ///
        /// # Errors
        ///
        /// Returns `spend.ledger_unavailable` when the database cannot be opened.
        pub async fn new(database_url: &str) -> Result<Self> {
            let pool = SqlitePool::connect(database_url).await.map_err(unavailable)?;
            Ok(Self::from_pool(pool))
        }

        /// Uses an existing pool, such as the one a `SqliteSessionService` holds.
        pub fn from_pool(pool: SqlitePool) -> Self {
            Self {
                pool,
                limits: SpendLimits::new(),
                ttl: DEFAULT_RESERVATION_TTL,
                clock: Arc::new(SystemClock),
            }
        }

        /// Sets the limits every reservation is checked against.
        pub fn with_limits(mut self, limits: SpendLimits) -> Self {
            self.limits = limits;
            self
        }

        /// Sets how long an unsettled reservation holds budget.
        pub fn with_reservation_ttl(mut self, ttl: Duration) -> Self {
            self.ttl = ttl;
            self
        }

        /// Sets the clock that picks period windows and expires reservations.
        pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
            self.clock = clock;
            self
        }

        /// Creates or upgrades the ledger table and its indexes. Safe on a database an earlier
        /// release created, which can go on using it.
        ///
        /// # Errors
        ///
        /// Returns an error when a migration statement fails.
        pub async fn migrate(&self) -> Result<()> {
            crate::migration::sqlite_runner::run_sql_migrations(
                &self.pool,
                REGISTRY_TABLE,
                MIGRATIONS,
                || async { Ok(false) },
            )
            .await?;
            for (name, create) in INDEXES {
                if let Err(error) = sqlx::query(create).execute(&self.pool).await {
                    index_not_created(name, &error);
                }
            }
            Ok(())
        }
    }

    impl SqliteSpendLedger {
        async fn reserve_in_transaction(
            &self,
            key: &SpendKey,
            amount_micro_usd: u64,
        ) -> Result<ReservationId> {
            let amount = stored_amount(amount_micro_usd)?;
            // The write lock is taken before the limit check, so a concurrent reservation
            // waits for this one to commit instead of reading the same total.
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(unavailable)?;
            let now = self.clock.now();
            let now_us = now.timestamp_micros();
            for limit in self.limits.applicable(key) {
                let consumed: i64 = sqlx::query(CONSUMED)
                    .bind(window_start_micros(limit.key.period, now))
                    .bind(now_us)
                    .bind(&limit.key.org)
                    .bind(limit.key.agent.as_deref())
                    .bind(limit.key.vendor.as_deref())
                    .fetch_one(&mut *tx)
                    .await
                    .and_then(|row| row.try_get("consumed"))
                    .map_err(unavailable)?;
                if let Some(error) = limit_exceeded(limit, consumed, amount_micro_usd) {
                    return Err(error);
                }
            }
            let id = ReservationId::generate();
            sqlx::query(
                "INSERT INTO adk_spend_entries \
                 (id, org, agent, vendor, state, reserved_micro_usd, created_at_us, expires_at_us) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .bind(id.as_str())
            .bind(&key.org)
            .bind(key.agent.as_deref())
            .bind(key.vendor.as_deref())
            .bind(STATE_RESERVED)
            .bind(amount)
            .bind(now_us)
            .bind(expires_at_micros(now, self.ttl))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
            Ok(id)
        }
    }

    #[async_trait::async_trait]
    impl SpendLedger for SqliteSpendLedger {
        async fn reserve(&self, key: &SpendKey, amount_micro_usd: u64) -> Result<ReservationId> {
            let (ledger, key) = (self.clone(), key.clone());
            let handover = run_on_own_task(async move {
                let id = ledger.reserve_in_transaction(&key, amount_micro_usd).await?;
                Ok::<_, AdkError>(Handover::new(ledger, id))
            });
            Ok(handover.await?.take())
        }

        async fn commit(&self, id: ReservationId, actual_micro_usd: u64) -> Result<()> {
            let store = self.clone();
            run_on_own_task(async move {
                let amount = stored_amount(actual_micro_usd)?;
                let updated = sqlx::query(
                    "UPDATE adk_spend_entries \
                     SET state = ?1, committed_micro_usd = ?2, settled_at_us = ?3 \
                     WHERE id = ?4 AND state = ?5",
                )
                .bind(STATE_COMMITTED)
                .bind(amount)
                .bind(store.clock.now().timestamp_micros())
                .bind(id.as_str())
                .bind(STATE_RESERVED)
                .execute(&store.pool)
                .await
                .map_err(unavailable)?;
                if updated.rows_affected() == 0 {
                    return Err(SpendError::UnknownReservation(id).into());
                }
                Ok(())
            })
            .await
        }

        async fn commit_unreserved(&self, key: &SpendKey, actual_micro_usd: u64) -> Result<()> {
            let (store, key) = (self.clone(), key.clone());
            run_on_own_task(async move {
                let amount = stored_amount(actual_micro_usd)?;
                let now_us = store.clock.now().timestamp_micros();
                sqlx::query(
                    "INSERT INTO adk_spend_entries \
                     (id, org, agent, vendor, state, reserved_micro_usd, committed_micro_usd, \
                     created_at_us, expires_at_us, settled_at_us) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?7, ?7)",
                )
                .bind(ReservationId::generate().as_str())
                .bind(&key.org)
                .bind(key.agent.as_deref())
                .bind(key.vendor.as_deref())
                .bind(STATE_COMMITTED)
                .bind(amount)
                .bind(now_us)
                .execute(&store.pool)
                .await
                .map_err(unavailable)?;
                Ok(())
            })
            .await
        }

        async fn release(&self, id: ReservationId) -> Result<()> {
            let store = self.clone();
            run_on_own_task(async move {
                let updated = sqlx::query(
                    "UPDATE adk_spend_entries SET state = ?1, settled_at_us = ?2 \
                     WHERE id = ?3 AND state = ?4",
                )
                .bind(STATE_RELEASED)
                .bind(store.clock.now().timestamp_micros())
                .bind(id.as_str())
                .bind(STATE_RESERVED)
                .execute(&store.pool)
                .await
                .map_err(unavailable)?;
                if updated.rows_affected() == 0 {
                    return Err(SpendError::UnknownReservation(id).into());
                }
                Ok(())
            })
            .await
        }

        async fn spent(&self, key: &SpendKey, period: SpendPeriod) -> Result<u64> {
            let (store, key) = (self.clone(), key.clone());
            run_on_own_task(async move {
                let spent: i64 = sqlx::query(SPENT)
                    .bind(window_start_micros(period, store.clock.now()))
                    .bind(&key.org)
                    .bind(key.agent.as_deref())
                    .bind(key.vendor.as_deref())
                    .fetch_one(&store.pool)
                    .await
                    .and_then(|row| row.try_get("spent"))
                    .map_err(unavailable)?;
                Ok(u64::try_from(spent).unwrap_or(0))
            })
            .await
        }
    }
}

#[cfg(feature = "sqlite")]
pub use sqlite::SqliteSpendLedger;

#[cfg(feature = "postgres")]
pub(crate) mod postgres {
    use super::*;
    use sqlx::{Row, postgres::PgPool};

    const REGISTRY_TABLE: &str = "_adk_spend_migrations";

    pub(crate) const MIGRATIONS: &[(i64, &str, &str)] = &[(
        1,
        "create spend ledger entries",
        "\
CREATE TABLE IF NOT EXISTS adk_spend_orgs (org TEXT PRIMARY KEY);\
CREATE TABLE IF NOT EXISTS adk_spend_entries (\
    id TEXT PRIMARY KEY, \
    org TEXT NOT NULL, \
    agent TEXT, \
    vendor TEXT, \
    state TEXT NOT NULL, \
    reserved_micro_usd BIGINT NOT NULL, \
    committed_micro_usd BIGINT, \
    created_at_us BIGINT NOT NULL, \
    expires_at_us BIGINT NOT NULL, \
    settled_at_us BIGINT\
);\
CREATE INDEX IF NOT EXISTS adk_spend_entries_org_state ON adk_spend_entries (org, state);",
    )];

    /// Committed spend in the window plus live holds, for one limit's scope.
    pub(crate) const CONSUMED: &str = "\
SELECT ((SELECT COALESCE(SUM(committed_micro_usd), 0) FROM adk_spend_entries \
    WHERE state = 'committed' AND org = $3 AND settled_at_us >= $1 \
    AND ($4::TEXT IS NULL OR agent = $4) AND ($5::TEXT IS NULL OR vendor = $5)) \
+ (SELECT COALESCE(SUM(reserved_micro_usd), 0) FROM adk_spend_entries \
    WHERE state = 'reserved' AND org = $3 AND expires_at_us > $2 \
    AND ($4::TEXT IS NULL OR agent = $4) AND ($5::TEXT IS NULL OR vendor = $5)))::BIGINT AS consumed";

    pub(crate) const SPENT: &str = "\
SELECT COALESCE(SUM(committed_micro_usd), 0)::BIGINT AS spent \
FROM adk_spend_entries \
WHERE state = 'committed' AND settled_at_us >= $1 \
    AND org = $2 AND ($3::TEXT IS NULL OR agent = $3) AND ($4::TEXT IS NULL OR vendor = $4)";

    /// PostgreSQL-backed [`SpendLedger`].
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_core::{SpendKey, SpendLimits, SpendPeriod};
    /// use adk_session::PostgresSpendLedger;
    ///
    /// # async fn demo() -> adk_core::Result<()> {
    /// let ledger = PostgresSpendLedger::new("postgres://localhost/app")
    ///     .await?
    ///     .with_limits(
    ///         SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), 50_000_000),
    ///     );
    /// ledger.migrate().await?;
    /// # Ok(())
    /// # }
    /// ```
    #[derive(Debug, Clone)]
    pub struct PostgresSpendLedger {
        pool: PgPool,
        limits: SpendLimits,
        ttl: Duration,
        clock: Arc<dyn Clock>,
    }

    impl PostgresSpendLedger {
        /// Connects to `database_url` with no limits and [`DEFAULT_RESERVATION_TTL`].
        ///
        /// # Errors
        ///
        /// Returns `spend.ledger_unavailable` when the database cannot be reached.
        pub async fn new(database_url: &str) -> Result<Self> {
            let pool = PgPool::connect(database_url).await.map_err(unavailable)?;
            Ok(Self::from_pool(pool))
        }

        /// Uses an existing pool, such as the one a `PostgresSessionService` holds.
        pub fn from_pool(pool: PgPool) -> Self {
            Self {
                pool,
                limits: SpendLimits::new(),
                ttl: DEFAULT_RESERVATION_TTL,
                clock: Arc::new(SystemClock),
            }
        }

        /// Sets the limits every reservation is checked against.
        pub fn with_limits(mut self, limits: SpendLimits) -> Self {
            self.limits = limits;
            self
        }

        /// Sets how long an unsettled reservation holds budget.
        pub fn with_reservation_ttl(mut self, ttl: Duration) -> Self {
            self.ttl = ttl;
            self
        }

        /// Sets the clock that picks period windows and expires reservations.
        pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
            self.clock = clock;
            self
        }

        /// Creates or upgrades the ledger tables and indexes under an advisory lock, so
        /// concurrent processes can call it at startup. Safe on a database an earlier release
        /// created, which can go on using it.
        ///
        /// The first call after an upgrade from 3.0 builds two indexes, during which writes to
        /// `adk_spend_entries` wait. On a very large table, create them beforehand with
        /// `CREATE INDEX CONCURRENTLY` under the names `adk_spend_entries_committed` and
        /// `adk_spend_entries_reserved`; `migrate` then finds them.
        ///
        /// # Errors
        ///
        /// Returns an error when a migration statement fails.
        pub async fn migrate(&self) -> Result<()> {
            crate::migration::run_pg_migrations_locked(&self.pool, REGISTRY_TABLE, MIGRATIONS)
                .await?;
            for (name, create) in INDEXES {
                if let Err(error) = create_index(&self.pool, name, create).await {
                    index_not_created(name, &error);
                }
            }
            Ok(())
        }
    }

    /// Creates the index `name` unless it exists, and warns about one that is not valid:
    /// PostgreSQL keeps the name of a `CREATE INDEX CONCURRENTLY` that was interrupted, and no
    /// query reads that index.
    ///
    /// `CREATE INDEX IF NOT EXISTS` waits for the table's writers before it looks for the index,
    /// so the lookup comes first; the advisory lock keeps two starting processes from both
    /// building it.
    async fn create_index(
        pool: &PgPool,
        name: &'static str,
        create: &'static str,
    ) -> std::result::Result<(), sqlx::Error> {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 3810))")
            .bind(name)
            .execute(&mut *tx)
            .await?;
        let valid: Option<bool> = sqlx::query_scalar(
            "SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass($1)",
        )
        .bind(name)
        .fetch_optional(&mut *tx)
        .await?;
        match valid {
            Some(true) => {}
            // Not dropped here: the build may still be running.
            Some(false) => tracing::warn!(
                index = name,
                "a spend ledger index is not valid, so limit checks read more rows: its \
                 concurrent build was interrupted or is still running. If no build is running, \
                 run `DROP INDEX CONCURRENTLY {name}` and create it again"
            ),
            None => {
                sqlx::query(create).execute(&mut *tx).await?;
            }
        }
        tx.commit().await
    }

    impl PostgresSpendLedger {
        async fn reserve_in_transaction(
            &self,
            key: &SpendKey,
            amount_micro_usd: u64,
        ) -> Result<ReservationId> {
            let amount = stored_amount(amount_micro_usd)?;
            let mut tx = self.pool.begin().await.map_err(unavailable)?;
            // Every limit that covers this key shares its organization, so locking the
            // organization's row serializes every reservation that could interact.
            sqlx::query("INSERT INTO adk_spend_orgs (org) VALUES ($1) ON CONFLICT DO NOTHING")
                .bind(&key.org)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            sqlx::query("SELECT org FROM adk_spend_orgs WHERE org = $1 FOR UPDATE")
                .bind(&key.org)
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
            let now = self.clock.now();
            let now_us = now.timestamp_micros();
            for limit in self.limits.applicable(key) {
                let consumed: i64 = sqlx::query(CONSUMED)
                    .bind(window_start_micros(limit.key.period, now))
                    .bind(now_us)
                    .bind(&limit.key.org)
                    .bind(limit.key.agent.as_deref())
                    .bind(limit.key.vendor.as_deref())
                    .fetch_one(&mut *tx)
                    .await
                    .and_then(|row| row.try_get("consumed"))
                    .map_err(unavailable)?;
                if let Some(error) = limit_exceeded(limit, consumed, amount_micro_usd) {
                    return Err(error);
                }
            }
            let id = ReservationId::generate();
            sqlx::query(
                "INSERT INTO adk_spend_entries \
                 (id, org, agent, vendor, state, reserved_micro_usd, created_at_us, expires_at_us) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(id.as_str())
            .bind(&key.org)
            .bind(key.agent.as_deref())
            .bind(key.vendor.as_deref())
            .bind(STATE_RESERVED)
            .bind(amount)
            .bind(now_us)
            .bind(expires_at_micros(now, self.ttl))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
            Ok(id)
        }
    }

    #[async_trait::async_trait]
    impl SpendLedger for PostgresSpendLedger {
        async fn reserve(&self, key: &SpendKey, amount_micro_usd: u64) -> Result<ReservationId> {
            let (ledger, key) = (self.clone(), key.clone());
            let handover = run_on_own_task(async move {
                let id = ledger.reserve_in_transaction(&key, amount_micro_usd).await?;
                Ok::<_, AdkError>(Handover::new(ledger, id))
            });
            Ok(handover.await?.take())
        }

        async fn commit(&self, id: ReservationId, actual_micro_usd: u64) -> Result<()> {
            let store = self.clone();
            run_on_own_task(async move {
                let amount = stored_amount(actual_micro_usd)?;
                let updated = sqlx::query(
                    "UPDATE adk_spend_entries \
                     SET state = $1, committed_micro_usd = $2, settled_at_us = $3 \
                     WHERE id = $4 AND state = $5",
                )
                .bind(STATE_COMMITTED)
                .bind(amount)
                .bind(store.clock.now().timestamp_micros())
                .bind(id.as_str())
                .bind(STATE_RESERVED)
                .execute(&store.pool)
                .await
                .map_err(unavailable)?;
                if updated.rows_affected() == 0 {
                    return Err(SpendError::UnknownReservation(id).into());
                }
                Ok(())
            })
            .await
        }

        async fn commit_unreserved(&self, key: &SpendKey, actual_micro_usd: u64) -> Result<()> {
            let (store, key) = (self.clone(), key.clone());
            run_on_own_task(async move {
                let amount = stored_amount(actual_micro_usd)?;
                let now_us = store.clock.now().timestamp_micros();
                sqlx::query(
                    "INSERT INTO adk_spend_entries \
                     (id, org, agent, vendor, state, reserved_micro_usd, committed_micro_usd, \
                     created_at_us, expires_at_us, settled_at_us) \
                     VALUES ($1, $2, $3, $4, $5, 0, $6, $7, $7, $7)",
                )
                .bind(ReservationId::generate().as_str())
                .bind(&key.org)
                .bind(key.agent.as_deref())
                .bind(key.vendor.as_deref())
                .bind(STATE_COMMITTED)
                .bind(amount)
                .bind(now_us)
                .execute(&store.pool)
                .await
                .map_err(unavailable)?;
                Ok(())
            })
            .await
        }

        async fn release(&self, id: ReservationId) -> Result<()> {
            let store = self.clone();
            run_on_own_task(async move {
                let updated = sqlx::query(
                    "UPDATE adk_spend_entries SET state = $1, settled_at_us = $2 \
                     WHERE id = $3 AND state = $4",
                )
                .bind(STATE_RELEASED)
                .bind(store.clock.now().timestamp_micros())
                .bind(id.as_str())
                .bind(STATE_RESERVED)
                .execute(&store.pool)
                .await
                .map_err(unavailable)?;
                if updated.rows_affected() == 0 {
                    return Err(SpendError::UnknownReservation(id).into());
                }
                Ok(())
            })
            .await
        }

        async fn spent(&self, key: &SpendKey, period: SpendPeriod) -> Result<u64> {
            let (store, key) = (self.clone(), key.clone());
            run_on_own_task(async move {
                let spent: i64 = sqlx::query(SPENT)
                    .bind(window_start_micros(period, store.clock.now()))
                    .bind(&key.org)
                    .bind(key.agent.as_deref())
                    .bind(key.vendor.as_deref())
                    .fetch_one(&store.pool)
                    .await
                    .and_then(|row| row.try_get("spent"))
                    .map_err(unavailable)?;
                Ok(u64::try_from(spent).unwrap_or(0))
            })
            .await
        }
    }
}

#[cfg(feature = "postgres")]
pub use postgres::PostgresSpendLedger;
