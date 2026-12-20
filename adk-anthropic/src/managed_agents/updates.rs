//! Updates to agents, sessions and environments, agent versions, and environment pages.
//!
//! Update requests send only the fields set: the API keeps every field a request leaves
//! out, and clears a nullable field sent as `null`, which `with_field` sends.
//!
//! **Unverified:** the research notes name these resources but not their paths, verbs or
//! fields, so this module follows ADK's reading of the API reference and has not run against
//! the live API. Budget amounts in particular are sent as US cents in a string; check a
//! deployment's or session's budget in the Console before relying on it as a spend ceiling.

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::client::ManagedAgentsClient;
use super::types::{Agent, Environment, Session};
use crate::Result;
use crate::types::Page;

/// The `{"type": "limit"}` budget object for a ceiling in US cents.
pub(super) fn usd_budget(cents: u64) -> Value {
    json!({
        "type": "limit",
        "max_list_cost": {"amount": cents.to_string(), "currency": "USD"},
    })
}

/// Changes to a managed agent, sent by [`ManagedAgentsClient::update_agent`].
///
/// # Example
///
/// ```
/// use adk_anthropic::managed_agents::UpdateAgentParams;
///
/// let params = UpdateAgentParams::new().if_version(3).with_system("Answer in French.");
/// assert_eq!(params.as_json()["version"], 3);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct UpdateAgentParams(Map<String, Value>);

impl UpdateAgentParams {
    /// Creates an update that changes nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies the update only while the agent is at `version`; the API refuses it when the
    /// agent has moved on, so a concurrent change is not overwritten.
    pub fn if_version(self, version: u64) -> Self {
        self.with_field("version", json!(version))
    }

    /// Sets the agent's name.
    pub fn with_name(self, name: impl Into<String>) -> Self {
        self.with_field("name", Value::String(name.into()))
    }

    /// Sets the model: an ID string or a `{"id", "speed", "effort"}` object.
    pub fn with_model(self, model: impl Into<Value>) -> Self {
        self.with_field("model", model.into())
    }

    /// Sets the system prompt.
    pub fn with_system(self, system: impl Into<String>) -> Self {
        self.with_field("system", Value::String(system.into()))
    }

    /// Sets the description.
    pub fn with_description(self, description: impl Into<String>) -> Self {
        self.with_field("description", Value::String(description.into()))
    }

    /// Replaces the tools.
    pub fn with_tools(self, tools: Vec<Value>) -> Self {
        self.with_field("tools", Value::Array(tools))
    }

    /// Replaces the MCP servers.
    pub fn with_mcp_servers(self, mcp_servers: Vec<Value>) -> Self {
        self.with_field("mcp_servers", Value::Array(mcp_servers))
    }

    /// Replaces the skills.
    pub fn with_skills(self, skills: Vec<Value>) -> Self {
        self.with_field("skills", Value::Array(skills))
    }

    /// Sets the metadata.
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

/// Changes to a session, sent by [`ManagedAgentsClient::update_session`].
///
/// The agent's tools and MCP servers change only while the session is not running.
///
/// # Example
///
/// ```
/// use adk_anthropic::managed_agents::UpdateSessionParams;
///
/// let params = UpdateSessionParams::new().with_title("Order #1234").with_budget_usd_cents(2_500);
/// assert_eq!(params.as_json()["budget"]["max_list_cost"]["amount"], "2500");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct UpdateSessionParams(Map<String, Value>);

impl UpdateSessionParams {
    /// Creates an update that changes nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the title.
    pub fn with_title(self, title: impl Into<String>) -> Self {
        self.with_field("title", Value::String(title.into()))
    }

    /// Patches the metadata: a string value upserts its key, `Value::Null` deletes it.
    pub fn with_metadata(self, metadata: Map<String, Value>) -> Self {
        self.with_field("metadata", Value::Object(metadata))
    }

    /// Replaces the agent's tools for the rest of the session.
    pub fn with_agent_tools(self, tools: Vec<Value>) -> Self {
        self.with_agent_field("tools", tools)
    }

    /// Replaces the agent's MCP servers for the rest of the session.
    pub fn with_agent_mcp_servers(self, mcp_servers: Vec<Value>) -> Self {
        self.with_agent_field("mcp_servers", mcp_servers)
    }

    /// Replaces the spend ceiling of a session created with one, in US cents of list price;
    /// the shape and unit are unverified against the live API.
    pub fn with_budget_usd_cents(self, cents: u64) -> Self {
        self.with_field("budget", usd_budget(cents))
    }

    /// Removes the session's spend ceiling; a removed ceiling cannot be added back.
    pub fn without_budget(self) -> Self {
        self.with_field("budget", Value::Null)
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

    fn with_agent_field(mut self, key: &str, value: Vec<Value>) -> Self {
        let agent = self.0.entry("agent").or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(agent) = agent {
            agent.insert(key.to_string(), Value::Array(value));
        }
        self
    }
}

/// Changes to an environment, sent by [`ManagedAgentsClient::update_environment`].
///
/// An environment's `config.type` cannot change; a cloud config sent here replaces only
/// the parts it names.
///
/// # Example
///
/// ```
/// use adk_anthropic::managed_agents::UpdateEnvironmentParams;
///
/// let params = UpdateEnvironmentParams::new().with_description("Data-analysis packages.");
/// assert_eq!(params.as_json()["description"], "Data-analysis packages.");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct UpdateEnvironmentParams(Map<String, Value>);

impl UpdateEnvironmentParams {
    /// Creates an update that changes nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the name.
    pub fn with_name(self, name: impl Into<String>) -> Self {
        self.with_field("name", Value::String(name.into()))
    }

    /// Sets the description.
    pub fn with_description(self, description: impl Into<String>) -> Self {
        self.with_field("description", Value::String(description.into()))
    }

    /// Sets the configuration, such as `{"type": "cloud", "networking": {...}}`.
    pub fn with_config(self, config: Value) -> Self {
        self.with_field("config", config)
    }

    /// Patches the metadata: a `Value::Null` or empty-string value deletes its key.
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

/// Query of a page of a list: the cursor from the previous page and a page size.
#[derive(Serialize)]
struct PageQuery<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    include_archived: bool,
}

impl ManagedAgentsClient {
    /// Update a managed agent; each update creates a new version.
    ///
    /// Sends `POST /agents/{id}` with the fields set in `params`.
    ///
    /// # Errors
    ///
    /// Returns an error when the agent does not exist, when `if_version` no longer matches,
    /// or when the request fails.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_anthropic::managed_agents::{ManagedAgentsClient, UpdateAgentParams};
    ///
    /// # async fn run() -> adk_anthropic::Result<()> {
    /// let client = ManagedAgentsClient::from_env()?;
    /// let agent = client
    ///     .update_agent("agent_abc", UpdateAgentParams::new().if_version(1).with_name("Reviewer"))
    ///     .await?;
    /// println!("now at version {:?}", agent.version);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn update_agent(&self, agent_id: &str, params: UpdateAgentParams) -> Result<Agent> {
        let url = self.build_url(&format!("agents/{agent_id}"));
        self.send_json(self.client.post(&url).json(&params), "update_agent").await
    }

    /// List the versions of a managed agent, newest first.
    ///
    /// Sends `GET /agents/{id}/versions`; pass the returned `next_page` as `page` for the
    /// next page. `limit` is at most 100.
    ///
    /// # Errors
    ///
    /// Returns an error when the agent does not exist or the request fails.
    pub async fn list_agent_versions(
        &self,
        agent_id: &str,
        page: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Page<Agent>> {
        let url = self.build_url(&format!("agents/{agent_id}/versions"));
        let query = PageQuery { page, limit, include_archived: false };
        self.send_json(self.client.get(&url).query(&query), "list_agent_versions").await
    }

    /// Update a session's title, metadata, budget, or its agent's tools and MCP servers.
    ///
    /// Sends `POST /sessions/{id}` with the fields set in `params`.
    ///
    /// # Errors
    ///
    /// Returns an error when the session does not exist, when it is running and the update
    /// changes the agent, or when the request fails.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_anthropic::managed_agents::{ManagedAgentsClient, UpdateSessionParams};
    ///
    /// # async fn run() -> adk_anthropic::Result<()> {
    /// let client = ManagedAgentsClient::from_env()?;
    /// client.update_session("sesn_abc", UpdateSessionParams::new().with_title("Triage")).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn update_session(
        &self,
        session_id: &str,
        params: UpdateSessionParams,
    ) -> Result<Session> {
        let url = self.build_url(&format!("sessions/{session_id}"));
        self.send_json(self.client.post(&url).json(&params), "update_session").await
    }

    /// List environments, archived ones only when `include_archived` is set.
    ///
    /// Sends `GET /environments`; pass the returned `next_page` as `page` for the next page.
    /// `limit` is at most 1,000.
    ///
    /// # Errors
    ///
    /// Returns an error when the request fails.
    pub async fn list_environments(
        &self,
        page: Option<&str>,
        limit: Option<u32>,
        include_archived: bool,
    ) -> Result<Page<Environment>> {
        let url = self.build_url("environments");
        let query = PageQuery { page, limit, include_archived };
        self.send_json(self.client.get(&url).query(&query), "list_environments").await
    }

    /// Update an environment's name, description, configuration or metadata.
    ///
    /// Sends `POST /environments/{id}` with the fields set in `params`.
    ///
    /// # Errors
    ///
    /// Returns an error when the environment does not exist or is archived, when the update
    /// changes `config.type`, or when the request fails.
    pub async fn update_environment(
        &self,
        environment_id: &str,
        params: UpdateEnvironmentParams,
    ) -> Result<Environment> {
        let url = self.build_url(&format!("environments/{environment_id}"));
        self.send_json(self.client.post(&url).json(&params), "update_environment").await
    }
}
