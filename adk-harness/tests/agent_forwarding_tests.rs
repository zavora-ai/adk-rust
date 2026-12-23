//! A harness and its governed root answer the runner's questions with the agent they run:
//! user input and late tool results pass that agent's guardrails, before anything is saved.

#![cfg(all(feature = "runner", feature = "team"))]

use crate::common;

use std::sync::Arc;

use adk_core::{
    Agent, AgentTopology, AgentTransferDecision, AgentTransferRequest, Content, EventStream,
    InvocationContext, Result,
};
use adk_harness::MemberSpec;
use async_trait::async_trait;
use common::fixture;
use serde_json::{Value, json};

/// Answers every question the runner asks of a root with something other than the default.
struct Reviewer;

#[async_trait]
impl Agent for Reviewer {
    fn name(&self) -> &str {
        "reviewer"
    }
    fn description(&self) -> &str {
        "reviews"
    }
    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }
    fn topology(&self) -> Option<AgentTopology> {
        Some(AgentTopology {
            root: "reviewer".to_string(),
            coordinator: "reviewer".to_string(),
            members: Vec::new(),
            relationships: Vec::new(),
        })
    }
    fn transfer_targets_for(&self, agent_name: &str) -> Option<Vec<String>> {
        Some(vec![format!("after-{agent_name}")])
    }
    fn strict_transfer_policy(&self) -> bool {
        true
    }
    async fn govern_transfer(
        &self,
        _request: &AgentTransferRequest,
    ) -> Result<AgentTransferDecision> {
        Ok(AgentTransferDecision::Deny { reason: "reviewed".to_string() })
    }
    async fn screen_user_input(&self, _content: &Content) -> Result<Option<Content>> {
        Ok(Some(Content::new("user").with_text("[screened]")))
    }
    async fn screen_late_tool_result(&self, _: &str, _: &Value, _: Value) -> Result<Value> {
        Ok(json!("[screened]"))
    }
    async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        Ok(Box::pin(futures::stream::empty()))
    }
}

#[tokio::test]
async fn a_governed_root_answers_with_the_agent_it_governs() {
    let f = fixture(Vec::new(), |b| b).await;
    let root = f.harness.agent().governed_root(Arc::new(Reviewer));
    let asked = Content::new("user").with_text("my number is 078-05-1120");

    let screened = root.screen_user_input(&asked).await.unwrap().expect("a revised message");
    let late = root.screen_late_tool_result("render", &json!({}), json!("078-05-1120")).await;
    let request = AgentTransferRequest {
        invocation_id: "i".to_string(),
        from: "reviewer".to_string(),
        to: "writer".to_string(),
        depth: 1,
    };

    assert_eq!(screened.parts, Content::new("user").with_text("[screened]").parts);
    assert_eq!(late.unwrap(), json!("[screened]"));
    assert_eq!(root.topology(), Reviewer.topology());
    assert_eq!(root.transfer_targets_for("reviewer"), Some(vec!["after-reviewer".to_string()]));
    assert!(root.strict_transfer_policy());
    assert_eq!(
        root.govern_transfer(&request).await.unwrap(),
        AgentTransferDecision::Deny { reason: "reviewed".to_string() }
    );
    assert!(!root.supports_agent_transfer() && !root.capabilities().handoff);
}

#[tokio::test]
async fn a_harness_takes_the_late_result_of_its_own_call_with_and_without_members() {
    for with_member in [false, true] {
        let f =
            fixture(Vec::new(), |b| if with_member { b.member(MemberSpec::explore()) } else { b })
                .await;
        let result = json!({ "url": "https://example.com/intro.mp4" });

        let screened = f
            .harness
            .agent()
            .screen_late_tool_result("render", &json!({}), result.clone())
            .await
            .unwrap_or_else(|error| panic!("members: {with_member}: {error}"));

        assert_eq!(screened, result, "members: {with_member}");
    }
}
