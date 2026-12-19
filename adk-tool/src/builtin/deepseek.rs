use adk_core::{Result, Tool, ToolContext, ToolEffect};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

/// DeepSeek's server-side web search, declared on its Responses endpoint as
/// `{"type": "web_search"}` (spec 3.1 §7.20).
///
/// DeepSeek runs the search with `deepseek-v4-pro`, adds the results to the context and
/// continues the response; `deepseek-flash` ignores the tool. DeepSeek documents no options
/// for it — no domain allowlist, location or context size — so the declaration carries none
/// (<https://api-docs.deepseek.com/guides/responses_api>). On Chat Completions,
/// `deepseek-flash` takes DeepSeek's hosted web tools instead: [`DeepSeekHostedWebTool`].
///
/// Declare it to an `adk_model::openai::OpenAIResponsesClient` whose base URL is
/// `https://api.deepseek.com`; the client reports
/// [`NativeWebSearchTool::DeepSeekWebSearch`](adk_core::NativeWebSearchTool::DeepSeekWebSearch)
/// from `Llm::native_web_search` for `deepseek-v4-pro`.
///
/// # Example
///
/// ```
/// use adk_core::Tool;
/// use adk_tool::DeepSeekWebSearchTool;
///
/// let tool = DeepSeekWebSearchTool::new();
/// assert!(tool.is_builtin());
/// assert_eq!(tool.declaration()["x-adk-openai-tool"], serde_json::json!({ "type": "web_search" }));
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct DeepSeekWebSearchTool;

impl DeepSeekWebSearchTool {
    /// Creates the tool.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for DeepSeekWebSearchTool {
    fn name(&self) -> &str {
        "deepseek_web_search"
    }

    fn description(&self) -> &str {
        "Searches the web for current information (DeepSeek server-side)."
    }

    fn is_builtin(&self) -> bool {
        true
    }

    // Runs on the provider; a policy sees this effect before the tool is attached.
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    fn declaration(&self) -> Value {
        json!({
            "name": self.name(),
            "description": self.description(),
            "x-adk-openai-tool": { "type": "web_search" },
        })
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        Err(adk_core::AdkError::tool("DeepSeek web search is handled by DeepSeek's Responses API"))
    }
}

/// Which of DeepSeek's hosted web tools a [`DeepSeekHostedWebTool`] declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum HostedWebKind {
    WebSearch,
    ReadUrl,
}

/// One of DeepSeek's hosted web tools on Chat Completions, which `deepseek-flash` runs on
/// DeepSeek's side (spec 3.8 §7.9): `deepseek_web_search` searches the web (a deeper search
/// of up to about 20 steps with thinking on), and `deepseek_read_url` reads the first ten
/// distinct URLs of the last user message.
///
/// Declare it to an `adk_model::deepseek::DeepSeekClient` serving `deepseek-flash`; the client
/// sends `{"type": "deepseek_web_search"}` or `{"type": "deepseek_read_url"}`, keeps the steps
/// the model took (`server_tool_calls`, each read page's `signature` included) in history so
/// the next request sends them back unchanged, and returns the `url_citation` annotations as
/// the response's citations. DeepSeek documents no options for either tool: a domain list or a
/// location returns HTTP 400. The searches are not billed per call; their tokens are.
///
/// This is a different tool from [`DeepSeekWebSearchTool`], which declares the Responses
/// endpoint's `web_search` for `deepseek-v4-pro`, although both are named
/// `deepseek_web_search` (<https://api-docs.deepseek.com/guides/web_tools>).
///
/// # Example
///
/// ```
/// use adk_core::Tool;
/// use adk_tool::DeepSeekHostedWebTool;
///
/// let search = DeepSeekHostedWebTool::web_search();
/// let read = DeepSeekHostedWebTool::read_url();
/// assert!(search.is_builtin());
/// assert_eq!(read.name(), "deepseek_read_url");
/// assert_eq!(
///     search.declaration()["x-adk-deepseek-tool"],
///     serde_json::json!({ "type": "deepseek_web_search" })
/// );
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeepSeekHostedWebTool {
    kind: HostedWebKind,
}

impl DeepSeekHostedWebTool {
    /// The hosted `deepseek_web_search` tool.
    pub fn web_search() -> Self {
        Self { kind: HostedWebKind::WebSearch }
    }

    /// The hosted `deepseek_read_url` tool.
    pub fn read_url() -> Self {
        Self { kind: HostedWebKind::ReadUrl }
    }
}

#[async_trait]
impl Tool for DeepSeekHostedWebTool {
    fn name(&self) -> &str {
        match self.kind {
            HostedWebKind::WebSearch => "deepseek_web_search",
            HostedWebKind::ReadUrl => "deepseek_read_url",
        }
    }

    fn description(&self) -> &str {
        match self.kind {
            HostedWebKind::WebSearch => {
                "Searches the web for current information (DeepSeek hosted tool)."
            }
            HostedWebKind::ReadUrl => {
                "Reads the web pages the user's message links to (DeepSeek hosted tool)."
            }
        }
    }

    fn is_builtin(&self) -> bool {
        true
    }

    // Runs on the provider; a policy sees this effect before the tool is attached.
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    fn declaration(&self) -> Value {
        json!({
            "name": self.name(),
            "description": self.description(),
            "x-adk-deepseek-tool": { "type": self.name() },
        })
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        Err(adk_core::AdkError::tool(format!(
            "{} runs on DeepSeek's side; declare it to a DeepSeekClient serving deepseek-flash",
            self.name()
        )))
    }
}
