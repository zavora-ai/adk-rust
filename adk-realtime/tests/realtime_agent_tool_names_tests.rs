//! A tool of a `RealtimeAgent` reads the names of the agent's tools, its toolsets' included, so
//! a background sub-agent it starts may use no other tool.

#![cfg(feature = "scripted")]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::{
    Content, ReadonlyContext, SubagentRequest, SubagentStart, Tool, ToolContext, Toolset,
};
use adk_realtime::RealtimeAgent;
use adk_realtime::scripted::{self, ScriptedRealtimeModel, ScriptedReply};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};

/// Records the tools a sub-agent it starts would be limited to.
struct Delegate {
    ceiling: Arc<Mutex<Option<Vec<String>>>>,
}

#[async_trait]
impl Tool for Delegate {
    fn name(&self) -> &str {
        "delegate"
    }
    fn description(&self) -> &str {
        "starts a background sub-agent"
    }
    async fn execute(&self, ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        let start = SubagentStart::from_tool_context(ctx.as_ref(), SubagentRequest::new("book it"));
        *self.ceiling.lock().unwrap() = start.allowed_tools;
        Ok(json!({ "started": true }))
    }
}

struct Lookup;

#[async_trait]
impl Tool for Lookup {
    fn name(&self) -> &str {
        "lookup"
    }
    fn description(&self) -> &str {
        "looks an order up"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        Ok(json!({}))
    }
}

struct Orders;

#[async_trait]
impl Toolset for Orders {
    fn name(&self) -> &str {
        "orders"
    }
    async fn tools(&self, _ctx: Arc<dyn ReadonlyContext>) -> adk_core::Result<Vec<Arc<dyn Tool>>> {
        Ok(vec![Arc::new(Lookup)])
    }
}

#[tokio::test]
async fn a_sub_agent_started_from_a_voice_agent_is_limited_to_its_tools() {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "voice-app".to_string(),
            user_id: "alice".to_string(),
            session_id: Some("s1".to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let ceiling = Arc::new(Mutex::new(None));
    let script = scripted::calls("c1", "delegate", json!({}));
    let model = ScriptedRealtimeModel::new(vec![ScriptedReply::new(script).on_connect()])
        .with_idle_timeout(Duration::from_millis(100));
    let agent = RealtimeAgent::builder("voice")
        .model(Arc::new(model))
        .tool(Arc::new(Delegate { ceiling: ceiling.clone() }))
        .toolset(Arc::new(Orders))
        .build()
        .unwrap();
    let runner = Runner::builder()
        .app_name("voice-app")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .build()
        .unwrap();

    let events: Vec<_> =
        runner.run_str("alice", "s1", Content::new("user")).await.unwrap().collect().await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let expected = vec!["delegate".to_string(), "lookup".to_string()];
    assert_eq!(*ceiling.lock().unwrap(), Some(expected));
}
