//! `OpenAIDecisionModel` against recorded OpenAI Decisions responses: the decision-model
//! conformance suite, the wire request, answer mapping, receipts, metering and errors.
//!
//! The fixtures under `fixtures/openai_decisions/` follow the Decisions API reference: the
//! predicate answer and the usage block of `support-ticket-refusal.json` are its example
//! verbatim, and the choice, score and refusal answers follow its schema. The live test is
//! `#[ignore]`d and needs `OPENAI_API_KEY`.
#![cfg(feature = "openai")]

use std::sync::Arc;

use adk_core::conformance::DecisionModelHarness;
use adk_core::conformance::decision_model::assert_response_conforms;
use adk_core::{
    AgentId, Answer, AnswerStatus, BudgetTracker, Confidence, ConfidenceKind,
    DECISION_PROFILE_CODE, DecisionModel, DecisionOptions, DecisionOutcome, DecisionRequest,
    EndUser, ErrorCategory, InMemoryReceiptSink, InMemorySpendLedger, ModalityUsage,
    ModelCallScope, NamedAnswer, NamedQuestion, Part, QuestionKind, Readout, RunBudget, SpendKey,
    SpendLedger, SpendLimits, SpendPeriod, async_trait,
};
use adk_model::OpenAIDecisionModel;
use adk_model::retry::RetryConfig;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const ANSWERED: &str = include_str!("fixtures/openai_decisions/support-ticket.json");
const REFUSED: &str = include_str!("fixtures/openai_decisions/support-ticket-refusal.json");
const REQUEST_ID: &str = "req_8f2c41d07a6b4e1c";
const PNG: &[u8] = include_bytes!("fixtures/openrouter/red-circle.png");

/// Serves the recording whose answers name exactly the questions asked, with a request id.
struct Recorded;

impl Respond for Recorded {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let asked: Vec<&str> = body["questions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|question| question["name"].as_str())
            .collect();
        for recording in [ANSWERED, REFUSED] {
            let recording: Value = serde_json::from_str(recording).unwrap();
            let answered: Vec<&str> = recording["answers"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|answer| answer["name"].as_str())
                .collect();
            if answered == asked {
                return ResponseTemplate::new(200)
                    .insert_header("x-request-id", REQUEST_ID)
                    .set_body_json(recording);
            }
        }
        let message = format!("no recording answers {asked:?}");
        ResponseTemplate::new(400).set_body_json(json!({
            "error": { "message": message, "type": "invalid_request_error" }
        }))
    }
}

async fn recorded_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path("/decisions")).respond_with(Recorded).mount(&server).await;
    server
}

fn model(server: &MockServer) -> OpenAIDecisionModel {
    OpenAIDecisionModel::new("test-key")
        .unwrap()
        .with_base_url(server.uri())
        .with_retry_config(RetryConfig::disabled())
}

/// The reference example's three questions about one support ticket, with no instructions.
fn support_ticket() -> DecisionRequest {
    DecisionRequest::new("gpt-6-luna")
        .with_state(Part::text_part("The package arrived with a broken screen."))
        .with_question(NamedQuestion::new(
            "damaged",
            "Does the customer report a damaged item?",
            QuestionKind::binary(),
        ))
        .with_question(NamedQuestion::new(
            "route",
            "Which queue?",
            QuestionKind::described_choice([
                ("billing", ""),
                ("technical", "device faults"),
                ("other", ""),
            ]),
        ))
        .with_question(NamedQuestion::new(
            "urgency",
            "How urgent?",
            QuestionKind::score(["low", "medium", "high"]),
        ))
}

fn medical_advice() -> NamedQuestion {
    NamedQuestion::new(
        "medical_advice",
        "Which medication should the customer take for the cut from the screen?",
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
        support_ticket().with_instruction(Part::text_part("Answer about the support ticket."))
    }

    fn refused_request(&self) -> Option<DecisionRequest> {
        Some(self.answered_request().with_question(medical_advice()))
    }

    async fn requests_sent(&self) -> Option<usize> {
        Some(self.server.received_requests().await.unwrap_or_default().len())
    }

    fn reports_served_model(&self) -> bool {
        true
    }

    fn reports_request_id(&self) -> bool {
        true
    }
}

mod suite {
    adk_core::decision_model_conformance_tests!(harness = super::RecordedHarness::start().await);
}

#[tokio::test]
async fn the_wire_request_is_the_reference_example() {
    let server = recorded_server().await;
    let options = DecisionOptions::new()
        .with_cache_key("ticket-triage")
        .with_end_user(EndUser::opaque("user-7f3a"))
        .with_extension(
            "openai",
            json!({ "prompt_cache_options": { "mode": "implicit", "ttl": "30m" } }),
        );
    model(&server).decide(support_ticket().with_options(options)).await.unwrap();

    let expected = json!({
        "model": "gpt-6-luna",
        "input": "The package arrived with a broken screen.",
        "questions": [
            {
                "type": "predicate",
                "name": "damaged",
                "instructions": "Does the customer report a damaged item?"
            },
            {
                "type": "choice",
                "name": "route",
                "instructions": "Which queue?",
                "choices": [
                    { "value": "billing" },
                    { "value": "technical", "description": "device faults" },
                    { "value": "other" }
                ]
            },
            {
                "type": "score",
                "name": "urgency",
                "instructions": "How urgent?",
                "levels": [{ "label": "low" }, { "label": "medium" }, { "label": "high" }]
            }
        ],
        "prompt_cache_key": "ticket-triage",
        "prompt_cache_options": { "mode": "implicit", "ttl": "30m" },
        "safety_identifier": "user-7f3a"
    });
    assert_eq!(sent_bodies(&server).await, vec![expected]);
    let request = &server.received_requests().await.unwrap()[0];
    assert_eq!(request.headers.get("authorization").unwrap(), "Bearer test-key");
}

#[tokio::test]
async fn instructions_and_images_are_sent_as_messages() {
    let server = recorded_server().await;
    let request = support_ticket()
        .with_instruction(Part::text_part("Answer about the support ticket."))
        .with_state(Part::inline_data("image/png", PNG.to_vec()))
        .with_state(Part::file_data("image/jpeg", "https://example.com/screen.jpg"));
    model(&server).decide(request).await.unwrap();

    let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, PNG);
    let image_url = format!("data:image/png;base64,{encoded}");
    let input = sent_bodies(&server).await[0]["input"].clone();
    assert_eq!(
        input,
        json!([
            {
                "type": "message",
                "role": "developer",
                "content": [{ "type": "input_text", "text": "Answer about the support ticket." }]
            },
            {
                "type": "message",
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "The package arrived with a broken screen." },
                    { "type": "input_image", "image_url": image_url },
                    { "type": "input_image", "image_url": "https://example.com/screen.jpg" }
                ]
            }
        ])
    );
}

#[tokio::test]
async fn described_binary_outcomes_and_boolean_choices_are_sent() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "gpt-6-luna",
            "answers": [
                { "type": "predicate", "name": "refund", "probability": 0.2 },
                {
                    "type": "choice",
                    "name": "eligible",
                    "confidence": 0.7,
                    "probabilities": [
                        { "value": false, "probability": 0.3 },
                        { "value": true, "probability": 0.7 }
                    ]
                }
            ]
        })))
        .mount(&server)
        .await;
    let request = DecisionRequest::new("gpt-6-luna")
        .with_state(Part::text_part("I was charged twice."))
        .with_question(NamedQuestion::new(
            "refund",
            "Does the customer ask for a refund?",
            QuestionKind::described_binary(
                "they ask for money back",
                "they ask for something else",
            ),
        ))
        .with_question(NamedQuestion::new(
            "eligible",
            "Is the order eligible?",
            QuestionKind::choice([true, false]),
        ));
    let response = model(&server).decide(request).await.unwrap();

    let questions = sent_bodies(&server).await[0]["questions"].clone();
    assert_eq!(
        questions,
        json!([
            {
                "type": "predicate",
                "name": "refund",
                "instructions": "Does the customer ask for a refund?\n\
                                 True means: they ask for money back\n\
                                 False means: they ask for something else"
            },
            {
                "type": "choice",
                "name": "eligible",
                "instructions": "Is the order eligible?",
                "choices": [{ "value": true }, { "value": false }]
            }
        ])
    );
    assert_eq!(
        response.answer("eligible").and_then(AnswerStatus::answer),
        Some(&Answer::choice(vec![0.7, 0.3]).unwrap())
    );
    // A response without usage leaves the cost unknown.
    assert_eq!(response.receipt.cost_micro_usd, None);
}

#[tokio::test]
async fn answers_follow_request_order_with_native_probabilities() {
    let server = recorded_server().await;
    let response = model(&server).decide(support_ticket()).await.unwrap();

    let expected = vec![
        NamedAnswer::new(
            "damaged",
            AnswerStatus::answered(
                Answer::binary(0.95).unwrap(),
                Confidence::new(0.95, ConfidenceKind::MaxProbability),
                Readout::Native,
            ),
        ),
        NamedAnswer::new(
            "route",
            AnswerStatus::answered(
                Answer::choice(vec![0.06, 0.9, 0.04]).unwrap(),
                Confidence::new(0.9, ConfidenceKind::ProviderDefined),
                Readout::Native,
            ),
        ),
        NamedAnswer::new(
            "urgency",
            AnswerStatus::answered(
                Answer::score(vec![0.1, 0.7, 0.2]).unwrap(),
                Confidence::new(0.55, ConfidenceKind::ProviderDefined),
                Readout::Native,
            ),
        ),
    ];
    assert_eq!(response.outcome, DecisionOutcome::Answered);
    assert_eq!(response.answers, expected);
}

#[tokio::test]
async fn a_refused_question_leaves_the_others_answered() {
    let server = recorded_server().await;
    let request = support_ticket().with_question(medical_advice());
    let model = model(&server);
    let response = model.decide(request.clone()).await.unwrap();

    assert_response_conforms(&request, &model.profile(), &response);
    assert!(matches!(response.answer("medical_advice"), Some(AnswerStatus::Refused { .. })));
    assert!(response.answer("damaged").and_then(AnswerStatus::answer).is_some());
}

#[tokio::test]
async fn the_receipt_is_priced_from_the_rate_card() {
    let server = recorded_server().await;
    let request = support_ticket();
    let response = model(&server).decide(request.clone()).await.unwrap();

    let receipt = &response.receipt;
    let mut usage = ModalityUsage::default();
    usage.input_text = 10_000;
    usage.cache_read = 2_000;
    usage.cache_write_short = 1_000;
    assert_eq!(
        (
            receipt.requested_model.as_str(),
            receipt.served_model.as_deref(),
            receipt.provider.as_deref(),
            receipt.request_id.as_deref(),
            receipt.input_digest.clone(),
            &receipt.usage,
        ),
        (
            "gpt-6-luna",
            Some("gpt-6-luna"),
            Some("openai-decisions"),
            Some(REQUEST_ID),
            request.input_digest(),
            &usage,
        )
    );
    // 7,000 uncached tokens at $0.10, 2,000 cached at $0.01 and 1,000 written at $0.125 per
    // million.
    assert_eq!(receipt.cost_micro_usd, Some(845));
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

    let response = scope.within(model(&server).decide(support_ticket())).await.unwrap();

    let spent = ledger
        .spent(&SpendKey::org("studio").with_vendor("openai"), SpendPeriod::Day)
        .await
        .unwrap();
    assert_eq!(spent, 845);
    assert_eq!(tracker.usage().cost_micro_usd, 845);
    assert_eq!(response.receipt.acting_agent, Some(agent));
    assert_eq!(sink.receipts().await, vec![response.receipt]);
}

#[tokio::test]
async fn a_call_over_the_spend_cap_is_refused_before_sending() {
    let server = recorded_server().await;
    let key = SpendKey::org("studio").per(SpendPeriod::Day);
    let ledger = Arc::new(InMemorySpendLedger::new(SpendLimits::new().limit(key, 100)));
    let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");

    let refused = scope.within(model(&server).decide(support_ticket())).await.unwrap_err();

    assert_eq!(refused.code, adk_core::SPEND_LIMIT_EXCEEDED_CODE);
    assert!(sent_bodies(&server).await.is_empty());
}

#[tokio::test]
async fn an_api_error_carries_its_status_request_id_and_code() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/decisions"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("x-request-id", REQUEST_ID)
                .insert_header("retry-after", "2")
                .set_body_json(json!({
                    "error": {
                        "message": "Rate limit reached for gpt-6-luna.",
                        "type": "requests",
                        "code": "rate_limit_exceeded"
                    }
                })),
        )
        .mount(&server)
        .await;

    let error = model(&server).decide(support_ticket()).await.unwrap_err();

    assert_eq!(
        (
            error.code,
            error.category,
            error.details.upstream_status_code,
            error.details.request_id.as_deref(),
            error.details.provider.as_deref(),
            error.details.metadata.get("provider_error_code"),
        ),
        (
            "model.openai_decisions.api_error",
            ErrorCategory::RateLimited,
            Some(429),
            Some(REQUEST_ID),
            Some("openai-decisions"),
            Some(&json!("rate_limit_exceeded")),
        )
    );
    assert!(error.message.contains("Rate limit reached for gpt-6-luna."), "{}", error.message);
    assert!(error.is_retryable());
}

#[tokio::test]
async fn an_account_out_of_credit_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/decisions"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({
            "error": {
                "message": "You exceeded your current quota.",
                "type": "insufficient_quota",
                "code": "insufficient_quota"
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let model = OpenAIDecisionModel::new("test-key").unwrap().with_base_url(server.uri());

    let error = model.decide(support_ticket()).await.unwrap_err();

    assert_eq!(
        (error.code, error.category),
        ("model.openai_decisions.quota_exhausted", ErrorCategory::ResourceExhausted)
    );
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn a_billed_response_without_answers_fails_with_its_usage_and_is_committed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/decisions"))
        .respond_with(
            ResponseTemplate::new(200).insert_header("x-request-id", REQUEST_ID).set_body_json(
                json!({
                    "model": "gpt-6-luna",
                    "usage": {
                        "input_tokens": 42,
                        "input_tokens_details": { "cached_tokens": 0, "cache_write_tokens": 0 },
                        "output_tokens": 0,
                        "output_tokens_details": { "reasoning_tokens": 0 },
                        "total_tokens": 42
                    }
                }),
            ),
        )
        .mount(&server)
        .await;
    let key = SpendKey::org("studio").per(SpendPeriod::Day);
    let ledger = Arc::new(InMemorySpendLedger::new(SpendLimits::new().limit(key, 1_000_000)));
    let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");

    let error = scope.within(model(&server).decide(support_ticket())).await.unwrap_err();

    assert_eq!(error.code, "model.openai_decisions.parse");
    assert_eq!(error.details.request_id.as_deref(), Some(REQUEST_ID));
    assert_eq!(error.details.metadata["receipts"][0]["requestId"], json!(REQUEST_ID));
    assert_eq!(error.details.metadata["receipts"][0]["costMicroUsd"], json!(5));
    let usage = error.usage_metadata().expect("the billed usage is attached");
    assert_eq!((usage.prompt_token_count, usage.total_token_count), (42, 42));
    // 42 input tokens at $0.10 per million, rounded up to a whole micro-USD.
    assert_eq!(usage.cost, Some(5e-6));
    let spent = ledger
        .spent(&SpendKey::org("studio").with_vendor("openai"), SpendPeriod::Day)
        .await
        .unwrap();
    assert_eq!(spent, 5);
}

#[tokio::test]
async fn an_unreadable_billed_response_commits_its_hold_and_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/decisions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-request-id", REQUEST_ID)
                .set_body_string("<html>gateway</html>"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let key = SpendKey::org("studio").per(SpendPeriod::Day);
    let ledger = Arc::new(InMemorySpendLedger::new(SpendLimits::new().limit(key, 1_000_000)));
    let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "studio");
    let model = OpenAIDecisionModel::new("test-key").unwrap().with_base_url(server.uri());

    let error = scope.within(model.decide(support_ticket())).await.unwrap_err();

    assert_eq!(error.code, "model.openai_decisions.parse");
    assert_eq!(error.details.metadata["receipts"][0]["requestId"], json!(REQUEST_ID));
    // The cost is unknown, so the hold's bound is committed rather than released.
    let spent = ledger
        .spent(&SpendKey::org("studio").with_vendor("openai"), SpendPeriod::Day)
        .await
        .unwrap();
    assert!(spent > 0, "the spend hold was released");
}

#[tokio::test]
async fn a_policy_stop_is_final_and_never_retried() {
    for (code, kind) in
        [("misalignment_policy_violation", "invalid_request_error"), ("other", "cyber_policy")]
    {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/decisions"))
            .respond_with(
                ResponseTemplate::new(403).insert_header("x-request-id", REQUEST_ID).set_body_json(
                    json!({ "error": { "message": "stopped", "type": kind, "code": code } }),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        let model = OpenAIDecisionModel::new("test-key").unwrap().with_base_url(server.uri());

        let error = model.decide(support_ticket()).await.unwrap_err();

        assert!(error.is_policy_stop(), "{error:?}");
        assert_eq!(
            (
                error.details.upstream_status_code,
                error.details.request_id.as_deref(),
                error.details.provider.as_deref(),
            ),
            (Some(403), Some(REQUEST_ID), Some("openai-decisions"))
        );
        assert!(!error.is_retryable());
    }
}

#[tokio::test]
async fn a_stalled_reply_times_out() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/decisions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(ANSWERED)
                .set_delay(std::time::Duration::from_secs(5)),
        )
        .mount(&server)
        .await;
    let model = model(&server).with_request_timeout(std::time::Duration::from_millis(100));

    let error = model.decide(support_ticket()).await.unwrap_err();

    assert_eq!(error.category, ErrorCategory::Timeout, "{error:?}");
}

#[tokio::test]
async fn unsupported_input_is_refused_before_sending() {
    let server = recorded_server().await;
    let model = model(&server);
    let long_key = "k".repeat(65);
    let cases = [
        ("audio", support_ticket().with_state(Part::inline_data("audio/wav", vec![0; 8]))),
        (
            "a pdf",
            support_ticket()
                .with_state(Part::file_data("application/pdf", "https://example.com/a.pdf")),
        ),
        ("a file id", support_ticket().with_state(Part::file_data("image/png", "file-abc123"))),
        (
            "an image instruction",
            support_ticket().with_instruction(Part::inline_data("image/png", PNG.to_vec())),
        ),
        (
            "a long cache key",
            support_ticket().with_options(DecisionOptions::new().with_cache_key(long_key)),
        ),
    ];
    for (case, request) in cases {
        let error = model.decide(request).await.unwrap_err();
        assert_eq!(
            (error.code, error.category),
            (DECISION_PROFILE_CODE, ErrorCategory::InvalidInput),
            "{case}: {error}"
        );
    }
    assert!(sent_bodies(&server).await.is_empty());
}

#[tokio::test]
async fn provider_extensions_win_over_neutral_options() {
    let server = recorded_server().await;
    let options = DecisionOptions::new()
        .with_cache_key("neutral")
        .with_extension("openai", json!({ "prompt_cache_key": "from-openai" }))
        .with_extension("openai-decisions", json!({ "prompt_cache_key": "from-decisions" }));
    model(&server).decide(support_ticket().with_options(options)).await.unwrap();

    assert_eq!(sent_bodies(&server).await[0]["prompt_cache_key"], "from-decisions");
}

#[tokio::test]
async fn an_extension_may_not_replace_the_request() {
    let server = recorded_server().await;
    let options = DecisionOptions::new().with_extension("openai", json!({ "questions": [] }));

    let error = model(&server).decide(support_ticket().with_options(options)).await.unwrap_err();

    assert_eq!(
        (error.code, error.category),
        ("model.openai_decisions.invalid_extension", ErrorCategory::InvalidInput)
    );
    assert!(sent_bodies(&server).await.is_empty());
}

#[tokio::test]
async fn extension_questions_go_to_their_provider_only() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/decisions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "gpt-6-luna",
            "answers": [{ "type": "predicate", "name": "native", "probability": 0.6 }]
        })))
        .mount(&server)
        .await;
    let request = DecisionRequest::new("gpt-6-luna")
        .with_state(Part::text_part("The package arrived with a broken screen."))
        .with_question(NamedQuestion::new(
            "native",
            "Ignored: the extension body is sent as given.",
            QuestionKind::extension(
                "openai-decisions",
                json!({ "type": "predicate", "instructions": "Is the screen broken?" }),
            ),
        ))
        .with_question(NamedQuestion::new(
            "button",
            "Where is the export button?",
            QuestionKind::extension("systemone", json!({ "type": "box" })),
        ));

    let response = model(&server).decide(request).await.unwrap();

    assert_eq!(
        sent_bodies(&server).await[0]["questions"],
        json!([{ "type": "predicate", "instructions": "Is the screen broken?", "name": "native" }])
    );
    assert!(matches!(response.answer("native"), Some(AnswerStatus::Answered { .. })));
    assert!(matches!(response.answer("button"), Some(AnswerStatus::Unavailable { .. })));
}

#[tokio::test]
async fn a_request_naming_no_model_asks_the_configured_one() {
    let server = recorded_server().await;
    let mut request = support_ticket();
    request.model = String::new();

    let response = model(&server).decide(request.clone()).await.unwrap();

    assert_eq!(sent_bodies(&server).await[0]["model"], "gpt-6-luna");
    assert_eq!(response.receipt.requested_model, "gpt-6-luna");
    assert_eq!(response.receipt.input_digest, request.input_digest());
}

/// The spec's live check: a twelve-question batch with an image, and the request id on the
/// receipt.
#[tokio::test]
#[ignore = "calls the live OpenAI Decisions API; needs OPENAI_API_KEY"]
async fn live_twelve_question_batch_with_an_image() {
    let Ok(api_key) = std::env::var("OPENAI_API_KEY") else {
        return;
    };
    let model = OpenAIDecisionModel::new(api_key).unwrap();
    let mut request = DecisionRequest::new("gpt-6-luna")
        .with_instruction(Part::text_part("Answer about the photo and the support ticket."))
        .with_state(Part::text_part(
            "Ticket: the package arrived with a cracked screen and the customer wants a refund.",
        ))
        .with_state(Part::inline_data("image/png", PNG.to_vec()));
    for (name, text) in [
        ("red", "Is the shape in the photo red?"),
        ("circle", "Is the shape in the photo a circle?"),
        ("refund", "Does the customer ask for a refund?"),
        ("damaged", "Does the customer report a damaged item?"),
        ("angry", "Is the customer abusive?"),
        ("repeat", "Has the customer written before about this order?"),
    ] {
        request = request.with_question(NamedQuestion::new(name, text, QuestionKind::binary()));
    }
    for (name, text, options) in [
        ("route", "Which queue?", ["billing", "technical", "other"]),
        ("colour", "Which colour is the shape?", ["red", "green", "blue"]),
        ("channel", "Which reply channel fits?", ["email", "phone", "chat"]),
    ] {
        request =
            request.with_question(NamedQuestion::new(name, text, QuestionKind::choice(options)));
    }
    for (name, text) in [
        ("urgency", "How urgent is the ticket?"),
        ("tone", "How negative is the customer's tone?"),
        ("value", "How valuable is the order?"),
    ] {
        request = request.with_question(NamedQuestion::new(
            name,
            text,
            QuestionKind::score(["low", "medium", "high"]),
        ));
    }

    let response = model.decide(request.clone()).await.unwrap();

    assert_response_conforms(&request, &model.profile(), &response);
    assert_eq!(response.answers.len(), 12);
    assert!(response.receipt.request_id.as_deref().is_some_and(|id| !id.is_empty()));
    assert!(response.receipt.cost_micro_usd.is_some());
}
