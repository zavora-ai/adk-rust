//! Deployments and their runs.
//!
//! A deployment binds an agent to an environment, credentials, initial events and an
//! optional cron schedule. Each scheduled or manual fire records a [`DeploymentRun`], which
//! carries the session it created or the error that stopped it.
//!
//! **Unverified:** the research notes name these resources but not their paths, verbs or
//! fields, so this module follows ADK's reading of the API reference and has not run against
//! the live API. Budget amounts in particular are sent as US cents in a string; check a
//! deployment's or session's budget in the Console before relying on it as a spend ceiling.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::client::ManagedAgentsClient;
use super::updates::usd_budget;
use crate::Result;
use crate::types::Page;

/// A reference to an agent at a version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AgentReference {
    /// The agent's ID.
    pub id: String,
    /// The agent's version; the API resolves it on every deployment and run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
}

/// A recurring cron schedule of a deployment.
///
/// # Example
///
/// ```
/// use adk_anthropic::managed_agents::DeploymentSchedule;
///
/// let schedule = DeploymentSchedule::cron("0 9 * * 1-5", "America/Los_Angeles");
/// assert_eq!(
///     serde_json::to_value(&schedule).unwrap(),
///     serde_json::json!({
///         "type": "cron",
///         "expression": "0 9 * * 1-5",
///         "timezone": "America/Los_Angeles",
///     })
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DeploymentSchedule {
    /// The schedule kind: `cron`.
    #[serde(rename = "type")]
    pub schedule_type: String,
    /// A five-field POSIX cron expression.
    pub expression: String,
    /// The IANA time zone the expression is read in.
    pub timezone: String,
    /// When the latest scheduled run started; set by the API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    /// Up to five upcoming fire times; set by the API.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upcoming_runs_at: Vec<String>,
}

impl DeploymentSchedule {
    /// A cron schedule, such as `0 9 * * 1-5` (weekdays at 09:00) in `UTC`.
    pub fn cron(expression: impl Into<String>, timezone: impl Into<String>) -> Self {
        Self {
            schedule_type: "cron".to_string(),
            expression: expression.into(),
            timezone: timezone.into(),
            last_run_at: None,
            upcoming_runs_at: Vec::new(),
        }
    }
}

/// A deployment, as the API returns it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Deployment {
    /// The deployment's ID.
    pub id: String,
    /// The name.
    pub name: String,
    /// The agent it runs, at a resolved version.
    pub agent: AgentReference,
    /// The environment its sessions run in.
    pub environment_id: String,
    /// `active` or `paused`; an archived deployment reports `active` with `archived_at` set.
    #[serde(default)]
    pub status: String,
    /// Why the deployment is paused, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_reason: Option<Value>,
    /// The schedule; `None` means manual runs only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<DeploymentSchedule>,
    /// The description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The events each new session receives first.
    #[serde(default)]
    pub initial_events: Vec<Value>,
    /// Whether sessions run tool calls asynchronously: `{"type": "enabled" | "disabled"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub async_tools: Option<Value>,
    /// The spend ceiling stamped on each session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<Value>,
    /// Vaults whose credentials sessions use.
    #[serde(default)]
    pub vault_ids: Vec<String>,
    /// Resources mounted in each session.
    #[serde(default)]
    pub resources: Vec<Value>,
    /// Metadata.
    #[serde(default)]
    pub metadata: Map<String, Value>,
    /// When the deployment was archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    /// When the deployment was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// When the deployment last changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Fields this type does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The body of [`ManagedAgentsClient::create_deployment`] or
/// [`ManagedAgentsClient::update_deployment`].
///
/// [`DeploymentParams::new`] sets the four fields a new deployment needs;
/// [`DeploymentParams::changes`] sets none, for an update that sends only what it names.
///
/// # Example
///
/// ```
/// use adk_anthropic::managed_agents::{DeploymentParams, DeploymentSchedule};
///
/// let params = DeploymentParams::new(
///     "Daily order report",
///     "agent_abc",
///     "env_abc",
///     "Compile yesterday's orders into report.md.",
/// )
/// .with_schedule(DeploymentSchedule::cron("0 9 * * 1-5", "UTC"))
/// .with_budget_usd_cents(2_500);
/// assert_eq!(params.as_json()["initial_events"][0]["type"], "user.message");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct DeploymentParams(Map<String, Value>);

impl DeploymentParams {
    /// A new deployment of the latest version of `agent_id` whose sessions start with
    /// `message`.
    pub fn new(
        name: impl Into<String>,
        agent_id: impl Into<String>,
        environment_id: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::changes()
            .with_name(name)
            .with_agent(agent_id)
            .with_environment_id(environment_id)
            .with_initial_events(vec![json!({
                "type": "user.message",
                "content": [{"type": "text", "text": message.into()}],
            })])
    }

    /// An update that changes nothing until fields are set.
    pub fn changes() -> Self {
        Self::default()
    }

    /// Sets the name.
    pub fn with_name(self, name: impl Into<String>) -> Self {
        self.with_field("name", Value::String(name.into()))
    }

    /// Runs the latest version of `agent_id`, re-pinned on each update.
    pub fn with_agent(self, agent_id: impl Into<String>) -> Self {
        self.with_field("agent", Value::String(agent_id.into()))
    }

    /// Runs `version` of `agent_id`.
    pub fn with_agent_version(self, agent_id: impl Into<String>, version: u64) -> Self {
        self.with_field(
            "agent",
            json!({"type": "agent", "id": agent_id.into(), "version": version}),
        )
    }

    /// Sets the environment sessions run in.
    pub fn with_environment_id(self, environment_id: impl Into<String>) -> Self {
        self.with_field("environment_id", Value::String(environment_id.into()))
    }

    /// Replaces the initial events: 1 to 50 `user.message`, `user.define_outcome` or
    /// `system.message` events.
    pub fn with_initial_events(self, events: Vec<Value>) -> Self {
        self.with_field("initial_events", Value::Array(events))
    }

    /// Sets the description.
    pub fn with_description(self, description: impl Into<String>) -> Self {
        self.with_field("description", Value::String(description.into()))
    }

    /// Sets the schedule.
    pub fn with_schedule(self, schedule: DeploymentSchedule) -> Self {
        let schedule = json!({
            "type": schedule.schedule_type,
            "expression": schedule.expression,
            "timezone": schedule.timezone,
        });
        self.with_field("schedule", schedule)
    }

    /// Removes the schedule, leaving manual runs only.
    pub fn without_schedule(self) -> Self {
        self.with_field("schedule", Value::Null)
    }

    /// Lets the agent keep working while its tool calls run; the API refuses `true` when a
    /// model the agent can use has no async tools.
    pub fn with_async_tools(self, enabled: bool) -> Self {
        let kind = if enabled { "enabled" } else { "disabled" };
        self.with_field("async_tools", json!({"type": kind}))
    }

    /// Caps each session at `cents` US cents of list price, sent as
    /// `budget.max_list_cost {amount: "<cents>", currency: "usd"}`; the shape and unit are
    /// unverified against the live API.
    pub fn with_budget_usd_cents(self, cents: u64) -> Self {
        self.with_field("budget", usd_budget(cents))
    }

    /// Removes the spend ceiling of later sessions.
    pub fn without_budget(self) -> Self {
        self.with_field("budget", Value::Null)
    }

    /// Replaces the vaults whose credentials sessions use.
    pub fn with_vault_ids(self, vault_ids: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let ids = vault_ids.into_iter().map(|id| Value::String(id.into())).collect();
        self.with_field("vault_ids", Value::Array(ids))
    }

    /// Replaces the resources mounted in each session.
    pub fn with_resources(self, resources: Vec<Value>) -> Self {
        self.with_field("resources", Value::Array(resources))
    }

    /// Sets the metadata; on update a `Value::Null` value deletes its key.
    pub fn with_metadata(self, metadata: Map<String, Value>) -> Self {
        self.with_field("metadata", Value::Object(metadata))
    }

    /// Sets any field; `Value::Null` clears a nullable one.
    pub fn with_field(mut self, key: impl Into<String>, value: Value) -> Self {
        self.0.insert(key.into(), value);
        self
    }

    /// The request body.
    pub fn as_json(&self) -> &Map<String, Value> {
        &self.0
    }
}

/// Filters of [`ManagedAgentsClient::list_deployments`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ListDeploymentsParams {
    /// Only deployments of this agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Only `active` or only `paused` deployments; not combined with `include_archived`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Archived deployments too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_archived: Option<bool>,
    /// Page size, at most 100.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next_page` cursor of the previous page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
}

impl ListDeploymentsParams {
    /// Lists every unarchived deployment.
    pub fn new() -> Self {
        Self::default()
    }

    /// Only deployments of `agent_id`.
    pub fn with_agent_id(mut self, agent_id: impl Into<String>) -> Self {
        self.agent_id = Some(agent_id.into());
        self
    }

    /// Only deployments in `status`, `active` or `paused`.
    pub fn with_status(mut self, status: impl Into<String>) -> Self {
        self.status = Some(status.into());
        self
    }

    /// Archived deployments too.
    pub fn including_archived(mut self) -> Self {
        self.include_archived = Some(true);
        self
    }

    /// Sets the page size.
    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Continues from a `next_page` cursor.
    pub fn with_page(mut self, page: impl Into<String>) -> Self {
        self.page = Some(page.into());
        self
    }
}

/// Why a deployment run created no session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DeploymentRunError {
    /// The error type, such as `environment_archived_error` or `session_rate_limited_error`.
    #[serde(rename = "type")]
    pub error_type: String,
    /// A readable description.
    #[serde(default)]
    pub message: String,
}

/// One fire of a deployment: the session it created, or the error that stopped it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DeploymentRun {
    /// The run's ID (`drun_...`).
    pub id: String,
    /// The deployment that fired.
    pub deployment_id: String,
    /// The agent at fire time.
    pub agent: AgentReference,
    /// The session the run created; exactly one of `session_id` and `error` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Why the run created no session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<DeploymentRunError>,
    /// What fired the run: `{"type": "schedule", "scheduled_at"}` or `{"type": "manual"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_context: Option<Value>,
    /// When the run was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// Fields this type does not name.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Filters of [`ManagedAgentsClient::list_deployment_runs`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ListDeploymentRunsParams {
    /// Only runs of this deployment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployment_id: Option<String>,
    /// `true` for failed runs only, `false` for runs that created a session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_error: Option<bool>,
    /// Only runs fired by `schedule` or `manual`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_type: Option<String>,
    /// Page size, at most 1,000.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next_page` cursor of the previous page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
}

impl ListDeploymentRunsParams {
    /// Lists every run in the workspace.
    pub fn new() -> Self {
        Self::default()
    }

    /// Only runs of `deployment_id`.
    pub fn for_deployment(mut self, deployment_id: impl Into<String>) -> Self {
        self.deployment_id = Some(deployment_id.into());
        self
    }

    /// Only failed runs (`true`) or only runs that created a session (`false`).
    pub fn with_has_error(mut self, has_error: bool) -> Self {
        self.has_error = Some(has_error);
        self
    }

    /// Only runs fired by `schedule` or `manual`.
    pub fn with_trigger_type(mut self, trigger_type: impl Into<String>) -> Self {
        self.trigger_type = Some(trigger_type.into());
        self
    }

    /// Sets the page size.
    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Continues from a `next_page` cursor.
    pub fn with_page(mut self, page: impl Into<String>) -> Self {
        self.page = Some(page.into());
        self
    }
}

impl ManagedAgentsClient {
    /// Create a deployment.
    ///
    /// Sends `POST /deployments`.
    ///
    /// # Errors
    ///
    /// Returns an error when the agent or environment does not exist or is archived, when a
    /// field is invalid, or when the request fails.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_anthropic::managed_agents::{DeploymentParams, DeploymentSchedule, ManagedAgentsClient};
    ///
    /// # async fn run() -> adk_anthropic::Result<()> {
    /// let client = ManagedAgentsClient::from_env()?;
    /// let deployment = client
    ///     .create_deployment(
    ///         &DeploymentParams::new("Daily report", "agent_abc", "env_abc", "Write report.md.")
    ///             .with_schedule(DeploymentSchedule::cron("0 9 * * 1-5", "UTC")),
    ///     )
    ///     .await?;
    /// let run = client.run_deployment(&deployment.id).await?;
    /// println!("session {:?}", run.session_id);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_deployment(&self, params: &DeploymentParams) -> Result<Deployment> {
        let url = self.build_url("deployments");
        self.send_json(self.client.post(&url).json(params), "create_deployment").await
    }

    /// Retrieve a deployment. Sends `GET /deployments/{id}`.
    ///
    /// # Errors
    ///
    /// Returns an error when the deployment does not exist or the request fails.
    pub async fn get_deployment(&self, deployment_id: &str) -> Result<Deployment> {
        let url = self.build_url(&format!("deployments/{deployment_id}"));
        self.send_json(self.client.get(&url), "get_deployment").await
    }

    /// List deployments. Sends `GET /deployments`.
    ///
    /// # Errors
    ///
    /// Returns an error when the request fails.
    pub async fn list_deployments(
        &self,
        params: &ListDeploymentsParams,
    ) -> Result<Page<Deployment>> {
        let url = self.build_url("deployments");
        self.send_json(self.client.get(&url).query(params), "list_deployments").await
    }

    /// Update a deployment with the fields set in `params`; changes apply from the next run.
    ///
    /// Sends `POST /deployments/{id}`.
    ///
    /// # Errors
    ///
    /// Returns an error when the deployment does not exist, when a field is invalid, or when
    /// the request fails.
    pub async fn update_deployment(
        &self,
        deployment_id: &str,
        params: &DeploymentParams,
    ) -> Result<Deployment> {
        let url = self.build_url(&format!("deployments/{deployment_id}"));
        self.send_json(self.client.post(&url).json(params), "update_deployment").await
    }

    /// Pause a deployment's schedule; manual runs still work.
    ///
    /// Sends `POST /deployments/{id}/pause`.
    ///
    /// # Errors
    ///
    /// Returns an error when the deployment does not exist or the request fails.
    pub async fn pause_deployment(&self, deployment_id: &str) -> Result<Deployment> {
        let url = self.build_url(&format!("deployments/{deployment_id}/pause"));
        self.send_json(self.client.post(&url), "pause_deployment").await
    }

    /// Resume a paused deployment's schedule.
    ///
    /// Sends `POST /deployments/{id}/unpause`.
    ///
    /// # Errors
    ///
    /// Returns an error when the deployment does not exist or the request fails.
    pub async fn unpause_deployment(&self, deployment_id: &str) -> Result<Deployment> {
        let url = self.build_url(&format!("deployments/{deployment_id}/unpause"));
        self.send_json(self.client.post(&url), "unpause_deployment").await
    }

    /// Archive a deployment; it stops firing and keeps its runs.
    ///
    /// Sends `POST /deployments/{id}/archive`.
    ///
    /// # Errors
    ///
    /// Returns an error when the deployment does not exist or the request fails.
    pub async fn archive_deployment(&self, deployment_id: &str) -> Result<Deployment> {
        let url = self.build_url(&format!("deployments/{deployment_id}/archive"));
        self.send_json(self.client.post(&url), "archive_deployment").await
    }

    /// Fire a deployment now, paused or not, and return the run it recorded.
    ///
    /// Sends `POST /deployments/{id}/run`.
    ///
    /// # Errors
    ///
    /// Returns an error when the deployment does not exist or the request fails. A run that
    /// could not create its session is returned with `error` set, not as an `Err`.
    pub async fn run_deployment(&self, deployment_id: &str) -> Result<DeploymentRun> {
        let url = self.build_url(&format!("deployments/{deployment_id}/run"));
        self.send_json(self.client.post(&url), "run_deployment").await
    }

    /// List deployment runs. Sends `GET /deployment_runs`.
    ///
    /// # Errors
    ///
    /// Returns an error when the request fails.
    pub async fn list_deployment_runs(
        &self,
        params: &ListDeploymentRunsParams,
    ) -> Result<Page<DeploymentRun>> {
        let url = self.build_url("deployment_runs");
        self.send_json(self.client.get(&url).query(params), "list_deployment_runs").await
    }

    /// Retrieve a deployment run. Sends `GET /deployment_runs/{id}`.
    ///
    /// # Errors
    ///
    /// Returns an error when the run does not exist or the request fails.
    pub async fn get_deployment_run(&self, run_id: &str) -> Result<DeploymentRun> {
        let url = self.build_url(&format!("deployment_runs/{run_id}"));
        self.send_json(self.client.get(&url), "get_deployment_run").await
    }
}
