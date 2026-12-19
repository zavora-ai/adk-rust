//! A runner's receipt sink stores one receipt for every model call its runs meter, and the
//! receipt travels on the turn-complete model event.

use std::sync::Arc;

use adk_core::{
    Agent, AgentId, Content, Event, EventStream, InMemoryReceiptSink, InvocationContext, Llm,
    LlmRequest, LlmResponse, LlmResponseStream, ModalityUsage, ModelCallScope, ProviderEcho,
    Receipt, Result, RunConfig, SessionId, UsageMetadata, UserId,
};
use adk_runner::Runner;
use adk_session::{InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;

/// Answers with one turn-complete response served by a dated snapshot.
struct Painter;

#[async_trait]
impl Llm for Painter {
    fn name(&self) -> &str {
        "gpt-6.3-astra"
    }

    async fn generate_content(
        &self,
        _request: LlmRequest,
        _stream: bool,
    ) -> Result<LlmResponseStream> {
        let mut response = LlmResponse::new(Content::new("model").with_text("a harbour at dusk"));
        response.model = Some("gpt-6.3-astra-2026-12-11".to_string());
        response.provider = Some("openai".to_string());
        response.usage_metadata = Some(UsageMetadata {
            prompt_token_count: 300,
            candidates_token_count: 40,
            total_token_count: 340,
            cost: Some(0.0031),
            ..Default::default()
        });
        ProviderEcho::new()
            .with_service_tier("priority")
            .with_request_id("req_harbour")
            .attach(&mut response.provider_metadata);
        Ok(Box::pin(futures::stream::iter([Ok(response)])))
    }
}

/// Calls its model through the run's scope, as `LlmAgent` does, and emits each response.
struct PaintingAgent;

#[async_trait]
impl Agent for PaintingAgent {
    fn name(&self) -> &str {
        "painter"
    }

    fn description(&self) -> &str {
        "paints through one metered model call"
    }

    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }

    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        let scope = ModelCallScope::for_run(ctx.run_config(), ctx.app_name(), self.name());
        let request = LlmRequest::new(
            "gpt-6.3-astra",
            vec![Content::new("user").with_text("paint the harbour")],
        );
        let responses = scope.generate(&Painter, request, false).await?;
        let invocation_id = ctx.invocation_id().to_string();
        Ok(Box::pin(responses.map(move |response| {
            let mut event = Event::new(&invocation_id);
            event.author = "painter".to_string();
            event.llm_response = response?;
            Ok(event)
        })))
    }
}

async fn sessions() -> Arc<InMemorySessionService> {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(adk_session::CreateRequest {
            app_name: "studio".to_string(),
            user_id: "user-1".to_string(),
            session_id: Some("session-1".to_string()),
            state: Default::default(),
        })
        .await
        .unwrap();
    sessions
}

async fn model_events(runner: &Runner, config: Option<RunConfig>) -> Vec<Event> {
    let mut events = runner
        .run_with_config(
            UserId::new("user-1").unwrap(),
            SessionId::new("session-1").unwrap(),
            Content::new("user").with_text("paint something"),
            config,
        )
        .await
        .unwrap();
    let mut model_events = Vec::new();
    while let Some(event) = events.next().await {
        let event = event.unwrap();
        if event.author == "painter" {
            model_events.push(event);
        }
    }
    model_events
}

#[tokio::test]
async fn the_runner_sink_stores_the_receipt_the_model_event_carries() {
    let sink = Arc::new(InMemoryReceiptSink::new());
    let runner = Runner::builder()
        .app_name("studio")
        .agent(Arc::new(PaintingAgent))
        .session_service(sessions().await)
        .receipt_sink(sink.clone())
        .build()
        .unwrap();

    let events = model_events(&runner, None).await;

    assert_eq!(events.len(), 1);
    let carried = Receipt::of_response(events[0].llm_response.provider_metadata.as_ref())
        .expect("the turn-complete model event carries its receipt");
    assert_eq!(sink.receipts().await, vec![carried.clone()]);
    let request =
        LlmRequest::new("gpt-6.3-astra", vec![Content::new("user").with_text("paint the harbour")]);
    let mut expected = Receipt::new("gpt-6.3-astra", Receipt::digest_request(&request))
        .with_served_model("gpt-6.3-astra-2026-12-11")
        .with_tier_served("priority")
        .with_provider("openai")
        .with_usage(ModalityUsage::from(&UsageMetadata {
            prompt_token_count: 300,
            candidates_token_count: 40,
            ..Default::default()
        }))
        .with_cost_micro_usd(3_100)
        .with_request_id("req_harbour")
        .with_acting_agent(AgentId::new("urn:adk:agent:studio/painter").unwrap())
        .with_at(carried.at);
    expected.id = carried.id.clone();
    assert_eq!(carried, expected);
}

#[tokio::test]
async fn a_run_with_its_own_config_still_stores_receipts_in_the_runner_sink() {
    let sink = Arc::new(InMemoryReceiptSink::new());
    let runner = Runner::builder()
        .app_name("studio")
        .agent(Arc::new(PaintingAgent))
        .session_service(sessions().await)
        .build()
        .unwrap()
        .with_receipt_sink(sink.clone());

    model_events(&runner, Some(RunConfig::default())).await;
    // A run config that already names the runner's sink stores each receipt in it once.
    model_events(&runner, Some(RunConfig::builder().receipt_sink(sink.clone()).build())).await;

    let receipts = sink.receipts().await;
    assert_eq!(receipts.len(), 2, "one receipt per run");
    assert_ne!(receipts[0].id, receipts[1].id);
}

#[tokio::test]
async fn a_run_config_sink_and_the_runner_sink_both_store_the_receipt() {
    let runner_sink = Arc::new(InMemoryReceiptSink::new());
    let run_sink = Arc::new(InMemoryReceiptSink::new());
    let runner = Runner::builder()
        .app_name("studio")
        .agent(Arc::new(PaintingAgent))
        .session_service(sessions().await)
        .receipt_sink(runner_sink.clone())
        .build()
        .unwrap();

    model_events(&runner, Some(RunConfig::builder().receipt_sink(run_sink.clone()).build())).await;

    let stored = run_sink.receipts().await;
    assert_eq!(stored.len(), 1);
    assert_eq!(runner_sink.receipts().await, stored);
}

#[tokio::test]
async fn a_run_that_meters_nothing_carries_no_receipt() {
    let runner = Runner::builder()
        .app_name("studio")
        .agent(Arc::new(PaintingAgent))
        .session_service(sessions().await)
        .build()
        .unwrap();

    let events = model_events(&runner, None).await;

    assert_eq!(events.len(), 1);
    assert_eq!(Receipt::of_response(events[0].llm_response.provider_metadata.as_ref()), None);
}
