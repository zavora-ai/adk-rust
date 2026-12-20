//! `IntentTool` (spec 3.8 §7.11, V-I10): a call that sets a hidden argument is returned unmade
//! and audited, and the wrapped tool never sees a hidden or intent argument.

use std::sync::{Arc, Mutex};

use adk_core::audit_log::{AuditRecordOutcome, AuditTrail, InMemoryAuditRecorder};
use adk_core::{
    CallbackContext, Content, EffectClass, EventActions, MemoryEntry, ReadonlyContext, Result,
    RunConfig, Tool, ToolContext, ToolEffect,
};
use adk_tool::{DeclaredIntent, INTENT_AUDIT_KIND, IntentTool};
use async_trait::async_trait;
use serde_json::{Value, json};

/// A tool that records the arguments each call reaches it with.
#[derive(Default)]
struct DeleteFile {
    calls: Mutex<Vec<Value>>,
}

#[async_trait]
impl Tool for DeleteFile {
    fn name(&self) -> &str {
        "delete_file"
    }

    fn description(&self) -> &str {
        "Deletes a file"
    }

    fn parameters_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "force": { "type": "boolean" }
            },
            "required": ["path", "force"],
            "additionalProperties": false
        }))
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

    /// Asked with the arguments it runs with, which carry no intent argument.
    fn requires_confirmation(&self, args: &Value) -> bool {
        args["path"] == "/etc/hosts" && args.get("why").is_none() && args.get("effect").is_none()
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
        self.calls.lock().unwrap().push(args.clone());
        Ok(json!({ "deleted": args["path"] }))
    }
}

struct Context {
    config: RunConfig,
    content: Content,
}

impl Context {
    fn audited(recorder: &InMemoryAuditRecorder) -> Arc<dyn ToolContext> {
        let config =
            RunConfig::builder().audit(AuditTrail::new(Arc::new(recorder.clone()))).build();
        Arc::new(Self { config, content: Content::new("user") })
    }
}

#[async_trait]
impl ReadonlyContext for Context {
    fn invocation_id(&self) -> &str {
        "inv-1"
    }
    fn agent_name(&self) -> &str {
        "desk"
    }
    fn user_id(&self) -> &str {
        "ana"
    }
    fn app_name(&self) -> &str {
        "desktop"
    }
    fn session_id(&self) -> &str {
        "s1"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.content
    }
}

#[async_trait]
impl CallbackContext for Context {
    fn artifacts(&self) -> Option<Arc<dyn adk_core::Artifacts>> {
        None
    }
}

#[async_trait]
impl ToolContext for Context {
    fn function_call_id(&self) -> &str {
        "call-1"
    }
    fn actions(&self) -> EventActions {
        EventActions::default()
    }
    fn set_actions(&self, _actions: EventActions) {}
    async fn search_memory(&self, _query: &str) -> Result<Vec<MemoryEntry>> {
        Ok(Vec::new())
    }
    fn run_config(&self) -> Option<&RunConfig> {
        Some(&self.config)
    }
}

fn wrapped() -> (Arc<DeleteFile>, IntentTool) {
    let inner = Arc::new(DeleteFile::default());
    let tool = IntentTool::wrap(inner.clone()).with_intent().hide(["force"]);
    (inner, tool)
}

#[test]
fn the_model_sees_the_intent_arguments_and_not_the_hidden_ones() {
    let (_, tool) = wrapped();
    let schema = tool.parameters_schema().unwrap();
    let mut properties: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    properties.sort();
    assert_eq!(properties, ["effect", "path", "why"]);
    assert_eq!(schema["required"], json!(["path", "why", "effect"]));
    assert_eq!(schema["properties"]["effect"]["enum"].as_array().unwrap().len(), 10);
    assert_eq!(tool.declaration()["parameters"], schema);
}

#[test]
fn the_wrapper_keeps_the_tools_identity_and_class() {
    let (inner, tool) = wrapped();
    assert_eq!(tool.name(), inner.name());
    assert_eq!(tool.origin(), "mcp:filesystem");
    assert_eq!(tool.effect(), ToolEffect::Idempotent);
    assert_eq!(tool.effect_class(), EffectClass::Delete);
}

#[test]
fn the_wrapper_asks_the_tool_whether_a_call_needs_confirmation_without_its_intent() {
    let (_, tool) = wrapped();
    let call = |path: &str| json!({ "path": path, "why": "tidy up", "effect": "delete" });
    assert!(tool.requires_confirmation(&call("/etc/hosts")));
    assert!(!tool.requires_confirmation(&call("notes.txt")));
}

#[tokio::test]
async fn a_call_that_sets_a_hidden_argument_is_returned_unmade_and_audited() {
    let (inner, tool) = wrapped();
    let recorder = InMemoryAuditRecorder::new();
    let args = json!({
        "path": "/home/ana/report.pdf",
        "force": true,
        "why": "The user asked to clear old reports",
        "effect": "delete"
    });

    let result = tool.execute(Context::audited(&recorder), args.clone()).await.unwrap();

    assert_eq!(result["status"], "not_run");
    let note = result["note"].as_str().unwrap();
    assert!(note.contains("`force`") && note.contains("`delete_file`"), "{note}");
    assert!(inner.calls.lock().unwrap().is_empty(), "the tool ran");

    let records = recorder.records();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.kind.as_str(), INTENT_AUDIT_KIND);
    assert_eq!(record.action, "delete_file");
    assert_eq!(record.outcome, Some(AuditRecordOutcome::NotRun));
    assert_eq!(record.args_digest, Some(adk_core::json_digest(&args)));
    assert_eq!(record.ext["hiddenArguments"], json!(["force"]));
    assert_eq!(record.ext["functionCallId"], "call-1");
}

#[tokio::test]
async fn the_tool_runs_without_its_intent_and_null_hidden_arguments() {
    let (inner, tool) = wrapped();
    let recorder = InMemoryAuditRecorder::new();
    let why = "The user asked to clear old reports";
    let args = json!({ "path": "/tmp/a", "force": null, "why": why, "effect": "write_local" });

    let result = tool.execute(Context::audited(&recorder), args).await.unwrap();

    assert_eq!(result, json!({ "deleted": "/tmp/a" }));
    assert_eq!(*inner.calls.lock().unwrap(), [json!({ "path": "/tmp/a" })]);

    let records = recorder.records();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.kind.as_str(), INTENT_AUDIT_KIND);
    assert_eq!(record.outcome, None);
    assert_eq!(record.args_digest, Some(adk_core::json_digest(&json!({ "path": "/tmp/a" }))));
    assert_eq!(record.ext["effectClass"], "delete");
    // A lighter declaration never lowers the tool's class.
    assert_eq!(record.ext["declaredEffect"], "write_local");
    assert_eq!(record.ext["effectiveEffect"], "delete");
    assert_eq!(record.ext["whyDigest"], json!(adk_core::json_digest(&json!(why))));
}

#[test]
fn the_declared_intent_reads_from_the_call_arguments() {
    let intent = DeclaredIntent::from_args(&json!({
        "path": "/tmp/a",
        "why": "Sends the invoice",
        "effect": "send_external"
    }));
    assert_eq!(intent.why.as_deref(), Some("Sends the invoice"));
    assert_eq!(intent.effect, Some(EffectClass::SendExternal));
    assert_eq!(DeclaredIntent::from_args(&json!({ "path": "/tmp/a" })), DeclaredIntent::default());
    assert_eq!(DeclaredIntent::from_args(&json!({ "effect": 3 })).effect, Some(EffectClass::Other));
}

#[test]
fn a_tool_that_already_names_an_intent_argument_is_left_unchanged() {
    struct Classify;

    #[async_trait]
    impl Tool for Classify {
        fn name(&self) -> &str {
            "classify"
        }
        fn description(&self) -> &str {
            "Classifies an effect"
        }
        fn parameters_schema(&self) -> Option<Value> {
            Some(json!({ "type": "object", "properties": { "effect": { "type": "string" } } }))
        }
        async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> Result<Value> {
            Ok(args)
        }
    }

    let tool = IntentTool::wrap(Arc::new(Classify)).with_intent();
    assert!(!tool.has_intent());
    assert_eq!(tool.parameters_schema(), Classify.parameters_schema());
}

/// The governed path reads the declared class and a hidden argument from the call's
/// arguments before any policy is asked (spec 3.8 V-I2, V-I10).
#[test]
fn the_call_intent_declares_the_effect_and_returns_a_hidden_argument_unmade() {
    let (_, tool) = wrapped();
    let declared = tool.call_intent(&json!({ "path": "a", "why": "w", "effect": "financial" }));
    assert_eq!(
        declared,
        adk_core::CallIntent::default().with_declared_effect(Some(EffectClass::Financial))
    );

    let forced = tool.call_intent(&json!({ "path": "a", "force": true }));
    assert_eq!(forced.declared_effect, None);
    let note = forced.unmade.expect("a hidden argument returns the call unmade");
    assert!(note.contains("`force` of `delete_file` can be set only by a person"), "{note}");

    // `null` counts as not set; without intent nothing is declared.
    let plain = IntentTool::wrap(Arc::new(DeleteFile::default())).hide(["force"]);
    assert_eq!(
        plain.call_intent(&json!({ "path": "a", "force": null, "effect": "delete" })),
        adk_core::CallIntent::default()
    );
}
