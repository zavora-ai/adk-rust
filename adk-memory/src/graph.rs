//! Knowledge-graph-backed memory service.
//!
//! [`GraphMemoryService`] stores the agent's long-term memory as a **bi-temporal
//! knowledge graph** — entities, typed relations, and observations — backed by
//! SQLite (via `sqlx`). It is the *semantic* memory tier: structured facts the
//! agent accrues about a user, distinct from document retrieval (`adk-rag`)
//! and complementary to the flat backends in this crate.
//!
//! # Two surfaces
//!
//! - **[`MemoryService`]** (the narrow contract the realtime runner consumes):
//!   [`search`](GraphMemoryService::search) renders relevant *current* facts as
//!   [`MemoryEntry`]s for context injection, and
//!   [`add_session`](GraphMemoryService::add_session) cheaply records each turn
//!   into an episodic log (heavy fact-extraction is left to an out-of-band
//!   consolidation pass — never the hot path).
//! - **Inherent graph ops** ([`create_entities`](GraphMemoryService::create_entities),
//!   [`search_nodes`](GraphMemoryService::search_nodes), …): the rich, typed API
//!   intended to be exposed as agent tools for explicit recall/curation.
//!
//! # Bi-temporal facts
//!
//! Observations and relations carry `valid_from` and an optional `valid_to`. A
//! fact is *current* while `valid_to IS NULL`; superseding a fact stamps
//! `valid_to` rather than deleting it, so history is preserved and queries never
//! surface stale facts. This is what keeps a year of drift survivable.
//!
//! # Example
//!
//! ```rust,ignore
//! use adk_memory::GraphMemoryService;
//!
//! let kg = GraphMemoryService::new("sqlite::memory:").await?;
//! kg.migrate().await?;
//! kg.create_entities("app", "shai", vec![
//!     adk_memory::graph::CreateEntityInput {
//!         name: "Shai".into(),
//!         entity_type: "person".into(),
//!         observations: vec!["Relocated to the Bay Area".into()],
//!     },
//! ]).await?;
//! ```

use crate::service::*;
use crate::text::ArtifactReference;
use adk_core::{Content, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{Row, SqlitePool};
use std::time::Duration;

/// Sentinel query the realtime runner uses at session start; we answer it with
/// the compact profile card rather than a topic match.
const PROFILE_QUERY: &str = "session context";

// ─── Public data model ───────────────────────────────────────────────────────

/// An entity with its currently-valid observations.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Entity {
    /// Unique (per user) entity name.
    pub name: String,
    /// Free-form category, e.g. "person", "place", "preference".
    pub entity_type: String,
    /// Currently-valid observations about this entity.
    pub observations: Vec<Observation>,
}

/// A single fact attached to an entity.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Observation {
    /// Stable id (used to invalidate the fact later).
    pub id: i64,
    /// The fact text.
    pub content: String,
    /// When the fact became true.
    pub valid_from: DateTime<Utc>,
}

/// A typed edge between two entities.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Relation {
    /// Stable id.
    pub id: i64,
    /// Source entity name.
    pub source: String,
    /// Relation type, e.g. "works_at".
    pub relation_type: String,
    /// Target entity name.
    pub target: String,
}

/// An entity plus its current relations and a relevance score.
#[derive(Debug, Clone, Serialize)]
pub struct GraphSearchResult {
    /// The matched entity.
    pub entity: Entity,
    /// Relations where this entity is the source or target (currently valid).
    pub relations: Vec<Relation>,
    /// Relevance score (higher is better).
    pub score: f64,
}

/// Input for [`GraphMemoryService::create_entities`].
#[derive(Debug, Clone, Deserialize)]
pub struct CreateEntityInput {
    /// Entity name.
    pub name: String,
    /// Entity category.
    #[serde(default = "default_entity_type")]
    pub entity_type: String,
    /// Initial observations.
    #[serde(default)]
    pub observations: Vec<String>,
}

fn default_entity_type() -> String {
    "general".to_string()
}

/// Input for [`GraphMemoryService::create_relations`].
#[derive(Debug, Clone, Deserialize)]
pub struct CreateRelationInput {
    /// Source entity name.
    pub source: String,
    /// Relation type.
    pub relation_type: String,
    /// Target entity name.
    pub target: String,
}

// ─── Service ─────────────────────────────────────────────────────────────────

/// Knowledge-graph memory backed by SQLite.
#[derive(Clone)]
pub struct GraphMemoryService {
    pool: SqlitePool,
    /// Max entities shown in the always-on profile card.
    profile_entities: usize,
    /// Max observations per entity shown in the profile card.
    profile_observations: usize,
    /// How long an episodic turn lives when it carries no expiry of its own.
    default_ttl: Option<Duration>,
}

impl GraphMemoryService {
    /// Connect to SQLite (e.g. `sqlite:kg.db`, `sqlite::memory:`), creating the
    /// file if missing.
    ///
    /// An in-memory database lasts only while a connection to it is open, so its pool keeps
    /// one connection and never closes it for idling or age.
    pub async fn new(database_url: &str) -> Result<Self> {
        Ok(Self::from_pool(crate::sqlite::connect(database_url, SqlitePoolOptions::new()).await?))
    }

    /// Build from an existing pool.
    pub fn from_pool(pool: SqlitePool) -> Self {
        Self { pool, profile_entities: 12, profile_observations: 5, default_ttl: None }
    }

    /// Override how many entities / observations-per-entity the profile card includes.
    pub fn with_profile_budget(mut self, entities: usize, observations_per_entity: usize) -> Self {
        self.profile_entities = entities;
        self.profile_observations = observations_per_entity;
        self
    }

    /// Expires each episodic turn written without an expiry `ttl` after it is written.
    ///
    /// The TTL covers the episodic log that [`MemoryService`] writes. Entities, observations
    /// and relations are curated through the graph operations and end with
    /// [`invalidate_observation`](Self::invalidate_observation) or
    /// [`delete_entities`](Self::delete_entities).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use adk_memory::GraphMemoryService;
    /// use std::time::Duration;
    ///
    /// let kg = GraphMemoryService::new("sqlite:kg.db")
    ///     .await?
    ///     .with_default_ttl(Duration::from_secs(90 * 24 * 3600));
    /// ```
    pub fn with_default_ttl(mut self, ttl: Duration) -> Self {
        self.default_ttl = Some(ttl);
        self
    }

    const REGISTRY_TABLE: &'static str = "_adk_kg_migrations";

    const MIGRATIONS: &'static [(i64, &'static str, &'static str)] = &[
        (
            1,
            "create bi-temporal knowledge-graph + episodic tables",
            "\
CREATE TABLE IF NOT EXISTS kg_entities (\
    app_name TEXT NOT NULL, user_id TEXT NOT NULL, \
    name TEXT NOT NULL, entity_type TEXT NOT NULL, updated_at TEXT NOT NULL, \
    PRIMARY KEY (app_name, user_id, name)\
);\
CREATE TABLE IF NOT EXISTS kg_observations (\
    id INTEGER PRIMARY KEY AUTOINCREMENT, \
    app_name TEXT NOT NULL, user_id TEXT NOT NULL, entity_name TEXT NOT NULL, \
    content TEXT NOT NULL, valid_from TEXT NOT NULL, valid_to TEXT\
);\
CREATE INDEX IF NOT EXISTS idx_kg_obs ON kg_observations(app_name, user_id, entity_name);\
CREATE TABLE IF NOT EXISTS kg_relations (\
    id INTEGER PRIMARY KEY AUTOINCREMENT, \
    app_name TEXT NOT NULL, user_id TEXT NOT NULL, \
    source TEXT NOT NULL, relation_type TEXT NOT NULL, target TEXT NOT NULL, \
    valid_from TEXT NOT NULL, valid_to TEXT\
);\
CREATE INDEX IF NOT EXISTS idx_kg_rel ON kg_relations(app_name, user_id);\
CREATE TABLE IF NOT EXISTS kg_episodic (\
    id INTEGER PRIMARY KEY AUTOINCREMENT, \
    app_name TEXT NOT NULL, user_id TEXT NOT NULL, session_id TEXT NOT NULL, \
    author TEXT NOT NULL, text TEXT NOT NULL, timestamp TEXT NOT NULL\
);\
CREATE INDEX IF NOT EXISTS idx_kg_epi ON kg_episodic(app_name, user_id);",
        ),
        (
            2,
            "add memory_id and expires_at to the episodic log",
            "\
ALTER TABLE kg_episodic ADD COLUMN memory_id TEXT;\
ALTER TABLE kg_episodic ADD COLUMN expires_at INTEGER;\
UPDATE kg_episodic SET memory_id = lower(hex(randomblob(16))) WHERE memory_id IS NULL;\
CREATE INDEX IF NOT EXISTS idx_kg_epi_memory_id ON kg_episodic(app_name, user_id, memory_id);\
CREATE INDEX IF NOT EXISTS idx_kg_epi_expires_at ON kg_episodic(expires_at);",
        ),
        (
            3,
            "keep the artifacts an episodic turn refers to",
            "ALTER TABLE kg_episodic ADD COLUMN artifacts TEXT;",
        ),
    ];

    /// Apply schema migrations (idempotent).
    pub async fn migrate(&self) -> Result<()> {
        let pool = self.pool.clone();
        crate::migration::sqlite_runner::run_sql_migrations(
            &pool,
            Self::REGISTRY_TABLE,
            Self::MIGRATIONS,
            || async {
                let row = sqlx::query(
                    "SELECT COUNT(*) AS cnt FROM sqlite_master \
                     WHERE type='table' AND name='kg_entities'",
                )
                .fetch_one(&pool)
                .await
                .map_err(|e| {
                    adk_core::AdkError::memory(format!("baseline detection failed: {e}"))
                })?;
                let count: i64 = row.try_get("cnt").unwrap_or(0);
                Ok(count > 0)
            },
        )
        .await
    }

    // ── Create ───────────────────────────────────────────────────────────────

    /// Create entities, merging observations into any that already exist.
    /// Returns the names touched.
    pub async fn create_entities(
        &self,
        app_name: &str,
        user_id: &str,
        inputs: Vec<CreateEntityInput>,
    ) -> Result<Vec<String>> {
        let now = Utc::now().to_rfc3339();
        let mut touched = Vec::new();
        let (pool, app_name, user_id) =
            (self.pool.clone(), app_name.to_string(), user_id.to_string());
        adk_core::run_on_own_task(async move {
            let mut tx = pool.begin().await.map_err(map_sql)?;

            for input in inputs {
                sqlx::query(
                    "INSERT INTO kg_entities (app_name, user_id, name, entity_type, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5) \
                     ON CONFLICT(app_name, user_id, name) \
                     DO UPDATE SET entity_type = excluded.entity_type, updated_at = excluded.updated_at",
                )
                .bind(&app_name)
                .bind(&user_id)
                .bind(&input.name)
                .bind(&input.entity_type)
                .bind(&now)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;

                for content in &input.observations {
                    sqlx::query(
                        "INSERT INTO kg_observations \
                         (app_name, user_id, entity_name, content, valid_from, valid_to) \
                         VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
                    )
                    .bind(&app_name)
                    .bind(&user_id)
                    .bind(&input.name)
                    .bind(content)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_sql)?;
                }
                touched.push(input.name);
            }

            tx.commit().await.map_err(map_sql)?;
            Ok(touched)
        })
        .await
    }

    /// Add typed relations. Returns the new relation ids.
    pub async fn create_relations(
        &self,
        app_name: &str,
        user_id: &str,
        inputs: Vec<CreateRelationInput>,
    ) -> Result<Vec<i64>> {
        let now = Utc::now().to_rfc3339();
        let mut ids = Vec::new();
        let (pool, app_name, user_id) =
            (self.pool.clone(), app_name.to_string(), user_id.to_string());
        adk_core::run_on_own_task(async move {
            let mut tx = pool.begin().await.map_err(map_sql)?;

            for input in inputs {
                let res = sqlx::query(
                    "INSERT INTO kg_relations \
                     (app_name, user_id, source, relation_type, target, valid_from, valid_to) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
                )
                .bind(&app_name)
                .bind(&user_id)
                .bind(&input.source)
                .bind(&input.relation_type)
                .bind(&input.target)
                .bind(&now)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
                ids.push(res.last_insert_rowid());
            }

            tx.commit().await.map_err(map_sql)?;
            Ok(ids)
        })
        .await
    }

    /// Append observations to an existing entity. Returns the new observation
    /// ids, or an error if the entity is unknown.
    pub async fn add_observations(
        &self,
        app_name: &str,
        user_id: &str,
        entity_name: &str,
        contents: Vec<String>,
    ) -> Result<Vec<i64>> {
        if !self.entity_exists(app_name, user_id, entity_name).await? {
            return Err(adk_core::AdkError::memory(format!("unknown entity: {entity_name}")));
        }
        let now = Utc::now().to_rfc3339();
        let mut ids = Vec::new();
        let (pool, app_name, user_id, entity_name) =
            (self.pool.clone(), app_name.to_string(), user_id.to_string(), entity_name.to_string());
        adk_core::run_on_own_task(async move {
            let mut tx = pool.begin().await.map_err(map_sql)?;
            for content in contents {
                let res = sqlx::query(
                    "INSERT INTO kg_observations \
                     (app_name, user_id, entity_name, content, valid_from, valid_to) \
                     VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
                )
                .bind(&app_name)
                .bind(&user_id)
                .bind(&entity_name)
                .bind(&content)
                .bind(&now)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
                ids.push(res.last_insert_rowid());
            }
            tx.commit().await.map_err(map_sql)?;
            Ok(ids)
        })
        .await
    }

    // ── Bi-temporal supersession ───────────────────────────────────────────────

    /// Mark an observation no longer current (stamps `valid_to`), preserving history.
    pub async fn invalidate_observation(&self, id: i64) -> Result<()> {
        let pool = self.pool.clone();
        adk_core::run_on_own_task(async move {
            let now = Utc::now().to_rfc3339();
            sqlx::query(
                "UPDATE kg_observations SET valid_to = ?1 WHERE id = ?2 AND valid_to IS NULL",
            )
            .bind(&now)
            .bind(id)
            .execute(&pool)
            .await
            .map_err(map_sql)?;
            Ok(())
        })
        .await
    }

    /// Mark a relation no longer current.
    pub async fn invalidate_relation(&self, id: i64) -> Result<()> {
        let pool = self.pool.clone();
        adk_core::run_on_own_task(async move {
            let now = Utc::now().to_rfc3339();
            sqlx::query("UPDATE kg_relations SET valid_to = ?1 WHERE id = ?2 AND valid_to IS NULL")
                .bind(&now)
                .bind(id)
                .execute(&pool)
                .await
                .map_err(map_sql)?;
            Ok(())
        })
        .await
    }

    // ── Delete ──────────────────────────────────────────────────────────────

    /// Delete entities and cascade-remove their observations and relations.
    /// Returns the names actually removed.
    pub async fn delete_entities(
        &self,
        app_name: &str,
        user_id: &str,
        names: Vec<String>,
    ) -> Result<Vec<String>> {
        let mut deleted = Vec::new();
        let (pool, app_name, user_id) =
            (self.pool.clone(), app_name.to_string(), user_id.to_string());
        adk_core::run_on_own_task(async move {
            let mut tx = pool.begin().await.map_err(map_sql)?;
            for name in names {
                let res =
                    sqlx::query("DELETE FROM kg_entities WHERE app_name=?1 AND user_id=?2 AND name=?3")
                        .bind(&app_name)
                        .bind(&user_id)
                        .bind(&name)
                        .execute(&mut *tx)
                        .await
                        .map_err(map_sql)?;
                if res.rows_affected() == 0 {
                    continue;
                }
                sqlx::query(
                    "DELETE FROM kg_observations WHERE app_name=?1 AND user_id=?2 AND entity_name=?3",
                )
                .bind(&app_name)
                .bind(&user_id)
                .bind(&name)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
                sqlx::query(
                    "DELETE FROM kg_relations WHERE app_name=?1 AND user_id=?2 AND (source=?3 OR target=?3)",
                )
                .bind(&app_name)
                .bind(&user_id)
                .bind(&name)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
                deleted.push(name);
            }
            tx.commit().await.map_err(map_sql)?;
            Ok(deleted)
        })
        .await
    }

    // ── Query ─────────────────────────────────────────────────────────────────

    /// Number of entities for a user.
    pub async fn entity_count(&self, app_name: &str, user_id: &str) -> Result<usize> {
        let row =
            sqlx::query("SELECT COUNT(*) AS cnt FROM kg_entities WHERE app_name=?1 AND user_id=?2")
                .bind(app_name)
                .bind(user_id)
                .fetch_one(&self.pool)
                .await
                .map_err(map_sql)?;
        Ok(row.try_get::<i64, _>("cnt").unwrap_or(0) as usize)
    }

    /// Score entities against a free-text query, returning the best matches with
    /// their current relations. Only currently-valid facts are considered.
    ///
    /// The query is split into content tokens (see `tokenize`); an entity
    /// scores per token found in its name (×3), type (×2), or observations (×1),
    /// so a multi-word recall query like "dietary notes and allergies" matches an
    /// entity whose facts mention "allergic" or "peanuts" — which a whole-string
    /// substring match would miss. Matching is still substring-on-token (no
    /// stemming or embeddings).
    pub async fn search_nodes(
        &self,
        app_name: &str,
        user_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<GraphSearchResult>> {
        let (store, app_name, user_id, query) =
            (self.clone(), app_name.to_string(), user_id.to_string(), query.to_string());
        adk_core::run_on_own_task(async move {
            let tokens = tokenize(&query);
            let mut results = Vec::new();

            for entity in store.load_entities(&app_name, &user_id, None).await? {
                let name = entity.name.to_lowercase();
                let ty = entity.entity_type.to_lowercase();
                let mut score = 0.0;
                for t in &tokens {
                    if name.contains(t) {
                        score += 3.0;
                    }
                    if ty.contains(t) {
                        score += 2.0;
                    }
                    for obs in &entity.observations {
                        if obs.content.to_lowercase().contains(t) {
                            score += 1.0;
                        }
                    }
                }
                if score > 0.0 {
                    let relations = store.load_relations(&app_name, &user_id, &entity.name).await?;
                    results.push(GraphSearchResult { entity, relations, score });
                }
            }
            results
                .sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
            results.truncate(limit);
            Ok(results)
        })
        .await
    }

    /// Fetch specific entities by name with their current relations.
    pub async fn open_nodes(
        &self,
        app_name: &str,
        user_id: &str,
        names: Vec<String>,
    ) -> Result<Vec<GraphSearchResult>> {
        let (store, app_name, user_id) = (self.clone(), app_name.to_string(), user_id.to_string());
        adk_core::run_on_own_task(async move {
            let mut out = Vec::new();
            for entity in store.load_entities(&app_name, &user_id, Some(&names)).await? {
                let relations = store.load_relations(&app_name, &user_id, &entity.name).await?;
                out.push(GraphSearchResult { entity, relations, score: 1.0 });
            }
            Ok(out)
        })
        .await
    }

    /// Dump all current entities and relations for a user.
    pub async fn read_graph(
        &self,
        app_name: &str,
        user_id: &str,
    ) -> Result<(Vec<Entity>, Vec<Relation>)> {
        let (store, app_name, user_id) = (self.clone(), app_name.to_string(), user_id.to_string());
        adk_core::run_on_own_task(async move {
            let entities = store.load_entities(&app_name, &user_id, None).await?;
            let relations = store.load_all_relations(&app_name, &user_id).await?;
            Ok((entities, relations))
        })
        .await
    }

    /// Build the always-on profile card: the most-recently-updated entities with
    /// their latest current observations, compacted for prompt injection.
    pub async fn profile_card(&self, app_name: &str, user_id: &str) -> Result<String> {
        let (store, app_name, user_id) = (self.clone(), app_name.to_string(), user_id.to_string());
        adk_core::run_on_own_task(async move {
            let names: Vec<String> = sqlx::query(
                "SELECT name FROM kg_entities WHERE app_name=?1 AND user_id=?2 \
                 ORDER BY updated_at DESC LIMIT ?3",
            )
            .bind(&app_name)
            .bind(&user_id)
            .bind(store.profile_entities as i64)
            .fetch_all(&store.pool)
            .await
            .map_err(map_sql)?
            .into_iter()
            .map(|r| r.get::<String, _>("name"))
            .collect();

            if names.is_empty() {
                return Ok(String::new());
            }

            let entities = store.load_entities(&app_name, &user_id, Some(&names)).await?;
            let mut out = String::from("[Known about the user]\n");
            for e in &entities {
                out.push_str(&format!("• {} ({})", e.name, e.entity_type));
                if !e.observations.is_empty() {
                    let recent: Vec<&str> = e
                        .observations
                        .iter()
                        .rev()
                        .take(store.profile_observations)
                        .map(|o| o.content.as_str())
                        .collect();
                    out.push_str(": ");
                    out.push_str(&recent.into_iter().rev().collect::<Vec<_>>().join("; "));
                }
                out.push('\n');
            }
            Ok(out)
        })
        .await
    }

    // ── Internal helpers ───────────────────────────────────────────────────────

    async fn entity_exists(&self, app_name: &str, user_id: &str, name: &str) -> Result<bool> {
        let row = sqlx::query(
            "SELECT 1 AS x FROM kg_entities WHERE app_name=?1 AND user_id=?2 AND name=?3 LIMIT 1",
        )
        .bind(app_name)
        .bind(user_id)
        .bind(name)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sql)?;
        Ok(row.is_some())
    }

    /// Load entities (optionally restricted to `names`) with their current observations.
    async fn load_entities(
        &self,
        app_name: &str,
        user_id: &str,
        names: Option<&[String]>,
    ) -> Result<Vec<Entity>> {
        let ent_rows = sqlx::query(
            "SELECT name, entity_type FROM kg_entities WHERE app_name=?1 AND user_id=?2 ORDER BY name",
        )
        .bind(app_name)
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sql)?;

        let mut entities = Vec::new();
        for row in ent_rows {
            let name: String = row.get("name");
            if let Some(filter) = names
                && !filter.iter().any(|n| n == &name)
            {
                continue;
            }
            let entity_type: String = row.get("entity_type");
            let obs = sqlx::query(
                "SELECT id, content, valid_from FROM kg_observations \
                 WHERE app_name=?1 AND user_id=?2 AND entity_name=?3 AND valid_to IS NULL \
                 ORDER BY id",
            )
            .bind(app_name)
            .bind(user_id)
            .bind(&name)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sql)?
            .into_iter()
            .map(|r| Observation {
                id: r.get::<i64, _>("id"),
                content: r.get::<String, _>("content"),
                valid_from: parse_ts(&r.get::<String, _>("valid_from")),
            })
            .collect();

            entities.push(Entity { name, entity_type, observations: obs });
        }
        Ok(entities)
    }

    async fn load_relations(
        &self,
        app_name: &str,
        user_id: &str,
        entity: &str,
    ) -> Result<Vec<Relation>> {
        let rows = sqlx::query(
            "SELECT id, source, relation_type, target FROM kg_relations \
             WHERE app_name=?1 AND user_id=?2 AND (source=?3 OR target=?3) AND valid_to IS NULL \
             ORDER BY id",
        )
        .bind(app_name)
        .bind(user_id)
        .bind(entity)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sql)?;
        Ok(rows.into_iter().map(row_to_relation).collect())
    }

    async fn load_all_relations(&self, app_name: &str, user_id: &str) -> Result<Vec<Relation>> {
        let rows = sqlx::query(
            "SELECT id, source, relation_type, target FROM kg_relations \
             WHERE app_name=?1 AND user_id=?2 AND valid_to IS NULL ORDER BY id",
        )
        .bind(app_name)
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sql)?;
        Ok(rows.into_iter().map(row_to_relation).collect())
    }

    /// Recent raw turns ranked by query-token overlap (newest first within ties).
    ///
    /// Scans a bounded window of the most recent turns and keeps those mentioning
    /// at least one query token, ranked by how many distinct tokens they contain —
    /// the episodic counterpart of [`search_nodes`](Self::search_nodes)'s scoring.
    async fn recall_episodic(
        &self,
        app_name: &str,
        user_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        let (pool, app_name, user_id, query) =
            (self.pool.clone(), app_name.to_string(), user_id.to_string(), query.to_string());
        adk_core::run_on_own_task(async move {
            let tokens = tokenize(&query);
            // Bounded recent window; ranking happens in Rust to keep the SQL simple
            // and injection-safe regardless of token count.
            const WINDOW: i64 = 200;
            let rows = sqlx::query(
                "SELECT memory_id, author, text, artifacts, timestamp, expires_at FROM kg_episodic \
                 WHERE app_name=?1 AND user_id=?2 AND (expires_at IS NULL OR expires_at > ?4) \
                 ORDER BY id DESC LIMIT ?3",
            )
            .bind(&app_name)
            .bind(&user_id)
            .bind(WINDOW)
            // Mirrors `expiry::is_expired`: a turn is live while `expires_at > now`.
            .bind(Utc::now().timestamp_millis())
            .fetch_all(&pool)
            .await
            .map_err(map_sql)?;

            // (token_overlap, entry); rows arrive newest-first, and the sort below is
            // stable, so equal-overlap turns stay in recency order.
            let mut scored: Vec<(usize, MemoryEntry)> = rows
                .into_iter()
                .filter_map(|r| {
                    let text: String = r.get("text");
                    let lc = text.to_lowercase();
                    let overlap = tokens.iter().filter(|t| lc.contains(t.as_str())).count();
                    if overlap == 0 {
                        return None;
                    }
                    Some((overlap, episodic_entry(&r, text)))
                })
                .collect();
            scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
            Ok(scored.into_iter().take(limit).map(|(_, m)| m).collect())
        })
        .await
    }
}

/// Split a free-text query into lowercase content tokens for relevance matching.
///
/// Splits on non-alphanumeric boundaries, drops very short tokens and common
/// stopwords, and de-duplicates. Falls back to the whole trimmed query when
/// nothing survives, so short or single-word queries still match.
fn tokenize(query: &str) -> Vec<String> {
    const STOPWORDS: &[&str] = &[
        "the", "and", "you", "your", "yours", "for", "with", "what", "that", "this", "are", "was",
        "has", "have", "had", "about", "when", "where", "which", "will", "can", "did", "does",
        "into", "from", "they", "them", "our", "but", "not", "any", "all", "know", "tell", "there",
        "their", "would", "should", "could", "been", "were", "who",
    ];
    let mut tokens: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 3 && !STOPWORDS.contains(t))
        .map(str::to_string)
        .collect();
    tokens.sort();
    tokens.dedup();
    if tokens.is_empty() {
        let q = query.trim().to_lowercase();
        if !q.is_empty() {
            tokens.push(q);
        }
    }
    tokens
}

/// Render a search result as a single compact line of fact text.
fn result_to_sentence(r: &GraphSearchResult) -> String {
    let mut s = format!("{} ({})", r.entity.name, r.entity.entity_type);
    if !r.entity.observations.is_empty() {
        let obs: Vec<&str> = r.entity.observations.iter().map(|o| o.content.as_str()).collect();
        s.push_str(": ");
        s.push_str(&obs.join("; "));
    }
    for rel in &r.relations {
        s.push_str(&format!(" | {} -[{}]-> {}", rel.source, rel.relation_type, rel.target));
    }
    s
}

fn row_to_relation(r: sqlx::sqlite::SqliteRow) -> Relation {
    Relation {
        id: r.get::<i64, _>("id"),
        source: r.get::<String, _>("source"),
        relation_type: r.get::<String, _>("relation_type"),
        target: r.get::<String, _>("target"),
    }
}

/// A row of `kg_episodic` (`memory_id`, `author`, `artifacts`, `timestamp`, `expires_at`) as
/// a memory: its text, then a `Part::FileData` for each artifact it refers to.
fn episodic_entry(row: &sqlx::sqlite::SqliteRow, text: String) -> MemoryEntry {
    let author: String = row.get("author");
    let mut content = Content::new(author.clone());
    if !text.is_empty() {
        content = content.with_text(text);
    }
    let artifacts: Vec<ArtifactReference> = row
        .get::<Option<String>, _>("artifacts")
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    content.parts.extend(artifacts.iter().map(ArtifactReference::to_part));
    let mut entry = MemoryEntry::new(content, author)
        .with_timestamp(parse_ts(&row.get::<String, _>("timestamp")));
    entry.id = row.get("memory_id");
    entry.expires_at =
        row.get::<Option<i64>, _>("expires_at").and_then(DateTime::from_timestamp_millis);
    entry
}

fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).map(|d| d.with_timezone(&Utc)).unwrap_or_else(|_| Utc::now())
}

/// Concatenate the text parts of a [`Content`] (the searchable/recordable text).
fn content_text(c: &Content) -> String {
    c.parts.iter().filter_map(|p| p.text()).collect::<Vec<_>>().join(" ")
}

fn map_sql(e: sqlx::Error) -> adk_core::AdkError {
    adk_core::AdkError::memory(format!("knowledge-graph sqlite error: {e}"))
}

// ─── MemoryService adapter ───────────────────────────────────────────────────

#[async_trait]
impl MemoryService for GraphMemoryService {
    /// Cheap ingest: record each turn into the episodic log. Distilling turns
    /// into entities/relations is deliberately left to an out-of-band
    /// consolidation pass so the realtime write path stays fast.
    ///
    /// A turn keeps its text and the artifacts it refers to
    /// ([`artifact_references`](crate::text::artifact_references)), never inline bytes; a
    /// turn with neither is skipped.
    async fn add_session(
        &self,
        app_name: &str,
        user_id: &str,
        session_id: &str,
        entries: Vec<MemoryEntry>,
    ) -> Result<()> {
        let now = Utc::now();
        let (pool, app_name, user_id, session_id, default_ttl) = (
            self.pool.clone(),
            app_name.to_string(),
            user_id.to_string(),
            session_id.to_string(),
            self.default_ttl,
        );
        adk_core::run_on_own_task(async move {
            let mut tx = pool.begin().await.map_err(map_sql)?;
            for e in entries {
                let text = content_text(&e.content);
                let artifacts = crate::text::artifact_references(&e.content);
                if text.is_empty() && artifacts.is_empty() {
                    continue;
                }
                let artifacts = if artifacts.is_empty() {
                    None
                } else {
                    Some(serde_json::to_string(&artifacts).map_err(|err| {
                        adk_core::AdkError::memory(format!("artifact references: {err}"))
                    })?)
                };
                let e = crate::expiry::stamp(e, default_ttl, now);
                sqlx::query(
                    "INSERT INTO kg_episodic \
                     (app_name, user_id, session_id, author, text, timestamp, memory_id, expires_at, \
                      artifacts) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .bind(&app_name)
                .bind(&user_id)
                .bind(&session_id)
                .bind(&e.author)
                .bind(&text)
                .bind(e.timestamp.to_rfc3339())
                .bind(&e.id)
                .bind(e.expires_at.map(|at| at.timestamp_millis()))
                .bind(artifacts)
                .execute(&mut *tx)
                .await
                .map_err(map_sql)?;
            }
            tx.commit().await.map_err(map_sql)?;
            Ok(())
        })
        .await
    }

    /// Retrieve relevant context as memory entries.
    ///
    /// The session-start sentinel (`"session context"`) or an empty query returns
    /// the compact profile card. Any other query runs hybrid recall: matching
    /// graph facts (rendered as fact sentences) plus matching raw turns.
    async fn search(&self, req: SearchRequest) -> Result<SearchResponse> {
        let limit = req.limit.unwrap_or(10);

        // Session-start / generic: inject the profile card.
        if req.query.trim().is_empty() || req.query == PROFILE_QUERY {
            let card = self.profile_card(&req.app_name, &req.user_id).await?;
            if card.is_empty() {
                return Ok(SearchResponse { memories: Vec::new() });
            }
            return Ok(SearchResponse {
                memories: vec![MemoryEntry::new(Content::new("memory").with_text(card), "memory")],
            });
        }

        // Topic query: graph facts first, then raw-turn recall.
        let mut memories = Vec::new();
        for r in self.search_nodes(&req.app_name, &req.user_id, &req.query, limit).await? {
            memories.push(MemoryEntry::new(
                Content::new("memory").with_text(result_to_sentence(&r)),
                "memory",
            ));
        }
        if memories.len() < limit {
            let remaining = limit - memories.len();
            memories.extend(
                self.recall_episodic(&req.app_name, &req.user_id, &req.query, remaining).await?,
            );
        }
        memories.truncate(limit);
        Ok(SearchResponse { memories })
    }

    /// Every row of the user's graph and episodic log, oldest first: one entry per entity,
    /// observation, relation (superseded ones included, marked with when they ended), and
    /// turn, authored `graph` except for turns.
    async fn export_user(&self, app_name: &str, user_id: &str) -> Result<Vec<UserMemory>> {
        let graph_entry = |text: String, timestamp: &str| UserMemory {
            entry: MemoryEntry::new(Content::new("model").with_text(text), "graph")
                .with_timestamp(parse_ts(timestamp)),
            session_id: None,
            project_id: None,
        };
        let until = |valid_to: Option<String>| {
            valid_to.map(|to| format!(" (until {to})")).unwrap_or_default()
        };
        let query = |sql: &'static str| sqlx::query(sql).bind(app_name).bind(user_id);
        let mut memories = Vec::new();
        for row in query(
            "SELECT name, entity_type, updated_at FROM kg_entities \
             WHERE app_name=?1 AND user_id=?2",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sql)?
        {
            let (name, kind): (String, String) = (row.get("name"), row.get("entity_type"));
            memories
                .push(graph_entry(format!("{name} ({kind})"), &row.get::<String, _>("updated_at")));
        }
        for row in query(
            "SELECT entity_name, content, valid_from, valid_to FROM kg_observations \
             WHERE app_name=?1 AND user_id=?2",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sql)?
        {
            let (entity, content): (String, String) = (row.get("entity_name"), row.get("content"));
            let text = format!("{entity}: {content}{}", until(row.get("valid_to")));
            memories.push(graph_entry(text, &row.get::<String, _>("valid_from")));
        }
        for row in query(
            "SELECT source, relation_type, target, valid_from, valid_to FROM kg_relations \
             WHERE app_name=?1 AND user_id=?2",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sql)?
        {
            let (source, relation, target): (String, String, String) =
                (row.get("source"), row.get("relation_type"), row.get("target"));
            let text = format!("{source} {relation} {target}{}", until(row.get("valid_to")));
            memories.push(graph_entry(text, &row.get::<String, _>("valid_from")));
        }
        for row in query(
            "SELECT session_id, memory_id, author, text, artifacts, timestamp, expires_at \
             FROM kg_episodic \
             WHERE app_name=?1 AND user_id=?2",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sql)?
        {
            memories.push(UserMemory {
                entry: episodic_entry(&row, row.get("text")),
                session_id: Some(row.get("session_id")),
                project_id: None,
            });
        }
        memories.sort_by_key(|memory| memory.entry.timestamp);
        Ok(memories)
    }

    /// Drops the user's entire graph and episodic log.
    async fn delete_user(&self, app_name: &str, user_id: &str) -> Result<()> {
        let (pool, app_name, user_id) =
            (self.pool.clone(), app_name.to_string(), user_id.to_string());
        adk_core::run_on_own_task(async move {
            let mut tx = pool.begin().await.map_err(map_sql)?;
            for delete in [
                "DELETE FROM kg_entities WHERE app_name=?1 AND user_id=?2",
                "DELETE FROM kg_observations WHERE app_name=?1 AND user_id=?2",
                "DELETE FROM kg_relations WHERE app_name=?1 AND user_id=?2",
                "DELETE FROM kg_episodic WHERE app_name=?1 AND user_id=?2",
            ] {
                sqlx::query(delete)
                    .bind(&app_name)
                    .bind(&user_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_sql)?;
            }
            tx.commit().await.map_err(map_sql)?;
            Ok(())
        })
        .await
    }

    async fn delete_session(&self, app_name: &str, user_id: &str, session_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM kg_episodic WHERE app_name=?1 AND user_id=?2 AND session_id=?3")
            .bind(app_name)
            .bind(user_id)
            .bind(session_id)
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(())
    }

    /// Deletes the episodic turn `memory_id`. Graph facts carry no memory id; they end with
    /// [`invalidate_observation`](Self::invalidate_observation) or
    /// [`delete_entities`](Self::delete_entities).
    async fn delete_memory(&self, app_name: &str, user_id: &str, memory_id: &str) -> Result<u64> {
        let (pool, app_name, user_id, memory_id) =
            (self.pool.clone(), app_name.to_string(), user_id.to_string(), memory_id.to_string());
        adk_core::run_on_own_task(async move {
            let result = sqlx::query(
                "DELETE FROM kg_episodic WHERE app_name=?1 AND user_id=?2 AND memory_id=?3",
            )
            .bind(&app_name)
            .bind(&user_id)
            .bind(&memory_id)
            .execute(&pool)
            .await
            .map_err(map_sql)?;
            Ok(result.rows_affected())
        })
        .await
    }

    async fn purge_expired(&self) -> Result<u64> {
        let result = sqlx::query("DELETE FROM kg_episodic WHERE expires_at <= ?1")
            .bind(Utc::now().timestamp_millis())
            .execute(&self.pool)
            .await
            .map_err(map_sql)?;
        Ok(result.rows_affected())
    }

    async fn health_check(&self) -> Result<()> {
        sqlx::query("SELECT 1").execute(&self.pool).await.map_err(map_sql)?;
        Ok(())
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    async fn svc() -> GraphMemoryService {
        let s = GraphMemoryService::new("sqlite::memory:").await.unwrap();
        s.migrate().await.unwrap();
        s
    }

    fn entry(author: &str, text: &str) -> MemoryEntry {
        MemoryEntry::new(Content::new(author).with_text(text), author.to_string())
    }

    #[tokio::test]
    async fn episodic_turns_keep_their_artifact_references() {
        let kg = svc().await;
        let frame = "artifact://inspector/u1/s1/vision-ab12.png#0";
        let captioned = entry("model", "torn seal on carton 117, conveyor 1")
            .with_id("caption-1")
            .with_artifact(frame, "image/png");
        // Inline bytes are not a reference; inline data naming its source is.
        let mut inline = entry("model", "a page").with_id("page-1");
        inline.content.parts.push(adk_core::Part::InlineData {
            mime_type: "image/png".into(),
            data: vec![1, 2, 3],
            uri: Some("artifact://inspector/u1/s1/page.png#2".into()),
            annotations: None,
        });
        let mut bare = MemoryEntry::new(Content::new("model"), "model").with_id("frame-only");
        bare.content.parts.push(ArtifactReference::new(frame, "image/png").to_part());
        let empty = MemoryEntry::new(Content::new("model"), "model");
        kg.add_session("app", "u1", "s1", vec![captioned, inline, bare, empty]).await.unwrap();

        let found = kg
            .search(SearchRequest {
                query: "torn seal".into(),
                user_id: "u1".into(),
                app_name: "app".into(),
                limit: Some(5),
                min_score: None,
                project_id: None,
            })
            .await
            .unwrap();
        let caption = found.memories.iter().find(|m| m.id.as_deref() == Some("caption-1")).unwrap();
        assert_eq!(
            crate::text::extract_text(&caption.content),
            "torn seal on carton 117, conveyor 1"
        );
        assert_eq!(caption.artifact_references(), vec![ArtifactReference::new(frame, "image/png")]);

        let exported = kg.export_user("app", "u1").await.unwrap();
        let by_id = |id: &str| {
            exported.iter().find(|m| m.entry.id.as_deref() == Some(id)).map(|m| &m.entry).unwrap()
        };
        assert_eq!(
            by_id("page-1").artifact_references(),
            vec![ArtifactReference::new("artifact://inspector/u1/s1/page.png#2", "image/png")]
        );
        assert!(
            by_id("page-1")
                .content
                .parts
                .iter()
                .all(|p| !matches!(p, adk_core::Part::InlineData { .. }))
        );
        assert_eq!(
            by_id("frame-only").content.parts,
            vec![ArtifactReference::new(frame, "image/png").to_part()]
        );
        assert_eq!(exported.len(), 3, "a turn with no text and no artifact is skipped");

        assert_eq!(kg.delete_memory("app", "u1", "caption-1").await.unwrap(), 1);
    }

    #[tokio::test]
    async fn an_in_memory_graph_keeps_its_tables_past_the_pool_idle_timeout() {
        let reaping = SqlitePoolOptions::new().idle_timeout(Duration::from_millis(50));
        let kg = GraphMemoryService::from_pool(
            crate::sqlite::connect("sqlite::memory:", reaping).await.unwrap(),
        );
        kg.migrate().await.unwrap();
        let mia = CreateEntityInput {
            name: "Mia".into(),
            entity_type: "person".into(),
            observations: vec!["Prefers the night shift".into()],
        };
        kg.create_entities("app", "u", vec![mia]).await.unwrap();
        // Long enough for the pool's reaper to find the connection idle past the timeout.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(kg.entity_count("app", "u").await.unwrap(), 1);
    }

    #[tokio::test]
    async fn only_an_in_memory_graph_changes_the_pool_settings() {
        let settings = |options: &SqlitePoolOptions| {
            (options.get_max_connections(), options.get_idle_timeout(), options.get_max_lifetime())
        };
        let path = std::env::temp_dir().join(format!("adk-kg-pool-{}.db", uuid::Uuid::new_v4()));
        let on_disk =
            GraphMemoryService::new(&format!("sqlite://{}", path.display())).await.unwrap();
        assert_eq!(settings(on_disk.pool.options()), settings(&SqlitePoolOptions::new()));
        on_disk.pool.close().await;
        let _ = std::fs::remove_file(&path);

        let named = format!("sqlite:kg-{}?mode=memory", uuid::Uuid::new_v4());
        for url in ["sqlite::memory:", named.as_str()] {
            let in_memory = GraphMemoryService::new(url).await.unwrap();
            assert_eq!(settings(in_memory.pool.options()), (1, None, None), "{url}");
        }
    }

    #[tokio::test]
    async fn create_search_and_relations() {
        let kg = svc().await;
        kg.create_entities(
            "app",
            "shai",
            vec![CreateEntityInput {
                name: "Shai".into(),
                entity_type: "person".into(),
                observations: vec!["Relocated to the Bay Area".into()],
            }],
        )
        .await
        .unwrap();
        kg.create_relations(
            "app",
            "shai",
            vec![CreateRelationInput {
                source: "Shai".into(),
                relation_type: "house_hunting_in".into(),
                target: "Bay Area".into(),
            }],
        )
        .await
        .unwrap();

        assert_eq!(kg.entity_count("app", "shai").await.unwrap(), 1);
        let hits = kg.search_nodes("app", "shai", "bay area", 10).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entity.name, "Shai");
        assert_eq!(hits[0].relations.len(), 1);
    }

    #[tokio::test]
    async fn search_matches_individual_query_tokens() {
        let kg = svc().await;
        kg.create_entities(
            "app",
            "alex",
            vec![CreateEntityInput {
                name: "Alex".into(),
                entity_type: "person".into(),
                observations: vec!["vegetarian".into(), "severely allergic to peanuts".into()],
            }],
        )
        .await
        .unwrap();

        // Tokens "peanuts" + "vegetarian" live in separate observations; a
        // whole-string substring of this query would score nothing.
        let hits =
            kg.search_nodes("app", "alex", "peanuts and vegetarian dishes", 5).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entity.name, "Alex");

        // No shared token → no match.
        let none = kg.search_nodes("app", "alex", "quarterly revenue forecast", 5).await.unwrap();
        assert!(none.is_empty());
    }

    #[tokio::test]
    async fn episodic_recall_ranks_by_token_overlap() {
        let kg = svc().await;
        kg.add_session(
            "app",
            "alex",
            "s1",
            vec![
                entry("user", "I am training for a marathon in April"),
                entry("user", "I work at Acme Corp as a data engineer"),
            ],
        )
        .await
        .unwrap();

        // No entities exist, so search() falls through to token-based episodic
        // recall; "work" matches the Acme turn but not the marathon one.
        let resp = kg
            .search(SearchRequest {
                query: "where does the user work".into(),
                user_id: "alex".into(),
                app_name: "app".into(),
                limit: Some(5),
                min_score: None,
                project_id: None,
            })
            .await
            .unwrap();
        let joined: String =
            resp.memories.iter().map(|m| content_text(&m.content)).collect::<Vec<_>>().join(" ");
        assert!(joined.contains("Acme"), "expected the Acme turn; got: {joined}");
        assert!(!joined.contains("marathon"), "marathon turn shares no token; got: {joined}");
    }

    #[test]
    fn tokenize_drops_stopwords_and_short_tokens() {
        let t = tokenize("What do you know about my allergies?");
        assert!(t.contains(&"allergies".to_string()));
        assert!(!t.iter().any(|w| w == "you" || w == "what" || w == "do"));
        // All-stopword/short query falls back to the whole trimmed query.
        assert_eq!(tokenize("is it?"), vec!["is it?".to_string()]);
    }

    #[tokio::test]
    async fn merge_observations_on_duplicate_entity() {
        let kg = svc().await;
        let mk = |obs: &str| CreateEntityInput {
            name: "Shai".into(),
            entity_type: "person".into(),
            observations: vec![obs.into()],
        };
        kg.create_entities("app", "u", vec![mk("Likes breath work")]).await.unwrap();
        kg.create_entities("app", "u", vec![mk("Dislikes somatic grounding")]).await.unwrap();

        assert_eq!(kg.entity_count("app", "u").await.unwrap(), 1, "entity must not duplicate");
        let (entities, _) = kg.read_graph("app", "u").await.unwrap();
        assert_eq!(entities[0].observations.len(), 2, "observations must merge");
    }

    #[tokio::test]
    async fn bitemporal_supersede_hides_stale_facts() {
        let kg = svc().await;
        kg.create_entities(
            "app",
            "u",
            vec![CreateEntityInput {
                name: "Shai".into(),
                entity_type: "person".into(),
                observations: vec!["Lives in the Bay Area".into()],
            }],
        )
        .await
        .unwrap();
        let (e, _) = kg.read_graph("app", "u").await.unwrap();
        let stale_id = e[0].observations[0].id;

        // Fact changed: supersede the old, add the new.
        kg.invalidate_observation(stale_id).await.unwrap();
        kg.add_observations("app", "u", "Shai", vec!["Moved to Austin".into()]).await.unwrap();

        let (e, _) = kg.read_graph("app", "u").await.unwrap();
        let current: Vec<&str> = e[0].observations.iter().map(|o| o.content.as_str()).collect();
        assert_eq!(current, vec!["Moved to Austin"], "stale fact must not surface");
    }

    #[tokio::test]
    async fn memoryservice_add_session_then_recall() {
        let kg = svc().await;
        kg.add_session(
            "app",
            "u",
            "s1",
            vec![
                entry("user", "I want to talk about my sleep schedule"),
                entry("model", "Tell me more"),
            ],
        )
        .await
        .unwrap();

        let resp = kg
            .search(SearchRequest {
                query: "sleep".into(),
                user_id: "u".into(),
                app_name: "app".into(),
                limit: Some(5),
                min_score: None,
                project_id: None,
            })
            .await
            .unwrap();
        assert!(
            resp.memories.iter().any(|m| content_text(&m.content).contains("sleep schedule")),
            "episodic recall should find the turn"
        );
    }

    #[tokio::test]
    async fn profile_card_is_returned_for_session_context() {
        let kg = svc().await;
        kg.create_entities(
            "app",
            "u",
            vec![CreateEntityInput {
                name: "Shai".into(),
                entity_type: "person".into(),
                observations: vec!["Prefers to be addressed by name".into()],
            }],
        )
        .await
        .unwrap();

        let resp = kg
            .search(SearchRequest {
                query: PROFILE_QUERY.into(),
                user_id: "u".into(),
                app_name: "app".into(),
                limit: Some(10),
                min_score: None,
                project_id: None,
            })
            .await
            .unwrap();
        assert_eq!(resp.memories.len(), 1);
        let card = content_text(&resp.memories[0].content);
        assert!(card.contains("Shai"));
        assert!(card.contains("addressed by name"));
    }

    #[tokio::test]
    async fn delete_user_clears_everything() {
        let kg = svc().await;
        kg.create_entities(
            "app",
            "u",
            vec![CreateEntityInput {
                name: "X".into(),
                entity_type: "t".into(),
                observations: vec!["o".into()],
            }],
        )
        .await
        .unwrap();
        kg.add_session("app", "u", "s", vec![entry("user", "hello")]).await.unwrap();

        kg.delete_user("app", "u").await.unwrap();
        assert_eq!(kg.entity_count("app", "u").await.unwrap(), 0);
        let (e, r) = kg.read_graph("app", "u").await.unwrap();
        assert!(e.is_empty() && r.is_empty());
    }

    #[tokio::test]
    async fn per_user_isolation() {
        let kg = svc().await;
        kg.create_entities(
            "app",
            "alice",
            vec![CreateEntityInput {
                name: "Secret".into(),
                entity_type: "t".into(),
                observations: vec![],
            }],
        )
        .await
        .unwrap();
        assert_eq!(kg.entity_count("app", "alice").await.unwrap(), 1);
        assert_eq!(kg.entity_count("app", "bob").await.unwrap(), 0, "users must be isolated");
    }

    #[tokio::test]
    async fn cascade_delete_removes_relations() {
        let kg = svc().await;
        kg.create_entities(
            "app",
            "u",
            vec![
                CreateEntityInput {
                    name: "A".into(),
                    entity_type: "t".into(),
                    observations: vec![],
                },
                CreateEntityInput {
                    name: "B".into(),
                    entity_type: "t".into(),
                    observations: vec![],
                },
            ],
        )
        .await
        .unwrap();
        kg.create_relations(
            "app",
            "u",
            vec![CreateRelationInput {
                source: "A".into(),
                relation_type: "knows".into(),
                target: "B".into(),
            }],
        )
        .await
        .unwrap();

        kg.delete_entities("app", "u", vec!["A".into()]).await.unwrap();
        let (_, relations) = kg.read_graph("app", "u").await.unwrap();
        assert!(relations.is_empty(), "relations touching a deleted entity must be removed");
    }
}
