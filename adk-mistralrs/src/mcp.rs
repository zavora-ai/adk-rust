//! MCP (Model Context Protocol) servers as tools for a local model.
//!
//! A model running in mistral.rs reaches MCP tools the way any ADK-Rust model does: as
//! `adk-tool` [`McpToolset`](adk_tool::McpToolset)s on an `LlmAgent`. The agent runs every
//! call through `adk_core::authorize_tool_call`, so tool policies, confirmations, the
//! governance kill switch and audit apply to it. mistral.rs's own MCP client is not used: it
//! runs tools inside the inference engine, where none of those controls can see the call.
//!
//! [`McpClientConfig::connect`] (feature `mcp`) turns this configuration into connected
//! toolsets, one per enabled server: stdio processes and Streamable HTTP servers.
//!
//! # Example
//!
//! ```rust,no_run
//! # #[cfg(feature = "mcp")]
//! # async fn run(model: std::sync::Arc<adk_mistralrs::MistralRsModel>) -> Result<(), Box<dyn std::error::Error>> {
//! use adk_agent::LlmAgentBuilder;
//! use adk_mistralrs::{McpClientConfig, McpServerConfig};
//!
//! let config = McpClientConfig::new()
//!     .add_server(
//!         McpServerConfig::process("filesystem", "mcp-server-filesystem")
//!             .with_args(vec!["/srv/docs".to_string()])
//!             .with_allowed_tools(vec!["read_file".to_string()]),
//!     )
//!     .add_server(McpServerConfig::http("search", "https://mcp.example.com/mcp"));
//!
//! let mut agent = LlmAgentBuilder::new("assistant").model(model);
//! for toolset in config.connect().await? {
//!     agent = agent.toolset(toolset);
//! }
//! let agent = agent.build()?;
//! # let _ = agent;
//! # Ok(())
//! # }
//! ```

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use uuid::Uuid;

use crate::error::{MistralRsError, Result};

/// Supported MCP server transport sources.
///
/// Defines the different ways to connect to MCP servers, each optimized for
/// specific use cases and deployment scenarios.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum McpServerSource {
    /// Streamable HTTP MCP server.
    Http {
        /// URL of the MCP endpoint (http:// or https://)
        url: String,
        /// Timeout in seconds for each HTTP request, tool calls included; 30 seconds when unset
        #[serde(default)]
        timeout_secs: Option<u64>,
        /// Optional headers to include in requests
        #[serde(default)]
        headers: Option<HashMap<String, String>>,
    },
    /// Local process-based MCP server using stdin/stdout communication.
    ///
    /// Best for: Local tools, development servers, sandboxed environments.
    Process {
        /// Command to execute (e.g., "mcp-server-filesystem")
        command: String,
        /// Arguments to pass to the command
        #[serde(default)]
        args: Vec<String>,
        /// Optional working directory for the process
        #[serde(default)]
        work_dir: Option<String>,
        /// Optional environment variables for the process
        #[serde(default)]
        env: Option<HashMap<String, String>>,
    },
    /// WebSocket-based MCP server. `adk-tool` has no WebSocket transport, so
    /// [`McpClientConfig::connect`] rejects it.
    #[deprecated(
        since = "3.0.0",
        note = "only mistral.rs's own MCP client spoke WebSocket; use `Http` (Streamable HTTP) \
                or `Process`"
    )]
    WebSocket {
        /// WebSocket URL (ws:// or wss://)
        url: String,
        /// Optional timeout in seconds for connection establishment
        #[serde(default)]
        timeout_secs: Option<u64>,
        /// Optional headers for the WebSocket handshake
        #[serde(default)]
        headers: Option<HashMap<String, String>>,
    },
}

/// MCP servers whose tools a local model uses through an `LlmAgent`.
///
/// [`McpClientConfig::connect`] (feature `mcp`) connects the enabled servers. Tool-call
/// timeouts and concurrency are the agent's: `LlmAgentBuilder::tool_timeout` bounds every
/// call, and the agent runs calls in parallel only for tools that declare it safe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpClientConfig {
    /// List of MCP servers to connect to
    pub servers: Vec<McpServerConfig>,
    /// Not read: the toolsets from [`McpClientConfig::connect`] reach the model through the
    /// agent they are attached to.
    #[deprecated(
        since = "3.0.0",
        note = "only mistral.rs's own MCP client registered tools with the model; attach the \
                toolsets from `McpClientConfig::connect` to an `LlmAgent`"
    )]
    #[serde(default = "default_true")]
    pub auto_register_tools: bool,
    /// Not read: `LlmAgentBuilder::tool_timeout` bounds every tool call.
    #[deprecated(
        since = "3.0.0",
        note = "tool calls run on the agent's governed path; set `LlmAgentBuilder::tool_timeout`"
    )]
    #[serde(default)]
    pub tool_timeout_secs: Option<u64>,
    /// Not read: the agent decides which tool calls run concurrently.
    #[deprecated(
        since = "3.0.0",
        note = "tool calls run on the agent's governed path, which runs calls in parallel only \
                for tools that declare it safe"
    )]
    #[serde(default)]
    pub max_concurrent_calls: Option<usize>,
}

/// Configuration for an individual MCP server.
///
/// Defines connection parameters, authentication, and tool management
/// settings for a single MCP server instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerConfig {
    /// Unique identifier for this server
    #[serde(default = "generate_uuid")]
    pub id: String,
    /// Human-readable name for this server
    pub name: String,
    /// Transport-specific connection configuration
    pub source: McpServerSource,
    /// Whether this server should be activated
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Prefix added to the name of every tool from this server, as `<prefix>_<name>`
    #[serde(default)]
    pub tool_prefix: Option<String>,
    /// Names of the tools the model sees; every tool the server lists when unset
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    /// Not read by [`McpClientConfig::connect`].
    #[deprecated(
        since = "3.0.0",
        note = "not read; read resources with `McpToolset::list_resources` and `read_resource`"
    )]
    #[serde(default)]
    pub resources: Option<Vec<String>>,
    /// Bearer token sent to a Streamable HTTP server; not used for a process server
    #[serde(default)]
    pub bearer_token: Option<String>,
}

/// Information about a tool discovered from an MCP server.
#[deprecated(
    since = "3.0.0",
    note = "nothing in this crate produces it; an `McpToolset` discovers the server's tools"
)]
#[derive(Debug, Clone)]
pub struct McpToolInfo {
    /// Name of the tool as reported by the MCP server
    pub name: String,
    /// Optional human-readable description of what the tool does
    pub description: Option<String>,
    /// JSON schema describing the tool's input parameters
    pub input_schema: serde_json::Value,
    /// ID of the server this tool comes from
    pub server_id: String,
    /// Display name of the server for logging and debugging
    pub server_name: String,
}

impl Default for McpClientConfig {
    // The deprecated fields still need default values.
    #[allow(deprecated)]
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            auto_register_tools: true,
            tool_timeout_secs: None,
            max_concurrent_calls: Some(1),
        }
    }
}

impl Default for McpServerConfig {
    // The deprecated field still needs a default value.
    #[allow(deprecated)]
    fn default() -> Self {
        Self {
            id: generate_uuid(),
            name: String::new(),
            source: McpServerSource::Http { url: String::new(), timeout_secs: None, headers: None },
            enabled: true,
            tool_prefix: None,
            allowed_tools: None,
            resources: None,
            bearer_token: None,
        }
    }
}

fn generate_uuid() -> String {
    Uuid::new_v4().to_string()
}

fn default_true() -> bool {
    true
}

impl McpClientConfig {
    /// Create a new empty MCP client configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create an MCP client configuration with a single server.
    pub fn with_server(server: McpServerConfig) -> Self {
        Self { servers: vec![server], ..Default::default() }
    }

    /// Add a server to the configuration.
    pub fn add_server(mut self, server: McpServerConfig) -> Self {
        self.servers.push(server);
        self
    }

    /// Set the tool timeout in seconds. Not read.
    #[deprecated(
        since = "3.0.0",
        note = "tool calls run on the agent's governed path; set `LlmAgentBuilder::tool_timeout`"
    )]
    #[allow(deprecated)]
    pub fn with_tool_timeout(mut self, timeout_secs: u64) -> Self {
        self.tool_timeout_secs = Some(timeout_secs);
        self
    }

    /// Set the maximum number of concurrent tool calls. Not read.
    #[deprecated(
        since = "3.0.0",
        note = "tool calls run on the agent's governed path, which runs calls in parallel only \
                for tools that declare it safe"
    )]
    #[allow(deprecated)]
    pub fn with_max_concurrent_calls(mut self, max_calls: usize) -> Self {
        self.max_concurrent_calls = Some(max_calls);
        self
    }

    /// Disable automatic tool registration. Not read.
    #[deprecated(
        since = "3.0.0",
        note = "only mistral.rs's own MCP client registered tools with the model; attach the \
                toolsets from `McpClientConfig::connect` to an `LlmAgent`"
    )]
    #[allow(deprecated)]
    pub fn without_auto_register(mut self) -> Self {
        self.auto_register_tools = false;
        self
    }

    /// Load MCP configuration from a JSON file.
    ///
    /// # Arguments
    ///
    /// * `path` - Path to the JSON configuration file
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let config = McpClientConfig::from_file("mcp-config.json")?;
    /// ```
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();

        if !path.exists() {
            return Err(MistralRsError::mcp_client(
                "config",
                format!("MCP configuration file not found: {}", path.display()),
            ));
        }

        let content = std::fs::read_to_string(path).map_err(|e| {
            MistralRsError::mcp_client(
                "config",
                format!("Failed to read MCP config file '{}': {}", path.display(), e),
            )
        })?;

        serde_json::from_str(&content).map_err(|e| {
            MistralRsError::mcp_client(
                "config",
                format!("Failed to parse MCP config file '{}': {}", path.display(), e),
            )
        })
    }

    /// Validate the MCP configuration.
    ///
    /// Checks for common issues like empty server lists, invalid URLs, etc.
    pub fn validate(&self) -> Result<()> {
        if self.servers.is_empty() {
            return Err(MistralRsError::mcp_client(
                "config",
                "MCP configuration has no servers defined",
            ));
        }

        let mut seen_ids = std::collections::HashSet::new();
        for server in &self.servers {
            // Check for duplicate IDs
            if !seen_ids.insert(&server.id) {
                return Err(MistralRsError::mcp_client(
                    &server.id,
                    format!("Duplicate server ID: '{}'", server.id),
                ));
            }

            // Validate server name
            if server.name.is_empty() {
                return Err(MistralRsError::mcp_client(
                    &server.id,
                    format!("Server '{}' has empty name", server.id),
                ));
            }

            // Validate source-specific requirements
            match &server.source {
                // The deprecated variant is still validated while configurations carry it.
                #[allow(deprecated)]
                McpServerSource::Http { url, .. } | McpServerSource::WebSocket { url, .. } => {
                    if url.is_empty() {
                        return Err(MistralRsError::mcp_client(
                            &server.id,
                            format!("Server '{}' has empty URL", server.id),
                        ));
                    }
                    if !url.starts_with("http://")
                        && !url.starts_with("https://")
                        && !url.starts_with("ws://")
                        && !url.starts_with("wss://")
                    {
                        return Err(MistralRsError::mcp_client(
                            &server.id,
                            format!("Server '{}' has invalid URL scheme: {}", server.id, url),
                        ));
                    }
                }
                McpServerSource::Process { command, .. } => {
                    if command.is_empty() {
                        return Err(MistralRsError::mcp_client(
                            &server.id,
                            format!("Server '{}' has empty command", server.id),
                        ));
                    }
                }
            }
        }

        Ok(())
    }

    /// Get the number of enabled servers.
    pub fn enabled_server_count(&self) -> usize {
        self.servers.iter().filter(|s| s.enabled).count()
    }
}

impl McpServerConfig {
    /// Create a new HTTP-based MCP server configuration.
    pub fn http(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            source: McpServerSource::Http { url: url.into(), timeout_secs: None, headers: None },
            ..Default::default()
        }
    }

    /// Create a new process-based MCP server configuration.
    pub fn process(name: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            source: McpServerSource::Process {
                command: command.into(),
                args: Vec::new(),
                work_dir: None,
                env: None,
            },
            ..Default::default()
        }
    }

    /// Create a new WebSocket-based MCP server configuration, which
    /// [`McpClientConfig::connect`] rejects.
    #[deprecated(
        since = "3.0.0",
        note = "only mistral.rs's own MCP client spoke WebSocket; use `McpServerConfig::http` \
                (Streamable HTTP) or `McpServerConfig::process`"
    )]
    #[allow(deprecated)]
    pub fn websocket(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            source: McpServerSource::WebSocket {
                url: url.into(),
                timeout_secs: None,
                headers: None,
            },
            ..Default::default()
        }
    }

    /// Set the server ID.
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    /// Set the tool prefix.
    pub fn with_tool_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.tool_prefix = Some(prefix.into());
        self
    }

    /// Limit the tools the model sees to `names`.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_mistralrs::McpServerConfig;
    ///
    /// let server = McpServerConfig::http("search", "https://mcp.example.com/mcp")
    ///     .with_allowed_tools(vec!["search".to_string()]);
    /// assert_eq!(server.allowed_tools, Some(vec!["search".to_string()]));
    /// ```
    pub fn with_allowed_tools(mut self, names: Vec<String>) -> Self {
        self.allowed_tools = Some(names);
        self
    }

    /// Set the bearer token for authentication.
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }

    /// Disable this server.
    pub fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    /// Add command arguments (for process-based servers).
    pub fn with_args(mut self, args: Vec<String>) -> Self {
        if let McpServerSource::Process { args: ref mut existing_args, .. } = self.source {
            *existing_args = args;
        }
        self
    }

    /// Set the working directory (for process-based servers).
    pub fn with_work_dir(mut self, work_dir: impl Into<String>) -> Self {
        if let McpServerSource::Process { work_dir: ref mut wd, .. } = self.source {
            *wd = Some(work_dir.into());
        }
        self
    }

    /// Set environment variables (for process-based servers).
    pub fn with_env(mut self, env: HashMap<String, String>) -> Self {
        if let McpServerSource::Process { env: ref mut e, .. } = self.source {
            *e = Some(env);
        }
        self
    }

    /// Set the timeout in seconds (for HTTP/WebSocket servers).
    pub fn with_timeout(mut self, timeout_secs: u64) -> Self {
        match &mut self.source {
            // The deprecated variant keeps its setters while configurations carry it.
            #[allow(deprecated)]
            McpServerSource::Http { timeout_secs: t, .. }
            | McpServerSource::WebSocket { timeout_secs: t, .. } => {
                *t = Some(timeout_secs);
            }
            McpServerSource::Process { .. } => {}
        }
        self
    }

    /// Set custom headers (for HTTP/WebSocket servers).
    pub fn with_headers(mut self, headers: HashMap<String, String>) -> Self {
        match &mut self.source {
            // The deprecated variant keeps its setters while configurations carry it.
            #[allow(deprecated)]
            McpServerSource::Http { headers: h, .. }
            | McpServerSource::WebSocket { headers: h, .. } => {
                *h = Some(headers);
            }
            McpServerSource::Process { .. } => {}
        }
        self
    }
}

#[cfg(feature = "mcp")]
impl McpClientConfig {
    /// Connects every enabled server and returns one toolset per server, to attach to an
    /// `LlmAgent` with `LlmAgentBuilder::toolset`.
    ///
    /// | Setting | Effect |
    /// |---------|--------|
    /// | `Process` source | Starts the command with its arguments, working directory and environment, and speaks MCP over its stdio |
    /// | `Http` source | Connects over Streamable HTTP with the source's headers and timeout, and `bearer_token` as the `Authorization` header |
    /// | `name` | The toolset's name; its tools report the origin `mcp:<name>`, which policies and approvals bind to |
    /// | `allowed_tools` | The only tools the model sees |
    /// | `tool_prefix` | Tool names become `<prefix>_<name>` |
    ///
    /// Every call goes through the agent's governed tool path. `Runner::close` ends the
    /// sessions and stops the processes.
    ///
    /// # Errors
    ///
    /// Returns the [`McpClientConfig::validate`] error for an invalid configuration, and
    /// [`MistralRsError::McpClient`] naming the server when a process cannot start, a
    /// connection or handshake fails, or a server uses the WebSocket transport.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_mistralrs::{McpClientConfig, McpServerConfig};
    ///
    /// # async fn run() -> adk_mistralrs::Result<()> {
    /// let toolsets = McpClientConfig::with_server(McpServerConfig::http(
    ///     "search",
    ///     "http://127.0.0.1:8080/mcp",
    /// ))
    /// .connect()
    /// .await?;
    /// assert_eq!(toolsets.len(), 1);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect(&self) -> Result<Vec<std::sync::Arc<dyn adk_core::Toolset>>> {
        use adk_tool::mcp::rmcp::ServiceExt;
        use adk_tool::mcp::rmcp::transport::TokioChildProcess;
        use adk_tool::{McpAuth, McpHttpClientBuilder, McpToolset, PrefixedToolset};
        use std::sync::Arc;

        self.validate()?;
        let mut toolsets: Vec<Arc<dyn adk_core::Toolset>> = Vec::new();
        for server in self.servers.iter().filter(|server| server.enabled) {
            let failed = |reason: String| MistralRsError::mcp_client(&server.name, reason);
            let toolset: McpToolset = match &server.source {
                McpServerSource::Process { command, args, work_dir, env } => {
                    let mut process = tokio::process::Command::new(command);
                    process.args(args);
                    if let Some(dir) = work_dir {
                        process.current_dir(dir);
                    }
                    if let Some(env) = env {
                        process.envs(env);
                    }
                    let transport = TokioChildProcess::new(process)
                        .map_err(|e| failed(format!("cannot start '{command}': {e}")))?;
                    let client = ().serve(transport).await.map_err(|e| {
                        failed(format!("the MCP handshake with '{command}' failed: {e}"))
                    })?;
                    McpToolset::new(client)
                }
                McpServerSource::Http { url, timeout_secs, headers } => {
                    let mut builder = McpHttpClientBuilder::new(url);
                    if let Some(secs) = timeout_secs {
                        builder = builder.timeout(std::time::Duration::from_secs(*secs));
                    }
                    for (name, value) in headers.iter().flatten() {
                        builder = builder.header(name, value);
                    }
                    if let Some(token) = &server.bearer_token {
                        builder = builder.with_auth(McpAuth::bearer(token));
                    }
                    builder
                        .connect()
                        .await
                        .map_err(|e| failed(format!("cannot connect to '{url}': {e}")))?
                }
                // The deprecated variant is refused with guidance while configurations carry it.
                #[allow(deprecated)]
                McpServerSource::WebSocket { url, .. } => {
                    return Err(failed(format!(
                        "'{url}' uses WebSocket, which adk-tool does not speak; use a \
                         Streamable HTTP endpoint (McpServerSource::Http) or a stdio process"
                    )));
                }
            };
            let mut toolset = toolset.with_name(&server.name);
            if let Some(names) = &server.allowed_tools {
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                toolset = toolset.with_tools(&names);
            }
            let toolset: Arc<dyn adk_core::Toolset> = Arc::new(toolset);
            toolsets.push(match &server.tool_prefix {
                Some(prefix) => Arc::new(PrefixedToolset::new(toolset, prefix.clone())),
                None => toolset,
            });
            tracing::info!(mcp.server = %server.name, "mcp server connected as a governed toolset");
        }
        Ok(toolsets)
    }
}

#[cfg(test)]
// The tests cover the deprecated fields and constructors too.
#[allow(deprecated)]
mod tests {
    use super::*;

    #[test]
    fn test_mcp_client_config_default() {
        let config = McpClientConfig::default();
        assert!(config.servers.is_empty());
        assert!(config.auto_register_tools);
        assert!(config.tool_timeout_secs.is_none());
        assert_eq!(config.max_concurrent_calls, Some(1));
    }

    #[test]
    fn test_mcp_server_config_http() {
        let server = McpServerConfig::http("Test Server", "https://api.example.com/mcp");
        assert_eq!(server.name, "Test Server");
        assert!(server.enabled);
        assert!(matches!(server.source, McpServerSource::Http { .. }));
    }

    #[test]
    fn test_mcp_server_config_process() {
        let server = McpServerConfig::process("Filesystem", "mcp-server-filesystem")
            .with_args(vec!["--root".to_string(), "/tmp".to_string()])
            .with_tool_prefix("fs");

        assert_eq!(server.name, "Filesystem");
        assert_eq!(server.tool_prefix, Some("fs".to_string()));
        if let McpServerSource::Process { command, args, .. } = &server.source {
            assert_eq!(command, "mcp-server-filesystem");
            assert_eq!(args.len(), 2);
        } else {
            panic!("Expected Process source");
        }
    }

    #[test]
    fn test_mcp_server_config_websocket() {
        let server = McpServerConfig::websocket("Realtime", "wss://realtime.example.com/mcp")
            .with_bearer_token("secret-token")
            .with_timeout(30);

        assert_eq!(server.name, "Realtime");
        assert_eq!(server.bearer_token, Some("secret-token".to_string()));
        if let McpServerSource::WebSocket { url, timeout_secs, .. } = &server.source {
            assert_eq!(url, "wss://realtime.example.com/mcp");
            assert_eq!(*timeout_secs, Some(30));
        } else {
            panic!("Expected WebSocket source");
        }
    }

    #[test]
    fn test_mcp_client_config_builder() {
        let config = McpClientConfig::new()
            .add_server(McpServerConfig::http("Server1", "https://api1.example.com"))
            .add_server(McpServerConfig::http("Server2", "https://api2.example.com"))
            .with_tool_timeout(60)
            .with_max_concurrent_calls(5);

        assert_eq!(config.servers.len(), 2);
        assert_eq!(config.tool_timeout_secs, Some(60));
        assert_eq!(config.max_concurrent_calls, Some(5));
    }

    #[test]
    fn test_mcp_client_config_validation() {
        // Empty servers should fail
        let config = McpClientConfig::new();
        assert!(config.validate().is_err());

        // Valid config should pass
        let config =
            McpClientConfig::with_server(McpServerConfig::http("Test", "https://api.example.com"));
        assert!(config.validate().is_ok());

        // Empty URL should fail
        let config = McpClientConfig::with_server(McpServerConfig::http("Test", ""));
        assert!(config.validate().is_err());

        // Invalid URL scheme should fail
        let config =
            McpClientConfig::with_server(McpServerConfig::http("Test", "ftp://invalid.com"));
        assert!(config.validate().is_err());

        // Empty command should fail
        let config = McpClientConfig::with_server(McpServerConfig::process("Test", ""));
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_mcp_client_config_serialize() {
        let config = McpClientConfig::with_server(
            McpServerConfig::http("Test", "https://api.example.com")
                .with_id("test-server")
                .with_bearer_token("token123"),
        );

        let json = serde_json::to_string(&config).unwrap();
        let parsed: McpClientConfig = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.servers.len(), 1);
        assert_eq!(parsed.servers[0].id, "test-server");
        assert_eq!(parsed.servers[0].bearer_token, Some("token123".to_string()));
    }

    #[test]
    fn test_enabled_server_count() {
        let config = McpClientConfig::new()
            .add_server(McpServerConfig::http("Server1", "https://api1.example.com"))
            .add_server(McpServerConfig::http("Server2", "https://api2.example.com").disabled())
            .add_server(McpServerConfig::http("Server3", "https://api3.example.com"));

        assert_eq!(config.enabled_server_count(), 2);
    }
}
