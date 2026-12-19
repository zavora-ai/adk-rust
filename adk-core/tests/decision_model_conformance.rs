//! A scripted decision model passes the decision-model conformance suite, and the suite's
//! response checks catch each violation of the contract.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_core::conformance::DecisionModelHarness;
use adk_core::conformance::decision_model::assert_response_conforms;
use adk_core::{
    Answer, AnswerStatus, Confidence, ConfidenceKind, DecisionModel, DecisionOutcome,
    DecisionProfile, DecisionRequest, DecisionResponse, NamedAnswer, NamedQuestion, Part,
    QuestionKind, Readout, Receipt, Result, async_trait,
};
use serde_json::json;

/// Answers from a script: a request with a question named `block_*` is blocked, a question named
/// `refuse_*` is refused, and every other question gets weights rising with the option index.
#[derive(Default)]
struct Scripted {
    sent: AtomicUsize,
}

fn rising(count: usize) -> Vec<f64> {
    (1..=count).map(|weight| weight as f64).collect()
}

#[async_trait]
impl DecisionModel for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn profile(&self) -> DecisionProfile {
        DecisionProfile::new(Readout::Native)
            .with_max_questions(8)
            .with_max_choices(6)
            .with_max_score_levels(5)
            .with_per_question_refusal(true)
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        self.profile().check(&request)?;
        let sent = self.sent.fetch_add(1, Ordering::SeqCst) + 1;
        let receipt = Receipt::new(&request.model, request.input_digest())
            .with_served_model(format!("{}-2026-12-19", request.model))
            .with_request_id(format!("req_{sent}"));
        if request.questions.iter().any(|question| question.name.starts_with("block_")) {
            return Ok(DecisionResponse::blocked(&request, "safety", receipt));
        }
        let mut answers = Vec::with_capacity(request.questions.len());
        for question in &request.questions {
            let status = if question.name.starts_with("refuse_") {
                AnswerStatus::refused("declined")
            } else {
                let answer = match &question.kind {
                    QuestionKind::Binary { .. } => Answer::binary(0.8)?,
                    QuestionKind::Choice { options, .. } => Answer::choice(rising(options.len()))?,
                    QuestionKind::Score { levels, .. } => Answer::score(rising(levels.len()))?,
                    _ => Answer::extension(json!({ "box": [0.1, 0.2, 0.3, 0.4] })),
                };
                let confidence = Confidence::new(
                    answer.max_probability().unwrap_or(1.0),
                    ConfidenceKind::MaxProbability,
                );
                AnswerStatus::answered(answer, confidence, Readout::Native)
            };
            answers.push(NamedAnswer::new(&question.name, status));
        }
        Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
    }
}

/// The support-ticket batch, with one binary question per name in `extra`.
fn batch(extra: &[&str]) -> DecisionRequest {
    let mut request = DecisionRequest::new("scripted-1")
        .with_instruction(Part::text_part("Answer about the support ticket."))
        .with_state(Part::text_part("I was charged twice and the export button does nothing."))
        .with_question(NamedQuestion::new(
            "refund",
            "Does the customer ask for a refund?",
            QuestionKind::binary(),
        ))
        .with_question(NamedQuestion::new(
            "team",
            "Which team should answer?",
            QuestionKind::described_choice([
                ("billing", "Charges and refunds"),
                ("support", "Product problems"),
                ("sales", ""),
            ]),
        ))
        .with_question(NamedQuestion::new(
            "urgency",
            "How urgent is the ticket?",
            QuestionKind::score(["low", "medium", "high"]),
        ))
        .with_question(NamedQuestion::new(
            "button",
            "Where is the export button?",
            QuestionKind::extension("systemone", json!({ "type": "box" })),
        ));
    for name in extra {
        request = request.with_question(NamedQuestion::new(
            *name,
            "Is this question answered?",
            QuestionKind::binary(),
        ));
    }
    request
}

#[derive(Default)]
struct ScriptedHarness(Arc<Scripted>);

#[async_trait]
impl DecisionModelHarness for ScriptedHarness {
    async fn open(&self) -> Arc<dyn DecisionModel> {
        self.0.clone()
    }

    fn answered_request(&self) -> DecisionRequest {
        batch(&[])
    }

    fn blocked_request(&self) -> Option<DecisionRequest> {
        Some(batch(&["block_me"]))
    }

    fn refused_request(&self) -> Option<DecisionRequest> {
        Some(batch(&["refuse_me"]))
    }

    async fn requests_sent(&self) -> Option<usize> {
        Some(self.0.sent.load(Ordering::SeqCst))
    }

    fn reports_served_model(&self) -> bool {
        true
    }

    fn reports_request_id(&self) -> bool {
        true
    }
}

mod suite {
    adk_core::decision_model_conformance_tests!(harness = super::ScriptedHarness::default());
}

/// The scripted model with a profile that may declare no per-question refusal, marking every
/// answer unsure when `unsure` is set.
#[derive(Default)]
struct Wrapped {
    inner: Scripted,
    unsure: bool,
    no_refusal: bool,
}

#[async_trait]
impl DecisionModel for Wrapped {
    fn name(&self) -> &str {
        "wrapped"
    }

    fn profile(&self) -> DecisionProfile {
        self.inner.profile().with_per_question_refusal(!self.no_refusal)
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        let mut response = self.inner.decide(request).await?;
        for named in &mut response.answers {
            if let (true, AnswerStatus::Answered { answer, confidence, readout, .. }) =
                (self.unsure, &named.status)
            {
                named.status = AnswerStatus::unsure(answer.clone(), *confidence, *readout);
            }
        }
        Ok(response)
    }
}

struct WrappedHarness(Arc<Wrapped>);

#[async_trait]
impl DecisionModelHarness for WrappedHarness {
    async fn open(&self) -> Arc<dyn DecisionModel> {
        self.0.clone()
    }

    fn answered_request(&self) -> DecisionRequest {
        batch(&[])
    }

    fn provider_refusal_request(&self) -> Option<DecisionRequest> {
        Some(batch(&["refuse_me"]))
    }
}

#[tokio::test]
#[should_panic(expected = "a backend has no stored threshold")]
async fn an_unsure_answer_from_a_bare_backend_is_caught() {
    let harness = WrappedHarness(Arc::new(Wrapped { unsure: true, ..Wrapped::default() }));
    adk_core::conformance::decision_model::probabilities_normalise(&harness).await;
}

#[tokio::test]
#[should_panic(expected = "declares no per-question refusal")]
async fn a_provider_refusal_the_profile_does_not_declare_is_caught() {
    let harness = WrappedHarness(Arc::new(Wrapped { no_refusal: true, ..Wrapped::default() }));
    adk_core::conformance::decision_model::blocks_are_outcomes_and_refusals_are_answers(&harness)
        .await;
}

#[tokio::test]
async fn a_provider_refusal_the_profile_declares_conforms() {
    let harness = WrappedHarness(Arc::new(Wrapped::default()));
    adk_core::conformance::decision_model::blocks_are_outcomes_and_refusals_are_answers(&harness)
        .await;
}

/// The scripted model's answer to the support-ticket batch.
async fn answered() -> (DecisionRequest, DecisionProfile, DecisionResponse) {
    let model = Scripted::default();
    let request = batch(&[]);
    let response = model.decide(request.clone()).await.unwrap();
    (request, model.profile(), response)
}

fn bad_answer(value: serde_json::Value) -> AnswerStatus {
    let answer: Answer = serde_json::from_value(value).unwrap();
    AnswerStatus::answered(
        answer,
        Confidence::new(0.9, ConfidenceKind::MaxProbability),
        Readout::Native,
    )
}

#[tokio::test]
async fn the_scripted_answers_conform() {
    let (request, profile, response) = answered().await;
    assert_response_conforms(&request, &profile, &response);
}

#[tokio::test]
#[should_panic(expected = "answer 0 is for `team`")]
async fn answers_out_of_order_are_caught() {
    let (request, profile, mut response) = answered().await;
    response.answers.swap(0, 1);
    assert_response_conforms(&request, &profile, &response);
}

#[tokio::test]
#[should_panic(expected = "holds 3 answers for 4 questions")]
async fn a_missing_answer_is_caught() {
    let (request, profile, mut response) = answered().await;
    response.answers.pop();
    assert_response_conforms(&request, &profile, &response);
}

#[tokio::test]
#[should_panic(expected = "sum to")]
async fn probabilities_that_do_not_sum_to_one_are_caught() {
    let (request, profile, mut response) = answered().await;
    response.answers[1].status =
        bad_answer(json!({ "type": "choice", "value": { "probabilities": [0.5, 0.5, 0.5] } }));
    assert_response_conforms(&request, &profile, &response);
}

#[tokio::test]
#[should_panic(expected = "has 3 options or levels but its answer has 2 probabilities")]
async fn a_probability_vector_of_the_wrong_length_is_caught() {
    let (request, profile, mut response) = answered().await;
    response.answers[1].status =
        bad_answer(json!({ "type": "choice", "value": { "probabilities": [0.5, 0.5] } }));
    assert_response_conforms(&request, &profile, &response);
}

#[tokio::test]
#[should_panic(expected = "but its answer is")]
async fn an_answer_of_another_kind_is_caught() {
    let (request, profile, mut response) = answered().await;
    response.answers[0].status =
        bad_answer(json!({ "type": "score", "value": { "probabilities": [0.5, 0.5] } }));
    assert_response_conforms(&request, &profile, &response);
}

#[tokio::test]
#[should_panic(expected = "declares no per-question refusal")]
async fn a_refusal_the_profile_does_not_declare_is_caught() {
    let (request, profile, mut response) = answered().await;
    response.answers[0].status = AnswerStatus::refused("declined");
    assert_response_conforms(&request, &profile.with_per_question_refusal(false), &response);
}

#[tokio::test]
#[should_panic(expected = "answered by the profile's readout")]
async fn a_readout_other_than_the_profiles_is_caught() {
    let (request, profile, mut response) = answered().await;
    response.answers[0].status = AnswerStatus::answered(
        Answer::binary(0.8).unwrap(),
        Confidence::new(0.8, ConfidenceKind::Prompted),
        Readout::Prompted,
    );
    assert_response_conforms(&request, &profile, &response);
}

#[tokio::test]
#[should_panic(expected = "of a blocked request is refused, not answered")]
async fn an_answer_under_a_block_is_caught() {
    let (request, profile, mut response) = answered().await;
    response.outcome = DecisionOutcome::blocked("safety");
    assert_response_conforms(&request, &profile, &response);
}
