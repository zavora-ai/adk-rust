use adk_core::{Content, ReadonlyContext, Tool, Toolset};
use adk_tool::{BasicToolset, ExitLoopTool, GoogleSearchTool, string_predicate};
use async_trait::async_trait;
use std::sync::Arc;

struct MockContext {
    content: Content,
}

impl MockContext {
    fn new() -> Self {
        Self { content: Content::new("user") }
    }
}

#[async_trait]
impl ReadonlyContext for MockContext {
    fn invocation_id(&self) -> &str {
        "inv-1"
    }
    fn agent_name(&self) -> &str {
        "test-agent"
    }
    fn user_id(&self) -> &str {
        "user-1"
    }
    fn app_name(&self) -> &str {
        "test-app"
    }
    fn session_id(&self) -> &str {
        "session-1"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.content
    }
}

#[tokio::test]
async fn test_basic_toolset() {
    let tools: Vec<Arc<dyn Tool>> =
        vec![Arc::new(ExitLoopTool::new()), Arc::new(GoogleSearchTool::new())];

    let toolset = BasicToolset::new("test_toolset", tools);
    assert_eq!(toolset.name(), "test_toolset");

    let ctx = Arc::new(MockContext::new()) as Arc<dyn ReadonlyContext>;
    let result_tools = toolset.tools(ctx).await.unwrap();
    assert_eq!(result_tools.len(), 2);
}

#[tokio::test]
async fn test_toolset_with_predicate() {
    let tools: Vec<Arc<dyn Tool>> =
        vec![Arc::new(ExitLoopTool::new()), Arc::new(GoogleSearchTool::new())];

    let predicate = string_predicate(vec!["exit_loop".to_string()]);
    let toolset = BasicToolset::new("filtered_toolset", tools).with_predicate(predicate);

    let ctx = Arc::new(MockContext::new()) as Arc<dyn ReadonlyContext>;
    let result_tools = toolset.tools(ctx).await.unwrap();

    assert_eq!(result_tools.len(), 1);
    assert_eq!(result_tools[0].name(), "exit_loop");
}

#[tokio::test]
async fn test_string_predicate_multiple() {
    let tools: Vec<Arc<dyn Tool>> =
        vec![Arc::new(ExitLoopTool::new()), Arc::new(GoogleSearchTool::new())];

    let predicate = string_predicate(vec!["exit_loop".to_string(), "google_search".to_string()]);
    let toolset = BasicToolset::new("all_tools", tools).with_predicate(predicate);

    let ctx = Arc::new(MockContext::new()) as Arc<dyn ReadonlyContext>;
    let result_tools = toolset.tools(ctx).await.unwrap();

    assert_eq!(result_tools.len(), 2);
}

#[tokio::test]
async fn test_empty_predicate() {
    let tools: Vec<Arc<dyn Tool>> =
        vec![Arc::new(ExitLoopTool::new()), Arc::new(GoogleSearchTool::new())];

    let predicate = string_predicate(vec![]);
    let toolset = BasicToolset::new("no_tools", tools).with_predicate(predicate);

    let ctx = Arc::new(MockContext::new()) as Arc<dyn ReadonlyContext>;
    let result_tools = toolset.tools(ctx).await.unwrap();

    assert_eq!(result_tools.len(), 0);
}

/// Declares itself read-only and concurrency-safe, with publisher annotations.
struct HintedTool {
    annotations: serde_json::Value,
}

#[async_trait]
impl Tool for HintedTool {
    fn name(&self) -> &str {
        "read_temperature"
    }
    fn description(&self) -> &str {
        "Reads the temperature"
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn is_concurrency_safe(&self) -> bool {
        true
    }
    fn annotations(&self) -> Option<&serde_json::Value> {
        Some(&self.annotations)
    }
    async fn execute(
        &self,
        _ctx: Arc<dyn adk_core::ToolContext>,
        _args: serde_json::Value,
    ) -> adk_core::Result<serde_json::Value> {
        Ok(serde_json::json!(21.5))
    }
}

#[tokio::test]
async fn prefixed_tools_keep_the_safety_signals_and_annotations_of_the_tool_they_wrap() {
    let annotations = serde_json::json!({ "readOnlyHint": true, "openWorldHint": false });
    let inner = BasicToolset::new(
        "home",
        vec![Arc::new(HintedTool { annotations: annotations.clone() }) as Arc<dyn Tool>],
    );
    let prefixed = adk_tool::PrefixedToolset::new(Arc::new(inner), "home");

    let ctx = Arc::new(MockContext::new()) as Arc<dyn ReadonlyContext>;
    let tools = prefixed.tools(ctx).await.unwrap();

    let described: Vec<_> = tools
        .iter()
        .map(|tool| {
            (
                tool.name().to_string(),
                tool.is_read_only(),
                tool.is_concurrency_safe(),
                tool.effect(),
                tool.annotations().cloned(),
            )
        })
        .collect();
    let bare = HintedTool { annotations: described[0].4.clone().unwrap() };
    assert_eq!(tools[0].origin(), bare.origin(), "a prefix is not a new publisher");
    assert_eq!(
        adk_core::ToolOrigin::of(tools[0].as_ref()).source,
        adk_core::ToolOrigin::of(&bare).source
    );
    assert_eq!(
        described,
        vec![(
            "home_read_temperature".to_string(),
            true,
            true,
            adk_core::ToolEffect::ReadOnly,
            Some(annotations),
        )]
    );
}

/// Counts how often it is closed.
struct ClosingToolset {
    name: &'static str,
    closed: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl Toolset for ClosingToolset {
    fn name(&self) -> &str {
        self.name
    }

    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
        Ok(Vec::new())
    }

    async fn close(&self) {
        self.closed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[tokio::test]
async fn composed_toolsets_close_every_member_once() {
    let counters: Vec<Arc<std::sync::atomic::AtomicUsize>> =
        (0..3).map(|_| Arc::default()).collect();
    let member = |index: usize, name| -> Arc<dyn Toolset> {
        Arc::new(ClosingToolset { name, closed: Arc::clone(&counters[index]) })
    };
    let filtered = adk_tool::FilteredToolset::new(
        member(0, "files"),
        string_predicate(vec!["read_file".to_string()]),
    );
    let merged = adk_tool::MergedToolset::new(
        "workspace",
        vec![Arc::new(filtered) as Arc<dyn Toolset>, member(1, "search")],
    )
    .with_toolset(member(2, "shell"));
    let composed = adk_tool::PrefixedToolset::new(Arc::new(merged), "ws");

    composed.close().await;

    let closed: Vec<usize> =
        counters.iter().map(|counter| counter.load(std::sync::atomic::Ordering::SeqCst)).collect();
    assert_eq!(closed, vec![1, 1, 1]);
}

/// Describes its one tool in every model request.
struct GuidedToolset(&'static str);

#[async_trait]
impl Toolset for GuidedToolset {
    fn name(&self) -> &str {
        self.0
    }

    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
        Ok(Vec::new())
    }

    async fn process_llm_request(
        &self,
        _ctx: Arc<dyn ReadonlyContext>,
        request: &mut adk_core::LlmRequest,
    ) -> adk_core::Result<()> {
        request.contents.insert(0, Content::new("user").with_text(format!("use {}", self.0)));
        Ok(())
    }
}

/// The texts `toolset` puts before the user's message.
async fn guidance(toolset: &dyn Toolset) -> Vec<String> {
    let ctx = Arc::new(MockContext::new()) as Arc<dyn ReadonlyContext>;
    let message = Content::new("user").with_text("hello");
    let mut request = adk_core::LlmRequest::new("model", vec![message]);
    toolset.process_llm_request(ctx, &mut request).await.unwrap();
    let mut texts: Vec<String> = request
        .contents
        .iter()
        .flat_map(|content| content.parts.iter().filter_map(|part| part.text()))
        .map(str::to_string)
        .collect();
    assert_eq!(texts.pop().as_deref(), Some("hello"));
    texts
}

#[tokio::test]
async fn composed_toolsets_keep_the_guidance_of_their_members() {
    let filtered = adk_tool::FilteredToolset::new(
        Arc::new(GuidedToolset("search")),
        string_predicate(vec!["find".to_string()]),
    );
    assert_eq!(guidance(&filtered).await, ["use search"]);

    let merged = adk_tool::MergedToolset::new(
        "all",
        vec![
            Arc::new(GuidedToolset("search")) as Arc<dyn Toolset>,
            Arc::new(GuidedToolset("skills")),
        ],
    );
    assert_eq!(guidance(&merged).await, ["use skills", "use search"]);

    let prefixed = adk_tool::PrefixedToolset::new(Arc::new(GuidedToolset("skills")), "team");
    let texts = guidance(&prefixed).await;
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(texts[0].contains("`team_`"), "the prefix is explained: {texts:?}");
    assert_eq!(texts[1], "use skills");

    // A toolset without guidance gets no note about its names.
    let silent = BasicToolset::new("plain", Vec::new());
    assert!(guidance(&adk_tool::PrefixedToolset::new(Arc::new(silent), "team")).await.is_empty());
}

#[tokio::test]
async fn a_prefixed_built_in_tool_keeps_its_provider_declaration() {
    let search: Arc<dyn Tool> = Arc::new(GoogleSearchTool::new());
    let toolset = BasicToolset::new("search", vec![search.clone()]);
    let prefixed = adk_tool::PrefixedToolset::new(Arc::new(toolset), "web");

    let tools = prefixed.tools(Arc::new(MockContext::new())).await.unwrap();

    let mut expected = search.declaration();
    expected["name"] = serde_json::json!("web_google_search");
    assert_eq!(tools[0].declaration(), expected);
    assert!(tools[0].is_builtin());
}
