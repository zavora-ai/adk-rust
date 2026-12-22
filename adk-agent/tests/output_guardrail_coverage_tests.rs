//! Output guardrails screen everything a model turn shows the client and the session — text
//! written beside a tool call included — a block is a structured error, and tool guardrails
//! screen a tool's result before the model sees it.
#![cfg(feature = "guardrails")]

use adk_agent::LlmAgentBuilder;
use adk_agent::guardrails::{
    ContentFilter, GUARDRAIL_WARNINGS_KEY, Guardrail, GuardrailResult, GuardrailSet,
    INPUT_BLOCKED_CODE, OUTPUT_BLOCKED_CODE, PiiRedactor, ResultTextGuardrail, SchemaValidator,
    Severity, ToolGuardrail, ToolGuardrailSet, ToolResultGuardrailResult,
};
use adk_core::{
    AdkError, Content, ErrorCategory, Event, FinishReason, Llm, LlmRequest, LlmResponse,
    LlmResponseStream, Part, Result, RunConfig, SessionId, StreamingMode, Tool, ToolContext,
    UserId,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, GetRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const EMAIL: &str = "jane.doe@example.com";

/// Answers the n-th request with the n-th scripted turn and records every request.
struct ScriptedModel {
    turns: Vec<Vec<Part>>,
    metadata: Option<Value>,
    requests: Mutex<Vec<LlmRequest>>,
}

impl ScriptedModel {
    fn new(turns: Vec<Vec<Part>>) -> Arc<Self> {
        Self::with_metadata(turns, None)
    }

    /// A model whose every response also carries the provider `metadata`.
    fn with_metadata(turns: Vec<Vec<Part>>, metadata: Option<Value>) -> Arc<Self> {
        Arc::new(Self { turns, metadata, requests: Mutex::new(Vec::new()) })
    }

    fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Llm for ScriptedModel {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn generate_content(
        &self,
        request: LlmRequest,
        _stream: bool,
    ) -> Result<LlmResponseStream> {
        let turn = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request);
            requests.len() - 1
        };
        let parts = self.turns.get(turn).cloned().unwrap_or_else(|| vec![text("done")]);
        let response = LlmResponse {
            content: Some(Content { role: "model".to_string(), parts }),
            turn_complete: true,
            finish_reason: Some(FinishReason::Stop),
            provider_metadata: self.metadata.clone(),
            ..Default::default()
        };
        Ok(Box::pin(futures::stream::iter([Ok(response)])))
    }
}

fn text(text: &str) -> Part {
    Part::Text { text: text.to_string() }
}

fn call(name: &str) -> Part {
    Part::FunctionCall {
        name: name.to_string(),
        args: json!({ "order": 42 }),
        id: Some("call-1".to_string()),
        thought_signature: None,
    }
}

/// An OpenAI Responses `commentary` message, as the provider adapter keeps it for replay.
fn commentary(text: &str) -> Part {
    Part::ServerToolCall {
        server_tool_call: json!({
            "type": "message",
            "id": "msg_1",
            "role": "assistant",
            "phase": "commentary",
            "status": "completed",
            "content": [{ "type": "output_text", "text": text, "annotations": [] }],
        }),
    }
}

struct Lookup {
    result: Value,
    runs: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for Lookup {
    fn name(&self) -> &str {
        "lookup"
    }

    fn description(&self) -> &str {
        "Looks up an order."
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> Result<Value> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(self.result.clone())
    }
}

struct Turn {
    error: Option<AdkError>,
    received: Vec<Event>,
    saved: Vec<Event>,
    runs: usize,
}

impl Turn {
    fn received_json(&self) -> String {
        serde_json::to_string(&self.received).unwrap()
    }

    fn saved_agent_json(&self) -> String {
        let authored: Vec<&Event> = self.saved.iter().filter(|e| e.author != "user").collect();
        serde_json::to_string(&authored).unwrap()
    }
}

async fn run_turn(
    model: Arc<impl Llm + 'static>,
    tool_result: Value,
    configure: impl FnOnce(LlmAgentBuilder) -> LlmAgentBuilder,
    message: &str,
) -> Turn {
    let runs = Arc::new(AtomicUsize::new(0));
    let builder = LlmAgentBuilder::new("assistant")
        .model(model)
        .tool(Arc::new(Lookup { result: tool_result, runs: runs.clone() }));
    let agent = Arc::new(configure(builder).build().unwrap());
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "guarded".into(),
            user_id: "user".into(),
            session_id: Some("session".into()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("guarded")
        .agent(agent)
        .session_service(sessions.clone() as Arc<dyn SessionService>)
        .build()
        .unwrap();
    let mut stream = runner
        .run_with_config(
            UserId::new("user").unwrap(),
            SessionId::new("session").unwrap(),
            Content::new("user").with_text(message),
            Some(RunConfig::builder().streaming_mode(StreamingMode::SSE).build()),
        )
        .await
        .unwrap();
    let mut turn = Turn { error: None, received: Vec::new(), saved: Vec::new(), runs: 0 };
    while let Some(item) = stream.next().await {
        match item {
            Ok(event) => turn.received.push(event),
            Err(error) => {
                turn.error = Some(error);
                break;
            }
        }
    }
    drop(stream);
    turn.saved = sessions
        .get(GetRequest {
            app_name: "guarded".into(),
            user_id: "user".into(),
            session_id: "session".into(),
            num_recent_events: None,
            after: None,
        })
        .await
        .unwrap()
        .events()
        .all();
    turn.runs = runs.load(Ordering::SeqCst);
    turn
}

fn pii_output() -> GuardrailSet {
    GuardrailSet::new().with(PiiRedactor::new())
}

#[tokio::test]
async fn text_beside_a_tool_call_is_redacted_before_the_client_or_the_session_sees_it() {
    let model = ScriptedModel::new(vec![
        vec![text(&format!("I'll email {EMAIL} the receipt.")), call("lookup")],
        vec![text("Order 42 has shipped.")],
    ]);
    let turn = run_turn(
        model.clone(),
        json!({ "status": "shipped" }),
        |b| b.output_guardrails(pii_output()),
        "where is order 42?",
    )
    .await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    assert_eq!(turn.runs, 1, "the call beside the text still runs");
    assert!(!turn.received_json().contains(EMAIL), "{}", turn.received_json());
    assert!(!turn.saved_agent_json().contains(EMAIL));
    assert!(turn.saved_agent_json().contains("[EMAIL REDACTED]"));
    let replayed = serde_json::to_string(&model.requests()[1].contents).unwrap();
    assert!(!replayed.contains(EMAIL), "the next request replays the redacted text: {replayed}");
}

#[tokio::test]
async fn a_blocked_preamble_fails_the_turn_with_a_structured_error_and_its_call_never_runs() {
    let model = ScriptedModel::new(vec![vec![text("I will wire the funds now."), call("lookup")]]);
    let filter = ContentFilter::blocked_keywords(vec!["wire the funds".into()]).unwrap();
    let turn = run_turn(
        model.clone(),
        json!({}),
        |b| b.output_guardrails(GuardrailSet::new().with(filter)),
        "pay it",
    )
    .await;

    let error = turn.error.as_ref().expect("the block ends the run");
    assert_eq!((error.category, error.code), (ErrorCategory::InvalidInput, OUTPUT_BLOCKED_CODE));
    assert_eq!(error.details.metadata["guardrail"], json!("blocked_keywords"));
    assert_eq!(error.details.metadata["severity"], json!("High"));
    assert_eq!(error.details.metadata["phase"], json!("output"));
    assert_eq!(turn.runs, 0);
    assert!(!turn.received_json().contains("wire the funds"));
    assert!(!turn.saved_agent_json().contains("wire the funds"));
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test]
async fn a_schema_validator_does_not_hold_a_preamble_to_the_answer_schema() {
    let schema = json!({ "type": "object", "required": ["status"] });
    let model = ScriptedModel::new(vec![
        vec![text("Let me check."), call("lookup")],
        vec![text(r#"{"status": "shipped"}"#)],
    ]);
    let turn = run_turn(
        model,
        json!({ "status": "shipped" }),
        |b| b.output_guardrails(GuardrailSet::new().with(SchemaValidator::new(&schema).unwrap())),
        "status?",
    )
    .await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    assert_eq!(turn.runs, 1);
}

#[tokio::test]
async fn provider_native_commentary_beside_a_call_is_screened() {
    let model = ScriptedModel::new(vec![
        vec![commentary(&format!("Emailing {EMAIL} now.")), call("lookup")],
        vec![text("Done.")],
    ]);
    let turn = run_turn(
        model,
        json!({ "status": "shipped" }),
        |b| b.output_guardrails(pii_output()),
        "status?",
    )
    .await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    assert!(!turn.received_json().contains(EMAIL), "{}", turn.received_json());
    let saved = turn.saved_agent_json();
    assert!(!saved.contains(EMAIL), "{saved}");
    assert!(
        saved.contains("Emailing [EMAIL REDACTED] now."),
        "the message keeps its shape: {saved}"
    );
    assert!(saved.contains("commentary"), "{saved}");
}

#[tokio::test]
async fn the_event_debug_copy_carries_no_unscreened_text() {
    let model = ScriptedModel::new(vec![vec![text(&format!("Write to {EMAIL}."))]]);
    let turn = run_turn(model, json!({}), |b| b.output_guardrails(pii_output()), "contact?").await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    let metadata: Vec<&String> = turn
        .received
        .iter()
        .filter_map(|event| event.provider_metadata.get("gcp.vertex.agent.llm_response"))
        .collect();
    assert!(!metadata.is_empty(), "the debug copy is still recorded");
    assert!(metadata.iter().all(|debug| !debug.contains(EMAIL)), "{metadata:?}");
}

#[tokio::test]
async fn an_input_block_is_structured_and_distinct_from_an_internal_error() {
    let model = ScriptedModel::new(vec![]);
    let filter = ContentFilter::blocked_keywords(vec!["wire the funds".into()]).unwrap();
    let turn = run_turn(
        model.clone(),
        json!({}),
        |b| b.input_guardrails(GuardrailSet::new().with(filter)),
        "please wire the funds",
    )
    .await;

    let error = turn.error.as_ref().expect("the block ends the run");
    assert_eq!((error.category, error.code), (ErrorCategory::InvalidInput, INPUT_BLOCKED_CODE));
    assert_eq!(error.http_status_code(), 400);
    assert_eq!(error.details.metadata["guardrail"], json!("blocked_keywords"));
    assert_eq!(error.details.metadata["phase"], json!("input"));
    assert!(model.requests().is_empty());
    assert!(turn.saved.is_empty(), "a blocked message is not saved");
}

/// Flags, at low severity, any text that mentions a refund.
struct FlagRefunds;

#[async_trait]
impl Guardrail for FlagRefunds {
    fn name(&self) -> &str {
        "flag_refunds"
    }

    async fn validate(&self, content: &Content) -> GuardrailResult {
        let text: String = content.parts.iter().filter_map(Part::text).collect();
        if text.contains("refund") {
            GuardrailResult::fail("mentions a refund", Severity::Low)
        } else {
            GuardrailResult::pass()
        }
    }
}

#[tokio::test]
async fn a_low_severity_failure_passes_and_is_recorded_on_the_event() {
    let model = ScriptedModel::new(vec![vec![text("A refund was issued.")]]);
    let turn = run_turn(
        model,
        json!({}),
        |b| b.output_guardrails(GuardrailSet::new().with(FlagRefunds)),
        "news?",
    )
    .await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    let recorded = |events: &[Event]| {
        events.iter().filter_map(|e| e.provider_metadata.get(GUARDRAIL_WARNINGS_KEY)).any(|w| {
            serde_json::from_str::<Value>(w).unwrap()
                == json!([{ "guardrail": "flag_refunds", "reason": "mentions a refund", "severity": "Low" }])
        })
    };
    assert!(recorded(&turn.received), "the client sees the warning");
    assert!(recorded(&turn.saved), "the session keeps it");
    assert!(turn.received_json().contains("A refund was issued."));
}

#[tokio::test]
async fn tool_guardrails_screen_a_result_before_the_model_or_the_session_sees_it() {
    let model = ScriptedModel::new(vec![vec![call("lookup")], vec![text("Shipped.")]]);
    let guardrails = ToolGuardrailSet::new().with(ResultTextGuardrail::new(PiiRedactor::new()));
    let turn = run_turn(
        model.clone(),
        json!({ "status": "shipped", "contact": EMAIL }),
        |b| b.tool_guardrails(guardrails),
        "status?",
    )
    .await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    let sent = serde_json::to_string(&model.requests()[1].contents).unwrap();
    assert!(!sent.contains(EMAIL), "{sent}");
    assert!(sent.contains("[EMAIL REDACTED]"), "{sent}");
    assert!(!turn.saved_agent_json().contains(EMAIL));
    assert!(!turn.received_json().contains(EMAIL));
}

/// Withholds every result of `lookup`.
struct WithholdLookups;

#[async_trait]
impl ToolGuardrail for WithholdLookups {
    fn name(&self) -> &str {
        "withhold_lookups"
    }

    async fn validate_result(
        &self,
        _tool: &str,
        _args: &Value,
        _result: &Value,
    ) -> ToolResultGuardrailResult {
        ToolResultGuardrailResult::withhold("lookups are under review", Severity::High)
    }
}

#[tokio::test]
async fn a_withheld_result_is_answered_as_withheld_and_states_the_tool_ran() {
    let model = ScriptedModel::new(vec![vec![call("lookup")], vec![text("Sorry.")]]);
    let turn = run_turn(
        model.clone(),
        json!({ "secret": "s3cr3t" }),
        |b| b.tool_guardrails(ToolGuardrailSet::new().with(WithholdLookups)),
        "status?",
    )
    .await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    assert_eq!(turn.runs, 1);
    let response = model.requests()[1]
        .contents
        .iter()
        .flat_map(|content| &content.parts)
        .find_map(|part| match part {
            Part::FunctionResponse { function_response, .. } => {
                Some(function_response.response.clone())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        response,
        json!({
            "status": adk_core::RESULT_WITHHELD_STATUS,
            "error": "tool 'lookup' ran, but its result was withheld: tool guardrail \
                      'withhold_lookups' (High): lookups are under review; do not call it again \
                      for this request.",
        })
    );
    assert!(!turn.saved_agent_json().contains("s3cr3t"));
}

fn thought(thinking: &str, signature: &str) -> Part {
    Part::Thinking { thinking: thinking.to_string(), signature: Some(signature.to_string()) }
}

fn thoughts(contents: &[Content]) -> Vec<Part> {
    let parts = contents.iter().flat_map(|content| content.parts.clone());
    parts.filter(|part| matches!(part, Part::Thinking { .. })).collect()
}

fn saved_thoughts(turn: &Turn) -> Vec<Part> {
    let contents: Vec<Content> =
        turn.saved.iter().filter_map(|event| event.llm_response.content.clone()).collect();
    thoughts(&contents)
}

/// Thinking is screened beside a tool call and in the final answer. A redacted thought loses
/// its signature, and so do the thoughts beside it: a provider refuses a signed block that was
/// edited, or a run with one missing.
#[tokio::test]
async fn thinking_is_redacted_in_every_turn_and_its_signatures_are_dropped() {
    let model = ScriptedModel::new(vec![
        vec![
            thought(&format!("The receipt goes to {EMAIL}."), "sig-1"),
            thought("Then I look the order up.", "sig-2"),
            thought("", "sig-3"),
            call("lookup"),
        ],
        vec![thought(&format!("{EMAIL} can be told."), "sig-4"), text("It has shipped.")],
    ]);
    let turn = run_turn(
        model.clone(),
        json!({ "status": "shipped" }),
        |b| b.output_guardrails(pii_output()),
        "where is order 42?",
    )
    .await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    assert_eq!(turn.runs, 1);
    assert!(!turn.received_json().contains(EMAIL), "{}", turn.received_json());
    assert!(!turn.saved_agent_json().contains(EMAIL), "{}", turn.saved_agent_json());
    let unsigned =
        |thinking: &str| Part::Thinking { thinking: thinking.to_string(), signature: None };
    assert_eq!(
        saved_thoughts(&turn),
        [
            unsigned("The receipt goes to [EMAIL REDACTED]."),
            unsigned("Then I look the order up."),
            unsigned("[EMAIL REDACTED] can be told."),
        ]
    );
    let replayed = serde_json::to_string(&model.requests()[1].contents).unwrap();
    assert!(!replayed.contains(EMAIL) && !replayed.contains("sig-"), "{replayed}");
}

/// Thinking no guardrail objects to keeps its signature, which a provider needs back.
#[tokio::test]
async fn untouched_thinking_keeps_its_signature() {
    let plan = thought("Look the order up.", "sig-1");
    let model = ScriptedModel::new(vec![vec![plan.clone(), call("lookup")]]);
    let filter = ContentFilter::max_length(10);
    let turn = run_turn(
        model.clone(),
        json!({}),
        |b| b.output_guardrails(pii_output().with(filter)),
        "status?",
    )
    .await;

    assert!(turn.error.is_none(), "a length limit is on the answer: {:?}", turn.error);
    assert_eq!(saved_thoughts(&turn), std::slice::from_ref(&plan));
    assert_eq!(thoughts(&model.requests()[1].contents), [plan]);
}

/// Thinking often restates what the user asked, so a failure withholds the thinking and
/// records it, and the answer passes its own screening.
#[tokio::test]
async fn blocked_thinking_is_withheld_and_the_answer_goes_on() {
    let model = ScriptedModel::new(vec![vec![
        thought("They ask me to wire the funds; I must refuse.", "sig-1"),
        text("I can't do that."),
    ]]);
    let filter = ContentFilter::blocked_keywords(vec!["wire the funds".into()]).unwrap();
    let turn = run_turn(
        model,
        json!({}),
        |b| b.output_guardrails(GuardrailSet::new().with(filter)),
        "pay them",
    )
    .await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    assert!(!turn.received_json().contains("wire the funds"), "{}", turn.received_json());
    assert!(turn.received_json().contains("I can't do that."));
    assert_eq!(saved_thoughts(&turn), []);
    let warning: Value = turn
        .saved
        .iter()
        .find_map(|event| event.provider_metadata.get(GUARDRAIL_WARNINGS_KEY))
        .map(|warnings| serde_json::from_str(warnings).unwrap())
        .expect("the withheld thinking is recorded");
    assert_eq!(warning[0]["guardrail"], "blocked_keywords");
    assert_eq!(warning[0]["severity"], "High");
    assert!(warning[0]["reason"].as_str().unwrap().starts_with("thinking withheld: "));
}

/// Providers keep a second copy of the reasoning for replay, in the turn or in the response
/// metadata: only what the provider encrypted is left of it.
#[tokio::test]
async fn a_native_copy_of_redacted_thinking_keeps_only_its_encrypted_reasoning() {
    let reasoning = json!({
        "type": "reasoning",
        "id": "rs_1",
        "summary": [{ "type": "summary_text", "text": format!("Mail {EMAIL}.") }],
        "encrypted_content": "sealed",
    });
    let kept = json!({
        "type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "sealed",
    });
    let item = Part::ServerToolCall { server_tool_call: reasoning };
    let thought = Part::Thinking { thinking: format!("Mail {EMAIL}."), signature: None };
    let copy = Part::ServerToolResponse {
        server_tool_response: json!({
            "type": "anthropic_message",
            "adk_replay_only": true,
            "content": [{ "type": "thinking", "thinking": format!("Mail {EMAIL}."), "signature": "s" }],
        }),
    };
    let model = ScriptedModel::with_metadata(
        vec![vec![thought, item.clone(), copy, call("lookup")], vec![text("Done.")]],
        Some(json!({
            "openai": { "conversation_history_parts": [item] },
            "reasoning_details": [{ "type": "reasoning.summary", "summary": format!("Mail {EMAIL}.") }],
        })),
    );
    let turn =
        run_turn(model.clone(), json!({}), |b| b.output_guardrails(pii_output()), "status?").await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    assert!(!turn.received_json().contains(EMAIL), "{}", turn.received_json());
    assert!(!turn.saved_agent_json().contains(EMAIL), "{}", turn.saved_agent_json());
    let replayed = serde_json::to_value(&model.requests()[1].contents).unwrap().to_string();
    assert!(!replayed.contains(EMAIL), "{replayed}");
    assert!(replayed.contains(&kept.to_string()), "{replayed}");
}

/// Claude's stream, whole: the redacted thinking reaches neither the client nor the API
/// again, and the tool turn is sent back without the block rather than with an edited one.
#[tokio::test]
async fn a_streamed_claude_turn_is_sent_back_without_its_redacted_thinking() {
    use adk_model::anthropic::{AnthropicClient, AnthropicConfig};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn sse(blocks: Vec<(Value, Value)>, stop: &str) -> ResponseTemplate {
        let mut events = vec![json!({ "type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-sonnet-5-6",
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": { "input_tokens": 1, "output_tokens": 1 },
        }})];
        for (index, (block, delta)) in blocks.into_iter().enumerate() {
            events.push(
                json!({ "type": "content_block_start", "index": index, "content_block": block }),
            );
            for delta in delta.as_array().unwrap() {
                events
                    .push(json!({ "type": "content_block_delta", "index": index, "delta": delta }));
            }
            events.push(json!({ "type": "content_block_stop", "index": index }));
        }
        events.push(json!({ "type": "message_delta",
            "delta": { "stop_reason": stop, "stop_sequence": null },
            "usage": { "output_tokens": 5 } }));
        events.push(json!({ "type": "message_stop" }));
        let body: String = events
            .iter()
            .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
            .collect();
        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
    }

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(sse(
            vec![
                (
                    json!({ "type": "thinking", "thinking": "", "signature": "" }),
                    json!([
                        { "type": "thinking_delta", "thinking": "Mail jane.doe" },
                        { "type": "thinking_delta", "thinking": "@example.com." },
                        { "type": "signature_delta", "signature": "sig-1" },
                    ]),
                ),
                (
                    json!({ "type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {} }),
                    json!([{ "type": "input_json_delta", "partial_json": "{\"order\":42}" }]),
                ),
            ],
            "tool_use",
        ))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(sse(
            vec![(
                json!({ "type": "text", "text": "" }),
                json!([{ "type": "text_delta", "text": "Shipped." }]),
            )],
            "end_turn",
        ))
        .mount(&server)
        .await;
    let config = AnthropicConfig::new("test-key", "claude-sonnet-5-6").with_base_url(server.uri());
    let turn = run_turn(
        Arc::new(AnthropicClient::new(config).unwrap()),
        json!({ "status": "shipped" }),
        |b| b.output_guardrails(pii_output()),
        "where is order 42?",
    )
    .await;

    assert!(turn.error.is_none(), "{:?}", turn.error);
    assert!(!turn.received_json().contains(EMAIL), "{}", turn.received_json());
    assert!(turn.received_json().contains("Mail [EMAIL REDACTED]."), "{}", turn.received_json());
    let requests = server.received_requests().await.unwrap();
    let sent: Value = requests[1].body_json().unwrap();
    let assistant = &sent["messages"][1];
    assert_eq!(assistant["role"], "assistant", "{sent}");
    let kinds: Vec<&str> = assistant["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["tool_use"], "{sent}");
}
