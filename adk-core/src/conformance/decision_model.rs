//! Conformance cases for [`DecisionModel`] backends.
//!
//! | Case | Contract |
//! |------|----------|
//! | [`profile_is_coherent`] | The backend names itself; its profile allows a question, two options and two levels, and admits the harness's request |
//! | [`answers_come_back_in_request_order`] | One answer per question, under the question's name, in request order |
//! | [`probabilities_normalise`] | Each answer matches its question's kind; a choice or score answer has one probability per option or level, each in 0..=1, summing to 1 within [`PROBABILITY_TOLERANCE`]; confidences lie in 0..=1; readouts are the profile's; no answer is [`AnswerStatus::Unsure`], which only a stored threshold produces |
//! | [`requests_beyond_the_profile_are_refused_before_sending`] | Too many questions, options or levels, an image the profile does not take, and malformed requests fail with `decision.profile` or `decision.invalid_request` and reach no provider |
//! | [`blocks_are_outcomes_and_refusals_are_answers`] | A blocked request is [`DecisionOutcome::Blocked`] with every question refused; a refused question leaves the outcome [`DecisionOutcome::Answered`]; a refusal the provider signals is reported as the profile declares |
//! | [`receipts_name_the_request`] | The receipt carries the requested model and [`DecisionRequest::input_digest`], and the served model and request id when the provider reports them |
//!
//! [`assert_response_conforms`] runs the per-response checks on its own, for recorded-response
//! tests outside the suite.

use std::sync::Arc;

use async_trait::async_trait;

use crate::{
    Answer, AnswerStatus, DECISION_INVALID_REQUEST_CODE, DECISION_PROFILE_CODE, DecisionModel,
    DecisionOutcome, DecisionProfile, DecisionRequest, DecisionResponse, ErrorCategory,
    NamedQuestion, PROBABILITY_TOLERANCE, Part, QuestionKind,
};

/// Opens a [`DecisionModel`] backend for the conformance suite, pointed at recorded responses
/// or a live provider, and supplies the requests the suite sends.
///
/// The suite derives its refused requests from [`answered_request`](Self::answered_request),
/// so a recorded backend needs fixtures only for the requests the harness returns.
///
/// # Example
///
/// ```rust,ignore
/// use std::sync::Arc;
///
/// use adk_core::conformance::DecisionModelHarness;
/// use adk_core::{DecisionModel, DecisionRequest, async_trait};
///
/// struct Recorded(Arc<MyDecisionModel>);
///
/// #[async_trait]
/// impl DecisionModelHarness for Recorded {
///     async fn open(&self) -> Arc<dyn DecisionModel> {
///         self.0.clone()
///     }
///
///     fn answered_request(&self) -> DecisionRequest {
///         fixtures::twelve_questions()
///     }
///
///     fn blocked_request(&self) -> Option<DecisionRequest> {
///         Some(fixtures::blocked())
///     }
///
///     async fn requests_sent(&self) -> Option<usize> {
///         Some(self.0.server().received_requests().await.len())
///     }
///
///     fn reports_served_model(&self) -> bool {
///         true
///     }
/// }
///
/// adk_core::decision_model_conformance_tests!(harness = Recorded::start());
/// ```
#[async_trait]
pub trait DecisionModelHarness: Send + Sync {
    /// Opens the backend under test. Panics when it cannot be opened.
    async fn open(&self) -> Arc<dyn DecisionModel>;

    /// A request the backend answers in full, with at least two questions, that fits its
    /// profile.
    fn answered_request(&self) -> DecisionRequest;

    /// A request the provider blocks as a whole; `None`, the default, skips the block check.
    fn blocked_request(&self) -> Option<DecisionRequest> {
        None
    }

    /// A request the provider answers with at least one question refused; `None`, the default,
    /// skips the refusal check.
    fn refused_request(&self) -> Option<DecisionRequest> {
        None
    }

    /// A request the provider answers with a refusal signal of its own, such as a refusal in
    /// place of a question's probabilities, whatever the backend's profile declares; `None`, the
    /// default, skips the check.
    ///
    /// The response must conform to the profile: a backend that declares no per-question
    /// refusal reports such a question [`Unavailable`](AnswerStatus::Unavailable), not
    /// [`Refused`](AnswerStatus::Refused).
    fn provider_refusal_request(&self) -> Option<DecisionRequest> {
        None
    }

    /// How many requests have reached the provider. `None`, the default, skips the check that
    /// a refused request sends nothing.
    async fn requests_sent(&self) -> Option<usize> {
        None
    }

    /// Whether the provider reports the model it served, so the receipt must carry it.
    fn reports_served_model(&self) -> bool {
        false
    }

    /// Whether the provider reports a request id, so the receipt must carry it.
    fn reports_request_id(&self) -> bool {
        false
    }
}

/// Profile limits above which the suite builds no over-limit request.
const LARGEST_LIMIT_BUILT: u32 = 4_096;

/// The backend names itself; its profile allows a question, two options and two levels, and
/// admits the harness's request.
pub async fn profile_is_coherent<H: DecisionModelHarness + ?Sized>(harness: &H) {
    let model = harness.open().await;
    assert!(!model.name().trim().is_empty(), "a decision model names itself");
    let profile = model.profile();
    assert!(profile.max_questions >= 1, "the profile allows at least one question: {profile:?}");
    assert!(profile.max_choices >= 2, "the profile allows at least two options: {profile:?}");
    assert!(profile.max_score_levels >= 2, "the profile allows at least two levels: {profile:?}");
    let request = harness.answered_request();
    assert!(
        request.questions.len() >= 2,
        "the harness's answered request asks at least two questions"
    );
    if let Err(error) = profile.check(&request) {
        panic!("the harness's answered request fits the backend's profile: {error}");
    }
    if harness.refused_request().is_some() {
        assert!(
            profile.per_question_refusal,
            "a backend whose provider refuses single questions declares per_question_refusal"
        );
    }
}

/// One answer per question, under the question's name, in request order.
pub async fn answers_come_back_in_request_order<H: DecisionModelHarness + ?Sized>(harness: &H) {
    let model = harness.open().await;
    let request = harness.answered_request();
    let response = decide(model.as_ref(), &request).await;
    assert_eq!(response.outcome, DecisionOutcome::Answered, "the answered request is answered");
    assert_answer_order(&request, &response);
}

/// Each answer matches its question's kind and its probabilities normalise, and none is unsure.
pub async fn probabilities_normalise<H: DecisionModelHarness + ?Sized>(harness: &H) {
    let model = harness.open().await;
    let request = harness.answered_request();
    let response = decide(model.as_ref(), &request).await;
    assert_response_conforms(&request, &model.profile(), &response);
    for named in &response.answers {
        assert!(
            !matches!(named.status, AnswerStatus::Unsure { .. }),
            "question `{}` is answered unsure, but a backend has no stored threshold; only a \
             ThresholdedDecisionModel marks an answer unsure",
            named.name
        );
    }
    assert!(
        response.answers.iter().any(|answer| answer.status.answer().is_some()),
        "the answered request gets at least one answer: {response:?}"
    );
}

/// Requests beyond the profile, and malformed requests, fail before anything is sent.
pub async fn requests_beyond_the_profile_are_refused_before_sending<
    H: DecisionModelHarness + ?Sized,
>(
    harness: &H,
) {
    let model = harness.open().await;
    let profile = model.profile();
    let base = harness.answered_request();
    let mut refused: Vec<(&str, &str, DecisionRequest)> = Vec::new();

    if profile.max_questions < LARGEST_LIMIT_BUILT {
        let mut request = base.clone();
        for extra in request.questions.len()..=profile.max_questions as usize {
            request.questions.push(NamedQuestion::new(
                format!("conformance_extra_{extra}"),
                format!("Is extra statement {extra} true?"),
                QuestionKind::binary(),
            ));
        }
        refused.push(("too many questions", DECISION_PROFILE_CODE, request));
    }
    if profile.max_choices < LARGEST_LIMIT_BUILT {
        let options = (0..=profile.max_choices).map(|index| format!("option_{index}"));
        let question = NamedQuestion::new(
            "conformance_choice",
            "Which option fits?",
            QuestionKind::choice(options),
        );
        refused.push(("too many options", DECISION_PROFILE_CODE, with_only(&base, question)));
    }
    if profile.max_score_levels < LARGEST_LIMIT_BUILT {
        let levels = (0..=profile.max_score_levels).map(|index| format!("level_{index}"));
        let question = NamedQuestion::new(
            "conformance_score",
            "Which level fits?",
            QuestionKind::score(levels),
        );
        refused.push(("too many score levels", DECISION_PROFILE_CODE, with_only(&base, question)));
    }
    if !profile.image_state {
        let request = base.clone().with_state(Part::inline_data("image/png", b"\x89PNG".to_vec()));
        refused.push(("an image in text-only state", DECISION_PROFILE_CODE, request));
    }
    let mut empty = base.clone();
    empty.questions.clear();
    refused.push(("no questions", DECISION_INVALID_REQUEST_CODE, empty));
    let mut repeated = base.clone();
    repeated.questions.push(base.questions[0].clone());
    refused.push(("a repeated question name", DECISION_INVALID_REQUEST_CODE, repeated));

    let sent_before = harness.requests_sent().await;
    for (case, code, request) in refused {
        match model.decide(request).await {
            Ok(response) => panic!("{case}: refused before sending, but answered: {response:?}"),
            Err(error) => {
                assert_eq!(error.code, code, "{case}: {error}");
                assert_eq!(error.category, ErrorCategory::InvalidInput, "{case}: {error}");
            }
        }
    }
    if let (Some(before), Some(after)) = (sent_before, harness.requests_sent().await) {
        assert_eq!(after, before, "a refused request never reaches the provider");
    }
}

/// A blocked request is an outcome with every question refused; a refused question is an
/// answer status.
pub async fn blocks_are_outcomes_and_refusals_are_answers<H: DecisionModelHarness + ?Sized>(
    harness: &H,
) {
    let model = harness.open().await;
    let profile = model.profile();
    if let Some(request) = harness.blocked_request() {
        let response = decide(model.as_ref(), &request).await;
        assert!(
            matches!(response.outcome, DecisionOutcome::Blocked { .. }),
            "a blocked request has a blocked outcome: {:?}",
            response.outcome
        );
        assert_response_conforms(&request, &profile, &response);
    }
    if let Some(request) = harness.refused_request() {
        let response = decide(model.as_ref(), &request).await;
        assert_eq!(
            response.outcome,
            DecisionOutcome::Answered,
            "a refused question leaves the request answered"
        );
        assert_response_conforms(&request, &profile, &response);
        assert!(
            response
                .answers
                .iter()
                .any(|answer| matches!(answer.status, AnswerStatus::Refused { .. })),
            "the refused request has a refused answer: {response:?}"
        );
    }
    if let Some(request) = harness.provider_refusal_request() {
        let response = decide(model.as_ref(), &request).await;
        assert_response_conforms(&request, &profile, &response);
        assert!(
            response.answers.iter().any(|answer| answer.status.answer().is_none()),
            "the provider's refusal leaves a question unanswered: {response:?}"
        );
    }
}

/// The receipt names the request: its model, its input digest, and what the provider reports.
pub async fn receipts_name_the_request<H: DecisionModelHarness + ?Sized>(harness: &H) {
    let model = harness.open().await;
    let request = harness.answered_request();
    let response = decide(model.as_ref(), &request).await;
    let receipt = &response.receipt;
    if request.model.is_empty() {
        assert!(!receipt.requested_model.is_empty(), "the receipt names the default model asked");
    } else {
        assert_eq!(receipt.requested_model, request.model, "the receipt names the model asked");
    }
    assert_eq!(
        receipt.input_digest,
        request.input_digest(),
        "the receipt's input digest is DecisionRequest::input_digest"
    );
    if harness.reports_served_model() {
        assert!(
            receipt.served_model.as_deref().is_some_and(|model| !model.is_empty()),
            "the receipt carries the served model the provider reports: {receipt:?}"
        );
    }
    if harness.reports_request_id() {
        assert!(
            receipt.request_id.as_deref().is_some_and(|id| !id.is_empty()),
            "the receipt carries the request id the provider reports: {receipt:?}"
        );
    }
}

/// Panics unless `response` answers `request` as `profile` promises: one answer per question in
/// request order; under a block, every question refused; a single refusal only when the
/// profile declares per-question refusal; each answer of its question's kind, with
/// normalised probabilities, a confidence in 0..=1 and the profile's readout.
///
/// # Example
///
/// ```rust
/// use adk_core::conformance::decision_model::assert_response_conforms;
/// use adk_core::{DecisionProfile, DecisionRequest, DecisionResponse, NamedQuestion, QuestionKind, Readout, Receipt};
///
/// let request = DecisionRequest::new("gemini-decision-2")
///     .with_question(NamedQuestion::new("cat", "Is there a cat?", QuestionKind::binary()));
/// let receipt = Receipt::new(&request.model, request.input_digest());
/// let response = DecisionResponse::blocked(&request, "safety", receipt);
/// assert_response_conforms(&request, &DecisionProfile::new(Readout::Native), &response);
/// ```
pub fn assert_response_conforms(
    request: &DecisionRequest,
    profile: &DecisionProfile,
    response: &DecisionResponse,
) {
    assert_answer_order(request, response);
    let blocked = matches!(response.outcome, DecisionOutcome::Blocked { .. });
    for (question, named) in request.questions.iter().zip(&response.answers) {
        let name = &question.name;
        match &named.status {
            AnswerStatus::Refused { .. } => assert!(
                blocked || profile.per_question_refusal,
                "the backend refuses question `{name}` but its profile declares no per-question \
                 refusal"
            ),
            AnswerStatus::Unavailable { .. } => {}
            AnswerStatus::Answered { answer, confidence, readout }
            | AnswerStatus::Unsure { answer, confidence, readout } => {
                assert!(
                    !blocked,
                    "question `{name}` of a blocked request is refused, not answered"
                );
                assert!(
                    (0.0..=1.0).contains(&confidence.value),
                    "the confidence of question `{name}` is {}, outside 0..=1",
                    confidence.value
                );
                assert_eq!(
                    *readout, profile.readout,
                    "question `{name}` is answered by the profile's readout"
                );
                assert_answer_fits(question, answer);
            }
        }
    }
}

async fn decide(model: &dyn DecisionModel, request: &DecisionRequest) -> DecisionResponse {
    match model.decide(request.clone()).await {
        Ok(response) => response,
        Err(error) => panic!("the backend answers the harness's request: {error}"),
    }
}

/// `request` with its questions replaced by `question`.
fn with_only(request: &DecisionRequest, question: NamedQuestion) -> DecisionRequest {
    let mut request = request.clone();
    request.questions = vec![question];
    request
}

fn assert_answer_order(request: &DecisionRequest, response: &DecisionResponse) {
    assert_eq!(
        response.answers.len(),
        request.questions.len(),
        "the response holds {} answers for {} questions",
        response.answers.len(),
        request.questions.len()
    );
    for (index, (question, answer)) in request.questions.iter().zip(&response.answers).enumerate() {
        assert_eq!(
            answer.name, question.name,
            "answer {index} is for `{}`, but question {index} is `{}`",
            answer.name, question.name
        );
    }
}

fn assert_answer_fits(question: &NamedQuestion, answer: &Answer) {
    let name = &question.name;
    match (&question.kind, answer) {
        (QuestionKind::Binary { .. }, Answer::Binary { p_true }) => assert!(
            (0.0..=1.0).contains(p_true),
            "the probability of question `{name}` is {p_true}, outside 0..=1"
        ),
        (QuestionKind::Choice { options, .. }, Answer::Choice { probabilities }) => {
            assert_distribution(name, probabilities, options.len());
        }
        (QuestionKind::Score { levels }, Answer::Score { probabilities }) => {
            assert_distribution(name, probabilities, levels.len());
        }
        (QuestionKind::Extension { .. }, _) => {}
        (kind, answer) => {
            panic!("question `{name}` is a {kind:?} question, but its answer is {answer:?}")
        }
    }
}

fn assert_distribution(name: &str, probabilities: &[f64], expected: usize) {
    assert_eq!(
        probabilities.len(),
        expected,
        "question `{name}` has {expected} options or levels but its answer has {} probabilities",
        probabilities.len()
    );
    assert!(
        probabilities.iter().all(|probability| (0.0..=1.0).contains(probability)),
        "question `{name}` has a probability outside 0..=1: {probabilities:?}"
    );
    let total: f64 = probabilities.iter().sum();
    assert!(
        (total - 1.0).abs() <= PROBABILITY_TOLERANCE,
        "the probabilities of question `{name}` sum to {total}, not 1: {probabilities:?}"
    );
}
