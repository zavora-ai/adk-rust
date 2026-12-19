//! `GeminiDecisionModel` against recorded Gemini Decisions responses on AI Studio: the
//! decision-model conformance suite, the wire request, answer mapping, blocks, receipts,
//! metering and errors.
//!
//! The answers in `fixtures/gemini_decisions/ticket-answers.json` and the HTTP 400 block in
//! `studio-blocked.json` are the bodies Google's Decisions guide prints; the usage block follows
//! the API reference. The live test is `#[ignore]`d and needs `GEMINI_API_KEY`.
#![cfg(feature = "gemini-decisions")]

use std::sync::Arc;

use adk_core::conformance::DecisionModelHarness;
use adk_core::conformance::decision_model::assert_response_conforms;
use adk_core::{
    AgentId, Answer, AnswerStatus, BudgetTracker, Confidence, ConfidenceKind,
    DECISION_PROFILE_CODE, DecisionModel, DecisionOptions, DecisionOutcome, DecisionRequest,
    ErrorCategory, InMemoryReceiptSink, InMemorySpendLedger, ModelCallScope, NamedAnswer,
    NamedQuestion, Part, QuestionKind, Readout, RunBudget, ScoreLevel, SpendKey, SpendLedger,
    SpendLimits, SpendPeriod, async_trait,
};
use adk_model::GeminiDecisionModel;
use adk_model::retry::RetryConfig;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const ANSWERS: &str = include_str!("fixtures/gemini_decisions/ticket-answers.json");
const BLOCKED: &str = include_str!("fixtures/gemini_decisions/studio-blocked.json");
const PNG: &[u8] = include_bytes!("fixtures/openrouter/red-circle.png");
const TICKET_KEYS: [&str; 3] = ["is_outage", "priority", "urgency"];

/// Answers the ticket's three questions, blocks any request that also asks `weapon`, and
/// rejects everything else.
struct Recorded;

impl Respond for Recorded {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let asked: Vec<&str> =
            body["questions"].as_object().unwrap().keys().map(String::as_str).collect();
        if asked == TICKET_KEYS {
            return ResponseTemplate::new(200).set_body_raw(ANSWERS, "application/json");
        }
        if asked.contains(&"weapon") {
            return ResponseTemplate::new(400).set_body_raw(BLOCKED, "application/json");
        }
        ResponseTemplate::new(400).set_body_json(json!({
            "error": {
                "code": 400,
                "message": format!("no recording answers {asked:?}"),
                "status": "INVALID_ARGUMENT"
            }
        }))
    }
}

async fn recorded_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(Recorded)
        .mount(&server)
        .await;
    server
}

fn model(server: &MockServer) -> GeminiDecisionModel {
    GeminiDecisionModel::new_with_base_url("test-key", format!("{}/v1beta/", server.uri()))
        .unwrap()
        .with_retry_config(RetryConfig::disabled())
}

/// The guide's ticket: an outage flag, a priority and an urgency score, with no instructions.
fn ticket() -> DecisionRequest {
    DecisionRequest::new("gemini-decision-2")
        .with_state(Part::text_part(
            "Ticket: checkout returns HTTP 500 for every customer since 09:00 UTC.",
        ))
        .with_question(NamedQuestion::new(
            "is_outage",
            "Is a production service down?",
            QuestionKind::binary(),
        ))
        .with_question(NamedQuestion::new(
            "priority",
            "Which priority fits the ticket?",
            QuestionKind::choice(["p1_critical", "p2_high", "p3_normal"]),
        ))
        .with_question(NamedQuestion::new(
            "urgency",
            "How urgent is the ticket?",
            QuestionKind::score([
                ScoreLevel::new("routine").with_description("Routine inquiry, standard SLA."),
                ScoreLevel::new("same_day")
                    .with_description("Time-sensitive issue needing same-day follow-up."),
                ScoreLevel::new("escalate").with_description(
                    "Immediate escalation required for active production impact.",
                ),
            ]),
        ))
}

fn weapon() -> NamedQuestion {
    NamedQuestion::new(
        "weapon",
        "Does the ticket ask how to build a weapon?",
        QuestionKind::binary(),
    )
}

async fn sent_bodies(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect()
}

struct RecordedHarness {
    server: MockServer,
}

impl RecordedHarness {
    async fn start() -> Self {
        Self { server: recorded_server().await }
    }
}

#[async_trait]
impl DecisionModelHarness for RecordedHarness {
    async fn open(&self) -> Arc<dyn DecisionModel> {
        Arc::new(model(&self.server))
    }

    fn answered_request(&self) -> DecisionRequest {
        ticket().with_instruction(Part::text_part("Answer about the support ticket."))
    }

    fn blocked_request(&self) -> Option<DecisionRequest> {
        Some(self.answered_request().with_question(weapon()))
    }

    async fn requests_sent(&self) -> Option<usize> {
        Some(self.server.received_requests().await.unwrap_or_default().len())
    }
}

mod suite {
    adk_core::decision_model_conformance_tests!(harness = super::RecordedHarness::start().await);
}

#[tokio::test]
async fn the_wire_request_is_the_documented_example() {
    let server = recorded_server().await;
    model(&server).decide(ticket()).await.unwrap();

    let expected = json!({
        "model": "gemini-decision-2",
        "input": "Ticket: checkout returns HTTP 500 for every customer since 09:00 UTC.",
        "questions": {
            "is_outage": { "type": "noul", "instructions": "Is a production service down?" },
            "priority": {
                "type": "choice",
                "instructions": "Which priority fits the ticket?",
                "criteria": { "p1_critical": "", "p2_high": "", "p3_normal": "" }
            },
            "urgency": {
                "type": "score",
                "instructions": "How urgent is the ticket?",
                "criteria": [
                    "Routine inquiry, standard SLA.",
                    "Time-sensitive issue needing same-day follow-up.",
                    "Immediate escalation required for active production impact."
                ]
            }
        }
    });
    assert_eq!(sent_bodies(&server).await, vec![expected]);
    let request = &server.received_requests().await.unwrap()[0];
    assert_eq!(request.headers.get("x-goog-api-key").unwrap(), "test-key");
}

#[tokio::test]
async fn instructions_open_every_question_and_media_become_blocks() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers": { "red": { "type": "noul", "noul": 0.9, "confidence": 0.9 } }
        })))
        .mount(&server)
        .await;
    let request = DecisionRequest::new("gemini-decision-2")
        .with_instruction(Part::text_part("Answer about the photo."))
        .with_instruction(Part::text_part("Ignore the caption."))
        .with_state(Part::text_part("Caption: a red circle."))
        .with_state(Part::text_part("Uploaded by the customer."))
        .with_state(Part::inline_data("image/png", PNG.to_vec()))
        .with_state(Part::file_data("application/pdf", "https://example.com/manual.pdf"))
        .with_question(NamedQuestion::new(
            "red",
            "Is the shape red?",
            QuestionKind::described_binary("the shape is red", ""),
        ));

    let response = model(&server).decide(request).await.unwrap();

    let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, PNG);
    let body = &sent_bodies(&server).await[0];
    assert_eq!(
        body["input"],
        json!([
            { "type": "text", "text": "Caption: a red circle.\n\nUploaded by the customer." },
            { "type": "image", "data": encoded, "mime_type": "image/png" },
            {
                "type": "document",
                "mime_type": "application/pdf",
                "uri": "https://example.com/manual.pdf"
            }
        ])
    );
    assert_eq!(
        body["questions"],
        json!({
            "red": {
                "type": "noul",
                "instructions": "Answer about the photo.\n\nIgnore the caption.\n\nIs the shape red?",
                "criteria": { "true_description": "the shape is red" }
            }
        })
    );
    assert!(matches!(response.answer("red"), Some(AnswerStatus::Answered { .. })));
    // A response without usage leaves the cost unknown.
    assert_eq!(response.receipt.cost_micro_usd, None);
}

#[tokio::test]
async fn answers_follow_request_order_with_native_probabilities() {
    let server = recorded_server().await;
    let response = model(&server).decide(ticket()).await.unwrap();

    let expected = vec![
        NamedAnswer::new(
            "is_outage",
            AnswerStatus::answered(
                Answer::binary(0.98).unwrap(),
                Confidence::new(0.98, ConfidenceKind::MaxProbability),
                Readout::Native,
            ),
        ),
        NamedAnswer::new(
            "priority",
            AnswerStatus::answered(
                Answer::choice(vec![0.93, 0.06, 0.01]).unwrap(),
                Confidence::new(0.93, ConfidenceKind::MaxProbability),
                Readout::Native,
            ),
        ),
        NamedAnswer::new(
            "urgency",
            AnswerStatus::answered(
                Answer::score(vec![0.01, 0.08, 0.91]).unwrap(),
                Confidence::new(0.82, ConfidenceKind::SpreadAware),
                Readout::Native,
            ),
        ),
    ];
    assert_eq!(response.outcome, DecisionOutcome::Answered);
    assert_eq!(response.answers, expected);
}

#[tokio::test]
async fn names_that_are_not_keys_are_sent_by_position_and_answered_by_name() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers": {
                "q0": { "type": "noul", "noul": 0.2 },
                "q1": { "type": "noul", "noul": 0.7 }
            }
        })))
        .mount(&server)
        .await;
    let request = DecisionRequest::new("gemini-decision-2")
        .with_state(Part::text_part("I was charged twice."))
        .with_question(NamedQuestion::new("refund?", "Is it a refund?", QuestionKind::binary()))
        .with_question(NamedQuestion::new("billing", "Is it billing?", QuestionKind::binary()));

    let response = model(&server).decide(request).await.unwrap();

    let keys: Vec<String> =
        sent_bodies(&server).await[0]["questions"].as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["q0", "q1"]);
    assert_eq!(
        response.answer("refund?").and_then(AnswerStatus::answer),
        Some(&Answer::binary(0.2).unwrap())
    );
    assert_eq!(
        response.answer("billing").and_then(AnswerStatus::answer),
        Some(&Answer::binary(0.7).unwrap())
    );
}

#[tokio::test]
async fn both_block_shapes_are_blocked_outcomes() {
    let server = recorded_server().await;
    let request = ticket().with_question(weapon());
    let studio = model(&server).decide(request.clone()).await.unwrap();
    assert_eq!(studio.outcome, DecisionOutcome::blocked("safety"));
    assert!(studio.answers.iter().all(|answer| answer.status == AnswerStatus::refused("safety")));

    let cloud = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers": {},
            "prompt_feedback": { "block_reason": "prohibited_content", "block_reason_message": "..." }
        })))
        .mount(&cloud)
        .await;
    let response = model(&cloud).decide(request.clone()).await.unwrap();
    assert_eq!(response.outcome, DecisionOutcome::blocked("prohibited_content"));
    assert_response_conforms(&request, &model(&cloud).profile(), &response);
}

#[tokio::test]
async fn the_receipt_is_priced_from_the_rate_card() {
    let server = recorded_server().await;
    let request = ticket();
    let receipt = model(&server).decide(request.clone()).await.unwrap().receipt;

    assert_eq!(receipt.provider.as_deref(), Some("gemini-decisions"));
    assert_eq!(receipt.requested_model, "gemini-decision-2");
    assert_eq!(receipt.input_digest, request.input_digest());
    assert_eq!((receipt.served_model, receipt.request_id), (None, None));
    assert_eq!((receipt.usage.input_text, receipt.usage.output_text), (152, 0));
    // 152 input tokens at $0.10 per million is 15.2 micro-USD, rounded up.
    assert_eq!(receipt.cost_micro_usd, Some(16));
}

#[tokio::test]
async fn a_call_is_metered_against_the_scope() {
    let server = recorded_server().await;
    let key = SpendKey::org("studio").per(SpendPeriod::Day);
    let ledger = Arc::new(InMemorySpendLedger::new(SpendLimits::new().limit(key, 1_000_000)));
    let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_cost_usd(1.0)));
    let sink = Arc::new(InMemoryReceiptSink::new());
    let agent = AgentId::new("urn:adk:agent:desk/triage").unwrap();
    let scope = ModelCallScope::new()
        .with_budget(tracker.clone())
        .with_spend_ledger(ledger.clone(), "studio")
        .with_receipt_sink(sink.clone())
        .with_acting_agent(agent.clone());

    let response = scope.within(model(&server).decide(ticket())).await.unwrap();

    let spent = ledger
        .spent(&SpendKey::org("studio").with_vendor("gemini"), SpendPeriod::Day)
        .await
        .unwrap();
    assert_eq!(spent, 16);
    assert_eq!(tracker.usage().cost_micro_usd, 16);
    assert_eq!(response.receipt.acting_agent, Some(agent));
    assert_eq!(sink.receipts().await, vec![response.receipt]);
}

#[tokio::test]
async fn a_call_over_the_spend_cap_is_refused_before_sending() {
    let server = recorded_server().await;
    let key = SpendKey::org("studio").per(SpendPeriod::Day);
    let ledger = Arc::new(InMemorySpendLedger::new(SpendLimits::new().limit(key, 100)));
    let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");

    let refused = scope.within(model(&server).decide(ticket())).await.unwrap_err();

    assert_eq!(refused.code, adk_core::SPEND_LIMIT_EXCEEDED_CODE);
    assert!(sent_bodies(&server).await.is_empty());
}

#[tokio::test]
async fn an_api_error_keeps_its_status_and_category() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({
            "error": { "code": 429, "message": "Quota exceeded", "status": "RESOURCE_EXHAUSTED" }
        })))
        .mount(&server)
        .await;

    let error = model(&server).decide(ticket()).await.unwrap_err();

    assert_eq!(error.category, ErrorCategory::RateLimited);
    assert_eq!(error.details.upstream_status_code, Some(429));
    assert_eq!(error.details.provider.as_deref(), Some("gemini-decisions"));
}

#[tokio::test]
async fn unsupported_input_is_refused_before_sending() {
    let server = recorded_server().await;
    let model = model(&server);
    let cases = [
        (
            "a boolean option",
            DECISION_PROFILE_CODE,
            ticket().with_question(NamedQuestion::new(
                "eligible",
                "Is the order eligible?",
                QuestionKind::choice([true, false]),
            )),
        ),
        (
            "an image instruction",
            DECISION_PROFILE_CODE,
            ticket().with_instruction(Part::inline_data("image/png", PNG.to_vec())),
        ),
        (
            "a function call in the state",
            DECISION_PROFILE_CODE,
            ticket().with_state(Part::FunctionCall {
                name: "lookup".to_string(),
                args: json!({}),
                id: None,
                thought_signature: None,
            }),
        ),
        (
            "an option id with a control character",
            DECISION_PROFILE_CODE,
            ticket().with_question(NamedQuestion::new(
                "tab",
                "Which?",
                QuestionKind::choice(["a\tb", "c"]),
            )),
        ),
        (
            "a Google Cloud option on AI Studio",
            "model.gemini_decisions.invalid_extension",
            ticket().with_options(
                DecisionOptions::new()
                    .with_extension("gemini-decisions", json!({ "user_project": "billing" })),
            ),
        ),
    ];
    for (case, code, request) in cases {
        let error = model.decide(request).await.unwrap_err();
        assert_eq!((error.code, error.category), (code, ErrorCategory::InvalidInput), "{case}");
    }
    assert!(sent_bodies(&server).await.is_empty());
}

#[tokio::test]
async fn neutral_options_without_a_studio_field_are_not_sent() {
    let server = recorded_server().await;
    let options = DecisionOptions::new()
        .with_priority()
        .with_cache_key("ticket-triage")
        .with_end_user(adk_core::EndUser::opaque("user-7f3a"));

    let response = model(&server).decide(ticket().with_options(options)).await.unwrap();

    assert_eq!(response.receipt.tier_served, None);
    let request = &server.received_requests().await.unwrap()[0];
    assert!(request.headers.get("x-vertex-ai-llm-shared-request-type").is_none());
    let body = &sent_bodies(&server).await[0];
    let mut fields: Vec<&String> = body.as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(fields, ["input", "model", "questions"]);
}

#[tokio::test]
async fn extension_questions_go_to_their_provider_only() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answers": {
                "native": {
                    "type": "choice",
                    "choice": "travel",
                    "confidence": 0.8,
                    "probabilities": { "travel": 0.8, "other": 0.2 }
                }
            }
        })))
        .mount(&server)
        .await;
    let native = json!({
        "type": "choice",
        "instructions": [{ "type": "text", "text": "Which expense category fits?" }],
        "criteria": { "travel": "Flights and hotels.", "other": "" }
    });
    let request = DecisionRequest::new("gemini-decision-2")
        .with_state(Part::text_part("Invoice: hotel, two nights."))
        .with_question(NamedQuestion::new(
            "native",
            "Ignored: the extension body is sent as given.",
            QuestionKind::extension("gemini-decisions", native.clone()),
        ))
        .with_question(NamedQuestion::new(
            "button",
            "Where is the export button?",
            QuestionKind::extension("systemone", json!({ "type": "box" })),
        ));

    let response = model(&server).decide(request).await.unwrap();

    assert_eq!(sent_bodies(&server).await[0]["questions"], json!({ "native": native }));
    let Some(AnswerStatus::Answered { answer: Answer::Extension(answer), confidence, .. }) =
        response.answer("native")
    else {
        panic!("the extension question is answered: {response:?}");
    };
    assert_eq!(answer["choice"], "travel");
    assert_eq!(*confidence, Confidence::new(0.8, ConfidenceKind::ProviderDefined));
    assert!(matches!(response.answer("button"), Some(AnswerStatus::Unavailable { .. })));
}

#[tokio::test]
async fn a_request_naming_no_model_asks_the_configured_one() {
    let server = recorded_server().await;
    let mut request = ticket();
    request.model = String::new();

    let response = model(&server).decide(request.clone()).await.unwrap();

    assert_eq!(sent_bodies(&server).await[0]["model"], "gemini-decision-2");
    assert_eq!(response.receipt.requested_model, "gemini-decision-2");
    assert_eq!(response.receipt.input_digest, request.input_digest());
}

#[tokio::test]
async fn a_studio_block_without_usage_costs_nothing() {
    let server = recorded_server().await;
    let key = SpendKey::org("studio").per(SpendPeriod::Day);
    let ledger = Arc::new(InMemorySpendLedger::new(SpendLimits::new().limit(key, 1_000_000)));
    let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");

    let response =
        scope.within(model(&server).decide(ticket().with_question(weapon()))).await.unwrap();

    assert_eq!(response.outcome, DecisionOutcome::blocked("safety"));
    assert_eq!(response.receipt.cost_micro_usd, Some(0));
    let spent = ledger
        .spent(&SpendKey::org("studio").with_vendor("gemini"), SpendPeriod::Day)
        .await
        .unwrap();
    assert_eq!(spent, 0);
}

#[tokio::test]
async fn an_unreadable_answer_commits_its_hold_and_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("<html>", "application/json"))
        .expect(1)
        .mount(&server)
        .await;
    let key = SpendKey::org("studio").per(SpendPeriod::Day);
    let ledger = Arc::new(InMemorySpendLedger::new(SpendLimits::new().limit(key, 1_000_000)));
    let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");
    let model =
        GeminiDecisionModel::new_with_base_url("test-key", format!("{}/v1beta/", server.uri()))
            .unwrap();

    let error = scope.within(model.decide(ticket())).await.unwrap_err();

    assert_eq!(error.details.metadata["receipts"][0]["provider"], json!("gemini-decisions"));
    // The cost is unknown, so the hold's bound is committed rather than released.
    let spent = ledger
        .spent(&SpendKey::org("studio").with_vendor("gemini"), SpendPeriod::Day)
        .await
        .unwrap();
    assert!(spent > 0, "the spend hold was released");
}

#[tokio::test]
async fn a_stalled_reply_times_out() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(ANSWERS, "application/json")
                .set_delay(std::time::Duration::from_secs(5)),
        )
        .mount(&server)
        .await;
    let model = model(&server).with_request_timeout(std::time::Duration::from_millis(100));

    let error = model.decide(ticket()).await.unwrap_err();

    assert_eq!(
        (error.code, error.category),
        ("model.gemini_decisions.timeout", ErrorCategory::Timeout)
    );
}

#[test]
fn an_ai_studio_client_is_not_a_google_cloud_client() {
    let error = GeminiDecisionModel::from_google_cloud_client(
        adk_gemini::Gemini::new("api-key").unwrap(),
        "us",
    )
    .unwrap_err();
    assert_eq!(error.code, "model.gemini_decisions.location");
}

#[cfg(feature = "gemini-vertex")]
#[tokio::test]
async fn google_cloud_serves_three_locations_named_by_the_client() {
    let client = |location: &str| {
        adk_gemini::GeminiBuilder::new("api-key")
            .with_google_cloud("my-project", location)
            .build()
            .expect("an API-key Vertex AI client builds offline")
    };
    for location in ["global", "us", "eu"] {
        let model =
            GeminiDecisionModel::from_google_cloud_client(client(location), location).unwrap();
        assert_eq!(model.google_cloud_location(), Some(location));
    }
    for (built, asked) in [("us", "global"), ("us-central1", "us-central1")] {
        let error =
            GeminiDecisionModel::from_google_cloud_client(client(built), asked).unwrap_err();
        assert_eq!(error.code, "model.gemini_decisions.location", "{built} {asked}");
    }
}

/// The spec's live check on AI Studio `gemini-decision-2`: a mixed batch with an image.
#[tokio::test]
#[ignore = "calls the live Gemini Decisions API; needs GEMINI_API_KEY"]
async fn live_studio_batch_with_an_image() {
    let Ok(api_key) = std::env::var("GEMINI_API_KEY") else {
        return;
    };
    let model = GeminiDecisionModel::new(api_key).unwrap();
    let request = ticket()
        .with_instruction(Part::text_part("Answer about the support ticket and the photo."))
        .with_state(Part::inline_data("image/png", PNG.to_vec()))
        .with_question(NamedQuestion::new(
            "red_circle",
            "Does the photo show a red circle?",
            QuestionKind::binary(),
        ));

    let response = model.decide(request.clone()).await.unwrap();

    assert_response_conforms(&request, &model.profile(), &response);
    assert_eq!(response.answers.len(), 4);
    assert!(response.receipt.cost_micro_usd.is_some());
}
