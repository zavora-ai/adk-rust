//! What every harness tool wrapper forwards to the tool it wraps, for the governed path.
//!
//! `Tool`'s governance methods have defaults — no declared intent, no lane, no confirmation
//! requirement, the class from the effect — so a wrapper that forgets one still compiles and
//! silently drops it: a hidden argument is no longer returned unmade, a desktop tool no longer
//! takes its lane, and a call its tool asks a person about runs on the policy. Each
//! wrapper's tests wrap [`sentinel`] and call [`assert_forwards_governance`].

use std::sync::Arc;

use adk_core::{CallIntent, EffectClass, Result, Tool, ToolContext};
use async_trait::async_trait;
use serde_json::{Value, json};

/// The lane the sentinel names.
pub(crate) const SENTINEL_LANE: &str = "sentinel-lane";

/// A tool with a non-default value for every governance method a wrapper forwards.
struct SentinelTool;

#[async_trait]
impl Tool for SentinelTool {
    fn name(&self) -> &str {
        "sentinel"
    }

    fn description(&self) -> &str {
        "declares every governance method"
    }

    fn effect_class(&self) -> EffectClass {
        EffectClass::Delete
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
        Some(SENTINEL_LANE)
    }

    fn requires_confirmation(&self, args: &Value) -> bool {
        args.get("force").is_some()
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        Ok(Value::Null)
    }
}

/// The sentinel, to wrap.
pub(crate) fn sentinel() -> Arc<dyn Tool> {
    Arc::new(SentinelTool)
}

/// Asserts that `wrapped`, a wrapper around [`sentinel`], reports the sentinel's class, call
/// intent, lane and confirmation requirement.
pub(crate) fn assert_forwards_governance(wrapper: &str, wrapped: &dyn Tool) {
    let args = json!({ "effect": "send_external", "force": true });
    assert_eq!(wrapped.effect_class(), EffectClass::Delete, "{wrapper} drops the effect class");
    assert_eq!(
        wrapped.call_intent(&args),
        SentinelTool.call_intent(&args),
        "{wrapper} drops the call's declared effect or hidden-argument note"
    );
    assert_eq!(wrapped.resource_lane(), Some(SENTINEL_LANE), "{wrapper} drops the resource lane");
    assert!(wrapped.requires_confirmation(&args), "{wrapper} drops the confirmation requirement");
}
