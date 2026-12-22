//! The sums a budget or limit check reads: each gives what the whole-table sum it replaced
//! gave, reads one range of an index, and works on a database an earlier release created.
//!
//! The PostgreSQL cases run against a server at `DATABASE_URL`, in a schema of their own:
//!
//! ```bash
//! DATABASE_URL=postgres://postgres@localhost:5432/postgres \
//!   cargo nextest run -p adk-session --features postgres --run-ignored only --lib
//! ```

use adk_core::BudgetPath;
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::{Config, TestRunner};

/// Segments that sort next to a separator or next to each other, under one collation or
/// another.
const SEGMENTS: [&str; 10] = ["a", "ab", "a b", "a!", "A", "é", "a\u{a0}", "~", " ", "\u{10ffff}"];

#[derive(Debug, Clone)]
struct Hold {
    path: BudgetPath,
    state: &'static str,
    amount: i64,
    expires_at: i64,
    charge: Option<(i64, i64)>,
}

#[derive(Debug, Clone)]
struct Entry {
    org: &'static str,
    agent: Option<&'static str>,
    vendor: Option<&'static str>,
    state: &'static str,
    reserved: i64,
    committed: Option<i64>,
    expires_at: i64,
    settled_at: Option<i64>,
}

/// A limit's scope and instants: what a limit check binds.
#[derive(Debug, Clone)]
struct Scope {
    org: &'static str,
    agent: Option<&'static str>,
    vendor: Option<&'static str>,
    window_start: i64,
    now: i64,
}

fn path() -> impl Strategy<Value = BudgetPath> {
    proptest::collection::vec(prop::sample::select(SEGMENTS.to_vec()), 1..4)
        .prop_map(|segments| BudgetPath::new(segments).unwrap())
}

/// Instants close enough together that rows fall on both sides of every boundary and on it.
fn instant() -> impl Strategy<Value = i64> {
    0_i64..12
}

fn window_start() -> impl Strategy<Value = i64> {
    prop_oneof![3 => instant(), 1 => Just(i64::MIN)]
}

fn hold() -> impl Strategy<Value = Hold> {
    let state = prop::sample::select(vec!["held", "uncertain", "charged"]);
    (path(), state, 0_i64..1_000, instant(), 0_i64..1_000, instant()).prop_map(
        |(path, state, amount, expires_at, charged, charged_at)| Hold {
            path,
            state,
            amount,
            expires_at,
            charge: (state == "charged").then_some((charged, charged_at)),
        },
    )
}

fn agent() -> impl Strategy<Value = Option<&'static str>> {
    prop::sample::select(vec![None, Some("painter"), Some("writer")])
}

fn vendor() -> impl Strategy<Value = Option<&'static str>> {
    prop::sample::select(vec![None, Some("gemini"), Some("openai")])
}

fn org() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec!["acme", "acme2"])
}

fn entry() -> impl Strategy<Value = Entry> {
    let state = prop::sample::select(vec!["reserved", "committed", "released"]);
    ((org(), agent(), vendor(), state), 0_i64..1_000, 0_i64..1_000, instant(), instant()).prop_map(
        |((org, agent, vendor, state), reserved, committed, expires_at, settled_at)| Entry {
            org,
            agent,
            vendor,
            state,
            reserved,
            committed: (state == "committed").then_some(committed),
            expires_at,
            settled_at: (state != "reserved").then_some(settled_at),
        },
    )
}

fn scope() -> impl Strategy<Value = Scope> {
    (org(), agent(), vendor(), window_start(), instant()).prop_map(
        |(org, agent, vendor, window_start, now)| Scope { org, agent, vendor, window_start, now },
    )
}

/// `count` random cases of `strategy`. The checks are async on one connection, so the cases
/// are drawn here and not by `proptest!`.
fn cases<S: Strategy>(count: u32, strategy: S) -> Vec<S::Value> {
    let mut runner = TestRunner::new(Config::default());
    (0..count).map(|_| strategy.new_tree(&mut runner).unwrap().current()).collect()
}

type BudgetCase = (Vec<Hold>, Vec<(BudgetPath, i64, i64)>);

fn budget_cases() -> Vec<BudgetCase> {
    cases(
        150,
        (
            proptest::collection::vec(hold(), 0..40),
            proptest::collection::vec((path(), window_start(), instant()), 6),
        ),
    )
}

type SpendCase = (Vec<Entry>, Vec<Scope>);

fn spend_cases() -> Vec<SpendCase> {
    cases(150, (proptest::collection::vec(entry(), 0..40), proptest::collection::vec(scope(), 6)))
}

#[cfg(feature = "sqlite")]
mod sqlite {
    use super::*;
    use adk_core::{BudgetLedger, BudgetWindow, NodeUsage, SpendKey, SpendLedger, SpendPeriod};
    use sqlx::sqlite::{SqlitePool, SqlitePoolOptions};

    use crate::budget_ledger::sqlite as budget;
    use crate::migration::sqlite_runner;
    use crate::spend::sqlite as spend;
    use crate::{SqliteBudgetLedger, SqliteSpendLedger};

    /// The sums these queries replaced.
    const WHOLE_NODE_USAGE: &str = "SELECT \
         COALESCE(SUM(CASE WHEN state = 'charged' AND charged_at_us >= ?3 \
             THEN charged_micro_usd ELSE 0 END), 0), \
         COALESCE(SUM(CASE WHEN state = 'uncertain' OR (state = 'held' AND expires_at_us > ?2) \
             THEN amount_micro_usd ELSE 0 END), 0) \
         FROM adk_budget_holds WHERE substr(path_key, 1, length(?1)) = ?1";
    const WHOLE_CONSUMED: &str = "SELECT COALESCE(SUM(CASE \
         WHEN state = 'committed' AND settled_at_us >= ?1 THEN committed_micro_usd \
         WHEN state = 'reserved' AND expires_at_us > ?2 THEN reserved_micro_usd \
         ELSE 0 END), 0) FROM adk_spend_entries \
         WHERE org = ?3 AND (?4 IS NULL OR agent = ?4) AND (?5 IS NULL OR vendor = ?5)";

    async fn pool() -> SqlitePool {
        SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap()
    }

    async fn insert_hold(pool: &SqlitePool, claim: &str, hold: &Hold) {
        sqlx::query(
            "INSERT INTO adk_budget_holds (claim, path_key, path, amount_micro_usd, state, \
             expires_at_us, charged_micro_usd, charged_at_us, reserved_at_us, request_ids) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, '[]')",
        )
        .bind(claim)
        .bind(hold.path.storage_key())
        .bind(serde_json::to_string(&hold.path).unwrap())
        .bind(hold.amount)
        .bind(hold.state)
        .bind(hold.expires_at)
        .bind(hold.charge.map(|(charged, _)| charged))
        .bind(hold.charge.map(|(_, at)| at))
        .execute(pool)
        .await
        .unwrap();
    }

    async fn insert_entry(pool: &SqlitePool, id: &str, entry: &Entry) {
        sqlx::query(
            "INSERT INTO adk_spend_entries (id, org, agent, vendor, state, reserved_micro_usd, \
             committed_micro_usd, created_at_us, expires_at_us, settled_at_us) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9)",
        )
        .bind(id)
        .bind(entry.org)
        .bind(entry.agent)
        .bind(entry.vendor)
        .bind(entry.state)
        .bind(entry.reserved)
        .bind(entry.committed)
        .bind(entry.expires_at)
        .bind(entry.settled_at)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_nodes_usage_equals_the_sum_over_the_whole_table() {
        let pool = pool().await;
        SqliteBudgetLedger::from_pool(pool.clone()).migrate().await.unwrap();
        for (holds, nodes) in budget_cases() {
            sqlx::query("DELETE FROM adk_budget_holds").execute(&pool).await.unwrap();
            for (index, hold) in holds.iter().enumerate() {
                insert_hold(&pool, &index.to_string(), hold).await;
            }
            for (node, window_start, now) in nodes {
                let whole: (i64, i64) = sqlx::query_as(WHOLE_NODE_USAGE)
                    .bind(node.storage_key())
                    .bind(now)
                    .bind(window_start)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                let (first, end) = crate::budget_ledger::subtree_keys(&node);
                let ranged: (i64, i64) = sqlx::query_as(budget::NODE_USAGE)
                    .bind(first)
                    .bind(now)
                    .bind(window_start)
                    .bind(end)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(ranged, whole, "{node:?} from {window_start} at {now} over {holds:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_limits_consumption_equals_the_sum_over_the_whole_table() {
        let pool = pool().await;
        SqliteSpendLedger::from_pool(pool.clone()).migrate().await.unwrap();
        for (entries, scopes) in spend_cases() {
            sqlx::query("DELETE FROM adk_spend_entries").execute(&pool).await.unwrap();
            for (index, entry) in entries.iter().enumerate() {
                insert_entry(&pool, &index.to_string(), entry).await;
            }
            for scope in scopes {
                let mut sums = [0_i64; 2];
                for (sum, sql) in sums.iter_mut().zip([WHOLE_CONSUMED, spend::CONSUMED]) {
                    *sum = sqlx::query_scalar(sql)
                        .bind(scope.window_start)
                        .bind(scope.now)
                        .bind(scope.org)
                        .bind(scope.agent)
                        .bind(scope.vendor)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                }
                assert_eq!(sums[1], sums[0], "{scope:?} over {entries:?}");
            }
        }
    }

    async fn plan(pool: &SqlitePool, sql: &'static str) -> Vec<String> {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        sqlx::query_as::<_, (i64, i64, i64, String)>(sqlx::AssertSqlSafe(explain))
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .map(|(_, _, _, detail)| detail)
            .filter(|detail| detail.contains("adk_"))
            .collect()
    }

    /// A budget or limit check runs under the write lock, so it must not read the table.
    #[tokio::test]
    async fn every_sum_reads_one_range_of_a_covering_index() {
        let pool = pool().await;
        SqliteBudgetLedger::from_pool(pool.clone()).migrate().await.unwrap();
        SqliteSpendLedger::from_pool(pool.clone()).migrate().await.unwrap();

        let committed = "SEARCH adk_spend_entries USING COVERING INDEX \
                         adk_spend_entries_committed (org=? AND settled_at_us>?)";
        let reserved = "SEARCH adk_spend_entries USING COVERING INDEX \
                        adk_spend_entries_reserved (org=? AND expires_at_us>?)";
        assert_eq!(
            [
                plan(&pool, budget::NODE_USAGE).await,
                plan(&pool, spend::CONSUMED).await,
                plan(&pool, spend::SPENT).await,
            ],
            [
                vec![
                    "SEARCH adk_budget_holds USING COVERING INDEX idx_adk_budget_holds_usage \
                     (path_key>? AND path_key<?)"
                ],
                vec![committed, reserved],
                vec![committed],
            ]
        );
    }

    /// The spend table is as old as 3.0.0, whose `migrate` accepts registry version 1 only.
    #[tokio::test]
    async fn a_3_0_spend_database_is_upgraded_and_still_opens_with_3_0() {
        let pool = pool().await;
        let migrate_3_0 = || {
            sqlite_runner::run_sql_migrations(
                &pool,
                "_adk_spend_migrations",
                &spend::MIGRATIONS[..1],
                || async { Ok(false) },
            )
        };
        migrate_3_0().await.unwrap();
        let entry = Entry {
            org: "acme",
            agent: Some("painter"),
            vendor: None,
            state: "committed",
            reserved: 10,
            committed: Some(7),
            expires_at: 1,
            settled_at: Some(1),
        };
        insert_entry(&pool, "old", &entry).await;

        let ledger = SqliteSpendLedger::from_pool(pool.clone());
        ledger.migrate().await.unwrap();
        ledger.migrate().await.unwrap();
        assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Lifetime).await.unwrap(), 7);
        let indexes: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            indexes,
            [
                "adk_spend_entries_committed",
                "adk_spend_entries_org_state",
                "adk_spend_entries_reserved"
            ]
        );
        migrate_3_0().await.unwrap();
    }

    #[tokio::test]
    async fn a_budget_database_without_the_usage_index_gains_it() {
        let pool = pool().await;
        sqlite_runner::run_sql_migrations(
            &pool,
            "_adk_budget_ledger_migrations",
            &budget::MIGRATIONS[..1],
            || async { Ok(false) },
        )
        .await
        .unwrap();
        let node = BudgetPath::new(["a"]).unwrap();
        let hold = Hold {
            path: node.child("b").unwrap(),
            state: "uncertain",
            amount: 9,
            expires_at: 0,
            charge: None,
        };
        insert_hold(&pool, "old", &hold).await;

        let ledger = SqliteBudgetLedger::from_pool(pool.clone());
        ledger.migrate().await.unwrap();
        assert_eq!(
            ledger.usage(&node, &BudgetWindow::Lifetime).await.unwrap(),
            NodeUsage::new(0, 9)
        );
        assert!(plan(&pool, budget::NODE_USAGE).await[0].contains("idx_adk_budget_holds_usage"));
    }
}

#[cfg(feature = "postgres")]
mod postgres {
    use super::*;
    use adk_core::{SpendKey, SpendLedger, SpendPeriod};
    use sqlx::postgres::{PgPool, PgPoolOptions};

    use crate::budget_ledger::postgres as budget;
    use crate::migration::run_pg_migrations_locked;
    use crate::spend::postgres as spend;
    use crate::{PostgresBudgetLedger, PostgresSpendLedger};

    const WHOLE_NODE_USAGE: &str = "SELECT \
         COALESCE(SUM(CASE WHEN state = 'charged' AND charged_at_us >= $3 \
             THEN charged_micro_usd ELSE 0 END), 0)::BIGINT, \
         COALESCE(SUM(CASE WHEN state = 'uncertain' OR (state = 'held' AND expires_at_us > $2) \
             THEN amount_micro_usd ELSE 0 END), 0)::BIGINT \
         FROM adk_budget_holds WHERE substr(path_key, 1, length($1)) = $1";
    const WHOLE_CONSUMED: &str = "SELECT COALESCE(SUM(CASE \
         WHEN state = 'committed' AND settled_at_us >= $1 THEN committed_micro_usd \
         WHEN state = 'reserved' AND expires_at_us > $2 THEN reserved_micro_usd \
         ELSE 0 END), 0)::BIGINT FROM adk_spend_entries \
         WHERE org = $3 AND ($4::TEXT IS NULL OR agent = $4) AND ($5::TEXT IS NULL OR vendor = $5)";

    /// A schema of its own, dropped by [`Scratch::drop_schema`].
    struct Scratch {
        pool: PgPool,
        schema: String,
    }

    impl Scratch {
        async fn new(connections: u32) -> Self {
            let url = std::env::var("DATABASE_URL")
                .unwrap_or_else(|_| "postgres://postgres@localhost:5432/postgres".to_string());
            let schema = format!("adk_sums_{}", uuid::Uuid::new_v4().simple());
            let search_path = format!("SET search_path TO {schema}");
            let pool = PgPoolOptions::new()
                .max_connections(connections)
                .after_connect(move |connection, _| {
                    let search_path = search_path.clone();
                    Box::pin(async move {
                        sqlx::query(sqlx::AssertSqlSafe(search_path)).execute(connection).await?;
                        Ok(())
                    })
                })
                .connect(&url)
                .await
                .expect("connect to postgres");
            let create = format!("CREATE SCHEMA {schema}");
            sqlx::query(sqlx::AssertSqlSafe(create)).execute(&pool).await.unwrap();
            Self { pool, schema }
        }

        async fn drop_schema(self) {
            let drop = format!("DROP SCHEMA {} CASCADE", self.schema);
            sqlx::query(sqlx::AssertSqlSafe(drop)).execute(&self.pool).await.unwrap();
        }
    }

    async fn insert_entry(pool: &PgPool, id: &str, entry: &Entry) {
        sqlx::query(
            "INSERT INTO adk_spend_entries (id, org, agent, vendor, state, reserved_micro_usd, \
             committed_micro_usd, created_at_us, expires_at_us, settled_at_us) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, 0, $8, $9)",
        )
        .bind(id)
        .bind(entry.org)
        .bind(entry.agent)
        .bind(entry.vendor)
        .bind(entry.state)
        .bind(entry.reserved)
        .bind(entry.committed)
        .bind(entry.expires_at)
        .bind(entry.settled_at)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires a PostgreSQL server at DATABASE_URL"]
    async fn a_nodes_usage_equals_the_sum_over_the_whole_table() {
        let scratch = Scratch::new(1).await;
        let pool = scratch.pool.clone();
        PostgresBudgetLedger::from_pool(pool.clone()).migrate().await.unwrap();
        for (holds, nodes) in budget_cases() {
            sqlx::query("DELETE FROM adk_budget_holds").execute(&pool).await.unwrap();
            for (index, hold) in holds.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO adk_budget_holds (claim, path_key, path, amount_micro_usd, \
                     state, expires_at_us, charged_micro_usd, charged_at_us, reserved_at_us, \
                     request_ids) VALUES ($1, $2, '[]', $3, $4, $5, $6, $7, 0, '[]')",
                )
                .bind(index.to_string())
                .bind(hold.path.storage_key())
                .bind(hold.amount)
                .bind(hold.state)
                .bind(hold.expires_at)
                .bind(hold.charge.map(|(charged, _)| charged))
                .bind(hold.charge.map(|(_, at)| at))
                .execute(&pool)
                .await
                .unwrap();
            }
            for (node, window_start, now) in nodes {
                let whole: (i64, i64) = sqlx::query_as(WHOLE_NODE_USAGE)
                    .bind(node.storage_key())
                    .bind(now)
                    .bind(window_start)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                let (first, end) = crate::budget_ledger::subtree_keys(&node);
                let ranged: (i64, i64) = sqlx::query_as(budget::NODE_USAGE)
                    .bind(first)
                    .bind(now)
                    .bind(window_start)
                    .bind(end)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(ranged, whole, "{node:?} from {window_start} at {now} over {holds:?}");
            }
        }
        scratch.drop_schema().await;
    }

    #[tokio::test]
    #[ignore = "requires a PostgreSQL server at DATABASE_URL"]
    async fn a_limits_consumption_equals_the_sum_over_the_whole_table() {
        let scratch = Scratch::new(1).await;
        let pool = scratch.pool.clone();
        PostgresSpendLedger::from_pool(pool.clone()).migrate().await.unwrap();
        for (entries, scopes) in spend_cases() {
            sqlx::query("DELETE FROM adk_spend_entries").execute(&pool).await.unwrap();
            for (index, entry) in entries.iter().enumerate() {
                insert_entry(&pool, &index.to_string(), entry).await;
            }
            for scope in scopes {
                let mut sums = [0_i64; 2];
                for (sum, sql) in sums.iter_mut().zip([WHOLE_CONSUMED, spend::CONSUMED]) {
                    *sum = sqlx::query_scalar(sql)
                        .bind(scope.window_start)
                        .bind(scope.now)
                        .bind(scope.org)
                        .bind(scope.agent)
                        .bind(scope.vendor)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                }
                assert_eq!(sums[1], sums[0], "{scope:?} over {entries:?}");
            }
        }
        scratch.drop_schema().await;
    }

    #[tokio::test]
    #[ignore = "requires a PostgreSQL server at DATABASE_URL"]
    async fn every_sum_reads_one_range_of_its_index() {
        let scratch = Scratch::new(2).await;
        let pool = &scratch.pool;
        PostgresBudgetLedger::from_pool(pool.clone()).migrate().await.unwrap();
        PostgresSpendLedger::from_pool(pool.clone()).migrate().await.unwrap();
        for fill in [
            "INSERT INTO adk_budget_holds (claim, path_key, path, amount_micro_usd, state, \
             expires_at_us, charged_micro_usd, charged_at_us, reserved_at_us, request_ids) \
             SELECT n::TEXT, 'p' || n % 200 || chr(31) || 's' || n || chr(31), '[]', 5, 'charged', \
             n, 5, n, n, '[]' FROM generate_series(1, 20000) AS n",
            "INSERT INTO adk_spend_entries (id, org, agent, state, reserved_micro_usd, \
             committed_micro_usd, created_at_us, expires_at_us, settled_at_us) \
             SELECT n::TEXT, 'acme', 'painter', CASE WHEN n % 100 = 0 THEN 'reserved' \
             ELSE 'committed' END, 5, 5, n, n, n FROM generate_series(1, 20000) AS n",
            "VACUUM ANALYZE adk_budget_holds",
            "VACUUM ANALYZE adk_spend_entries",
        ] {
            sqlx::query(fill).execute(pool).await.unwrap();
        }
        let (first, end) = crate::budget_ledger::subtree_keys(&BudgetPath::new(["p7"]).unwrap());
        let explain = |sql: &str| sqlx::AssertSqlSafe(format!("EXPLAIN (COSTS OFF) {sql}"));
        let node_usage: Vec<String> = sqlx::query_scalar(explain(budget::NODE_USAGE))
            .bind(first)
            .bind(10_i64)
            .bind(19_000_i64)
            .bind(end)
            .fetch_all(pool)
            .await
            .unwrap();
        let consumed: Vec<String> = sqlx::query_scalar(explain(spend::CONSUMED))
            .bind(19_900_i64)
            .bind(19_900_i64)
            .bind("acme")
            .bind(Some("painter"))
            .bind(None::<String>)
            .fetch_all(pool)
            .await
            .unwrap();
        let (node_usage, consumed) = (node_usage.join("\n"), consumed.join("\n"));
        // An index-only or a bitmap scan: which one depends on the pages VACUUM could mark
        // visible, and a transaction open in another test keeps it from marking any.
        for (plan, index, bound) in [
            (&node_usage, "idx_adk_budget_holds_usage", "< 'p7 '"),
            (&consumed, "adk_spend_entries_committed", "settled_at_us >= "),
            (&consumed, "adk_spend_entries_reserved", "expires_at_us > "),
        ] {
            let range = plan.lines().skip_while(|line| !line.contains(index)).nth(1);
            assert!(
                range.is_some_and(|line| line.contains("Index Cond: ") && line.contains(bound)),
                "{plan}"
            );
            assert!(!plan.contains("Seq Scan"), "{plan}");
        }
        scratch.drop_schema().await;
    }

    /// The spend table is as old as 3.0.0, whose `migrate` accepts registry version 1 only.
    /// Replicas of both releases start together in a rolling deployment.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires a PostgreSQL server at DATABASE_URL"]
    async fn a_3_0_spend_database_is_upgraded_and_still_opens_with_3_0() {
        let scratch = Scratch::new(12).await;
        let pool = scratch.pool.clone();
        let v1 = &spend::MIGRATIONS[..1];
        run_pg_migrations_locked(&pool, "_adk_spend_migrations", v1).await.unwrap();
        let entry = Entry {
            org: "acme",
            agent: Some("painter"),
            vendor: None,
            state: "committed",
            reserved: 10,
            committed: Some(7),
            expires_at: 1,
            settled_at: Some(1),
        };
        insert_entry(&pool, "old", &entry).await;

        let starts = (0..6).map(|replica| {
            let pool = pool.clone();
            async move {
                if replica % 3 == 0 {
                    run_pg_migrations_locked(&pool, "_adk_spend_migrations", v1).await
                } else {
                    PostgresSpendLedger::from_pool(pool).migrate().await
                }
            }
        });
        for start in futures::future::join_all(starts).await {
            start.unwrap();
        }

        let ledger = PostgresSpendLedger::from_pool(pool.clone());
        assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Lifetime).await.unwrap(), 7);
        let indexes: Vec<String> = sqlx::query_scalar(
            "SELECT indexname::TEXT FROM pg_indexes \
             WHERE schemaname = $1 AND tablename = 'adk_spend_entries' ORDER BY 1",
        )
        .bind(&scratch.schema)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            indexes,
            [
                "adk_spend_entries_committed",
                "adk_spend_entries_org_state",
                "adk_spend_entries_pkey",
                "adk_spend_entries_reserved"
            ]
        );
        scratch.drop_schema().await;
    }

    /// PostgreSQL keeps the name of a concurrent build that did not finish, and no query reads
    /// that index, so finding the name is not enough.
    #[tokio::test]
    #[ignore = "requires a PostgreSQL server at DATABASE_URL"]
    async fn an_index_left_by_an_interrupted_concurrent_build_is_reported() {
        let scratch = Scratch::new(1).await;
        let pool = scratch.pool.clone();
        let v1 = &spend::MIGRATIONS[..1];
        run_pg_migrations_locked(&pool, "_adk_spend_migrations", v1).await.unwrap();
        sqlx::query(
            "INSERT INTO adk_spend_entries (id, org, state, reserved_micro_usd, created_at_us, \
             expires_at_us) VALUES ('1', 'acme', 'reserved', 5, 0, 1), \
             ('2', 'acme', 'reserved', 5, 0, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        // The repeated value fails the build midway, which leaves what an interruption does.
        sqlx::query(
            "CREATE UNIQUE INDEX CONCURRENTLY adk_spend_entries_committed \
             ON adk_spend_entries (org)",
        )
        .execute(&pool)
        .await
        .expect_err("a repeated value cannot be indexed as unique");

        let log = tempfile::NamedTempFile::new().unwrap();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(std::sync::Arc::new(log.reopen().unwrap()))
                .with_max_level(tracing::Level::WARN)
                .with_ansi(false)
                .finish(),
        );
        let logged = || std::fs::read_to_string(log.path()).unwrap();
        let ledger = PostgresSpendLedger::from_pool(pool.clone());
        ledger.migrate().await.unwrap();
        let warning = logged();
        assert!(
            warning.contains("DROP INDEX CONCURRENTLY adk_spend_entries_committed"),
            "{warning}"
        );

        // Following the advice ends the warning.
        sqlx::query("DROP INDEX CONCURRENTLY adk_spend_entries_committed")
            .execute(&pool)
            .await
            .unwrap();
        ledger.migrate().await.unwrap();
        assert_eq!(logged(), warning);
        let valid: Vec<(String, bool)> = sqlx::query_as(
            "SELECT indexrelid::regclass::TEXT, indisvalid FROM pg_index \
             WHERE indexrelid IN (to_regclass('adk_spend_entries_committed'), \
             to_regclass('adk_spend_entries_reserved')) ORDER BY 1",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            valid,
            [
                ("adk_spend_entries_committed".to_string(), true),
                ("adk_spend_entries_reserved".to_string(), true)
            ]
        );
        scratch.drop_schema().await;
    }
}
