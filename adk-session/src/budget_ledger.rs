//! SQL-backed [`BudgetLedger`](adk_core::BudgetLedger)s: a programme → batch → slot budget held across processes and
//! restarts (spec 3.8 §7.4).
//!
//! | Backend | Feature | How reservations are serialised |
//! |---------|---------|---------------------------------|
//! | `SqliteBudgetLedger` | `sqlite` | `BEGIN IMMEDIATE` takes the write lock before the ceiling checks |
//! | `PostgresBudgetLedger` | `postgres` | A transaction-scoped advisory lock on the path's top node |
//!
//! Each hold is one row of `adk_budget_holds`, keyed by its claim, so a claim is held once.
//! A ceiling sums the rows whose `path_key` starts with the node's: charges inside its window,
//! and live or uncertain holds. The keys of a subtree are one range in byte order, so the sum
//! reads that range of a covering index and no row outside the subtree. `adk_budget_requests`
//! maps each provider request ID a charge recorded to its claim, so reconciliation finds a
//! statement line's hold without reading every hold.

use std::time::Duration;

use adk_core::{
    AdkError, BudgetError, BudgetHold, BudgetHoldState, BudgetPath, ErrorCategory, ErrorComponent,
    NodeUsage, Result,
};
use chrono::{DateTime, Utc};

/// A `SELECT` of every column of `adk_budget_holds`, followed by `$tail`.
macro_rules! select_hold {
    ($tail:literal) => {
        concat!(
            "SELECT claim, path, amount_micro_usd, state, expires_at_us, charged_micro_usd, \
             charged_at_us, reserved_at_us, request_ids FROM adk_budget_holds",
            $tail
        )
    };
}

const HELD: &str = "held";
const UNCERTAIN: &str = "uncertain";
const CHARGED: &str = "charged";

fn unavailable(error: impl std::fmt::Display) -> AdkError {
    BudgetError::Unavailable(error.to_string()).into()
}

fn corrupt(column: &str, error: impl std::fmt::Display) -> AdkError {
    unavailable(format!("budget ledger column '{column}' is corrupt: {error}"))
}

fn stored(micro_usd: u64) -> Result<i64> {
    i64::try_from(micro_usd).map_err(|_| {
        AdkError::new(
            ErrorComponent::Guardrail,
            ErrorCategory::InvalidInput,
            "budget.amount_too_large",
            format!(
                "{micro_usd} micro-USD does not fit the budget ledger's storage; the most it \
                 holds is {} micro-USD",
                i64::MAX
            ),
        )
    })
}

/// `now` cut to whole microseconds, the precision the ledgers store, so a hold returned by
/// `reserve` equals the one read back.
fn stored_now(now: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp_micros(now.timestamp_micros()).unwrap_or(now)
}

fn expires_at(now: DateTime<Utc>, ttl: Duration) -> DateTime<Utc> {
    chrono::Duration::from_std(ttl)
        .ok()
        .and_then(|ttl| now.checked_add_signed(ttl))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

fn micros(column: &str, value: i64) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp_micros(value)
        .ok_or_else(|| corrupt(column, format!("{value} is out of range")))
}

/// The claim's stored hold when it is at `path`, else the claim conflict.
fn existing(hold: BudgetHold, path: &BudgetPath) -> Result<BudgetHold> {
    if hold.path != *path {
        return Err(BudgetError::ClaimConflict {
            claim: hold.claim.clone(),
            held: hold.path,
            requested: path.clone(),
        }
        .into());
    }
    Ok(hold)
}

/// A row of `adk_budget_holds`, as both backends read it.
struct StoredHold {
    claim: String,
    path: String,
    amount_micro_usd: i64,
    state: String,
    expires_at_us: i64,
    charged_micro_usd: Option<i64>,
    charged_at_us: Option<i64>,
    reserved_at_us: i64,
    request_ids: String,
}

impl StoredHold {
    fn into_hold(self) -> Result<BudgetHold> {
        let path: BudgetPath =
            serde_json::from_str(&self.path).map_err(|error| corrupt("path", error))?;
        let amount = u64::try_from(self.amount_micro_usd)
            .map_err(|error| corrupt("amount_micro_usd", error))?;
        let expires_at = micros("expires_at_us", self.expires_at_us)?;
        let mut hold = BudgetHold::held(
            path,
            self.claim,
            amount,
            micros("reserved_at_us", self.reserved_at_us)?,
            expires_at,
        );
        hold.state = match self.state.as_str() {
            HELD => BudgetHoldState::Held { expires_at },
            UNCERTAIN => BudgetHoldState::Uncertain,
            CHARGED => {
                let charged = self
                    .charged_micro_usd
                    .ok_or_else(|| corrupt("charged_micro_usd", "missing on a charged hold"))?;
                let charged_at = self
                    .charged_at_us
                    .ok_or_else(|| corrupt("charged_at_us", "missing on a charged hold"))?;
                BudgetHoldState::Charged {
                    micro_usd: u64::try_from(charged)
                        .map_err(|error| corrupt("charged_micro_usd", error))?,
                    charged_at: micros("charged_at_us", charged_at)?,
                }
            }
            other => return Err(corrupt("state", format!("unknown state `{other}`"))),
        };
        hold.request_ids = serde_json::from_str(&self.request_ids)
            .map_err(|error| corrupt("request_ids", error))?;
        Ok(hold)
    }
}

/// The columns a charge writes.
struct ChargeColumns {
    state: &'static str,
    charged_micro_usd: Option<i64>,
    charged_at_us: Option<i64>,
    request_ids: String,
}

impl ChargeColumns {
    fn of(hold: &BudgetHold) -> Result<Self> {
        let (state, charged_micro_usd, charged_at_us) = match &hold.state {
            BudgetHoldState::Charged { micro_usd, charged_at } => {
                (CHARGED, Some(stored(*micro_usd)?), Some(charged_at.timestamp_micros()))
            }
            BudgetHoldState::Uncertain => (UNCERTAIN, None, None),
            _ => (HELD, None, None),
        };
        Ok(Self {
            state,
            charged_micro_usd,
            charged_at_us,
            request_ids: serde_json::to_string(&hold.request_ids).map_err(unavailable)?,
        })
    }
}

/// `current` once `presented` settles it with `charge` at `now`, or `None` when nothing
/// changes.
fn settle(
    mut current: BudgetHold,
    presented: BudgetHold,
    charge: adk_core::Charge,
    now: DateTime<Utc>,
) -> Result<Option<BudgetHold>> {
    let next = adk_core::next_hold_state(&current, &presented, charge, now)?;
    let mut changed = false;
    for request_id in presented.request_ids {
        if !current.request_ids.contains(&request_id) {
            current.request_ids.push(request_id);
            changed = true;
        }
    }
    if let Some(state) = next {
        current.state = state;
        changed = true;
    }
    Ok(changed.then_some(current))
}

/// The storage keys at or below `node`: from the first, up to but not including the second, in
/// byte order.
///
/// Every segment of a key ends with U+001F and holds no control character, so the keys below a
/// node are those between its own key and the same key ending in U+0020 instead.
pub(crate) fn subtree_keys(node: &BudgetPath) -> (String, String) {
    let first = node.storage_key();
    let mut end = first.clone();
    end.pop();
    end.push(' ');
    (first, end)
}

fn usage(charged: i64, held: i64) -> NodeUsage {
    NodeUsage::new(u64::try_from(charged).unwrap_or(0), u64::try_from(held).unwrap_or(0))
}

#[cfg(feature = "sqlite")]
pub use sqlite::SqliteBudgetLedger;

#[cfg(feature = "sqlite")]
pub(crate) mod sqlite {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use adk_core::{
        BudgetCeilings, BudgetLedger, BudgetWindow, Charge, Clock, DEFAULT_RESERVATION_TTL,
        ReconcileReport, Statement, SystemClock, reconcile_holds, run_on_own_task,
    };
    use async_trait::async_trait;
    use sqlx::Row as _;
    use sqlx::sqlite::{SqlitePool, SqliteRow};

    use super::*;

    const REGISTRY_TABLE: &str = "_adk_budget_ledger_migrations";

    pub(crate) const MIGRATIONS: &[(i64, &str, &str)] = &[
        (
            1,
            "create budget holds and request index",
            "\
CREATE TABLE IF NOT EXISTS adk_budget_holds (\
    claim TEXT PRIMARY KEY, \
    path_key TEXT NOT NULL, \
    path TEXT NOT NULL, \
    amount_micro_usd INTEGER NOT NULL, \
    state TEXT NOT NULL, \
    expires_at_us INTEGER NOT NULL, \
    charged_micro_usd INTEGER, \
    charged_at_us INTEGER, \
    reserved_at_us INTEGER NOT NULL, \
    request_ids TEXT NOT NULL\
);\
CREATE INDEX IF NOT EXISTS idx_adk_budget_holds_path ON adk_budget_holds (path_key);\
CREATE INDEX IF NOT EXISTS idx_adk_budget_holds_state ON adk_budget_holds (state);\
CREATE TABLE IF NOT EXISTS adk_budget_requests (\
    request_id TEXT NOT NULL, \
    claim TEXT NOT NULL, \
    PRIMARY KEY (request_id, claim)\
);",
        ),
        (
            2,
            "index what a budget node's usage reads",
            "\
CREATE INDEX IF NOT EXISTS idx_adk_budget_holds_usage ON adk_budget_holds \
    (path_key, state, charged_at_us, charged_micro_usd, expires_at_us, amount_micro_usd);\
DROP INDEX IF EXISTS idx_adk_budget_holds_path;",
        ),
    ];

    /// Charges since ?3 and holds live at ?2 on the paths from ?1 up to ?4. SQLite compares
    /// text by its bytes.
    pub(crate) const NODE_USAGE: &str = "SELECT \
         COALESCE(SUM(CASE WHEN state = 'charged' AND charged_at_us >= ?3 \
             THEN charged_micro_usd ELSE 0 END), 0) AS charged, \
         COALESCE(SUM(CASE WHEN state = 'uncertain' OR (state = 'held' AND expires_at_us > ?2) \
             THEN amount_micro_usd ELSE 0 END), 0) AS held \
         FROM adk_budget_holds WHERE path_key >= ?1 AND path_key < ?4";

    fn read_row(row: &SqliteRow) -> Result<BudgetHold> {
        StoredHold {
            claim: row.try_get("claim").map_err(|error| corrupt("claim", error))?,
            path: row.try_get("path").map_err(|error| corrupt("path", error))?,
            amount_micro_usd: row
                .try_get("amount_micro_usd")
                .map_err(|error| corrupt("amount_micro_usd", error))?,
            state: row.try_get("state").map_err(|error| corrupt("state", error))?,
            expires_at_us: row
                .try_get("expires_at_us")
                .map_err(|error| corrupt("expires_at_us", error))?,
            charged_micro_usd: row
                .try_get("charged_micro_usd")
                .map_err(|error| corrupt("charged_micro_usd", error))?,
            charged_at_us: row
                .try_get("charged_at_us")
                .map_err(|error| corrupt("charged_at_us", error))?,
            reserved_at_us: row
                .try_get("reserved_at_us")
                .map_err(|error| corrupt("reserved_at_us", error))?,
            request_ids: row
                .try_get("request_ids")
                .map_err(|error| corrupt("request_ids", error))?,
        }
        .into_hold()
    }

    async fn read_hold<'c, E>(executor: E, claim: &str) -> Result<Option<BudgetHold>>
    where
        E: sqlx::Executor<'c, Database = sqlx::Sqlite>,
    {
        let row = sqlx::query(select_hold!(" WHERE claim = ?1"))
            .bind(claim)
            .fetch_optional(executor)
            .await
            .map_err(unavailable)?;
        row.as_ref().map(read_row).transpose()
    }

    async fn node_usage<'c, E>(
        executor: E,
        node: &BudgetPath,
        window_start: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<NodeUsage>
    where
        E: sqlx::Executor<'c, Database = sqlx::Sqlite>,
    {
        let (first, end) = subtree_keys(node);
        let row = sqlx::query(NODE_USAGE)
            .bind(first)
            .bind(now.timestamp_micros())
            .bind(window_start.map_or(i64::MIN, |start| start.timestamp_micros()))
            .bind(end)
            .fetch_one(executor)
            .await
            .map_err(unavailable)?;
        Ok(usage(
            row.try_get("charged").map_err(unavailable)?,
            row.try_get("held").map_err(unavailable)?,
        ))
    }

    /// SQLite-backed [`BudgetLedger`]: one budget tree for every process on a host.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_core::{BudgetCeilings, BudgetLedger, BudgetPath, Charge};
    /// use adk_session::SqliteBudgetLedger;
    ///
    /// # async fn example() -> adk_core::Result<()> {
    /// let batch = BudgetPath::new(["suave", "series-1"])?;
    /// let ledger = SqliteBudgetLedger::new("sqlite:budget.db?mode=rwc")
    ///     .await?
    ///     .with_ceilings(BudgetCeilings::new().ceiling(batch.clone(), 20_000_000));
    /// ledger.migrate().await?;
    ///
    /// let hold = ledger.reserve(&batch.child("slot-03")?, "series-1/slot-03", 90_000).await?;
    /// ledger.charge(hold.with_request_id("req_7f2"), Charge::Known(41_250)).await?;
    /// # Ok(())
    /// # }
    /// ```
    #[derive(Debug, Clone)]
    pub struct SqliteBudgetLedger {
        pool: SqlitePool,
        ceilings: BudgetCeilings,
        ttl: Duration,
        clock: Arc<dyn Clock>,
    }

    impl SqliteBudgetLedger {
        /// Connects to SQLite and creates a connection pool. Call [`migrate`](Self::migrate)
        /// before first use.
        ///
        /// # Errors
        ///
        /// Returns `budget.ledger_unavailable` when the database cannot be opened.
        pub async fn new(database_url: &str) -> Result<Self> {
            Ok(Self::from_pool(SqlitePool::connect(database_url).await.map_err(unavailable)?))
        }

        /// Creates a ledger from an existing connection pool, with no ceilings and
        /// [`DEFAULT_RESERVATION_TTL`].
        pub fn from_pool(pool: SqlitePool) -> Self {
            Self {
                pool,
                ceilings: BudgetCeilings::new(),
                ttl: DEFAULT_RESERVATION_TTL,
                clock: Arc::new(SystemClock),
            }
        }

        /// Sets the ceilings every reservation is checked against.
        #[must_use]
        pub fn with_ceilings(mut self, ceilings: BudgetCeilings) -> Self {
            self.ceilings = ceilings;
            self
        }

        /// Sets how long a held reservation counts when it is never charged.
        #[must_use]
        pub fn with_reservation_ttl(mut self, ttl: Duration) -> Self {
            self.ttl = ttl;
            self
        }

        /// Sets the clock that picks windows and expires holds.
        #[must_use]
        pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
            self.clock = clock;
            self
        }

        /// Creates the ledger tables if they do not exist.
        ///
        /// # Errors
        ///
        /// Returns an error when a migration step fails.
        pub async fn migrate(&self) -> Result<()> {
            let pool = &self.pool;
            crate::migration::sqlite_runner::run_sql_migrations(
                pool,
                REGISTRY_TABLE,
                MIGRATIONS,
                || async {
                    let row = sqlx::query(
                        "SELECT COUNT(*) AS cnt FROM sqlite_master \
                         WHERE type='table' AND name='adk_budget_holds'",
                    )
                    .fetch_one(pool)
                    .await
                    .map_err(unavailable)?;
                    let count: i64 = row.try_get("cnt").unwrap_or(0);
                    Ok(count > 0)
                },
            )
            .await
        }
    }

    impl SqliteBudgetLedger {
        async fn reserve_in_transaction(
            &self,
            path: &BudgetPath,
            claim: &str,
            worst_case_micro_usd: u64,
        ) -> Result<BudgetHold> {
            let amount = stored(worst_case_micro_usd)?;
            // The write lock is taken before the claim and ceiling reads, so a concurrent
            // reservation waits for this one to commit instead of reading the same totals.
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(unavailable)?;
            if let Some(hold) = read_hold(&mut *tx, claim).await? {
                return existing(hold, path);
            }
            let now = stored_now(self.clock.now());
            for ceiling in self.ceilings.applicable(path) {
                let window_start = ceiling.window.start(now)?;
                let used = node_usage(&mut *tx, &ceiling.path, window_start, now).await?.total();
                if used.saturating_add(worst_case_micro_usd) > ceiling.max_micro_usd {
                    return Err(BudgetError::CeilingExceeded {
                        node: ceiling.path.clone(),
                        max_micro_usd: ceiling.max_micro_usd,
                        used_micro_usd: used,
                        requested_micro_usd: worst_case_micro_usd,
                    }
                    .into());
                }
            }
            let expires = stored_now(expires_at(now, self.ttl));
            let hold = BudgetHold::held(path.clone(), claim, worst_case_micro_usd, now, expires);
            sqlx::query(
                "INSERT INTO adk_budget_holds (claim, path_key, path, amount_micro_usd, state, \
                 expires_at_us, charged_micro_usd, charged_at_us, reserved_at_us, request_ids) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, ?7, '[]')",
            )
            .bind(claim)
            .bind(path.storage_key())
            .bind(serde_json::to_string(path).map_err(unavailable)?)
            .bind(amount)
            .bind(HELD)
            .bind(expires.timestamp_micros())
            .bind(now.timestamp_micros())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
            Ok(hold)
        }

        async fn charge_in_transaction(&self, hold: BudgetHold, charge: Charge) -> Result<()> {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(unavailable)?;
            let stored_hold = read_hold(&mut *tx, &hold.claim)
                .await?
                .ok_or_else(|| BudgetError::UnknownClaim(hold.claim.clone()))?;
            let now = stored_now(self.clock.now());
            let Some(next) = settle(stored_hold, hold, charge, now)? else {
                return Ok(());
            };
            let columns = ChargeColumns::of(&next)?;
            sqlx::query(
                "UPDATE adk_budget_holds SET state = ?1, charged_micro_usd = ?2, \
                 charged_at_us = ?3, request_ids = ?4 WHERE claim = ?5",
            )
            .bind(columns.state)
            .bind(columns.charged_micro_usd)
            .bind(columns.charged_at_us)
            .bind(&columns.request_ids)
            .bind(&next.claim)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            for request_id in &next.request_ids {
                sqlx::query(
                    "INSERT INTO adk_budget_requests (request_id, claim) VALUES (?1, ?2) \
                     ON CONFLICT DO NOTHING",
                )
                .bind(request_id)
                .bind(&next.claim)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            }
            tx.commit().await.map_err(unavailable)
        }

        async fn reconcile_in_transaction(&self, statement: &Statement) -> Result<ReconcileReport> {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(unavailable)?;
            let mut claims = BTreeSet::new();
            for line in &statement.lines {
                if let Some(request_id) = &line.request_id {
                    let rows =
                        sqlx::query("SELECT claim FROM adk_budget_requests WHERE request_id = ?1")
                            .bind(request_id)
                            .fetch_all(&mut *tx)
                            .await
                            .map_err(unavailable)?;
                    for row in rows {
                        claims.insert(row.try_get::<String, _>("claim").map_err(unavailable)?);
                    }
                }
                if let Some(claim) = &line.claim {
                    claims.insert(claim.clone());
                }
            }
            let mut holds = Vec::new();
            for row in sqlx::query(select_hold!(" WHERE state = ?1"))
                .bind(UNCERTAIN)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?
            {
                let hold = read_row(&row)?;
                claims.remove(&hold.claim);
                holds.push(hold);
            }
            for claim in &claims {
                if let Some(hold) = read_hold(&mut *tx, claim).await? {
                    holds.push(hold);
                }
            }
            let now = stored_now(self.clock.now());
            let report = reconcile_holds(&holds, statement, now);
            for settled in &report.settled {
                sqlx::query(
                    "UPDATE adk_budget_holds SET state = ?1, charged_micro_usd = ?2, \
                     charged_at_us = ?3 WHERE claim = ?4 AND state <> ?1",
                )
                .bind(CHARGED)
                .bind(stored(settled.micro_usd)?)
                .bind(now.timestamp_micros())
                .bind(&settled.claim)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            }
            tx.commit().await.map_err(unavailable)?;
            Ok(report)
        }
    }

    #[async_trait]
    impl BudgetLedger for SqliteBudgetLedger {
        async fn reserve(
            &self,
            path: &BudgetPath,
            claim: &str,
            worst_case_micro_usd: u64,
        ) -> Result<BudgetHold> {
            let (ledger, path, claim) = (self.clone(), path.clone(), claim.to_string());
            run_on_own_task(async move {
                ledger.reserve_in_transaction(&path, &claim, worst_case_micro_usd).await
            })
            .await
        }

        async fn charge(&self, hold: BudgetHold, charge: Charge) -> Result<()> {
            let ledger = self.clone();
            run_on_own_task(async move { ledger.charge_in_transaction(hold, charge).await }).await
        }

        async fn reconcile(&self, statement: &Statement) -> Result<ReconcileReport> {
            let (ledger, statement) = (self.clone(), statement.clone());
            run_on_own_task(async move { ledger.reconcile_in_transaction(&statement).await }).await
        }

        async fn hold(&self, claim: &str) -> Result<Option<BudgetHold>> {
            let (pool, claim) = (self.pool.clone(), claim.to_string());
            run_on_own_task(async move { read_hold(&pool, &claim).await }).await
        }

        async fn usage(&self, node: &BudgetPath, window: &BudgetWindow) -> Result<NodeUsage> {
            let (store, node, window) = (self.clone(), node.clone(), window.clone());
            run_on_own_task(async move {
                let now = store.clock.now();
                node_usage(&store.pool, &node, window.start(now)?, now).await
            })
            .await
        }
    }
}

#[cfg(feature = "postgres")]
pub use postgres::PostgresBudgetLedger;

#[cfg(feature = "postgres")]
pub(crate) mod postgres {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use adk_core::{
        BudgetCeilings, BudgetLedger, BudgetWindow, Charge, Clock, DEFAULT_RESERVATION_TTL,
        ReconcileReport, Statement, SystemClock, reconcile_holds, run_on_own_task,
    };
    use async_trait::async_trait;
    use sqlx::Row as _;
    use sqlx::postgres::{PgPool, PgRow};

    use super::*;

    const REGISTRY_TABLE: &str = "_adk_budget_ledger_migrations";

    pub(crate) const MIGRATIONS: &[(i64, &str, &str)] = &[
        (
            1,
            "create budget holds and request index",
            "\
CREATE TABLE IF NOT EXISTS adk_budget_holds (\
    claim TEXT PRIMARY KEY, \
    path_key TEXT NOT NULL, \
    path TEXT NOT NULL, \
    amount_micro_usd BIGINT NOT NULL, \
    state TEXT NOT NULL, \
    expires_at_us BIGINT NOT NULL, \
    charged_micro_usd BIGINT, \
    charged_at_us BIGINT, \
    reserved_at_us BIGINT NOT NULL, \
    request_ids TEXT NOT NULL\
);\
CREATE INDEX IF NOT EXISTS idx_adk_budget_holds_path ON adk_budget_holds (path_key);\
CREATE INDEX IF NOT EXISTS idx_adk_budget_holds_state ON adk_budget_holds (state);\
CREATE TABLE IF NOT EXISTS adk_budget_requests (\
    request_id TEXT NOT NULL, \
    claim TEXT NOT NULL, \
    PRIMARY KEY (request_id, claim)\
);",
        ),
        (
            2,
            "index what a budget node's usage reads",
            "\
CREATE INDEX IF NOT EXISTS idx_adk_budget_holds_usage ON adk_budget_holds (path_key COLLATE \"C\") \
    INCLUDE (state, charged_at_us, charged_micro_usd, expires_at_us, amount_micro_usd);\
DROP INDEX IF EXISTS idx_adk_budget_holds_path;",
        ),
    ];

    /// Charges since $3 and holds live at $2 on the paths from $1 up to $4. The database's own
    /// collation can order the separator anywhere, so the range is by bytes.
    pub(crate) const NODE_USAGE: &str = "SELECT \
         COALESCE(SUM(CASE WHEN state = 'charged' AND charged_at_us >= $3 \
             THEN charged_micro_usd ELSE 0 END), 0)::BIGINT AS charged, \
         COALESCE(SUM(CASE WHEN state = 'uncertain' OR (state = 'held' AND expires_at_us > $2) \
             THEN amount_micro_usd ELSE 0 END), 0)::BIGINT AS held \
         FROM adk_budget_holds \
         WHERE path_key COLLATE \"C\" >= $1 AND path_key COLLATE \"C\" < $4";

    fn read_row(row: &PgRow) -> Result<BudgetHold> {
        StoredHold {
            claim: row.try_get("claim").map_err(|error| corrupt("claim", error))?,
            path: row.try_get("path").map_err(|error| corrupt("path", error))?,
            amount_micro_usd: row
                .try_get("amount_micro_usd")
                .map_err(|error| corrupt("amount_micro_usd", error))?,
            state: row.try_get("state").map_err(|error| corrupt("state", error))?,
            expires_at_us: row
                .try_get("expires_at_us")
                .map_err(|error| corrupt("expires_at_us", error))?,
            charged_micro_usd: row
                .try_get("charged_micro_usd")
                .map_err(|error| corrupt("charged_micro_usd", error))?,
            charged_at_us: row
                .try_get("charged_at_us")
                .map_err(|error| corrupt("charged_at_us", error))?,
            reserved_at_us: row
                .try_get("reserved_at_us")
                .map_err(|error| corrupt("reserved_at_us", error))?,
            request_ids: row
                .try_get("request_ids")
                .map_err(|error| corrupt("request_ids", error))?,
        }
        .into_hold()
    }

    async fn read_hold<'c, E>(executor: E, claim: &str, lock: bool) -> Result<Option<BudgetHold>>
    where
        E: sqlx::Executor<'c, Database = sqlx::Postgres>,
    {
        let sql = if lock {
            select_hold!(" WHERE claim = $1 FOR UPDATE")
        } else {
            select_hold!(" WHERE claim = $1")
        };
        let row =
            sqlx::query(sql).bind(claim).fetch_optional(executor).await.map_err(unavailable)?;
        row.as_ref().map(read_row).transpose()
    }

    async fn node_usage<'c, E>(
        executor: E,
        node: &BudgetPath,
        window_start: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<NodeUsage>
    where
        E: sqlx::Executor<'c, Database = sqlx::Postgres>,
    {
        let (first, end) = subtree_keys(node);
        let row = sqlx::query(NODE_USAGE)
            .bind(first)
            .bind(now.timestamp_micros())
            .bind(window_start.map_or(i64::MIN, |start| start.timestamp_micros()))
            .bind(end)
            .fetch_one(executor)
            .await
            .map_err(unavailable)?;
        Ok(usage(
            row.try_get("charged").map_err(unavailable)?,
            row.try_get("held").map_err(unavailable)?,
        ))
    }

    /// PostgreSQL-backed [`BudgetLedger`]: one budget tree for every process and replica.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_core::{BudgetCeilings, BudgetPath, BudgetWindow};
    /// use adk_session::PostgresBudgetLedger;
    ///
    /// # async fn example() -> adk_core::Result<()> {
    /// let programme = BudgetPath::new(["suave"])?;
    /// let ledger = PostgresBudgetLedger::new("postgres://localhost/adk").await?.with_ceilings(
    ///     BudgetCeilings::new().ceiling_per(
    ///         programme,
    ///         300_000_000,
    ///         BudgetWindow::month_in("UTC"),
    ///     ),
    /// );
    /// ledger.migrate().await?;
    /// # Ok(())
    /// # }
    /// ```
    #[derive(Debug, Clone)]
    pub struct PostgresBudgetLedger {
        pool: PgPool,
        ceilings: BudgetCeilings,
        ttl: Duration,
        clock: Arc<dyn Clock>,
    }

    impl PostgresBudgetLedger {
        /// Connects to PostgreSQL and creates a connection pool. Call
        /// [`migrate`](Self::migrate) before first use.
        ///
        /// # Errors
        ///
        /// Returns `budget.ledger_unavailable` when the database cannot be reached.
        pub async fn new(database_url: &str) -> Result<Self> {
            Ok(Self::from_pool(PgPool::connect(database_url).await.map_err(unavailable)?))
        }

        /// Creates a ledger from an existing connection pool, with no ceilings and
        /// [`DEFAULT_RESERVATION_TTL`].
        pub fn from_pool(pool: PgPool) -> Self {
            Self {
                pool,
                ceilings: BudgetCeilings::new(),
                ttl: DEFAULT_RESERVATION_TTL,
                clock: Arc::new(SystemClock),
            }
        }

        /// Sets the ceilings every reservation is checked against.
        #[must_use]
        pub fn with_ceilings(mut self, ceilings: BudgetCeilings) -> Self {
            self.ceilings = ceilings;
            self
        }

        /// Sets how long a held reservation counts when it is never charged.
        #[must_use]
        pub fn with_reservation_ttl(mut self, ttl: Duration) -> Self {
            self.ttl = ttl;
            self
        }

        /// Sets the clock that picks windows and expires holds.
        #[must_use]
        pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
            self.clock = clock;
            self
        }

        /// Creates the ledger tables under an advisory lock if they do not exist.
        ///
        /// # Errors
        ///
        /// Returns an error when a migration step fails.
        pub async fn migrate(&self) -> Result<()> {
            crate::migration::run_pg_migrations_locked(&self.pool, REGISTRY_TABLE, MIGRATIONS).await
        }
    }

    impl PostgresBudgetLedger {
        async fn reserve_in_transaction(
            &self,
            path: &BudgetPath,
            claim: &str,
            worst_case_micro_usd: u64,
        ) -> Result<BudgetHold> {
            let amount = stored(worst_case_micro_usd)?;
            let mut tx = self.pool.begin().await.map_err(unavailable)?;
            // Every ceiling on a path is at or below its top node, so a lock on that node
            // serialises every reservation that could share a ceiling.
            let top = path.segments().first().cloned().unwrap_or_default();
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 3810))")
                .bind(format!("adk_budget:{top}"))
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            if let Some(hold) = read_hold(&mut *tx, claim, false).await? {
                return existing(hold, path);
            }
            let now = stored_now(self.clock.now());
            for ceiling in self.ceilings.applicable(path) {
                let window_start = ceiling.window.start(now)?;
                let used = node_usage(&mut *tx, &ceiling.path, window_start, now).await?.total();
                if used.saturating_add(worst_case_micro_usd) > ceiling.max_micro_usd {
                    return Err(BudgetError::CeilingExceeded {
                        node: ceiling.path.clone(),
                        max_micro_usd: ceiling.max_micro_usd,
                        used_micro_usd: used,
                        requested_micro_usd: worst_case_micro_usd,
                    }
                    .into());
                }
            }
            let expires = stored_now(expires_at(now, self.ttl));
            let hold = BudgetHold::held(path.clone(), claim, worst_case_micro_usd, now, expires);
            let inserted = sqlx::query(
                "INSERT INTO adk_budget_holds (claim, path_key, path, amount_micro_usd, state, \
                 expires_at_us, charged_micro_usd, charged_at_us, reserved_at_us, request_ids) \
                 VALUES ($1, $2, $3, $4, $5, $6, NULL, NULL, $7, '[]') \
                 ON CONFLICT (claim) DO NOTHING",
            )
            .bind(claim)
            .bind(path.storage_key())
            .bind(serde_json::to_string(path).map_err(unavailable)?)
            .bind(amount)
            .bind(HELD)
            .bind(expires.timestamp_micros())
            .bind(now.timestamp_micros())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            if inserted.rows_affected() == 0 {
                // The claim was taken at another top node's lock since it was read.
                drop(tx);
                let hold = read_hold(&self.pool, claim, false)
                    .await?
                    .ok_or_else(|| unavailable(format!("claim '{claim}' vanished")))?;
                return existing(hold, path);
            }
            tx.commit().await.map_err(unavailable)?;
            Ok(hold)
        }

        async fn charge_in_transaction(&self, hold: BudgetHold, charge: Charge) -> Result<()> {
            let mut tx = self.pool.begin().await.map_err(unavailable)?;
            let stored_hold = read_hold(&mut *tx, &hold.claim, true)
                .await?
                .ok_or_else(|| BudgetError::UnknownClaim(hold.claim.clone()))?;
            let now = stored_now(self.clock.now());
            let Some(next) = settle(stored_hold, hold, charge, now)? else {
                return Ok(());
            };
            let columns = ChargeColumns::of(&next)?;
            sqlx::query(
                "UPDATE adk_budget_holds SET state = $1, charged_micro_usd = $2, \
                 charged_at_us = $3, request_ids = $4 WHERE claim = $5",
            )
            .bind(columns.state)
            .bind(columns.charged_micro_usd)
            .bind(columns.charged_at_us)
            .bind(&columns.request_ids)
            .bind(&next.claim)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            for request_id in &next.request_ids {
                sqlx::query(
                    "INSERT INTO adk_budget_requests (request_id, claim) VALUES ($1, $2) \
                     ON CONFLICT DO NOTHING",
                )
                .bind(request_id)
                .bind(&next.claim)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            }
            tx.commit().await.map_err(unavailable)
        }

        async fn reconcile_in_transaction(&self, statement: &Statement) -> Result<ReconcileReport> {
            let mut tx = self.pool.begin().await.map_err(unavailable)?;
            // One reconciliation at a time, so two never settle a hold differently.
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 3810))")
                .bind("adk_budget:reconcile")
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            let mut claims = BTreeSet::new();
            for line in &statement.lines {
                if let Some(request_id) = &line.request_id {
                    let rows =
                        sqlx::query("SELECT claim FROM adk_budget_requests WHERE request_id = $1")
                            .bind(request_id)
                            .fetch_all(&mut *tx)
                            .await
                            .map_err(unavailable)?;
                    for row in rows {
                        claims.insert(row.try_get::<String, _>("claim").map_err(unavailable)?);
                    }
                }
                if let Some(claim) = &line.claim {
                    claims.insert(claim.clone());
                }
            }
            let mut holds = Vec::new();
            for row in sqlx::query(select_hold!(" WHERE state = $1"))
                .bind(UNCERTAIN)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?
            {
                let hold = read_row(&row)?;
                claims.remove(&hold.claim);
                holds.push(hold);
            }
            for claim in &claims {
                if let Some(hold) = read_hold(&mut *tx, claim, false).await? {
                    holds.push(hold);
                }
            }
            let now = stored_now(self.clock.now());
            let report = reconcile_holds(&holds, statement, now);
            for settled in &report.settled {
                sqlx::query(
                    "UPDATE adk_budget_holds SET state = $1, charged_micro_usd = $2, \
                     charged_at_us = $3 WHERE claim = $4 AND state <> $1",
                )
                .bind(CHARGED)
                .bind(stored(settled.micro_usd)?)
                .bind(now.timestamp_micros())
                .bind(&settled.claim)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            }
            tx.commit().await.map_err(unavailable)?;
            Ok(report)
        }
    }

    #[async_trait]
    impl BudgetLedger for PostgresBudgetLedger {
        async fn reserve(
            &self,
            path: &BudgetPath,
            claim: &str,
            worst_case_micro_usd: u64,
        ) -> Result<BudgetHold> {
            let (ledger, path, claim) = (self.clone(), path.clone(), claim.to_string());
            run_on_own_task(async move {
                ledger.reserve_in_transaction(&path, &claim, worst_case_micro_usd).await
            })
            .await
        }

        async fn charge(&self, hold: BudgetHold, charge: Charge) -> Result<()> {
            let ledger = self.clone();
            run_on_own_task(async move { ledger.charge_in_transaction(hold, charge).await }).await
        }

        async fn reconcile(&self, statement: &Statement) -> Result<ReconcileReport> {
            let (ledger, statement) = (self.clone(), statement.clone());
            run_on_own_task(async move { ledger.reconcile_in_transaction(&statement).await }).await
        }

        async fn hold(&self, claim: &str) -> Result<Option<BudgetHold>> {
            let (pool, claim) = (self.pool.clone(), claim.to_string());
            run_on_own_task(async move { read_hold(&pool, &claim, false).await }).await
        }

        async fn usage(&self, node: &BudgetPath, window: &BudgetWindow) -> Result<NodeUsage> {
            let (store, node, window) = (self.clone(), node.clone(), window.clone());
            run_on_own_task(async move {
                let now = store.clock.now();
                node_usage(&store.pool, &node, window.start(now)?, now).await
            })
            .await
        }
    }
}
