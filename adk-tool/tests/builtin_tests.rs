use adk_core::{
    CallbackContext, Content, ErrorCategory, EventActions, MemoryEntry, ReadonlyContext, Result,
    Tool, ToolContext,
};
use adk_tool::{
    AnthropicBashTool20250124, AnthropicTextEditorTool20250728, DeepSeekHostedWebTool,
    DeepSeekWebSearchTool, ExitLoopTool, GoogleSearchTool, OpenAIWebSearchTool, WebSearchTool,
};
use async_trait::async_trait;
use serde_json::json;
use std::sync::{Arc, Mutex};

struct MockToolContext {
    actions: Mutex<EventActions>,
    content: Content,
}

impl MockToolContext {
    fn new() -> Self {
        Self { actions: Mutex::new(EventActions::default()), content: Content::new("user") }
    }
}

#[async_trait]
impl ReadonlyContext for MockToolContext {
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

#[async_trait]
impl CallbackContext for MockToolContext {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

#[async_trait]
impl ToolContext for MockToolContext {
    fn function_call_id(&self) -> &str {
        "call-1"
    }
    fn actions(&self) -> EventActions {
        self.actions.lock().unwrap().clone()
    }
    fn set_actions(&self, actions: EventActions) {
        *self.actions.lock().unwrap() = actions;
    }
    async fn search_memory(&self, _query: &str) -> Result<Vec<MemoryEntry>> {
        Ok(vec![])
    }
}

#[test]
fn test_exit_loop_tool_metadata() {
    let tool = ExitLoopTool::new();
    assert_eq!(tool.name(), "exit_loop");
    assert!(tool.description().contains("Exits the loop"));
    assert!(!tool.is_long_running());
}

#[tokio::test]
async fn test_exit_loop_execute() {
    let tool = ExitLoopTool::new();
    let ctx = Arc::new(MockToolContext::new()) as Arc<dyn ToolContext>;
    let result = tool.execute(ctx, json!({})).await;
    assert!(result.is_ok());
}

#[test]
fn test_google_search_tool_metadata() {
    let tool = GoogleSearchTool::new();
    assert_eq!(tool.name(), "google_search");
    assert!(tool.description().contains("Google search"));
    assert!(!tool.is_long_running());
}

#[tokio::test]
async fn test_google_search_not_executable() {
    let tool = GoogleSearchTool::new();
    let ctx = Arc::new(MockToolContext::new()) as Arc<dyn ToolContext>;
    let result = tool.execute(ctx, json!({})).await;
    assert!(result.is_err());
}

#[test]
fn test_native_declarations_are_exposed() {
    let gemini_decl = GoogleSearchTool::new().declaration();
    assert_eq!(gemini_decl["x-adk-gemini-tool"]["google_search"], json!({}));

    let openai_decl = OpenAIWebSearchTool::new().declaration();
    assert_eq!(openai_decl["x-adk-openai-tool"]["type"], "web_search");
    let openai_preview_decl = OpenAIWebSearchTool::new().preview().declaration();
    assert_eq!(openai_preview_decl["x-adk-openai-tool"]["type"], "web_search_preview_2025_03_11");

    let anthropic_decl = WebSearchTool::new().declaration();
    assert_eq!(anthropic_decl["x-adk-anthropic-tool"]["type"], "web_search_20250305");
}

#[tokio::test]
async fn deepseek_web_search_is_a_provider_executed_responses_tool() {
    let tool = DeepSeekWebSearchTool::new();
    assert!(tool.is_builtin());
    assert_eq!(tool.effect(), adk_core::ToolEffect::ReadOnly);
    assert_eq!(
        tool.declaration(),
        json!({
            "name": "deepseek_web_search",
            "description": "Searches the web for current information (DeepSeek server-side).",
            "x-adk-openai-tool": { "type": "web_search" },
        })
    );
    let ctx = Arc::new(MockToolContext::new()) as Arc<dyn ToolContext>;
    assert!(tool.execute(ctx, json!({})).await.is_err(), "it never runs locally");
}

#[tokio::test]
async fn deepseek_hosted_web_tools_declare_their_chat_completions_types() {
    for (tool, name, description) in [
        (
            DeepSeekHostedWebTool::web_search(),
            "deepseek_web_search",
            "Searches the web for current information (DeepSeek hosted tool).",
        ),
        (
            DeepSeekHostedWebTool::read_url(),
            "deepseek_read_url",
            "Reads the web pages the user's message links to (DeepSeek hosted tool).",
        ),
    ] {
        assert!(tool.is_builtin());
        assert_eq!(tool.effect(), adk_core::ToolEffect::ReadOnly);
        assert_eq!(
            tool.declaration(),
            json!({
                "name": name,
                "description": description,
                "x-adk-deepseek-tool": { "type": name },
            })
        );
        let ctx = Arc::new(MockToolContext::new()) as Arc<dyn ToolContext>;
        assert!(tool.execute(ctx, json!({})).await.is_err(), "it never runs locally");
    }
}

#[test]
fn test_anthropic_web_search_dynamic_filtering_declaration() {
    let tool = WebSearchTool::new()
        .with_allowed_domains(["docs.rs"])
        .with_max_uses(2)
        .with_dynamic_filtering();

    assert_eq!(
        tool.declaration()["x-adk-anthropic-tool"],
        json!({
            "type": "web_search_20260209",
            "name": "web_search",
            "allowed_domains": ["docs.rs"],
            "blocked_domains": null,
            "max_uses": 2,
            "user_location": null,
            "allowed_callers": null,
        })
    );
}

#[test]
fn test_anthropic_web_search_direct_callers_disable_dynamic_filtering() {
    let tool = WebSearchTool::new().with_dynamic_filtering().with_allowed_callers(["direct"]);

    assert_eq!(
        tool.declaration()["x-adk-anthropic-tool"],
        json!({
            "type": "web_search_20260209",
            "name": "web_search",
            "allowed_domains": null,
            "blocked_domains": null,
            "max_uses": null,
            "user_location": null,
            "allowed_callers": ["direct"],
        })
    );
}

#[test]
fn test_anthropic_web_search_basic_version_omits_allowed_callers() {
    let tool = WebSearchTool::new().with_allowed_callers(["direct"]);

    assert_eq!(
        tool.declaration()["x-adk-anthropic-tool"],
        json!({
            "type": "web_search_20250305",
            "name": "web_search",
            "allowed_domains": null,
            "blocked_domains": null,
            "max_uses": null,
            "user_location": null,
            "allowed_callers": null,
        })
    );
}

#[tokio::test]
async fn test_anthropic_bash_tool_executes_shell_command() {
    let tool = AnthropicBashTool20250124::new();
    let ctx = Arc::new(MockToolContext::new()) as Arc<dyn ToolContext>;
    let result = tool
        .execute(ctx, json!({ "command": "printf hello", "restart": false }))
        .await
        .expect("bash should succeed");

    assert_eq!(result, json!("hello\nexit_code: 0\n"));
}

#[tokio::test]
async fn test_anthropic_text_editor_tool_executes_local_edits() {
    let tool = AnthropicTextEditorTool20250728::new();
    let ctx = Arc::new(MockToolContext::new()) as Arc<dyn ToolContext>;
    let file_path = std::env::temp_dir().join(format!("adk-tool-{}.txt", uuid::Uuid::new_v4()));
    let file_path_str = file_path.to_string_lossy().to_string();

    tool.execute(
        Arc::clone(&ctx),
        json!({ "command": "create", "path": file_path_str, "file_text": "alpha\nbeta\n" }),
    )
    .await
    .expect("create should succeed");

    let viewed = tool
        .execute(
            Arc::clone(&ctx),
            json!({ "command": "view", "path": file_path.to_string_lossy() }),
        )
        .await
        .expect("view should succeed");
    assert_eq!(viewed, json!("alpha\nbeta\n"));

    tool.execute(
        Arc::clone(&ctx),
        json!({
            "command": "str_replace",
            "path": file_path.to_string_lossy(),
            "old_str": "beta",
            "new_str": "gamma"
        }),
    )
    .await
    .expect("replace should succeed");

    let updated = tool
        .execute(ctx, json!({ "command": "view", "path": file_path.to_string_lossy() }))
        .await
        .expect("view after replace should succeed");
    assert_eq!(updated, json!("alpha\ngamma\n"));

    let _ = std::fs::remove_file(file_path);
}

/// Runs `insert` on a file holding `alpha`, `beta` and `gamma`; returns the file after it.
async fn insert_into_three_lines(insert_line: u32, insert_text: &str) -> Result<String> {
    let tool = AnthropicTextEditorTool20250728::new();
    let ctx = Arc::new(MockToolContext::new()) as Arc<dyn ToolContext>;
    let file_path = std::env::temp_dir().join(format!("adk-tool-{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&file_path, "alpha\nbeta\ngamma\n").unwrap();
    let inserted = tool
        .execute(
            ctx,
            json!({
                "command": "insert",
                "path": file_path.to_string_lossy(),
                "insert_line": insert_line,
                "insert_text": insert_text
            }),
        )
        .await;
    let content = std::fs::read_to_string(&file_path).unwrap();
    let _ = std::fs::remove_file(file_path);
    inserted.map(|_| content)
}

#[tokio::test]
async fn text_editor_insert_goes_after_the_named_line() {
    // Anthropic's text editor inserts after `insert_line`; 0 is the start of the file.
    assert_eq!(insert_into_three_lines(0, "start").await.unwrap(), "start\nalpha\nbeta\ngamma\n");
    assert_eq!(insert_into_three_lines(2, "middle").await.unwrap(), "alpha\nbeta\nmiddle\ngamma\n");
    assert_eq!(insert_into_three_lines(3, "end").await.unwrap(), "alpha\nbeta\ngamma\nend\n");
}

#[tokio::test]
async fn text_editor_insert_keeps_the_texts_own_lines() {
    // A model usually ends `insert_text` with a newline; that newline adds no blank line.
    assert_eq!(
        insert_into_three_lines(1, "one\ntwo\n").await.unwrap(),
        "alpha\none\ntwo\nbeta\ngamma\n"
    );
}

#[tokio::test]
async fn text_editor_insert_past_the_last_line_is_refused() {
    let error = insert_into_three_lines(4, "beyond").await.unwrap_err();
    assert_eq!(error.category, ErrorCategory::InvalidInput);
    // A rejection's message reaches the model, so it can correct the call.
    let shown = adk_core::tool_error_response("str_replace_based_edit_tool", &error, false);
    let shown = shown["error"].as_str().unwrap();
    assert!(shown.contains("insert_line 4 is out of range"), "{shown}");
    assert!(shown.contains("which has 3 lines; use 0 to insert at the start"), "{shown}");
}

#[test]
fn builtin_tools_declare_effects_for_policy_rules() {
    use adk_core::ToolEffect;
    use adk_tool::{
        GeminiCodeExecutionTool, GeminiComputerUseTool, GeminiFileSearchTool, GoogleMapsTool,
        OpenAICodeInterpreterTool, OpenAIFileSearchTool, OpenAIImageGenerationTool,
        OpenAIShellTool, UrlContextTool,
    };

    let read_only: Vec<Box<dyn Tool>> = vec![
        Box::new(GoogleSearchTool::new()),
        Box::new(UrlContextTool::new()),
        Box::new(GoogleMapsTool::new()),
        Box::new(GeminiFileSearchTool::new(["store"])),
        Box::new(WebSearchTool::new()),
        Box::new(OpenAIWebSearchTool::new()),
        Box::new(OpenAIFileSearchTool::new(["vs_1"])),
    ];
    for tool in read_only {
        assert!(tool.is_builtin(), "{}", tool.name());
        assert_eq!(tool.effect(), ToolEffect::ReadOnly, "{}", tool.name());
    }

    let side_effecting: Vec<Box<dyn Tool>> = vec![
        Box::new(GeminiCodeExecutionTool::new()),
        Box::new(GeminiComputerUseTool::default()),
        Box::new(OpenAICodeInterpreterTool::new()),
        Box::new(OpenAIImageGenerationTool::new()),
        Box::new(OpenAIShellTool::new()),
        Box::new(AnthropicBashTool20250124::new()),
        Box::new(AnthropicTextEditorTool20250728::new()),
    ];
    for tool in side_effecting {
        assert_eq!(tool.effect(), ToolEffect::NonIdempotent, "{}", tool.name());
    }
}
