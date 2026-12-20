//! The work queue of a self-hosted environment: poll, acknowledge and heartbeat.
//!
//! A worker polls for a work item, acknowledges it (`queued` to `starting`), and holds its
//! lease with heartbeats while it runs the session. Workers usually authenticate with the
//! environment key through [`ManagedAgentsClient::from_bearer_token`].
//!
//! **Unverified:** the paths, the `Anthropic-Worker-ID` header, [`NO_HEARTBEAT`] and the
//! [`WorkItem`] fields follow ADK's reading of the API reference and have not run against
//! the live API.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::client::{ManagedAgentsClient, handle_response};
use crate::{Error, Result};

/// The `expected_last_heartbeat` value that claims a lease no worker holds yet.
pub const NO_HEARTBEAT: &str = "NO_HEARTBEAT";

/// A unit of work in a self-hosted environment's queue.
///
/// `secret` is never serialized, and the `Debug` output redacts it along with every `extra`
/// field whose name suggests a credential, so a logged or queued item carries no credential.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WorkItem {
    /// The work item's ID.
    pub id: String,
    /// `queued`, `starting`, `active`, `stopping` or `stopped`.
    pub state: String,
    /// The environment whose queue holds it.
    #[serde(default)]
    pub environment_id: String,
    /// What to run: `{"type": "session", "id": "sesn_..."}`.
    #[serde(default)]
    pub data: Value,
    /// Metadata, such as the session's.
    #[serde(default)]
    pub metadata: Map<String, Value>,
    /// The credential the worker runs the item with; set only on a polled item, and never
    /// serialized.
    #[serde(default, skip_serializing)]
    pub secret: Option<String>,
    /// When the item was queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// When a worker acknowledged it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at: Option<String>,
    /// When it started running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// The latest heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_heartbeat_at: Option<String>,
    /// When a stop was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_requested_at: Option<String>,
    /// When it stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<String>,
    /// Fields this type does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl WorkItem {
    /// The session to run, when the item is a session.
    pub fn session_id(&self) -> Option<&str> {
        if self.data.get("type")?.as_str()? != "session" {
            return None;
        }
        self.data.get("id")?.as_str()
    }
}

impl std::fmt::Debug for WorkItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkItem")
            .field("id", &self.id)
            .field("state", &self.state)
            .field("environment_id", &self.environment_id)
            .field("data", &self.data)
            .field("metadata", &self.metadata)
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .field("created_at", &self.created_at)
            .field("acknowledged_at", &self.acknowledged_at)
            .field("started_at", &self.started_at)
            .field("latest_heartbeat_at", &self.latest_heartbeat_at)
            .field("stop_requested_at", &self.stop_requested_at)
            .field("stopped_at", &self.stopped_at)
            .field("extra", &RedactedExtra(&self.extra))
            .finish()
    }
}

/// `extra`, with the value of each credential-like field redacted.
struct RedactedExtra<'a>(&'a Map<String, Value>);

impl std::fmt::Debug for RedactedExtra<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const CREDENTIAL: [&str; 6] = ["secret", "token", "key", "password", "credential", "auth"];
        let mut map = f.debug_map();
        for (name, value) in self.0 {
            let lower = name.to_ascii_lowercase();
            if CREDENTIAL.iter().any(|word| lower.contains(word)) {
                map.entry(name, &"[REDACTED]");
            } else {
                map.entry(name, value);
            }
        }
        map.finish()
    }
}

/// Options of [`ManagedAgentsClient::poll_work`].
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct PollWorkParams {
    /// How long to wait for work, in milliseconds; `None` returns at once. The API's range
    /// is unverified, so the client sends any value.
    pub block_ms: Option<u32>,
    /// Hand out unacknowledged items older than this again; the API's default is 5,000.
    pub reclaim_older_than_ms: Option<u64>,
    /// The polling worker's ID, sent as `Anthropic-Worker-ID` for queue metrics.
    pub worker_id: Option<String>,
}

impl PollWorkParams {
    /// A poll that returns at once.
    pub fn new() -> Self {
        Self::default()
    }

    /// Waits up to `block_ms` milliseconds for work to arrive.
    pub fn with_block_ms(mut self, block_ms: u32) -> Self {
        self.block_ms = Some(block_ms);
        self
    }

    /// Reclaims unacknowledged items older than `milliseconds`.
    pub fn with_reclaim_older_than_ms(mut self, milliseconds: u64) -> Self {
        self.reclaim_older_than_ms = Some(milliseconds);
        self
    }

    /// Names the polling worker.
    pub fn with_worker_id(mut self, worker_id: impl Into<String>) -> Self {
        self.worker_id = Some(worker_id.into());
        self
    }
}

/// The answer to a heartbeat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WorkHeartbeat {
    /// The recorded heartbeat, to echo as `expected_last_heartbeat` next time; empty when
    /// none is recorded.
    #[serde(default)]
    pub last_heartbeat: String,
    /// Whether the lease was extended.
    #[serde(default)]
    pub lease_extended: bool,
    /// The item's state; `stopping` asks the worker to wind the session down.
    #[serde(default)]
    pub state: String,
    /// The lease length applied, in seconds.
    #[serde(default)]
    pub ttl_seconds: f64,
    /// Fields this type does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Serialize)]
struct PollQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    block_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reclaim_older_than_ms: Option<u64>,
}

#[derive(Serialize)]
struct HeartbeatQuery<'a> {
    expected_last_heartbeat: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    desired_ttl_seconds: Option<u64>,
}

impl ManagedAgentsClient {
    /// Poll an environment's queue for a work item.
    ///
    /// Sends `GET /environments/{id}/work/poll`. Returns `None` when no work is queued.
    ///
    /// # Errors
    ///
    /// Returns an error when the request fails.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_anthropic::managed_agents::{ManagedAgentsClient, NO_HEARTBEAT, PollWorkParams};
    ///
    /// # async fn run(environment_key: String) -> adk_anthropic::Result<()> {
    /// let worker = ManagedAgentsClient::from_bearer_token(environment_key)?;
    /// let params = PollWorkParams::new().with_block_ms(900).with_worker_id("worker-1");
    /// if let Some(item) = worker.poll_work("env_abc", &params).await? {
    ///     worker.ack_work("env_abc", &item.id).await?;
    ///     let beat = worker.heartbeat_work("env_abc", &item.id, NO_HEARTBEAT, Some(60)).await?;
    ///     println!("lease held for {}s", beat.ttl_seconds);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn poll_work(
        &self,
        environment_id: &str,
        params: &PollWorkParams,
    ) -> Result<Option<WorkItem>> {
        let url = self.build_url(&format!("environments/{environment_id}/work/poll"));
        let query = PollQuery {
            block_ms: params.block_ms,
            reclaim_older_than_ms: params.reclaim_older_than_ms,
        };
        let mut request =
            self.client.get(&url).headers((*self.cached_headers).clone()).query(&query);
        if let Some(worker_id) = &params.worker_id {
            request = request.header("Anthropic-Worker-ID", worker_id);
        }
        let response = request.send().await.map_err(|e| {
            Error::connection(format!("failed to send poll_work request: {e}"), None)
        })?;
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(None);
        }
        let item: Value = handle_response(response).await?;
        if item.is_null() {
            return Ok(None);
        }
        serde_json::from_value(item).map(Some).map_err(|e| Error::Serialization {
            message: format!("failed to deserialize work item: {e}"),
            source: None,
        })
    }

    /// Acknowledge a polled work item, moving it from `queued` to `starting` and out of the
    /// queue.
    ///
    /// Sends `POST /environments/{id}/work/{work_id}/ack`.
    ///
    /// # Errors
    ///
    /// Returns an error when the item does not exist or the request fails.
    pub async fn ack_work(&self, environment_id: &str, work_id: &str) -> Result<WorkItem> {
        let url = self.build_url(&format!("environments/{environment_id}/work/{work_id}/ack"));
        self.send_json(self.client.post(&url), "ack_work").await
    }

    /// Record a heartbeat that holds a work item's lease.
    ///
    /// Sends `POST /environments/{id}/work/{work_id}/heartbeat`. Pass [`NO_HEARTBEAT`] as
    /// `expected_last_heartbeat` to claim the lease, then the `last_heartbeat` of the
    /// previous answer.
    ///
    /// # Errors
    ///
    /// Returns an error with status 412 when `expected_last_heartbeat` does not match, so
    /// another worker may hold the lease, and an error when the request fails.
    pub async fn heartbeat_work(
        &self,
        environment_id: &str,
        work_id: &str,
        expected_last_heartbeat: &str,
        desired_ttl_seconds: Option<u64>,
    ) -> Result<WorkHeartbeat> {
        let url =
            self.build_url(&format!("environments/{environment_id}/work/{work_id}/heartbeat"));
        let query = HeartbeatQuery { expected_last_heartbeat, desired_ttl_seconds };
        self.send_json(self.client.post(&url).query(&query), "heartbeat_work").await
    }

    /// Retrieve a work item. Sends `GET /environments/{id}/work/{work_id}`.
    ///
    /// Takes an API key; the API refuses the environment key here.
    ///
    /// # Errors
    ///
    /// Returns an error when the item does not exist or the request fails.
    pub async fn get_work(&self, environment_id: &str, work_id: &str) -> Result<WorkItem> {
        let url = self.build_url(&format!("environments/{environment_id}/work/{work_id}"));
        self.send_json(self.client.get(&url), "get_work").await
    }
}
