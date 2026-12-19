//! Recorded-response tests for the Gemini Decisions client.
//!
//! The fixtures in `tests/fixtures/decisions/` are the request and response bodies printed in
//! Google's Decisions guide and API reference: the AI Studio answers and its HTTP 400 block,
//! and the Google Cloud HTTP 200 block with `prompt_feedback`. Google Cloud returns the same
//! answer schema as AI Studio, so its answer tests reuse the AI Studio bodies. The tests run
//! with `--features decisions`, the Google Cloud ones also with `vertex`, and need no network;
//! the live test is ignored.

#![cfg(feature = "decisions")]

use adk_gemini::decisions::{
    CreateDecisionRequest, DecisionAnswer, DecisionBlockReason, DecisionInstructions,
    DecisionOptions, DecisionQuestion, DecisionResponse, NoulCriteria,
};
use adk_gemini::interactions::{Content, ImageContent, ResponseModality, VideoContent};
use adk_gemini::{ClientError, Gemini};
use serde_json::Value;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const STUDIO_ANSWERS: &str = include_str!("fixtures/decisions/studio_answers.json");
const STUDIO_NOUL_ANSWER: &str = include_str!("fixtures/decisions/studio_noul_answer.json");
const STUDIO_BLOCKED: &str = include_str!("fixtures/decisions/studio_blocked.json");
const CLOUD_BLOCKED: &str = include_str!("fixtures/decisions/cloud_blocked.json");
const CLOUD_BLOCKED_CAMEL_CASE: &str =
    include_str!("fixtures/decisions/cloud_blocked_camel_case.json");
const REQUEST_NOUL_WITH_CRITERIA: &str =
    include_str!("fixtures/decisions/request_noul_with_criteria.json");
const REQUEST_DOCUMENT: &str = include_str!("fixtures/decisions/request_document.json");
const REQUEST_VIDEO: &str = include_str!("fixtures/decisions/request_video.json");

const BLOCK_MESSAGE: &str = "Request blocked due to safety violations (harmful content). Please modify your input and retry.";

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).expect("fixtures are JSON")
}

fn refund_request() -> CreateDecisionRequest {
    CreateDecisionRequest::builder()
        .model("gemini-decision-2")
        .state_text(
            "Customer message: Hi, I was charged twice for my monthly subscription this morning. \
             Can you refund the duplicate charge?",
        )
        .question(
            "needs_billing_refund",
            DecisionQuestion::noul_with_criteria(
                "Determine whether the customer is requesting a billing refund.",
                NoulCriteria::new()
                    .with_true_description(
                        "The customer explicitly asks for a refund or reversal of a charge.",
                    )
                    .with_false_description(
                        "The customer is asking a general question or reporting a non-billing \
                         issue.",
                    ),
            ),
        )
        .build()
        .expect("the documented request is valid")
}

fn ticket_request() -> CreateDecisionRequest {
    CreateDecisionRequest::builder()
        .state_text("Ticket: checkout returns HTTP 500 for every customer since 09:00 UTC.")
        .question("is_outage", DecisionQuestion::noul("Is a production service down?"))
        .question(
            "priority",
            DecisionQuestion::choice(
                "Which priority fits the ticket?",
                [("p1_critical", ""), ("p2_high", ""), ("p3_normal", "")],
            ),
        )
        .question(
            "urgency",
            DecisionQuestion::score(
                "How urgent is the ticket?",
                [
                    "Routine inquiry, standard SLA.",
                    "Time-sensitive issue needing same-day follow-up.",
                    "Immediate escalation required for active production impact.",
                ],
            ),
        )
        .build()
        .expect("the ticket request is valid")
}

fn studio(server: &MockServer) -> Gemini {
    Gemini::with_base_url("test-key", format!("{}/v1beta/", server.uri()).parse().unwrap())
        .expect("the Studio client builds")
}

fn decision_mock(status: u16, body: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.to_string(), "application/json")
}

// ── Requests ────────────────────────────────────────────────────────────

#[test]
fn the_builder_reproduces_the_documented_noul_request() {
    assert_eq!(
        serde_json::to_value(refund_request()).unwrap(),
        json_of(REQUEST_NOUL_WITH_CRITERIA)
    );
}

#[test]
fn the_builder_reproduces_the_documented_document_request() {
    let request = CreateDecisionRequest::builder()
        .state(Content::document("<BASE64_PDF_DATA>", "application/pdf"))
        .question(
            "has_po_number",
            DecisionQuestion::noul("Does the invoice include a purchase order (PO) number?"),
        )
        .question(
            "expense_category",
            DecisionQuestion::choice(
                "Which expense category fits this invoice?",
                [
                    ("cloud_infrastructure", "Servers, GPU compute, hosting, or storage."),
                    ("software_licenses", "SaaS subscriptions or seat licenses."),
                    ("travel", "Flights, hotels, meals, or ground transport."),
                    ("other", "Anything outside these categories."),
                ],
            ),
        )
        .build()
        .unwrap();

    assert_eq!(serde_json::to_value(&request).unwrap(), json_of(REQUEST_DOCUMENT));
    let keys: Vec<&str> = request.questions.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys, ["has_po_number", "expense_category"]);
}

#[test]
fn documented_requests_round_trip_in_order() {
    for text in [REQUEST_NOUL_WITH_CRITERIA, REQUEST_DOCUMENT, REQUEST_VIDEO] {
        let request: CreateDecisionRequest = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_value(&request).unwrap(), json_of(text));
    }
    let video: CreateDecisionRequest = serde_json::from_str(REQUEST_VIDEO).unwrap();
    let Some((_, DecisionQuestion::Choice { criteria, .. })) = video.questions.first() else {
        panic!("the video request asks one choice question");
    };
    let ids: Vec<&str> = criteria.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["clip_a", "clip_b", "both", "neither"]);
}

#[test]
fn the_builder_accepts_the_documented_maximums() {
    let options: Vec<(String, String)> =
        (0..255).map(|index| (format!("option {index}"), String::new())).collect();
    let builder = (0..999)
        .fold(CreateDecisionRequest::builder().state_text("A shared input."), |builder, index| {
            builder.question(format!("q{index}"), DecisionQuestion::noul("Is it?"))
        });
    let request = builder
        .question("k".repeat(64), DecisionQuestion::choice("Pick one.", options))
        .build()
        .expect("1,000 questions, 255 options and a 64-character key are allowed");
    assert_eq!(request.questions.len(), 1_000);
}

#[test]
fn the_builder_refuses_requests_outside_the_documented_limits() {
    let noul = || DecisionQuestion::noul("Is it?");
    let base = || CreateDecisionRequest::builder().state_text("A shared input.");
    let too_many_options: Vec<(String, String)> =
        (0..256).map(|index| (format!("option_{index}"), String::new())).collect();
    let ultra_high_video = Content::Video(VideoContent {
        data: None,
        mime_type: Some("video/mp4".to_string()),
        uri: Some("https://example.com/clip.mp4".to_string()),
        resolution: Some("ultra_high".to_string()),
    });

    let cases: Vec<(&str, Result<CreateDecisionRequest, ClientError>)> = vec![
        ("empty input", CreateDecisionRequest::builder().question("q", noul()).build()),
        ("no questions", base().build()),
        (
            "1,001 questions",
            (0..1_001)
                .fold(base(), |builder, index| builder.question(format!("q{index}"), noul()))
                .build(),
        ),
        ("key with a space", base().question("bad key", noul()).build()),
        ("key of 65 characters", base().question("k".repeat(65), noul()).build()),
        ("repeated key", base().question("q", noul()).question("q", noul()).build()),
        ("blank instructions", base().question("q", DecisionQuestion::noul("  ")).build()),
        (
            "image instructions",
            base()
                .question(
                    "q",
                    DecisionQuestion::noul(DecisionInstructions::Blocks(vec![Content::image(
                        "AAAA",
                        "image/png",
                    )])),
                )
                .build(),
        ),
        (
            "one option",
            base().question("q", DecisionQuestion::choice("Pick.", [("a", "")])).build(),
        ),
        (
            "256 options",
            base().question("q", DecisionQuestion::choice("Pick.", too_many_options)).build(),
        ),
        (
            "repeated option",
            base().question("q", DecisionQuestion::choice("Pick.", [("a", ""), ("a", "")])).build(),
        ),
        (
            "option ending in a space",
            base()
                .question("q", DecisionQuestion::choice("Pick.", [("a ", ""), ("b", "")]))
                .build(),
        ),
        (
            "option of 129 characters",
            base()
                .question(
                    "q",
                    DecisionQuestion::choice(
                        "Pick.",
                        [("x".repeat(129), String::new()), ("b".to_string(), String::new())],
                    ),
                )
                .build(),
        ),
        (
            "option with a non-ASCII space",
            base()
                .question("q", DecisionQuestion::choice("Pick.", [("a\u{a0}b", ""), ("c", "")]))
                .build(),
        ),
        ("one level", base().question("q", DecisionQuestion::score("How much?", ["all"])).build()),
        (
            "empty level",
            base().question("q", DecisionQuestion::score("How much?", ["low", " "])).build(),
        ),
        ("ultra_high video", base().state(ultra_high_video).question("q", noul()).build()),
    ];

    for (case, result) in cases {
        assert!(matches!(result, Err(ClientError::Validation { .. })), "{case}: {result:?}");
    }
}

// ── Responses ───────────────────────────────────────────────────────────

#[test]
fn both_google_cloud_block_shapes_decode_as_blocks() {
    let cases = [
        (CLOUD_BLOCKED, DecisionBlockReason::Safety),
        (CLOUD_BLOCKED_CAMEL_CASE, DecisionBlockReason::ProhibitedContent),
    ];
    for (body, reason) in cases {
        let response: DecisionResponse = serde_json::from_str(body).unwrap();
        let block = response.block().expect("prompt_feedback blocks the request");
        assert_eq!((block.reason, block.message.as_deref()), (reason, Some("...")));
        assert!(response.answers.is_empty());
    }
}

#[tokio::test]
async fn studio_posts_the_request_and_decodes_every_answer_type() {
    let server = MockServer::start().await;
    let request = ticket_request();
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .and(header("x-goog-api-key", "test-key"))
        .and(body_json(serde_json::to_value(&request).unwrap()))
        .respond_with(decision_mock(200, STUDIO_ANSWERS))
        .expect(1)
        .mount(&server)
        .await;

    let response = studio(&server).create_decision(request).await.unwrap();

    let expected = json_of(STUDIO_ANSWERS);
    assert_eq!(serde_json::to_value(&response.answers).unwrap(), expected["answers"]);
    assert!(response.block().is_none());
    assert!(matches!(
        response.answers.get("priority"),
        Some(DecisionAnswer::Choice { choice, .. }) if choice == "p1_critical"
    ));
    assert!(matches!(response.answers.get("urgency"), Some(DecisionAnswer::Score { .. })));
    assert_eq!(response.answers.get("is_outage").and_then(DecisionAnswer::confidence), Some(0.98));
}

#[tokio::test]
async fn studio_reports_usage_by_modality() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(decision_mock(200, STUDIO_NOUL_ANSWER))
        .expect(1)
        .mount(&server)
        .await;

    let response = studio(&server).create_decision(refund_request()).await.unwrap();

    let usage = response.usage.expect("the response reports usage");
    assert_eq!(
        (usage.total_input_tokens, usage.total_output_tokens, usage.total_tokens),
        (152, 0, 152)
    );
    let by_modality: Vec<(ResponseModality, i64)> =
        usage.input_tokens_by_modality.iter().map(|entry| (entry.modality, entry.tokens)).collect();
    assert_eq!(by_modality, [(ResponseModality::Text, 152)]);
}

#[tokio::test]
async fn a_studio_block_is_a_response_not_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(decision_mock(400, STUDIO_BLOCKED))
        .expect(1)
        .mount(&server)
        .await;

    let response = studio(&server).create_decision(refund_request()).await.unwrap();

    let block = response.block().expect("a block code blocks the request");
    assert_eq!(
        (block.reason, block.message.as_deref()),
        (DecisionBlockReason::Safety, Some(BLOCK_MESSAGE))
    );
    assert!(response.answers.is_empty());
}

#[tokio::test]
async fn a_studio_limit_error_stays_an_error() {
    let server = MockServer::start().await;
    let body = r#"{"error":{"code":400,"message":"questions: 1001 exceeds the limit of 1000","status":"INVALID_ARGUMENT"}}"#;
    Mock::given(method("POST"))
        .and(path("/v1beta/decisions"))
        .respond_with(decision_mock(400, body))
        .expect(1)
        .mount(&server)
        .await;

    let error = studio(&server).create_decision(refund_request()).await.unwrap_err();

    assert!(matches!(error, ClientError::BadResponse { code: 400, .. }), "{error:?}");
}

#[tokio::test]
async fn studio_refuses_what_only_google_cloud_takes_before_sending() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let gs_image = Content::Image(ImageContent {
        data: None,
        mime_type: Some("image/png".to_string()),
        uri: Some("gs://bucket/receipt.png".to_string()),
        resolution: None,
    });
    let gs_request = CreateDecisionRequest::builder()
        .state(gs_image)
        .question("is_receipt", DecisionQuestion::noul("Is this a receipt?"))
        .build()
        .unwrap();

    let gemini = studio(&server);
    let errors = [
        gemini
            .create_decision_with_options(
                refund_request(),
                DecisionOptions::new().with_priority(true),
            )
            .await
            .unwrap_err(),
        gemini
            .create_decision_with_options(
                refund_request(),
                DecisionOptions::new().with_user_project("billing-project"),
            )
            .await
            .unwrap_err(),
        gemini.create_decision(gs_request).await.unwrap_err(),
        Gemini::with_base_url("test-key", format!("{}/v1/", server.uri()).parse().unwrap())
            .unwrap()
            .create_decision(refund_request())
            .await
            .unwrap_err(),
    ];

    for error in errors {
        assert!(matches!(error, ClientError::Validation { .. }), "{error:?}");
    }
}

// ── Google Cloud ────────────────────────────────────────────────────────

#[cfg(feature = "vertex")]
mod google_cloud {
    use super::*;
    use adk_gemini::GeminiBuilder;
    use adk_gemini::decisions::DecisionApiVersion;

    fn cloud(server: &MockServer, location: &str) -> Gemini {
        GeminiBuilder::new("test-key")
            .with_google_cloud("my-project", location)
            .with_google_cloud_endpoint(server.uri())
            .build()
            .expect("an API-key Vertex AI client builds offline")
    }

    #[tokio::test]
    async fn a_cloud_client_reports_its_location_trimmed_and_lowercased() {
        let server = MockServer::start().await;

        assert_eq!(cloud(&server, " US ").google_cloud_location().as_deref(), Some("us"));
        assert_eq!(Gemini::new("api-key").unwrap().google_cloud_location(), None);
    }

    #[tokio::test]
    async fn cloud_posts_to_the_location_path_with_priority_and_user_project() {
        let server = MockServer::start().await;
        let request = ticket_request();
        Mock::given(method("POST"))
            .and(path("/v1/projects/my-project/locations/global/decisions"))
            .and(header("x-vertex-ai-llm-shared-request-type", "priority"))
            .and(header("x-goog-user-project", "billing-project"))
            .and(body_json(serde_json::to_value(&request).unwrap()))
            .respond_with(decision_mock(200, STUDIO_ANSWERS))
            .expect(1)
            .mount(&server)
            .await;

        let options =
            DecisionOptions::new().with_priority(true).with_user_project("billing-project");
        let response =
            cloud(&server, "global").create_decision_with_options(request, options).await.unwrap();

        let expected = json_of(STUDIO_ANSWERS);
        assert_eq!(serde_json::to_value(&response.answers).unwrap(), expected["answers"]);
    }

    #[tokio::test]
    async fn cloud_uses_the_requested_api_version() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1beta1/projects/my-project/locations/eu/decisions"))
            .respond_with(decision_mock(200, STUDIO_NOUL_ANSWER))
            .expect(1)
            .mount(&server)
            .await;

        let options = DecisionOptions::new().with_api_version(DecisionApiVersion::V1Beta1);
        let response = cloud(&server, "eu")
            .create_decision_with_options(refund_request(), options)
            .await
            .unwrap();

        assert!(response.answers.contains_key("needs_billing_refund"));
    }

    #[tokio::test]
    async fn a_cloud_block_arrives_as_http_200_with_prompt_feedback() {
        for (body, reason) in [
            (CLOUD_BLOCKED, DecisionBlockReason::Safety),
            (CLOUD_BLOCKED_CAMEL_CASE, DecisionBlockReason::ProhibitedContent),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/projects/my-project/locations/us/decisions"))
                .respond_with(decision_mock(200, body))
                .expect(1)
                .mount(&server)
                .await;

            let response = cloud(&server, "us").create_decision(refund_request()).await.unwrap();

            assert_eq!(response.block().map(|block| block.reason), Some(reason));
        }
    }

    #[tokio::test]
    async fn cloud_refuses_what_it_does_not_serve_before_sending() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let no_mime_type = CreateDecisionRequest::builder()
            .state(Content::Image(ImageContent {
                data: Some("AAAA".to_string()),
                mime_type: None,
                uri: None,
                resolution: None,
            }))
            .question("is_receipt", DecisionQuestion::noul("Is this a receipt?"))
            .build()
            .unwrap();
        let prefixed: CreateDecisionRequest = serde_json::from_value(serde_json::json!({
            "model": "models/gemini-decision-2",
            "input": "A shared input.",
            "questions": { "q": { "type": "noul", "instructions": "Is it?" } }
        }))
        .unwrap();

        let errors = [
            cloud(&server, "us-central1").create_decision(refund_request()).await.unwrap_err(),
            cloud(&server, "global").create_decision(no_mime_type).await.unwrap_err(),
            cloud(&server, "global").create_decision(prefixed).await.unwrap_err(),
        ];

        for error in errors {
            assert!(matches!(error, ClientError::Validation { .. }), "{error:?}");
        }
    }
}

// ── Live ────────────────────────────────────────────────────────────────

#[tokio::test]
#[ignore = "needs GEMINI_API_KEY or GOOGLE_API_KEY and network access"]
async fn live_studio_decision_2_answers_every_question() {
    let key = std::env::var("GEMINI_API_KEY")
        .or_else(|_| std::env::var("GOOGLE_API_KEY"))
        .expect("set GEMINI_API_KEY or GOOGLE_API_KEY");
    let gemini = Gemini::new(key).unwrap();

    let response = gemini.create_decision(ticket_request()).await.unwrap();

    assert!(response.block().is_none(), "{:?}", response.block());
    for key in ["is_outage", "priority", "urgency"] {
        assert!(response.answers.contains_key(key), "no answer for {key}");
    }
    for key in ["priority", "urgency"] {
        let probabilities = match response.answers.get(key) {
            Some(DecisionAnswer::Choice { probabilities, .. })
            | Some(DecisionAnswer::Score { probabilities, .. }) => probabilities,
            other => panic!("unexpected answer for {key}: {other:?}"),
        };
        let total: f64 = probabilities.values().sum();
        assert!((total - 1.0).abs() < 1e-3, "{key} probabilities sum to {total}");
    }
}
