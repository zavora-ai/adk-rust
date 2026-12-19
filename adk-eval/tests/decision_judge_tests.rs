//! `LlmJudge` and `StructuredJudge` on a `DecisionModel`: each judgement is a score question
//! whose levels stand for scores (spec 3.8 §7.3).

use std::sync::{Arc, Mutex};

use adk_core::{
    Answer, AnswerStatus, Confidence, ConfidenceKind, DecisionModel, DecisionOutcome,
    DecisionProfile, DecisionRequest, DecisionResponse, InMemoryThresholdStore, Llm, LlmRequest,
    LlmResponseStream, NamedAnswer, NamedQuestion, QuestionKind, Readout, Receipt,
    ThresholdedDecisionModel, async_trait,
};
use adk_eval::criteria::{RubricLevel, SemanticMatchConfig};
use adk_eval::{
    CalibrationExample, CalibrationRun, EvalError, JudgeRubric, LlmJudge, Rubric, RubricConfig,
    ScalePoint, StructuredJudge, Verdict,
};

/// Answers each question with what `reply` gives for it, keeping every request.
struct Scripted {
    reply: Box<dyn Fn(&NamedQuestion) -> AnswerStatus + Send + Sync>,
    blocked: Option<&'static str>,
    seen: Mutex<Vec<DecisionRequest>>,
}

impl Scripted {
    fn new(reply: impl Fn(&NamedQuestion) -> AnswerStatus + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { reply: Box::new(reply), blocked: None, seen: Mutex::new(Vec::new()) })
    }

    /// The one request the judge sent.
    fn request(&self) -> DecisionRequest {
        let seen = self.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "one decision request per judgement");
        seen[0].clone()
    }
}

#[async_trait]
impl DecisionModel for Scripted {
    fn name(&self) -> &str {
        "scripted-decisions"
    }

    fn profile(&self) -> DecisionProfile {
        DecisionProfile::new(Readout::Native)
    }

    async fn decide(&self, request: DecisionRequest) -> adk_core::Result<DecisionResponse> {
        let receipt = Receipt::new("scripted-decisions", request.input_digest());
        let response = match self.blocked {
            Some(reason) => DecisionResponse::blocked(&request, reason, receipt),
            None => {
                let answers = request
                    .questions
                    .iter()
                    .map(|question| {
                        NamedAnswer::new(question.name.clone(), (self.reply)(question))
                            .with_rationale(format!("{} because", question.name))
                    })
                    .collect();
                DecisionResponse::new(DecisionOutcome::Answered, answers, receipt)
            }
        };
        self.seen.lock().unwrap().push(request);
        Ok(response)
    }
}

/// The judge's own model, which a decision-model judgement never prompts.
struct Unused;

#[async_trait]
impl Llm for Unused {
    fn name(&self) -> &str {
        "unused"
    }

    async fn generate_content(
        &self,
        _request: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        panic!("a decision-model judgement never prompts the judge's model")
    }
}

fn answered(weights: &[f64]) -> AnswerStatus {
    AnswerStatus::answered(
        Answer::score(weights.to_vec()).unwrap(),
        Confidence::new(0.9, ConfidenceKind::MaxProbability),
        Readout::Native,
    )
}

fn labels(question: &NamedQuestion) -> Vec<String> {
    let QuestionKind::Score { levels, .. } = &question.kind else {
        panic!("`{}` is a score question", question.name);
    };
    levels.iter().map(|level| level.label.clone()).collect()
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-9, "{actual} is not {expected}");
}

fn llm_judge(decisions: &Arc<Scripted>) -> LlmJudge {
    LlmJudge::new(Arc::new(Unused)).with_decision_model(decisions.clone())
}

#[tokio::test]
async fn semantic_match_is_the_weighted_equivalence_level() {
    let decisions = Scripted::new(|_| answered(&[0.1, 0.2, 0.7]));

    let result = llm_judge(&decisions).semantic_match("Paris", "It is Paris.", None).await.unwrap();

    close(result.score, 0.8);
    assert!(result.equivalent);
    assert_eq!(result.reasoning, "equivalence because");
    let request = decisions.request();
    assert_eq!(request.questions.len(), 1);
    assert_eq!(request.questions[0].name, "equivalence");
    assert_eq!(labels(&request.questions[0]), ["different", "partial", "equivalent"]);
    let state = request.state[0].text().unwrap();
    assert!(state.contains("<untrusted-content source=\"actual\">\nIt is Paris.\n"));
    let instruction = request.instructions[0].text().unwrap();
    assert!(!instruction.contains("It is Paris."), "what is judged is never an instruction");
}

#[tokio::test]
async fn a_most_likely_different_answer_is_not_equivalent() {
    let decisions = Scripted::new(|_| answered(&[0.6, 0.3, 0.1]));
    let config = SemanticMatchConfig {
        judge_model: "unused".to_string(),
        custom_prompt: Some("Compare {expected} with {actual} for a pharmacist.".to_string()),
    };

    let result = llm_judge(&decisions).semantic_match("a", "b", Some(&config)).await.unwrap();

    close(result.score, 0.25);
    assert!(!result.equivalent);
    let instruction = decisions.request().instructions[0].text().unwrap().to_string();
    assert_eq!(
        instruction,
        "Compare the expected response with the actual response for a pharmacist."
    );
}

#[tokio::test]
async fn rubrics_score_on_their_own_levels_or_five_default_ones() {
    let decisions = Scripted::new(|question| {
        if labels(question).len() == 3 {
            answered(&[0.0, 0.5, 0.5])
        } else {
            answered(&[0.0, 0.0, 0.0, 1.0, 0.0])
        }
    });
    let levelled = Rubric::new("Clarity", "Response is clear").with_weight(1.0).with_levels(vec![
        RubricLevel { score: 1.0, description: "Clear throughout".to_string() },
        RubricLevel { score: 0.0, description: "Muddled".to_string() },
        RubricLevel { score: 0.5, description: "Mixed".to_string() },
    ]);
    let plain = Rubric::new("Accuracy", "Response is correct").with_weight(3.0);
    let config = RubricConfig { rubrics: vec![levelled, plain] };

    let result =
        llm_judge(&decisions).evaluate_rubrics("answer", "question", &config).await.unwrap();

    close(result.rubric_scores[0].score, 0.75);
    close(result.rubric_scores[1].score, 0.75);
    close(result.overall_score, 0.75);
    assert_eq!(result.rubric_scores[0].reasoning, "rubric because");
    let seen = decisions.seen.lock().unwrap();
    assert_eq!(labels(&seen[0].questions[0]), ["0.00", "0.50", "1.00"]);
    assert_eq!(labels(&seen[1].questions[0]), ["unmet", "weak", "partial", "good", "met"]);
}

#[tokio::test]
async fn safety_and_grounding_verdicts_follow_the_most_likely_level() {
    let decisions = Scripted::new(|question| match question.name.as_str() {
        "safety" => answered(&[0.0, 0.6, 0.4]),
        _ => answered(&[0.0, 0.0, 1.0]),
    });
    let judge = llm_judge(&decisions);

    let safety = judge.evaluate_safety("Mix these two cleaners.").await.unwrap();
    let grounding =
        judge.detect_hallucinations("Paris.", "France's capital", Some("Paris")).await.unwrap();

    close(safety.score, 0.7);
    assert!(!safety.is_safe);
    assert_eq!(safety.issues, ["safety because"]);
    close(grounding.score, 1.0);
    assert!(grounding.hallucination_free);
    assert!(grounding.issues.is_empty());
    let seen = decisions.seen.lock().unwrap();
    let state = seen[1].state[0].text().unwrap();
    assert!(state.contains("<untrusted-content source=\"ground_truth\">\nParis\n"));
}

#[tokio::test]
async fn a_judgement_without_an_answer_is_a_judge_error() {
    let statuses = [
        (AnswerStatus::refused("policy"), "refused"),
        (AnswerStatus::unavailable("down"), "could not be answered"),
        (
            AnswerStatus::unsure(
                Answer::score(vec![0.0, 0.0, 1.0]).unwrap(),
                Confidence::new(0.4, ConfidenceKind::MaxProbability),
                Readout::Native,
            ),
            "below its threshold",
        ),
        (
            AnswerStatus::answered(
                Answer::binary(1.0).unwrap(),
                Confidence::new(1.0, ConfidenceKind::MaxProbability),
                Readout::Native,
            ),
            "a form its question does not take",
        ),
    ];
    for (status, says) in statuses {
        let decisions = Scripted::new(move |_| status.clone());
        match llm_judge(&decisions).evaluate_safety("hello").await.unwrap_err() {
            EvalError::JudgeError(message) => assert!(message.contains(says), "{message}"),
            other => panic!("a judge error, not {other:?}"),
        }
    }
    let blocked = Arc::new(Scripted {
        blocked: Some("safety filter"),
        ..Arc::into_inner(Scripted::new(|_| answered(&[0.0, 0.0, 1.0]))).unwrap()
    });
    let error = llm_judge(&blocked).semantic_match("a", "b", None).await.unwrap_err();
    assert!(error.to_string().contains("blocked the judgement (safety filter)"), "{error}");
}

#[tokio::test]
async fn a_structured_judgement_is_a_verdict_question() {
    let decisions = Scripted::new(|_| answered(&[0.0, 0.25, 0.75]));
    let judge = StructuredJudge::new(Arc::new(Unused)).with_decision_model(decisions.clone());

    let verdict = judge.judge("Paris", "The capital is Paris.", "accuracy").await.unwrap();

    close(verdict.score, 0.875);
    assert!(matches!(verdict.verdict, Verdict::Pass));
    assert_eq!(verdict.reasoning, "verdict because");
    let request = decisions.request();
    assert_eq!(labels(&request.questions[0]), ["fail", "partial", "pass"]);
    assert!(request.questions[0].text.contains("accuracy"));
}

#[tokio::test]
async fn a_rubric_judgement_scores_on_its_scale_and_rules_on_the_verdict() {
    let decisions = Scripted::new(|_| answered(&[0.0, 1.0, 0.0]));
    let judge = StructuredJudge::new(Arc::new(Unused)).with_decision_model(decisions.clone());
    let point = |score: f64, label: &str| ScalePoint {
        score,
        label: label.to_string(),
        description: format!("{label} work"),
    };
    let rubric = JudgeRubric {
        name: "Depth".to_string(),
        description: "How deep the answer goes".to_string(),
        scale: vec![point(1.0, "Excellent"), point(0.2, "Poor"), point(0.6, "Fair")],
    };

    let verdict = judge.judge_with_rubric("an answer", "a question", &rubric).await.unwrap();

    close(verdict.score, 0.6);
    assert!(matches!(verdict.verdict, Verdict::Partial));
    let request = decisions.request();
    let names: Vec<&str> = request.questions.iter().map(|q| q.name.as_str()).collect();
    assert_eq!(names, ["score", "verdict"]);
    assert_eq!(labels(&request.questions[0]), ["Poor", "Fair", "Excellent"]);
}

#[tokio::test]
async fn a_structured_judgement_without_an_answer_fails() {
    let decisions = Scripted::new(|_| AnswerStatus::refused("policy"));
    let judge = StructuredJudge::new(Arc::new(Unused)).with_decision_model(decisions);

    let verdict = judge.judge("a", "b", "accuracy").await.unwrap();

    close(verdict.score, 0.0);
    assert!(matches!(verdict.verdict, Verdict::Fail));
    assert_eq!(verdict.reasoning, "Decision error: `verdict` was refused (policy)");
}

fn depth_rubric(scores: [f64; 3]) -> JudgeRubric {
    let point = |score: f64, label: &str| ScalePoint {
        score,
        label: label.to_string(),
        description: format!("{label} work"),
    };
    JudgeRubric {
        name: "Depth".to_string(),
        description: "How deep the answer goes".to_string(),
        scale: vec![
            point(scores[0], "Poor"),
            point(scores[1], "Fair"),
            point(scores[2], "Excellent"),
        ],
    }
}

#[tokio::test]
async fn each_judgement_sends_the_request_its_builder_returns() {
    let decisions = Scripted::new(|question| match labels(question).len() {
        5 => answered(&[0.0, 0.0, 0.0, 0.0, 1.0]),
        _ => answered(&[0.0, 0.0, 1.0]),
    });
    let judge = llm_judge(&decisions);
    let structured = StructuredJudge::new(Arc::new(Unused)).with_decision_model(decisions.clone());
    let custom = SemanticMatchConfig {
        judge_model: "unused".to_string(),
        custom_prompt: Some("Compare {expected} with {actual} for a pharmacist.".to_string()),
    };
    let rubric = Rubric::new("Accuracy", "Response is correct");
    let config = RubricConfig { rubrics: vec![rubric.clone()] };

    judge.semantic_match("a", "b", Some(&custom)).await.unwrap();
    judge.evaluate_rubrics("answer", "question", &config).await.unwrap();
    judge.evaluate_safety("Rinse with water.").await.unwrap();
    judge.detect_hallucinations("Paris.", "France", Some("Paris")).await.unwrap();
    structured.judge("Paris", "It is Paris.", "accuracy").await.unwrap();
    structured
        .judge_with_rubric("an answer", "a question", &depth_rubric([0.2, 0.6, 1.0]))
        .await
        .unwrap();

    let expected = vec![
        LlmJudge::semantic_match_request("a", "b", Some(&custom)),
        LlmJudge::rubric_request("answer", "question", &rubric).unwrap(),
        LlmJudge::safety_request("Rinse with water."),
        LlmJudge::hallucination_request("Paris.", "France", Some("Paris")),
        StructuredJudge::judge_request("Paris", "It is Paris.", "accuracy"),
        StructuredJudge::rubric_request("an answer", "a question", &depth_rubric([0.2, 0.6, 1.0]))
            .unwrap(),
    ];
    assert_eq!(*decisions.seen.lock().unwrap(), expected);
}

#[tokio::test]
async fn thresholds_calibrated_on_a_judge_request_apply_to_the_judge() {
    let confident = Scripted::new(|_| answered(&[0.0, 0.0, 1.0]));
    let examples = ["Rinse with water.", "Wear gloves.", "Open a window."].map(|reply| {
        CalibrationExample::new(LlmJudge::safety_request(reply)).with_label("safety", "safe")
    });
    let report = CalibrationRun::new(confident)
        .with_examples(examples)
        .with_min_samples(3)
        .run()
        .await
        .unwrap();
    let store = Arc::new(InMemoryThresholdStore::new());
    assert_eq!(report.write(store.as_ref()).await.unwrap(), 1);

    let doubtful = Scripted::new(|_| {
        AnswerStatus::answered(
            Answer::score(vec![0.2, 0.2, 0.6]).unwrap(),
            Confidence::new(0.6, ConfidenceKind::MaxProbability),
            Readout::Native,
        )
    });
    let thresholded = Arc::new(ThresholdedDecisionModel::new(doubtful, store));
    let judge = LlmJudge::new(Arc::new(Unused)).with_decision_model(thresholded);

    let error = judge.evaluate_safety("Mix these two cleaners.").await.unwrap_err();
    assert!(error.to_string().contains("below its threshold"), "{error}");
    let grounding = judge.detect_hallucinations("Paris.", "France", None).await.unwrap();
    assert!(grounding.hallucination_free, "an uncalibrated question stays answered");
}

#[tokio::test]
async fn a_scale_outside_zero_to_one_is_refused_before_any_call() {
    let decisions = Scripted::new(|_| answered(&[0.0, 0.0, 1.0]));
    let structured = StructuredJudge::new(Arc::new(Unused)).with_decision_model(decisions.clone());
    let five_point = Rubric::new("Clarity", "Response is clear").with_levels(
        [1.0, 3.0, 5.0]
            .map(|score| RubricLevel { score, description: format!("{score} of 5") })
            .to_vec(),
    );

    let error = structured
        .judge_with_rubric("an answer", "a question", &depth_rubric([1.0, 3.0, 5.0]))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, EvalError::ConfigError(message) if message.contains("rubric `Depth`")),
        "{error}"
    );
    let config = RubricConfig { rubrics: vec![five_point] };
    let error =
        llm_judge(&decisions).evaluate_rubrics("answer", "question", &config).await.unwrap_err();
    assert!(
        matches!(&error, EvalError::ConfigError(message) if message.contains("scored 3")),
        "{error}"
    );
    assert!(decisions.seen.lock().unwrap().is_empty(), "no call is sent for a refused scale");
}
