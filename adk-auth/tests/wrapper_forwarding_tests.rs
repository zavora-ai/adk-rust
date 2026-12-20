//! The RBAC and scope wrappers keep the wrapped tool's identity (spec 3.1 §10 F2).
//!
//! A wrapped MCP tool must report the same annotations, origin, effect, effect class, and
//! declaration digest as the bare tool, so its hints reach policy and an approval recorded
//! against the bare tool still matches the wrapped one.

use std::sync::{Arc, LazyLock};

use adk_auth::{
    AccessControl, AuthMiddleware, ContextScopeResolver, Permission, ProtectedTool, Role,
    ScopeGuard,
};
use adk_core::{CallIntent, EffectClass, Tool, ToolContext, ToolEffect, ToolOrigin};
use async_trait::async_trait;
use serde_json::{Value, json};

static HINTS: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "title": "Delete file",
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": true,
        "openWorldHint": false,
    })
});

/// Shaped like `adk_tool::McpTool`: hints from the server, an `mcp:{toolset}` origin, and
/// an effect derived from the hints.
struct McpLikeTool;

#[async_trait]
impl Tool for McpLikeTool {
    fn name(&self) -> &str {
        "delete_file"
    }

    fn description(&self) -> &str {
        "Deletes a file in the workspace"
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"],
        }))
    }

    fn annotations(&self) -> Option<&Value> {
        Some(&HINTS)
    }

    fn origin(&self) -> &str {
        "mcp:filesystem"
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::Idempotent
    }

    fn effect_class(&self) -> EffectClass {
        EffectClass::Delete
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        Ok(json!({ "deleted": true }))
    }
}

fn access_control() -> Arc<AccessControl> {
    Arc::new(
        AccessControl::builder()
            .role(Role::new("operator").allow(Permission::Tool("delete_file".into())))
            .build()
            .unwrap(),
    )
}

/// Everything a policy or an approval reads from a tool's identity.
fn identity(tool: &dyn Tool) -> (Option<Value>, String, ToolEffect, EffectClass, ToolOrigin) {
    (
        tool.annotations().cloned(),
        tool.origin().to_string(),
        tool.effect(),
        tool.effect_class(),
        ToolOrigin::of(tool),
    )
}

#[test]
fn every_auth_wrapper_keeps_the_wrapped_tools_identity() {
    let bare = identity(&McpLikeTool);
    assert_eq!(bare.0.as_ref(), Some(&*HINTS));
    assert_eq!(bare.3, EffectClass::Delete);
    assert_eq!(bare.4.source, "mcp:filesystem");

    let wrapped: Vec<(&str, Arc<dyn Tool>)> = vec![
        ("ProtectedTool", Arc::new(ProtectedTool::new(McpLikeTool, access_control()))),
        (
            "ProtectedToolDyn",
            AuthMiddleware::new(AccessControl::builder().build().unwrap())
                .protect_all(vec![Arc::new(McpLikeTool)])
                .remove(0),
        ),
        ("ScopedTool", Arc::new(ScopeGuard::new(ContextScopeResolver).protect(McpLikeTool))),
        (
            "ScopedToolDyn",
            ScopeGuard::new(ContextScopeResolver)
                .protect_all(vec![Arc::new(McpLikeTool)])
                .remove(0),
        ),
    ];

    for (wrapper, tool) in wrapped {
        assert_eq!(identity(tool.as_ref()), bare, "{wrapper} changes the tool's identity");
    }
}

#[test]
fn a_wrapper_over_a_tool_without_hints_reports_none() {
    struct Plain;

    #[async_trait]
    impl Tool for Plain {
        fn name(&self) -> &str {
            "plain"
        }
        fn description(&self) -> &str {
            "No hints"
        }
        async fn execute(
            &self,
            _ctx: Arc<dyn ToolContext>,
            _args: Value,
        ) -> adk_core::Result<Value> {
            Ok(Value::Null)
        }
    }

    let protected = ProtectedTool::new(Plain, access_control());
    assert_eq!(protected.annotations(), None);
    assert_eq!(ToolOrigin::of(&protected), ToolOrigin::of(&Plain));
}

/// A tool that builds its own declaration, as MCP tools and prefixed tools do.
#[derive(Debug)]
struct DeclaringTool;

#[async_trait]
impl Tool for DeclaringTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "reads a file"
    }

    fn declaration(&self) -> Value {
        json!({
            "name": "read_file",
            "description": "reads a file",
            "parameters": { "type": "object", "properties": { "path": { "type": "string" } } },
            "x-server": "filesystem"
        })
    }

    fn origin(&self) -> &str {
        "mcp:filesystem"
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        Ok(Value::Null)
    }
}

#[test]
fn every_auth_wrapper_keeps_a_tools_own_declaration() {
    let bare = ToolOrigin::of(&DeclaringTool);
    let wrapped: Vec<(&str, Arc<dyn Tool>)> = vec![
        ("ProtectedTool", Arc::new(ProtectedTool::new(DeclaringTool, access_control()))),
        (
            "ProtectedToolDyn",
            AuthMiddleware::new(AccessControl::builder().build().unwrap())
                .protect_all(vec![Arc::new(DeclaringTool)])
                .remove(0),
        ),
        ("ScopedTool", Arc::new(ScopeGuard::new(ContextScopeResolver).protect(DeclaringTool))),
        (
            "ScopedToolDyn",
            ScopeGuard::new(ContextScopeResolver)
                .protect_all(vec![Arc::new(DeclaringTool)])
                .remove(0),
        ),
    ];
    for (wrapper, tool) in wrapped {
        assert_eq!(tool.declaration(), DeclaringTool.declaration(), "{wrapper}");
        assert_eq!(ToolOrigin::of(tool.as_ref()), bare, "{wrapper} changes the declaration digest");
        assert!(tool.is_concurrency_safe(), "{wrapper} drops the dispatch flags");
    }
}

/// A desktop tool behind `IntentTool`: it reads a declared effect, refuses a hidden `force`
/// before authorization, and drives the desktop lane.
struct IntentLikeTool;

#[async_trait]
impl Tool for IntentLikeTool {
    fn name(&self) -> &str {
        "delete_file"
    }

    fn description(&self) -> &str {
        "Deletes a file on the desktop"
    }

    fn call_intent(&self, args: &Value) -> CallIntent {
        let declared = args["effect"].as_str().and_then(|name| name.parse().ok());
        let intent = CallIntent::default().with_declared_effect(declared);
        if args.get("force").is_some() {
            intent.unmade("`force` is set by a person")
        } else {
            intent
        }
    }

    fn resource_lane(&self) -> Option<&str> {
        Some("desktop")
    }

    fn requires_confirmation(&self, args: &Value) -> bool {
        args.get("force").is_some()
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        Ok(Value::Null)
    }
}

#[test]
fn every_auth_wrapper_forwards_call_intent_and_resource_lane() {
    let args = json!({ "path": "a.txt", "effect": "send_external", "force": true });
    let bare = (IntentLikeTool.call_intent(&args), IntentLikeTool.resource_lane());
    assert_eq!(bare.0.declared_effect, Some(EffectClass::SendExternal));
    assert!(bare.0.unmade.is_some());

    let wrapped: Vec<(&str, Arc<dyn Tool>)> = vec![
        ("ProtectedTool", Arc::new(ProtectedTool::new(IntentLikeTool, access_control()))),
        (
            "ProtectedToolDyn",
            AuthMiddleware::new(AccessControl::builder().build().unwrap())
                .protect_all(vec![Arc::new(IntentLikeTool)])
                .remove(0),
        ),
        ("ScopedTool", Arc::new(ScopeGuard::new(ContextScopeResolver).protect(IntentLikeTool))),
        (
            "ScopedToolDyn",
            ScopeGuard::new(ContextScopeResolver)
                .protect_all(vec![Arc::new(IntentLikeTool)])
                .remove(0),
        ),
    ];
    for (wrapper, tool) in wrapped {
        assert_eq!(
            (tool.call_intent(&args), tool.resource_lane()),
            (bare.0.clone(), bare.1),
            "{wrapper} drops the call intent or the resource lane"
        );
        assert!(tool.requires_confirmation(&args), "{wrapper} drops the confirmation requirement");
    }
}
