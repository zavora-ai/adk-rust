# Memory Backends

All backends implement the same [`MemoryService`](concepts.md#the-memoryservice-trait)
trait, so you choose one by enabling a feature flag and constructing it — your
agent code doesn't change.

> **Note:** the Redis, MongoDB and Neo4j backends are **Alpha**
> ([STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md#alpha-backends)): their user-wide `add_entry`, `delete_entries` and
> `list_recent` return an error, the project-scoped calls work, and the memory conformance
> suite does not yet run against them in CI.

## At a glance

| Backend | Feature | Persistence | Search | Use when |
|---------|---------|-------------|--------|----------|
| `InMemoryMemoryService` | *(default)* | Process only | Keyword | Development, tests, demos |
| `SqliteMemoryService` | `sqlite-memory` | A file | Keyword | Single-node apps, local persistence |
| `PostgresMemoryService` | `database-memory` | Postgres + `pgvector` | **Vector similarity** with an embedding provider; full-text (`tsvector`) without | Production semantic search |
| `RedisMemoryService` | `redis-memory` | Redis, keys expire natively | Keyword | Fast, ephemeral-ish, shared cache |
| `MongoMemoryService` | `mongodb-memory` | MongoDB | Atlas Vector Search with an embedding provider; text search without | Existing Mongo infra |
| `Neo4jMemoryService` | `neo4j-memory` | Neo4j | Vector index with an embedding provider; entries linked by `FOLLOWS` | Existing Neo4j infra |
| `VertexAiMemoryBankService` | `vertex-memory` | Vertex AI Agent Engine Memory Bank | Memory Bank similarity retrieval | Gemini Enterprise Agent Platform deployments |

(**`GraphMemoryService`** is covered on its own page — [Knowledge graph](knowledge-graph.md).)

## InMemory — start here

Zero setup. Everything lives in the process and disappears on exit.

```rust
use adk_memory::InMemoryMemoryService;
let memory = InMemoryMemoryService::new();
```

Perfect for development and the test suite; swap it for a durable backend with a
one-line change because the trait is identical.

### Keyword search

`InMemoryMemoryService`, `SqliteMemoryService`, `RedisMemoryService`, and `PostgresMemoryService`
without an embedding provider search by the same rule, so a question asked in ordinary words
finds what answers it:

| Step | Behaviour |
|------|-----------|
| **Words** | A word is a run of Unicode letters and digits, lowercased, so punctuation never sticks to it: `Hometown: Nairobi.` matches `hometown` and `nairobi`. CJK text also yields character unigrams and bigrams. |
| **Significant words** | English function words, such as `what`, `does`, `my` and `the`, are left out of the query: `What does my dog eat?` looks for `dog` and `eat`. A query of function words alone looks for all of them. A query looks for at most 128 different words. |
| **Match** | An entry matches when it contains any significant word of the query. |
| **Score** | The share of the query's significant words the entry contains, from 0.0 to 1.0. `SearchRequest::min_score` filters on it. |
| **Order** | Highest score first, then newest; `limit` (default 10) keeps the best. |
| **Plain text** | The query is never read as a query language: FTS5, `tsquery` and Lucene operators, quotes and wildcards in it have no effect. |
| **Entries without words** | Entries with no text, such as an image, are stored and returned by `list_recent`, and never match a query. |

MongoDB's text search and Neo4j's full-text index look for the same words and order what they
find by the server's own relevance score, which `min_score` then applies to.

Two differences come from how a server splits stored text. PostgreSQL indexes an email address,
a URL or a path as one word, so `ana@example.com` is found by the address, not by `example`.
SQLite and PostgreSQL index a run of CJK text without spaces as one word, where the in-memory and
Redis backends also match its characters.

Deleting by query is stricter on SQLite and PostgreSQL: `delete_entries` removes only entries
that contain every word of the query.

## SQLite — a file

Durable, single-file, no server. Great for desktop apps and single-node services.

```rust
use adk_memory::SqliteMemoryService;
let memory = SqliteMemoryService::new("sqlite://memory.db").await?;
// or build from an existing pool: SqliteMemoryService::from_pool(pool)
```

`sqlite::memory:` keeps the database in memory, for tests. An in-memory database lasts only
while a connection to it is open, so `SqliteMemoryService::new` gives it a pool of one
connection that is never closed for idling or age.

Search treats the query as plain text: an entry matches when it contains every
word of the query, and FTS5 syntax such as `'`, `?`, `*`, `AND` or `OR` is
matched literally, the same as `plainto_tsquery` in the Postgres backend.

## Postgres + pgvector — production semantic search

The backend for real similarity search. It stores embeddings in `pgvector` and
lets you pick the index strategy.

```rust
use adk_memory::{PostgresMemoryService, VectorIndexType};

// embedding_provider: Arc<dyn EmbeddingProvider>
let memory = PostgresMemoryService::builder("postgres://localhost/app", Some(embedding_provider))
    .vector_index(VectorIndexType::Hnsw { m: 32, ef_construction: 128 })  // or IvfFlat / None
    .build()
    .await?;
memory.migrate().await?;
```

`VectorIndexType::None` does exact (brute-force) search — fine for small sets;
`Hnsw` (the default, `m: 16, ef_construction: 64`) and `IvfFlat` scale to large ones.
Vector search needs an [embedding provider](#embeddings); with `None` the service ranks
entries by PostgreSQL full-text search (`plainto_tsquery`). Above 2000 embedding dimensions
the index uses `halfvec`, since pgvector indexes `vector` only up to 2000.

## Redis, MongoDB, Neo4j

Use these when you already run the infrastructure:

```rust
use adk_memory::{RedisMemoryService, RedisMemoryConfig};
use std::time::Duration;

let memory = RedisMemoryService::new(RedisMemoryConfig {
    url: "redis://localhost:6379".into(),
    ttl: Some(Duration::from_secs(60 * 60 * 24 * 30)),   // default TTL of each entry
}).await?;
```

MongoDB and Neo4j take a connected client (from the `mongodb` and `neo4rs` crates, added to
your own dependencies) and an optional embedding provider:

```rust
use adk_memory::{MongoMemoryService, Neo4jMemoryService};

let client = mongodb::Client::with_uri_str("mongodb://localhost:27017").await?;
let mongo = MongoMemoryService::new(client, "adk_memory", None)?;
mongo.migrate().await?;

let graph = neo4rs::Graph::new("bolt://localhost:7687", "neo4j", "password").await?;
let neo4j = Neo4jMemoryService::new(graph, None)?;
neo4j.migrate().await?;
```

All of them honor the `(app, user, project)` isolation from
[Concepts](concepts.md#isolation-app-user-and-project).

| Backend | Isolation detail |
|---------|------------------|
| Redis | Key segments are percent-encoded (`%` → `%25`, `:` → `%3A`), so app `a:b` with user `c` never shares keys with app `a` and user `b:c`. `delete_user` matches only the named user's keys, including ids such as `*`. |
| Neo4j | Entry ids are scoped by app, user, project and session, so ingesting the same session again updates it. Vector search over-fetches `limit × 10` candidates (capped at 1000) before filtering to the tenant; raise the cap with `with_vector_candidate_cap` when one index holds many tenants. |

## Embeddings

Backends that do **vector** similarity (Postgres, optionally Mongo) need to turn
text into vectors. Provide an `EmbeddingProvider`:

```rust
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    fn dimensions(&self) -> usize;
}
```

Keyword backends (InMemory, SQLite, Redis) don't need one. Match the embedding
model you index with the one you query with.

## Expiry and deletion

Every backend stores an id and an expiry with each entry, never recalls an expired entry, and
implements `delete_memory` and `purge_expired` ([Expiry](concepts.md#expiry)). Each one sets
its default TTL with `with_default_ttl` (Redis also through `RedisMemoryConfig::ttl`):

```rust
use adk_memory::SqliteMemoryService;
use std::time::Duration;

let memory = SqliteMemoryService::new("sqlite:memory.db")
    .await?
    .with_default_ttl(Duration::from_secs(30 * 24 * 3600));
memory.migrate().await?;
```

| Backend | Expired entries are removed by | Id of an entry written before 3.0 |
|---------|-------------------------------|-----------------------------------|
| InMemory | `purge_expired` | — |
| SQLite | `purge_expired` | A random id, assigned by migration 3 |
| Postgres | `purge_expired` | The row's UUID, assigned by migration 3 |
| Redis | A list key expires natively with its latest entry; `purge_expired` removes expired entries from live lists and index members whose list is gone | None |
| MongoDB | The TTL index migration 3 creates on `expires_at` (MongoDB's TTL monitor runs every 60 seconds), or `purge_expired` at once | The document's `_id` |
| Neo4j | `purge_expired`, which also deletes sessions left without entries | The node's internal id |
| Vertex AI Memory Bank | Memory Bank, at each memory's `expireTime`; `purge_expired` returns 0 | The memory's resource name |
| Knowledge graph | `purge_expired`, over the episodic log | A random id, assigned by migration 2 |

Memory Bank generates memories from the entries it is given, so an entry's expiry becomes the
`expireTime` of each memory the generation creates or updates: the service generates once per
distinct expiry and patches those memories. Without a per-entry expiry or `with_default_ttl`, the
reasoning engine's own `memoryBankConfig.ttlConfig`, configured on the engine outside this
client, decides when memories expire. The knowledge graph's TTL covers the episodic log that
`add_session` writes; entities, observations and relations end through the graph operations.

## Migrations

The SQLite, PostgreSQL, MongoDB, Neo4j, and graph services run **versioned, idempotent
migrations** to create and upgrade their schema, so deploying a new version doesn't require
manual DDL. Construction does not migrate: call the service's `migrate()` on startup.

Replicas that start together can migrate one database at once. PostgreSQL serializes them
with an advisory lock, and SQLite runs each step in a `BEGIN IMMEDIATE` transaction that
re-reads the registry. On MongoDB and Neo4j every index and constraint is created
idempotently, a statement that loses a race to create the same rule succeeds, and each
version is recorded once — with an upsert on MongoDB and `MERGE` on Neo4j.

## Choosing

- **Building / testing** → InMemory.
- **One node, want it to persist** → SQLite.
- **Real semantic recall at scale** → Postgres + pgvector.
- **You already run Redis / Mongo / Neo4j** → that backend.
- **You want a queryable model of the user, not a transcript** →
  [`GraphMemoryService`](knowledge-graph.md).

Next: [Knowledge graph →](knowledge-graph.md)
