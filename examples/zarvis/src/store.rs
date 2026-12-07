//! The demo's own state in SQLite: accounts, credits, conversations, the v4 project, sprints, submissions, publish
//! requests and the activity feed. Agent sessions live in the same database through `adk-session`.

use std::str::FromStr;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use sqlx::Row;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqliteRow};

use crate::model::*;

const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS zv_accounts (
        id TEXT PRIMARY KEY, name TEXT NOT NULL, email TEXT NOT NULL UNIQUE, modes TEXT NOT NULL,
        recording_ack INTEGER NOT NULL DEFAULT 0, credits INTEGER NOT NULL, created_at TEXT NOT NULL,
        last_seen TEXT)",
    "CREATE TABLE IF NOT EXISTS zv_logins (
        token TEXT PRIMARY KEY, account_id TEXT NOT NULL, created_at TEXT NOT NULL, expires_at TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS zv_ledger (
        id INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL, account_id TEXT NOT NULL, kind TEXT NOT NULL,
        credits INTEGER NOT NULL, detail TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS zv_messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT, account_id TEXT NOT NULL, conversation_id TEXT NOT NULL,
        role TEXT NOT NULL, channel TEXT NOT NULL, text TEXT NOT NULL, at TEXT NOT NULL)",
    "CREATE INDEX IF NOT EXISTS zv_messages_account ON zv_messages (account_id, conversation_id)",
    "CREATE TABLE IF NOT EXISTS zv_mission (
        id INTEGER PRIMARY KEY CHECK (id = 1), phase TEXT NOT NULL, step TEXT NOT NULL, progress REAL NOT NULL,
        sprint INTEGER, next_sprint_at TEXT, paused INTEGER NOT NULL DEFAULT 0, updated_at TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS zv_spend (
        id INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL, day TEXT NOT NULL, usd REAL NOT NULL,
        what TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS zv_research (
        id INTEGER PRIMARY KEY AUTOINCREMENT, track TEXT NOT NULL, title TEXT NOT NULL, markdown TEXT NOT NULL,
        sources TEXT NOT NULL, at TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS zv_project (
        id INTEGER PRIMARY KEY CHECK (id = 1), title TEXT NOT NULL, summary TEXT NOT NULL, markdown TEXT NOT NULL,
        epics TEXT NOT NULL, updated_at TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS zv_backlog (
        id INTEGER PRIMARY KEY AUTOINCREMENT, epic TEXT NOT NULL, title TEXT NOT NULL, detail TEXT NOT NULL,
        origin TEXT NOT NULL, status TEXT NOT NULL, priority INTEGER NOT NULL, sprint INTEGER,
        created_at TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS zv_sprints (
        n INTEGER PRIMARY KEY, goal TEXT NOT NULL, status TEXT NOT NULL, report TEXT NOT NULL DEFAULT '',
        started_at TEXT, ended_at TEXT)",
    "CREATE TABLE IF NOT EXISTS zv_deliverables (
        id INTEGER PRIMARY KEY AUTOINCREMENT, sprint INTEGER NOT NULL, backlog_id INTEGER, kind TEXT NOT NULL,
        title TEXT NOT NULL, markdown TEXT NOT NULL, at TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS zv_submissions (
        id INTEGER PRIMARY KEY AUTOINCREMENT, account_id TEXT NOT NULL, author TEXT NOT NULL, kind TEXT NOT NULL,
        sprint INTEGER, title TEXT, body TEXT NOT NULL, status TEXT NOT NULL, reason TEXT, reply TEXT,
        backlog_id INTEGER, created_at TEXT NOT NULL, decided_at TEXT)",
    "CREATE TABLE IF NOT EXISTS zv_publish (
        id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL,
        status TEXT NOT NULL, requested_at TEXT NOT NULL, decided_at TEXT, decided_by TEXT)",
    "CREATE TABLE IF NOT EXISTS zv_feed (
        id INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL,
        detail TEXT, cost_usd REAL)",
];

pub fn now() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn today() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

/// The mission row as the engine reads and writes it.
#[derive(Debug, Clone)]
pub struct MissionRow {
    pub phase: String,
    pub step: String,
    pub progress: f64,
    pub sprint: Option<i64>,
    pub next_sprint_at: Option<DateTime<Utc>>,
    pub paused: bool,
}

impl Store {
    pub async fn open(path: &std::path::Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePool::connect_with(options).await.context("opening the Zarvis database")?;
        let store = Self { pool };
        for stmt in SCHEMA {
            sqlx::query(stmt).execute(&store.pool).await.with_context(|| format!("schema: {stmt}"))?;
        }
        Ok(store)
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    // ---- accounts -------------------------------------------------------------------------------------------

    fn account_from(row: &SqliteRow) -> Result<Account> {
        Ok(Account {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            email: row.try_get("email")?,
            modes: serde_json::from_str(&row.try_get::<String, _>("modes")?)?,
            recording_ack: row.try_get::<i64, _>("recording_ack")? != 0,
            credits: row.try_get("credits")?,
            created_at: row.try_get("created_at")?,
        })
    }

    pub async fn create_account(
        &self,
        name: &str,
        email: &str,
        modes: Modes,
        recording_ack: bool,
        credits: i64,
    ) -> Result<Option<Account>> {
        let id = uuid::Uuid::new_v4().to_string();
        let at = now();
        let inserted = sqlx::query(
            "INSERT INTO zv_accounts (id, name, email, modes, recording_ack, credits, created_at, last_seen)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(email) DO NOTHING",
        )
        .bind(&id)
        .bind(name)
        .bind(email)
        .bind(serde_json::to_string(&modes)?)
        .bind(i64::from(recording_ack))
        .bind(credits)
        .bind(&at)
        .bind(&at)
        .execute(&self.pool)
        .await?;
        if inserted.rows_affected() == 0 {
            return Ok(None);
        }
        self.ledger(&id, "grant", credits, "Free account credits").await?;
        self.account(&id).await
    }

    pub async fn account(&self, id: &str) -> Result<Option<Account>> {
        let row = sqlx::query("SELECT * FROM zv_accounts WHERE id = ?").bind(id).fetch_optional(&self.pool).await?;
        row.as_ref().map(Self::account_from).transpose()
    }

    pub async fn account_by_email(&self, email: &str) -> Result<Option<Account>> {
        let row =
            sqlx::query("SELECT * FROM zv_accounts WHERE email = ?").bind(email).fetch_optional(&self.pool).await?;
        row.as_ref().map(Self::account_from).transpose()
    }

    pub async fn new_login(&self, account_id: &str) -> Result<String> {
        let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        let expires = (Utc::now() + chrono::Duration::days(90)).to_rfc3339();
        sqlx::query("INSERT INTO zv_logins (token, account_id, created_at, expires_at) VALUES (?, ?, ?, ?)")
            .bind(&token)
            .bind(account_id)
            .bind(now())
            .bind(expires)
            .execute(&self.pool)
            .await?;
        Ok(token)
    }

    pub async fn account_by_token(&self, token: &str) -> Result<Option<Account>> {
        let row = sqlx::query(
            "SELECT a.* FROM zv_logins l JOIN zv_accounts a ON a.id = l.account_id
             WHERE l.token = ? AND l.expires_at > ?",
        )
        .bind(token)
        .bind(Utc::now().to_rfc3339())
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(Self::account_from).transpose()
    }

    pub async fn end_login(&self, token: &str) -> Result<()> {
        sqlx::query("DELETE FROM zv_logins WHERE token = ?").bind(token).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn update_account(&self, id: &str, modes: Option<Modes>, recording_ack: Option<bool>) -> Result<()> {
        if let Some(modes) = modes {
            sqlx::query("UPDATE zv_accounts SET modes = ? WHERE id = ?")
                .bind(serde_json::to_string(&modes)?)
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        if let Some(ack) = recording_ack {
            sqlx::query("UPDATE zv_accounts SET recording_ack = ? WHERE id = ?")
                .bind(i64::from(ack))
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    async fn ledger(&self, account_id: &str, kind: &str, credits: i64, detail: &str) -> Result<()> {
        sqlx::query("INSERT INTO zv_ledger (at, account_id, kind, credits, detail) VALUES (?, ?, ?, ?, ?)")
            .bind(now())
            .bind(account_id)
            .bind(kind)
            .bind(credits)
            .bind(detail)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Draws credits, never below zero, and returns the new balance.
    pub async fn spend(&self, account_id: &str, credits: i64, detail: &str) -> Result<i64> {
        let row = sqlx::query(
            "UPDATE zv_accounts SET credits = MAX(0, credits - ?), last_seen = ? WHERE id = ? RETURNING credits",
        )
        .bind(credits)
        .bind(now())
        .bind(account_id)
        .fetch_one(&self.pool)
        .await?;
        self.ledger(account_id, "spend", -credits, detail).await?;
        Ok(row.try_get("credits")?)
    }

    pub async fn grant(&self, account_id: &str, credits: i64, detail: &str) -> Result<i64> {
        let row = sqlx::query("UPDATE zv_accounts SET credits = credits + ? WHERE id = ? RETURNING credits")
            .bind(credits)
            .bind(account_id)
            .fetch_one(&self.pool)
            .await?;
        self.ledger(account_id, "grant", credits, detail).await?;
        Ok(row.try_get("credits")?)
    }

    // ---- conversations --------------------------------------------------------------------------------------

    pub async fn add_message(
        &self,
        account_id: &str,
        conversation_id: &str,
        role: &str,
        channel: &str,
        text: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO zv_messages (account_id, conversation_id, role, channel, text, at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(account_id)
        .bind(conversation_id)
        .bind(role)
        .bind(channel)
        .bind(text)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn history(&self, account_id: &str) -> Result<Vec<Conversation>> {
        let rows = sqlx::query(
            "SELECT conversation_id, role, channel, text, at FROM zv_messages WHERE account_id = ? ORDER BY id",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?;
        let mut out: Vec<Conversation> = Vec::new();
        for row in rows {
            let id: String = row.try_get("conversation_id")?;
            let line = HistoryLine { role: row.try_get("role")?, text: row.try_get("text")?, at: row.try_get("at")? };
            match out.iter_mut().find(|c| c.id == id) {
                Some(conv) => conv.lines.push(line),
                None => out.push(Conversation {
                    id,
                    started_at: line.at.clone(),
                    channel: row.try_get("channel")?,
                    lines: vec![line],
                }),
            }
        }
        out.reverse();
        Ok(out)
    }

    pub async fn delete_conversation(&self, account_id: &str, conversation_id: &str) -> Result<u64> {
        let done = sqlx::query("DELETE FROM zv_messages WHERE account_id = ? AND conversation_id = ?")
            .bind(account_id)
            .bind(conversation_id)
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected())
    }

    // ---- mission --------------------------------------------------------------------------------------------

    pub async fn mission(&self) -> Result<MissionRow> {
        let row = sqlx::query("SELECT * FROM zv_mission WHERE id = 1").fetch_optional(&self.pool).await?;
        let Some(row) = row else {
            let fresh = MissionRow {
                phase: "research".into(),
                step: "starting".into(),
                progress: 0.0,
                sprint: None,
                next_sprint_at: None,
                paused: false,
            };
            self.save_mission(&fresh).await?;
            return Ok(fresh);
        };
        Ok(MissionRow {
            phase: row.try_get("phase")?,
            step: row.try_get("step")?,
            progress: row.try_get("progress")?,
            sprint: row.try_get("sprint")?,
            next_sprint_at: row
                .try_get::<Option<String>, _>("next_sprint_at")?
                .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                .map(|d| d.with_timezone(&Utc)),
            paused: row.try_get::<i64, _>("paused")? != 0,
        })
    }

    pub async fn save_mission(&self, m: &MissionRow) -> Result<()> {
        sqlx::query(
            "INSERT INTO zv_mission (id, phase, step, progress, sprint, next_sprint_at, paused, updated_at)
             VALUES (1, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET phase = excluded.phase, step = excluded.step,
               progress = excluded.progress, sprint = excluded.sprint, next_sprint_at = excluded.next_sprint_at,
               paused = excluded.paused, updated_at = excluded.updated_at",
        )
        .bind(&m.phase)
        .bind(&m.step)
        .bind(m.progress)
        .bind(m.sprint)
        .bind(m.next_sprint_at.map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)))
        .bind(i64::from(m.paused))
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn add_spend(&self, usd: f64, what: &str) -> Result<()> {
        sqlx::query("INSERT INTO zv_spend (at, day, usd, what) VALUES (?, ?, ?, ?)")
            .bind(now())
            .bind(today())
            .bind(usd)
            .bind(what)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn spent_today(&self) -> Result<f64> {
        let row = sqlx::query("SELECT COALESCE(SUM(usd), 0.0) AS s FROM zv_spend WHERE day = ? AND what LIKE 'mission:%'")
            .bind(today())
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get("s")?)
    }

    // ---- research and project -------------------------------------------------------------------------------

    pub async fn add_research(&self, track: &str, title: &str, markdown: &str, sources: &[String]) -> Result<i64> {
        let done = sqlx::query("INSERT INTO zv_research (track, title, markdown, sources, at) VALUES (?, ?, ?, ?, ?)")
            .bind(track)
            .bind(title)
            .bind(markdown)
            .bind(serde_json::to_string(sources)?)
            .bind(now())
            .execute(&self.pool)
            .await?;
        Ok(done.last_insert_rowid())
    }

    pub async fn research(&self) -> Result<Vec<ResearchNote>> {
        let rows = sqlx::query("SELECT * FROM zv_research ORDER BY id").fetch_all(&self.pool).await?;
        rows.iter()
            .map(|r| {
                Ok(ResearchNote {
                    id: r.try_get("id")?,
                    track: r.try_get("track")?,
                    title: r.try_get("title")?,
                    markdown: r.try_get("markdown")?,
                    sources: serde_json::from_str(&r.try_get::<String, _>("sources")?).unwrap_or_default(),
                    at: r.try_get("at")?,
                })
            })
            .collect()
    }

    pub async fn has_research(&self, track: &str) -> Result<bool> {
        let row = sqlx::query("SELECT COUNT(*) AS c FROM zv_research WHERE track = ?")
            .bind(track)
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get::<i64, _>("c")? > 0)
    }

    pub async fn save_project(&self, p: &Project) -> Result<()> {
        sqlx::query(
            "INSERT INTO zv_project (id, title, summary, markdown, epics, updated_at) VALUES (1, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET title = excluded.title, summary = excluded.summary,
               markdown = excluded.markdown, epics = excluded.epics, updated_at = excluded.updated_at",
        )
        .bind(&p.title)
        .bind(&p.summary)
        .bind(&p.markdown)
        .bind(serde_json::to_string(&p.epics)?)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn project(&self) -> Result<Option<Project>> {
        let row = sqlx::query("SELECT * FROM zv_project WHERE id = 1").fetch_optional(&self.pool).await?;
        row.map(|r| {
            Ok(Project {
                title: r.try_get("title")?,
                summary: r.try_get("summary")?,
                markdown: r.try_get("markdown")?,
                epics: serde_json::from_str(&r.try_get::<String, _>("epics")?).unwrap_or_default(),
            })
        })
        .transpose()
    }

    // ---- backlog, sprints, deliverables ---------------------------------------------------------------------

    pub async fn add_backlog(&self, epic: &str, title: &str, detail: &str, origin: &str, priority: i64) -> Result<i64> {
        let done = sqlx::query(
            "INSERT INTO zv_backlog (epic, title, detail, origin, status, priority, created_at)
             VALUES (?, ?, ?, ?, 'todo', ?, ?)",
        )
        .bind(epic)
        .bind(title)
        .bind(detail)
        .bind(origin)
        .bind(priority)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(done.last_insert_rowid())
    }

    fn backlog_from(r: &SqliteRow) -> Result<BacklogItem> {
        Ok(BacklogItem {
            id: r.try_get("id")?,
            epic: r.try_get("epic")?,
            title: r.try_get("title")?,
            detail: r.try_get("detail")?,
            origin: r.try_get("origin")?,
            status: r.try_get("status")?,
            priority: r.try_get("priority")?,
            sprint: r.try_get("sprint")?,
        })
    }

    pub async fn backlog(&self) -> Result<Vec<BacklogItem>> {
        let rows = sqlx::query("SELECT * FROM zv_backlog ORDER BY priority, id").fetch_all(&self.pool).await?;
        rows.iter().map(Self::backlog_from).collect()
    }

    pub async fn backlog_item(&self, id: i64) -> Result<Option<BacklogItem>> {
        let row = sqlx::query("SELECT * FROM zv_backlog WHERE id = ?").bind(id).fetch_optional(&self.pool).await?;
        row.as_ref().map(Self::backlog_from).transpose()
    }

    pub async fn set_backlog(&self, id: i64, status: &str, sprint: Option<i64>) -> Result<()> {
        sqlx::query("UPDATE zv_backlog SET status = ?, sprint = COALESCE(?, sprint) WHERE id = ?")
            .bind(status)
            .bind(sprint)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn amend_backlog(&self, id: i64, detail_addendum: &str) -> Result<()> {
        sqlx::query("UPDATE zv_backlog SET detail = detail || char(10) || char(10) || ? WHERE id = ?")
            .bind(detail_addendum)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn create_sprint(&self, n: i64, goal: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO zv_sprints (n, goal, status, started_at) VALUES (?, ?, 'active', ?)
             ON CONFLICT(n) DO UPDATE SET goal = excluded.goal",
        )
        .bind(n)
        .bind(goal)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn finish_sprint(&self, n: i64, report: &str) -> Result<()> {
        sqlx::query("UPDATE zv_sprints SET status = 'done', report = ?, ended_at = ? WHERE n = ?")
            .bind(report)
            .bind(now())
            .bind(n)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn set_sprint_status(&self, n: i64, status: &str) -> Result<()> {
        sqlx::query("UPDATE zv_sprints SET status = ? WHERE n = ?").bind(status).bind(n).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn sprints(&self) -> Result<Vec<SprintSummary>> {
        let rows = sqlx::query(
            "SELECT s.*,
               (SELECT COUNT(*) FROM zv_backlog b WHERE b.sprint = s.n) AS items,
               (SELECT COUNT(*) FROM zv_backlog b WHERE b.sprint = s.n AND b.status = 'done') AS done_items,
               (SELECT COUNT(*) FROM zv_submissions c WHERE c.sprint = s.n AND c.kind = 'comment'
                  AND c.status NOT IN ('pending', 'rejected')) AS comments
             FROM zv_sprints s ORDER BY s.n",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(SprintSummary {
                    n: r.try_get("n")?,
                    goal: r.try_get("goal")?,
                    status: r.try_get("status")?,
                    items: r.try_get("items")?,
                    done: r.try_get("done_items")?,
                    comments: r.try_get("comments")?,
                    started_at: r.try_get("started_at")?,
                    ended_at: r.try_get("ended_at")?,
                })
            })
            .collect()
    }

    pub async fn sprint_report(&self, n: i64) -> Result<Option<String>> {
        let row = sqlx::query("SELECT report FROM zv_sprints WHERE n = ?").bind(n).fetch_optional(&self.pool).await?;
        Ok(row.map(|r| r.try_get("report")).transpose()?)
    }

    pub async fn add_deliverable(
        &self,
        sprint: i64,
        backlog_id: Option<i64>,
        kind: &str,
        title: &str,
        markdown: &str,
    ) -> Result<i64> {
        let done = sqlx::query(
            "INSERT INTO zv_deliverables (sprint, backlog_id, kind, title, markdown, at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(sprint)
        .bind(backlog_id)
        .bind(kind)
        .bind(title)
        .bind(markdown)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(done.last_insert_rowid())
    }

    pub async fn deliverables(&self, sprint: i64) -> Result<Vec<Deliverable>> {
        let rows = sqlx::query("SELECT * FROM zv_deliverables WHERE sprint = ? ORDER BY id")
            .bind(sprint)
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| {
                Ok(Deliverable {
                    id: r.try_get("id")?,
                    backlog_id: r.try_get("backlog_id")?,
                    kind: r.try_get("kind")?,
                    title: r.try_get("title")?,
                    markdown: r.try_get("markdown")?,
                    at: r.try_get("at")?,
                })
            })
            .collect()
    }

    // ---- submissions ----------------------------------------------------------------------------------------

    fn submission_from(r: &SqliteRow) -> Result<Submission> {
        Ok(Submission {
            id: r.try_get("id")?,
            kind: r.try_get("kind")?,
            sprint: r.try_get("sprint")?,
            title: r.try_get("title")?,
            body: r.try_get("body")?,
            author: r.try_get("author")?,
            account_id: r.try_get("account_id")?,
            status: Decision::parse(&r.try_get::<String, _>("status")?),
            reason: r.try_get("reason")?,
            reply: r.try_get("reply")?,
            backlog_id: r.try_get("backlog_id")?,
            created_at: r.try_get("created_at")?,
            decided_at: r.try_get("decided_at")?,
        })
    }

    pub async fn add_submission(
        &self,
        account: &Account,
        kind: &str,
        sprint: Option<i64>,
        title: Option<&str>,
        body: &str,
    ) -> Result<Submission> {
        let done = sqlx::query(
            "INSERT INTO zv_submissions (account_id, author, kind, sprint, title, body, status, created_at)
             VALUES (?, ?, ?, ?, ?, ?, 'pending', ?)",
        )
        .bind(&account.id)
        .bind(&account.name)
        .bind(kind)
        .bind(sprint)
        .bind(title)
        .bind(body)
        .bind(now())
        .execute(&self.pool)
        .await?;
        match self.submission(done.last_insert_rowid()).await? {
            Some(s) => Ok(s),
            None => bail!("the submission vanished after insert"),
        }
    }

    pub async fn submission(&self, id: i64) -> Result<Option<Submission>> {
        let row = sqlx::query("SELECT * FROM zv_submissions WHERE id = ?").bind(id).fetch_optional(&self.pool).await?;
        row.as_ref().map(Self::submission_from).transpose()
    }

    pub async fn decide_submission(
        &self,
        id: i64,
        status: Decision,
        reason: &str,
        reply: Option<&str>,
        backlog_id: Option<i64>,
    ) -> Result<Option<Submission>> {
        sqlx::query(
            "UPDATE zv_submissions SET status = ?, reason = ?, reply = COALESCE(?, reply),
               backlog_id = COALESCE(?, backlog_id), decided_at = ? WHERE id = ?",
        )
        .bind(status.as_str())
        .bind(reason)
        .bind(reply)
        .bind(backlog_id)
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        self.submission(id).await
    }

    pub async fn submissions_public(&self, kind: Option<&str>, sprint: Option<i64>) -> Result<Vec<Submission>> {
        let rows = sqlx::query(
            "SELECT * FROM zv_submissions WHERE status NOT IN ('pending', 'rejected')
               AND (? IS NULL OR kind = ?) AND (? IS NULL OR sprint = ?) ORDER BY id DESC LIMIT 200",
        )
        .bind(kind)
        .bind(kind)
        .bind(sprint)
        .bind(sprint)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(Self::submission_from).collect()
    }

    pub async fn submissions_of(&self, account_id: &str) -> Result<Vec<Submission>> {
        let rows = sqlx::query("SELECT * FROM zv_submissions WHERE account_id = ? ORDER BY id DESC LIMIT 200")
            .bind(account_id)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(Self::submission_from).collect()
    }

    pub async fn submissions_with_status(&self, status: Decision) -> Result<Vec<Submission>> {
        let rows = sqlx::query("SELECT * FROM zv_submissions WHERE status = ? ORDER BY id")
            .bind(status.as_str())
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(Self::submission_from).collect()
    }

    pub async fn submissions_today(&self, account_id: &str, kind: &str) -> Result<i64> {
        let since = (Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
        let row = sqlx::query(
            "SELECT COUNT(*) AS c FROM zv_submissions WHERE account_id = ? AND kind = ? AND created_at > ?",
        )
        .bind(account_id)
        .bind(kind)
        .bind(since)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get("c")?)
    }

    // ---- publish requests -----------------------------------------------------------------------------------

    fn publish_from(r: &SqliteRow) -> Result<PublishRequest> {
        Ok(PublishRequest {
            id: r.try_get("id")?,
            kind: r.try_get("kind")?,
            title: r.try_get("title")?,
            body: r.try_get("body")?,
            status: r.try_get("status")?,
            requested_at: r.try_get("requested_at")?,
            decided_at: r.try_get("decided_at")?,
        })
    }

    pub async fn add_publish_request(&self, kind: &str, title: &str, body: &str) -> Result<PublishRequest> {
        let done = sqlx::query(
            "INSERT INTO zv_publish (kind, title, body, status, requested_at) VALUES (?, ?, ?, 'held', ?)",
        )
        .bind(kind)
        .bind(title)
        .bind(body)
        .bind(now())
        .execute(&self.pool)
        .await?;
        let row = sqlx::query("SELECT * FROM zv_publish WHERE id = ?")
            .bind(done.last_insert_rowid())
            .fetch_one(&self.pool)
            .await?;
        Self::publish_from(&row)
    }

    pub async fn decide_publish(&self, id: i64, approve: bool, by: &str) -> Result<Option<PublishRequest>> {
        sqlx::query(
            "UPDATE zv_publish SET status = ?, decided_at = ?, decided_by = ? WHERE id = ? AND status = 'held'",
        )
        .bind(if approve { "approved" } else { "denied" })
        .bind(now())
        .bind(by)
        .bind(id)
        .execute(&self.pool)
        .await?;
        let row = sqlx::query("SELECT * FROM zv_publish WHERE id = ?").bind(id).fetch_optional(&self.pool).await?;
        row.as_ref().map(Self::publish_from).transpose()
    }

    pub async fn publish_requests(&self, held_only: bool) -> Result<Vec<PublishRequest>> {
        let rows = sqlx::query("SELECT * FROM zv_publish WHERE (? = 0 OR status = 'held') ORDER BY id DESC")
            .bind(i64::from(held_only))
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(Self::publish_from).collect()
    }

    // ---- feed -----------------------------------------------------------------------------------------------

    pub async fn add_feed(&self, kind: &str, title: &str, detail: Option<&str>, cost_usd: Option<f64>) -> Result<FeedItem> {
        let at = now();
        let done = sqlx::query("INSERT INTO zv_feed (at, kind, title, detail, cost_usd) VALUES (?, ?, ?, ?, ?)")
            .bind(&at)
            .bind(kind)
            .bind(title)
            .bind(detail)
            .bind(cost_usd)
            .execute(&self.pool)
            .await?;
        Ok(FeedItem {
            id: done.last_insert_rowid(),
            at,
            kind: kind.into(),
            title: title.into(),
            detail: detail.map(Into::into),
            cost_usd,
        })
    }

    pub async fn feed_after(&self, after: i64, limit: i64) -> Result<Vec<FeedItem>> {
        let rows = sqlx::query(
            "SELECT * FROM (SELECT * FROM zv_feed WHERE id > ? ORDER BY id DESC LIMIT ?) ORDER BY id",
        )
        .bind(after)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(FeedItem {
                    id: r.try_get("id")?,
                    at: r.try_get("at")?,
                    kind: r.try_get("kind")?,
                    title: r.try_get("title")?,
                    detail: r.try_get("detail")?,
                    cost_usd: r.try_get("cost_usd")?,
                })
            })
            .collect()
    }
}
