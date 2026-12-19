//! The System One, vLLM decisions and logprob decision backends pass the decision-model
//! conformance suite against recorded responses, send the wire shapes they document, and read
//! answers, refusals, unsupported models and label tokens as documented.
#![cfg(feature = "systemone")]

use std::sync::Arc;

use adk_core::conformance::DecisionModelHarness;
use adk_core::{
    Answer, AnswerStatus, BudgetTracker, ConfidenceKind, DECISION_PROFILE_CODE, DecisionModel,
    DecisionOptions, DecisionOutcome, DecisionRequest, ErrorCategory, InMemoryReceiptSink,
    ModelCallScope, NamedQuestion, Part, QuestionKind, Readout, RunBudget, UsageUnit,
};
use adk_model::retry::RetryConfig;
use adk_model::{
    LOGPROB_LABEL_TOKENS_CODE, LabelStyle, LogprobDecisionModel, SystemOneDecisionModel,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const SYSTEM_ONE_MODEL: &str = "jev-1.16";
const VLLM_MODEL: &str = "Qwen/Qwen3.5-9B";

/// A ticket-triage request with a binary, a choice and a score question.
fn ticket_request(model: &str) -> DecisionRequest {
    DecisionRequest::new(model)
        .with_instruction(Part::text_part("You triage support tickets."))
        .with_state(Part::text_part("The export button does nothing since the update."))
        .with_question(NamedQuestion::new(
            "bug",
            "Does the customer report a bug?",
            QuestionKind::described_binary("a defect", "anything else"),
        ))
        .with_question(NamedQuestion::new(
            "team",
            "Which team should answer?",
            QuestionKind::described_choice([
                ("billing", "payments and invoices"),
                ("support", "product problems"),
            ]),
        ))
        .with_question(NamedQuestion::new(
            "urgency",
            "How urgent is it?",
            QuestionKind::score(["low", "medium", "high"]),
        ))
}

/// A System One `box` question, sent as an extension.
fn screen_question() -> NamedQuestion {
    NamedQuestion::new(
        "screen",
        "Where is the export button?",
        QuestionKind::extension("systemone", json!({ "type": "box" })),
    )
}

fn sent_bodies(requests: &[wiremock::Request]) -> Vec<Value> {
    requests.iter().map(|request| serde_json::from_slice(&request.body).unwrap()).collect()
}

fn no_retries() -> RetryConfig {
    RetryConfig::disabled()
}

// --- System One ---

/// System One answers keyed by name. The `box` answer is passed through as given.
fn system_one_answers() -> Value {
    json!({
        "model": SYSTEM_ONE_MODEL,
        "answers": {
            "bug": { "type": "noul", "noul": 0.92 },
            "team": {
                "type": "choice",
                "choice": "support",
                "probabilities": { "billing": 0.1, "support": 0.9 },
                "confidence": 0.53
            },
            "urgency": {
                "type": "score",
                "score": 1,
                "legend": "medium",
                "probabilities": { "0": 0.2, "1": 0.7, "2": 0.1 },
                "confidence": 0.27
            },
            "screen": { "type": "box", "box": [10, 20, 110, 60], "confidence": 0.8 },
            "advice": { "type": "refusal" }
        },
        "usage": { "input_tokens": 120, "output_tokens": 0 }
    })
}

async fn system_one_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-inference-id", "inf_7")
                .set_body_json(system_one_answers()),
        )
        .mount(&server)
        .await;
    server
}

fn system_one_model(server: &MockServer) -> SystemOneDecisionModel {
    SystemOneDecisionModel::new(format!("{}/v1", server.uri()), SYSTEM_ONE_MODEL)
        .unwrap()
        .with_retry_config(no_retries())
}

struct SystemOneHarness {
    server: MockServer,
}

impl SystemOneHarness {
    async fn start() -> Self {
        Self { server: system_one_server().await }
    }
}

#[async_trait]
impl DecisionModelHarness for SystemOneHarness {
    async fn open(&self) -> Arc<dyn DecisionModel> {
        Arc::new(system_one_model(&self.server))
    }

    fn answered_request(&self) -> DecisionRequest {
        ticket_request(SYSTEM_ONE_MODEL).with_question(screen_question())
    }

    fn provider_refusal_request(&self) -> Option<DecisionRequest> {
        Some(ticket_request(SYSTEM_ONE_MODEL).with_question(NamedQuestion::new(
            "advice",
            "Should the customer stop paying?",
            QuestionKind::binary(),
        )))
    }

    async fn requests_sent(&self) -> Option<usize> {
        self.server.received_requests().await.map(|requests| requests.len())
    }

    fn reports_served_model(&self) -> bool {
        true
    }

    fn reports_request_id(&self) -> bool {
        true
    }
}

mod system_one_suite {
    adk_core::decision_model_conformance_tests!(harness = super::SystemOneHarness::start().await);
}

#[tokio::test]
async fn system_one_sends_state_and_questions_keyed_by_name() {
    let server = system_one_server().await;
    let request = ticket_request(SYSTEM_ONE_MODEL)
        .with_question(screen_question())
        .with_question(NamedQuestion::new(
            "plan",
            "Which plan is the customer on?",
            QuestionKind::choice(["free", "pro"]),
        ))
        .with_options(
            DecisionOptions::new().with_extension("systemone", json!({ "keep_alive": "5m" })),
        );
    let sink = Arc::new(InMemoryReceiptSink::new());
    let response = ModelCallScope::new()
        .with_receipt_sink(sink.clone())
        .within(system_one_model(&server).decide(request.clone()))
        .await
        .unwrap();

    let shared = "You triage support tickets.\n\n";
    assert_eq!(
        sent_bodies(&server.received_requests().await.unwrap()),
        vec![json!({
            "model": SYSTEM_ONE_MODEL,
            "state": "The export button does nothing since the update.",
            "questions": {
                "bug": {
                    "type": "noul",
                    "instructions": format!("{shared}Does the customer report a bug?"),
                    "criteria": { "true": "a defect", "false": "anything else" }
                },
                "team": {
                    "type": "choice",
                    "instructions": format!("{shared}Which team should answer?"),
                    "criteria": { "billing": "payments and invoices", "support": "product problems" }
                },
                "urgency": {
                    "type": "score",
                    "instructions": format!("{shared}How urgent is it?"),
                    "criteria": ["low", "medium", "high"]
                },
                "screen": {
                    "type": "box",
                    "instructions": format!("{shared}Where is the export button?")
                },
                "plan": {
                    "type": "choice",
                    "instructions": format!("{shared}Which plan is the customer on?"),
                    "criteria": { "free": null, "pro": null }
                }
            },
            "keep_alive": "5m"
        })]
    );

    assert_eq!(response.outcome, DecisionOutcome::Answered);
    let status = |name: &str| response.answer(name).unwrap().clone();
    assert_eq!(status("bug").answer(), Some(&Answer::binary(0.92).unwrap()));
    assert_eq!(status("team").answer(), Some(&Answer::choice(vec![0.1, 0.9]).unwrap()));
    assert_eq!(status("urgency").answer(), Some(&Answer::score(vec![0.2, 0.7, 0.1]).unwrap()));
    assert_eq!(
        status("screen").answer(),
        Some(&Answer::extension(system_one_answers()["answers"]["screen"].clone()))
    );
    assert!(
        matches!(status("plan"), AnswerStatus::Unavailable { .. }),
        "an omitted answer is unavailable: {:?}",
        status("plan")
    );

    let team = status("team").confidence().unwrap();
    assert_eq!(team.kind, ConfidenceKind::NormalizedEntropy);
    let entropy = -(0.1_f64 * 0.1_f64.ln() + 0.9 * 0.9_f64.ln());
    assert!((team.value - (1.0 - entropy / 2.0_f64.ln())).abs() < 1e-9, "{team:?}");
    assert_eq!(status("bug").readout(), Some(Readout::Native));

    let receipt = &response.receipt;
    assert_eq!(
        (
            receipt.requested_model.as_str(),
            receipt.served_model.as_deref(),
            receipt.provider.as_deref(),
            receipt.request_id.as_deref(),
            receipt.usage.input_text,
            receipt.input_digest.clone(),
        ),
        (
            SYSTEM_ONE_MODEL,
            Some(SYSTEM_ONE_MODEL),
            Some("systemone"),
            Some("inf_7"),
            120,
            request.input_digest(),
        )
    );
    assert_eq!(sink.receipts().await, vec![response.receipt.clone()]);
}

#[tokio::test]
async fn system_one_refuses_boolean_options_and_colliding_extensions_before_sending() {
    let server = system_one_server().await;
    let model = system_one_model(&server);
    let boolean = ticket_request(SYSTEM_ONE_MODEL).with_question(NamedQuestion::new(
        "paid",
        "Has the customer paid?",
        QuestionKind::choice([true, false]),
    ));
    assert_eq!(model.decide(boolean).await.unwrap_err().code, DECISION_PROFILE_CODE);

    let colliding = ticket_request(SYSTEM_ONE_MODEL)
        .with_options(DecisionOptions::new().with_extension("systemone", json!({ "state": "x" })));
    let error = model.decide(colliding).await.unwrap_err();
    assert_eq!(error.code, "model.systemone.extension_conflict");

    assert!(server.received_requests().await.unwrap().is_empty());
}

// --- vLLM /v1/decisions ---

/// vLLM answers in the OpenAI Decisions shape; `advice` is refused.
fn vllm_answers() -> Value {
    json!({
        "model": VLLM_MODEL,
        "answers": [
            { "type": "predicate", "name": "bug", "probability": 0.8 },
            {
                "type": "choice",
                "name": "team",
                "choice": "support",
                "confidence": 0.7,
                "probabilities": [
                    { "value": "support", "probability": 0.75 },
                    { "value": "billing", "probability": 0.25 }
                ]
            },
            {
                "type": "score",
                "name": "urgency",
                "score": 1.1,
                "confidence": 0.55,
                "probabilities": [
                    { "label": "low", "value": 0, "probability": 0.1 },
                    { "label": "medium", "value": 1, "probability": 0.7 },
                    { "label": "high", "value": 2, "probability": 0.2 }
                ]
            },
            { "type": "refusal", "name": "advice" }
        ],
        "usage": {
            "input_tokens": 64,
            "input_tokens_details": { "cached_tokens": 16, "cache_write_tokens": 0 },
            "output_tokens": 0
        }
    })
}

async fn vllm_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-request-id", "req_3")
                .set_body_json(vllm_answers()),
        )
        .mount(&server)
        .await;
    server
}

fn vllm_model(server: &MockServer) -> SystemOneDecisionModel {
    SystemOneDecisionModel::vllm_decisions(format!("{}/v1", server.uri()), VLLM_MODEL)
        .unwrap()
        .with_retry_config(no_retries())
}

struct VllmHarness {
    server: MockServer,
}

impl VllmHarness {
    async fn start() -> Self {
        Self { server: vllm_server().await }
    }
}

#[async_trait]
impl DecisionModelHarness for VllmHarness {
    async fn open(&self) -> Arc<dyn DecisionModel> {
        Arc::new(vllm_model(&self.server))
    }

    fn answered_request(&self) -> DecisionRequest {
        ticket_request(VLLM_MODEL)
    }

    fn refused_request(&self) -> Option<DecisionRequest> {
        Some(ticket_request(VLLM_MODEL).with_question(NamedQuestion::new(
            "advice",
            "Should the customer stop paying?",
            QuestionKind::binary(),
        )))
    }

    async fn requests_sent(&self) -> Option<usize> {
        self.server.received_requests().await.map(|requests| requests.len())
    }

    fn reports_served_model(&self) -> bool {
        true
    }

    fn reports_request_id(&self) -> bool {
        true
    }
}

mod vllm_suite {
    adk_core::decision_model_conformance_tests!(harness = super::VllmHarness::start().await);
}

#[tokio::test]
async fn vllm_sends_the_decisions_shape_and_reads_answers_by_name() {
    let server = vllm_server().await;
    let response = vllm_model(&server).decide(ticket_request("")).await.unwrap();

    let shared = "You triage support tickets.\n\n";
    assert_eq!(
        sent_bodies(&server.received_requests().await.unwrap()),
        vec![json!({
            "model": VLLM_MODEL,
            "input": "The export button does nothing since the update.",
            "questions": [
                {
                    "type": "predicate",
                    "name": "bug",
                    "instructions": format!(
                        "{shared}Does the customer report a bug?\nTrue means: a defect\nFalse means: anything else"
                    )
                },
                {
                    "type": "choice",
                    "name": "team",
                    "instructions": format!("{shared}Which team should answer?"),
                    "choices": [
                        { "value": "billing", "description": "payments and invoices" },
                        { "value": "support", "description": "product problems" }
                    ]
                },
                {
                    "type": "score",
                    "name": "urgency",
                    "instructions": format!("{shared}How urgent is it?"),
                    "levels": [{ "label": "low" }, { "label": "medium" }, { "label": "high" }]
                }
            ]
        })]
    );

    let status = |name: &str| response.answer(name).unwrap().clone();
    assert_eq!(status("bug").answer(), Some(&Answer::binary(0.8).unwrap()));
    assert_eq!(status("team").answer(), Some(&Answer::choice(vec![0.25, 0.75]).unwrap()));
    assert_eq!(status("urgency").answer(), Some(&Answer::score(vec![0.1, 0.7, 0.2]).unwrap()));
    assert_eq!(status("team").readout(), Some(Readout::LogprobReadout));
    let receipt = &response.receipt;
    assert_eq!(
        (
            receipt.requested_model.as_str(),
            receipt.provider.as_deref(),
            receipt.request_id.as_deref(),
            receipt.usage.input_text,
            receipt.usage.cache_read,
        ),
        (VLLM_MODEL, Some("vllm"), Some("req_3"), 64, 16)
    );
}

#[tokio::test]
async fn a_model_vllm_cannot_read_leaves_every_question_unavailable() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/decisions"))
        .respond_with(ResponseTemplate::new(501).set_body_json(json!({
            "error": { "message": "decisions need --logprobs-mode", "type": "NotImplementedError" }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let response = vllm_model(&server).decide(ticket_request(VLLM_MODEL)).await.unwrap();
    assert_eq!(response.outcome, DecisionOutcome::Answered);
    assert_eq!(response.answers.len(), 3);
    for answer in &response.answers {
        assert!(matches!(answer.status, AnswerStatus::Unavailable { .. }), "{answer:?}");
    }
    assert_eq!(response.receipt.cost_micro_usd, Some(0));
}

// --- Logprob readout over chat completions ---

/// A chat completion whose first token is `token`, with `top` as its alternatives.
fn completion(token: &str, top: &[(&str, f64)]) -> Value {
    let top: Vec<Value> =
        top.iter().map(|(token, logprob)| json!({ "token": token, "logprob": logprob })).collect();
    json!({
        "id": "chatcmpl-9",
        "object": "chat.completion",
        "model": VLLM_MODEL,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": token },
            "logprobs": { "content": [{ "token": token, "logprob": top[0]["logprob"], "top_logprobs": top }] },
            "finish_reason": "length"
        }],
        "usage": { "prompt_tokens": 80, "completion_tokens": 1, "total_tokens": 81 }
    })
}

async fn chat_server(body: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    server
}

fn logprob_model(server: &MockServer) -> LogprobDecisionModel {
    LogprobDecisionModel::new(format!("{}/v1", server.uri()), VLLM_MODEL)
        .unwrap()
        .with_retry_config(no_retries())
}

struct LogprobHarness {
    server: MockServer,
}

impl LogprobHarness {
    async fn start() -> Self {
        // One recorded completion carries label tokens for every question of the request.
        let body = completion(
            "yes",
            &[("yes", -0.1), ("no", -2.5), ("A", -3.0), (" B", -3.5), ("0", -4.0), ("1", -4.2)],
        );
        Self { server: chat_server(body).await }
    }
}

#[async_trait]
impl DecisionModelHarness for LogprobHarness {
    async fn open(&self) -> Arc<dyn DecisionModel> {
        Arc::new(logprob_model(&self.server))
    }

    fn answered_request(&self) -> DecisionRequest {
        ticket_request(VLLM_MODEL)
    }

    async fn requests_sent(&self) -> Option<usize> {
        self.server.received_requests().await.map(|requests| requests.len())
    }

    fn reports_served_model(&self) -> bool {
        true
    }

    fn reports_request_id(&self) -> bool {
        true
    }
}

mod logprob_suite {
    adk_core::decision_model_conformance_tests!(harness = super::LogprobHarness::start().await);
}

#[tokio::test]
async fn logprob_asks_one_question_per_call_and_softmaxes_label_tokens() {
    let server = chat_server(completion(" B", &[(" B", -0.2), ("A", -1.8), ("The", -4.0)])).await;
    let request = DecisionRequest::new("")
        .with_instruction(Part::text_part("You triage support tickets."))
        .with_state(Part::text_part("The export button does nothing since the update."))
        .with_question(NamedQuestion::new(
            "team",
            "Which team should answer?",
            QuestionKind::described_choice([
                ("billing", "payments and invoices"),
                ("support", "product problems"),
            ]),
        ));
    let response = logprob_model(&server).decide(request).await.unwrap();

    let prompt = "You triage support tickets.\n\n\
                  State:\nThe export button does nothing since the update.\n\n\
                  Question: Which team should answer?\nOptions:\n\
                  A. billing: payments and invoices\nB. support: product problems\n\n\
                  Answer with one label only: A, B.";
    assert_eq!(
        sent_bodies(&server.received_requests().await.unwrap()),
        vec![json!({
            "model": VLLM_MODEL,
            "messages": [{ "role": "user", "content": prompt }],
            "max_tokens": 1,
            "logprobs": true,
            "top_logprobs": 20
        })]
    );

    let team = response.answer("team").unwrap();
    let (a, b) = ((-1.8_f64).exp(), (-0.2_f64).exp());
    assert_eq!(team.answer(), Some(&Answer::choice(vec![a, b]).unwrap()));
    let confidence = team.confidence().unwrap();
    // The top label's share times the label mass, the probability of ` B` itself: not the
    // answer's top probability, so not `MaxProbability`.
    assert_eq!(confidence.kind, ConfidenceKind::ProviderDefined);
    assert!((confidence.value - b).abs() < 1e-9, "{confidence:?}");
    assert_eq!(team.readout(), Some(Readout::LogprobReadout));
    assert_eq!(
        (
            response.receipt.served_model.as_deref(),
            response.receipt.request_id.as_deref(),
            response.receipt.usage.input_text,
        ),
        (Some(VLLM_MODEL), Some("chatcmpl-9"), 80)
    );
    // An open model's vendor is unknown, so the provider is the backend's own name.
    assert_eq!(response.receipt.provider.as_deref(), Some("logprob"));
}

#[tokio::test]
async fn logprob_refuses_non_ascii_labels_and_too_many_questions_before_sending() {
    let server = chat_server(completion("yes", &[("yes", -0.1)])).await;
    let model = logprob_model(&server).with_label_style(LabelStyle::Names);
    let request = DecisionRequest::new(VLLM_MODEL).with_question(NamedQuestion::new(
        "q",
        "Which season?",
        QuestionKind::choice(["été", "hiver"]),
    ));
    assert_eq!(model.decide(request).await.unwrap_err().code, LOGPROB_LABEL_TOKENS_CODE);

    let mut request = DecisionRequest::new(VLLM_MODEL);
    for index in 0..65 {
        request = request.with_question(NamedQuestion::new(
            format!("q{index}"),
            "Is it?",
            QuestionKind::binary(),
        ));
    }
    assert_eq!(model.decide(request).await.unwrap_err().code, DECISION_PROFILE_CODE);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn logprob_holds_every_call_against_the_budget() {
    let server = chat_server(completion("yes", &[("yes", -0.1)])).await;
    let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_units(UsageUnit::Requests, 2)));
    let scope = ModelCallScope::new().with_budget(tracker);

    // Three questions are three calls, over a two-request cap.
    let error = scope.within(logprob_model(&server).decide(ticket_request(VLLM_MODEL))).await;

    assert!(error.is_err(), "{error:?}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// Answers every chat completion with label tokens, except the one asking `forbidden`, which a
/// safety stop or an authentication failure answers.
struct OneForbidden {
    forbidden: &'static str,
    response: ResponseTemplate,
}

impl Respond for OneForbidden {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let prompt = body["messages"][0]["content"].as_str().unwrap_or_default();
        if prompt.contains(self.forbidden) {
            return self.response.clone();
        }
        ResponseTemplate::new(200).set_body_json(completion(
            "yes",
            &[("yes", -0.1), ("no", -2.5), ("A", -3.0), ("0", -4.0)],
        ))
    }
}

#[tokio::test]
async fn a_policy_stop_or_auth_failure_on_one_call_fails_the_request() {
    let cases = [
        (
            ResponseTemplate::new(403).set_body_json(json!({
                "error": { "message": "stopped", "type": "invalid_request_error", "code": "cyber_policy" }
            })),
            None,
        ),
        (
            ResponseTemplate::new(401)
                .set_body_json(json!({ "error": { "message": "bad key", "code": "invalid_api_key" } })),
            Some(ErrorCategory::Unauthorized),
        ),
    ];
    for (response, category) in cases {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(OneForbidden { forbidden: "Which team", response })
            .mount(&server)
            .await;
        let sink = Arc::new(InMemoryReceiptSink::new());

        let error = ModelCallScope::new()
            .with_receipt_sink(sink.clone())
            .within(logprob_model(&server).with_concurrency(1).decide(ticket_request(VLLM_MODEL)))
            .await
            .unwrap_err();

        match category {
            None => assert!(error.is_policy_stop(), "{error:?}"),
            Some(category) => assert_eq!(error.category, category, "{error:?}"),
        }
        // The question answered before the failure is committed, and its receipt attached.
        assert_eq!(error.details.metadata["receipts"][0]["provider"], json!("logprob"));
        assert_eq!(sink.receipts().await.len(), 1);
    }
}

#[tokio::test]
async fn a_successful_reply_that_cannot_be_read_is_committed_with_its_receipt() {
    for body in [
        ResponseTemplate::new(200).set_body_string("<html>gateway</html>"),
        ResponseTemplate::new(200).set_body_json(
            json!({ "error": { "message": "upstream failed" }, "usage": { "input_tokens": 9 } }),
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(body.insert_header("x-inference-id", "inf_9"))
            .mount(&server)
            .await;
        let sink = Arc::new(InMemoryReceiptSink::new());

        let error = ModelCallScope::new()
            .with_receipt_sink(sink.clone())
            .within(system_one_model(&server).decide(ticket_request(SYSTEM_ONE_MODEL)))
            .await
            .unwrap_err();

        assert_eq!(error.code, "model.systemone.response");
        assert_eq!(error.details.metadata["receipts"][0]["requestId"], json!("inf_9"));
        assert_eq!(sink.receipts().await.len(), 1, "the call is committed, not released");
    }
}

#[tokio::test]
async fn a_system_one_refusal_is_unavailable_and_a_stalled_reply_times_out() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": SYSTEM_ONE_MODEL,
            "answers": {
                "bug": { "type": "refusal" },
                "team": { "type": "choice", "probabilities": { "billing": 0.3, "support": 0.7 } },
                "urgency": { "type": "score", "probabilities": { "1": 0.2, "2": 0.3, "3": 0.5 } }
            }
        })))
        .mount(&server)
        .await;
    let request = ticket_request(SYSTEM_ONE_MODEL);
    let model = system_one_model(&server);

    let response = model.decide(request.clone()).await.unwrap();

    adk_core::conformance::decision_model::assert_response_conforms(
        &request,
        &model.profile(),
        &response,
    );
    let status = |name: &str| response.answer(name).unwrap().clone();
    assert!(matches!(status("bug"), AnswerStatus::Unavailable { .. }), "{:?}", status("bug"));
    assert!(matches!(status("team"), AnswerStatus::Answered { .. }));
    // A one-based score is refused rather than shifted by one level.
    assert!(matches!(status("urgency"), AnswerStatus::Unavailable { .. }));

    let stalled = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/systemone"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(system_one_answers())
                .set_delay(std::time::Duration::from_secs(5)),
        )
        .mount(&stalled)
        .await;
    let error = system_one_model(&stalled)
        .with_request_timeout(std::time::Duration::from_millis(100))
        .decide(ticket_request(SYSTEM_ONE_MODEL))
        .await
        .unwrap_err();
    assert_eq!(error.category, ErrorCategory::Timeout, "{error:?}");
}

#[tokio::test]
async fn labels_that_are_not_single_tokens_are_refused_before_sending() {
    let server = chat_server(completion("yes", &[("yes", -0.1)])).await;
    let model = logprob_model(&server).with_label_style(LabelStyle::Names);
    for kind in [
        QuestionKind::choice(["none", "no"]),
        QuestionKind::score(["not urgent", "urgent"]),
        QuestionKind::choice(["Billing", "bug"]),
    ] {
        let request = DecisionRequest::new(VLLM_MODEL).with_question(NamedQuestion::new(
            "q",
            "Which fits?",
            kind.clone(),
        ));
        let error = model.decide(request).await.unwrap_err();
        assert_eq!(error.code, LOGPROB_LABEL_TOKENS_CODE, "{kind:?}: {error}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_completion_without_label_tokens_is_unavailable() {
    let server = chat_server(completion("The", &[("The", -0.1), ("It", -2.0)])).await;
    let request = ticket_request(VLLM_MODEL);
    let response = logprob_model(&server).decide(request).await.unwrap();
    for answer in &response.answers {
        assert!(matches!(answer.status, AnswerStatus::Unavailable { .. }), "{answer:?}");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}
