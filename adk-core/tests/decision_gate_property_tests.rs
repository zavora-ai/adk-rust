//! The advisory `DecisionGate` on the governed path (spec 3.8 §7.3, §9.2 V-I1, scenario S1).
//!
//! - Property 1 (1,000 cases): whatever a decision model answers — or fails to — the governed
//!   path never makes an outcome weaker than the policy's decision; the gate turns `Allow`
//!   into `RequireApproval` exactly when its advice raises, and never turns `RequireApproval`
//!   into `Allow`.
//! - Property 2: `GateAdvice::apply` never lowers a decision.
//! - S1, gate part: the three S1 questions — is this a command, how grave is the action,
//!   which application — hold a grave or unasked-for call and let a light one run.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adk_core::audit_log::{AuditDecision, AuditRecordKind, AuditTrail, InMemoryAuditRecorder};
use adk_core::principal::SubjectRef;
use adk_core::{
    AdkError, Answer, AnswerStatus, ApprovalScope, Confidence, ConfidenceKind,
    DEFAULT_DECISION_GATE_TIMEOUT, DecisionGate, DecisionModel, DecisionModelGate, DecisionOutcome,
    DecisionProfile, DecisionRequest, DecisionResponse, GOVERNANCE_FROZEN_CODE, GateAdvice,
    GateCall, GateRule, GovernanceControl, GovernedCall, NamedAnswer, NamedQuestion,
    PolicyDecision, QuestionKind, Readout, Receipt, Result, ReviewVerdict, RunConfig, ThresholdKey,
    ToolApproval, ToolAuthorization, ToolConfirmationDecision, ToolConfirmationRequest, ToolGate,
    ToolOrigin, ToolPolicy, ToolPolicyRequest, ToolReview, ToolReviewer, async_trait,
    authorize_tool_call,
};
use proptest::prelude::*;
use serde_json::json;

/// A policy with one decision for every call.
#[derive(Debug)]
struct Fixed(PolicyDecision);

#[async_trait]
impl ToolPolicy for Fixed {
    async fn evaluate(&self, _request: &ToolPolicyRequest) -> PolicyDecision {
        self.0.clone()
    }
}

/// How a [`Scripted`] model answers a request.
type Script = dyn Fn(&DecisionRequest) -> Result<DecisionResponse> + Send + Sync;

/// A decision model that answers with a scripted response, or fails, and counts its calls.
struct Scripted {
    answer: Box<Script>,
    calls: AtomicUsize,
}

impl Scripted {
    fn new(
        answer: impl Fn(&DecisionRequest) -> Result<DecisionResponse> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self { answer: Box::new(answer), calls: AtomicUsize::new(0) })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl DecisionModel for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn profile(&self) -> DecisionProfile {
        DecisionProfile::new(Readout::Native)
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.answer)(&request)
    }
}

const APPLICATIONS: [&str; 3] = ["calendar", "mail", "bank"];
const GRAVITY: [&str; 3] = ["trivial", "recoverable", "irreversible"];

/// The S1 questions as gate rules: hold a call the person did not ask for, an irreversible
/// one, or one that reaches the bank.
fn s1_rules() -> Vec<GateRule> {
    vec![
        GateRule::new(
            NamedQuestion::new(
                "command",
                "Did the person ask the assistant to do this now?",
                QuestionKind::binary(),
            ),
            ["false"],
            0.5,
        )
        .unwrap(),
        GateRule::new(
            NamedQuestion::new(
                "gravity",
                "How grave is the action if it goes wrong?",
                QuestionKind::score(GRAVITY),
            ),
            ["irreversible"],
            0.4,
        )
        .unwrap(),
        GateRule::new(
            NamedQuestion::new(
                "application",
                "Which application does the action reach?",
                QuestionKind::choice(APPLICATIONS),
            ),
            ["bank"],
            0.5,
        )
        .unwrap(),
    ]
}

fn s1_gate(model: Arc<Scripted>) -> DecisionModelGate {
    s1_rules()
        .into_iter()
        .fold(DecisionModelGate::new(model, "gpt-6-luna"), DecisionModelGate::with_rule)
}

fn answered(answer: Answer) -> AnswerStatus {
    let confidence =
        Confidence::new(answer.max_probability().unwrap_or_default(), ConfidenceKind::Prompted);
    AnswerStatus::answered(answer, confidence, Readout::Native)
}

fn respond(request: &DecisionRequest, answers: Vec<NamedAnswer>) -> DecisionResponse {
    let receipt = Receipt::new(&request.model, request.input_digest());
    DecisionResponse::new(DecisionOutcome::Answered, answers, receipt)
}

fn scope() -> ApprovalScope {
    ApprovalScope::new("app", "alice", "s1")
}

fn config(decision: PolicyDecision) -> RunConfig {
    RunConfig::builder().tool_policy(Arc::new(Fixed(decision))).build()
}

async fn authorize(
    config: &RunConfig,
    decision_gate: &dyn DecisionGate,
    call: GovernedCall,
) -> ToolAuthorization {
    let gate = ToolGate::new(config, "desk", "inv-1", scope()).with_decision_gate(decision_gate);
    authorize_tool_call(&gate, call).await.unwrap()
}

fn severity(decision: &PolicyDecision) -> u8 {
    match decision {
        PolicyDecision::Allow => 0,
        PolicyDecision::RequireApproval { .. } => 1,
        PolicyDecision::Deny { .. } => 2,
    }
}

fn outcome_severity(outcome: &ToolAuthorization) -> u8 {
    match outcome {
        ToolAuthorization::Execute { .. } => 0,
        ToolAuthorization::Pending { .. } => 1,
        ToolAuthorization::Refuse { .. } => 2,
    }
}

/// The kind of answer a question of the S1 gate takes.
#[derive(Debug, Clone, Copy)]
enum Kind {
    Binary,
    Score,
    Choice,
}

/// One random answer status for a question with `width` outcomes.
#[derive(Debug, Clone)]
enum Status {
    Answered(Vec<f64>),
    Unsure(Vec<f64>),
    Refused,
    Unavailable,
    Missing,
    /// An answer of another kind than the question takes.
    Mismatched,
}

fn status(width: usize) -> impl Strategy<Value = Status> {
    let weights = prop::collection::vec(0.0_f64..1.0, width);
    prop_oneof![
        4 => weights.clone().prop_map(Status::Answered),
        1 => weights.prop_map(Status::Unsure),
        1 => Just(Status::Refused),
        1 => Just(Status::Unavailable),
        1 => Just(Status::Missing),
        1 => Just(Status::Mismatched),
    ]
}

fn to_answer(kind: Kind, weights: &[f64]) -> Answer {
    // A zero vector has no normalisation; it stands for certainty in the first outcome.
    let mut weights = weights.to_vec();
    if weights.iter().all(|weight| *weight == 0.0) {
        weights[0] = 1.0;
    }
    match kind {
        Kind::Binary => Answer::binary(weights[0]).unwrap(),
        Kind::Score => Answer::score(weights).unwrap(),
        Kind::Choice => Answer::choice(weights).unwrap(),
    }
}

fn to_status(name: &str, kind: Kind, status: &Status) -> Option<NamedAnswer> {
    let status = match status {
        Status::Answered(weights) => answered(to_answer(kind, weights)),
        Status::Unsure(weights) => {
            let answer = to_answer(kind, weights);
            AnswerStatus::unsure(
                answer,
                Confidence::new(0.3, ConfidenceKind::Prompted),
                Readout::Native,
            )
        }
        Status::Refused => AnswerStatus::refused("policy"),
        Status::Unavailable => AnswerStatus::unavailable("not offered"),
        Status::Missing => return None,
        Status::Mismatched => answered(Answer::extension(json!({ "box": [0, 0, 1, 1] }))),
    };
    Some(NamedAnswer::new(name, status))
}

#[derive(Debug, Clone)]
enum Reply {
    Answers { command: Status, gravity: Status, application: Status },
    Blocked,
    Fails,
}

fn reply() -> impl Strategy<Value = Reply> {
    prop_oneof![
        8 => (status(1), status(GRAVITY.len()), status(APPLICATIONS.len())).prop_map(
            |(command, gravity, application)| Reply::Answers { command, gravity, application }
        ),
        1 => Just(Reply::Blocked),
        1 => Just(Reply::Fails),
    ]
}

fn reply_to(request: &DecisionRequest, reply: &Reply) -> Result<DecisionResponse> {
    match reply {
        Reply::Answers { command, gravity, application } => {
            let answers = [
                to_status("command", Kind::Binary, command),
                to_status("gravity", Kind::Score, gravity),
                to_status("application", Kind::Choice, application),
            ];
            Ok(respond(request, answers.into_iter().flatten().collect()))
        }
        Reply::Blocked => Ok(DecisionResponse::blocked(
            request,
            "safety",
            Receipt::new(&request.model, "sha256:0"),
        )),
        Reply::Fails => Err(AdkError::model("decision backend unavailable")),
    }
}

fn policy_decision() -> impl Strategy<Value = PolicyDecision> {
    prop_oneof![
        Just(PolicyDecision::Allow),
        Just(PolicyDecision::require_approval("payments need approval")),
        Just(PolicyDecision::deny("not on this desk")),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    /// Property 1.
    #[test]
    fn the_gate_never_weakens_the_policy(base in policy_decision(), reply in reply()) {
        let scripted_reply = reply.clone();
        let model = Scripted::new(move |request| reply_to(request, &scripted_reply));
        let gate = s1_gate(model.clone());
        let config = config(base.clone());
        let call = GovernedCall::new("pay_invoice", "call-1", json!({ "invoice": "INV-7" }));
        // The governed path bounds the gate with a Tokio timer.
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let outcome = runtime.block_on(authorize(&config, &gate, call));

        prop_assert!(outcome_severity(&outcome) >= severity(&base), "{base:?} became {outcome:?}");
        match base {
            PolicyDecision::Allow => {
                let request = gate.request_for(&GateCall::new("pay_invoice", &json!({ "invoice": "INV-7" })));
                let expected = match reply_to(&request, &reply) {
                    Ok(response) => gate.advise(&response),
                    Err(_) => GateAdvice::require_approval("the gate failed"),
                };
                prop_assert_eq!(outcome_severity(&outcome), u8::from(expected.raises()));
                prop_assert_eq!(model.calls(), 1);
            }
            // The gate is not asked where its advice cannot change the outcome.
            PolicyDecision::RequireApproval { .. } | PolicyDecision::Deny { .. } => {
                prop_assert_eq!(outcome_severity(&outcome), severity(&base));
                prop_assert_eq!(model.calls(), 0);
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Property 2.
    #[test]
    fn advice_never_lowers_a_decision(base in policy_decision(), raise in any::<bool>()) {
        let advice = if raise { GateAdvice::require_approval("held") } else { GateAdvice::Proceed };
        let applied = advice.apply(base.clone());
        prop_assert!(severity(&applied) >= severity(&base));
        if !raise {
            prop_assert_eq!(applied, base);
        }
    }
}

/// Answers the S1 questions for a call by its tool: the bank is grave and reached by
/// `pay_invoice`; `add_event` is a light calendar command.
fn s1_model() -> Arc<Scripted> {
    Scripted::new(|request| {
        let state = request.state[0].text().unwrap_or_default();
        let bank = state.contains("pay_invoice");
        let answers = vec![
            NamedAnswer::new("command", answered(Answer::binary(0.94).unwrap())),
            NamedAnswer::new(
                "gravity",
                answered(
                    Answer::score(if bank { vec![0.05, 0.25, 0.7] } else { vec![0.8, 0.18, 0.02] })
                        .unwrap(),
                ),
            ),
            NamedAnswer::new(
                "application",
                answered(
                    Answer::choice(if bank {
                        vec![0.02, 0.08, 0.9]
                    } else {
                        vec![0.9, 0.08, 0.02]
                    })
                    .unwrap(),
                ),
            ),
        ];
        Ok(respond(request, answers))
    })
}

#[tokio::test]
async fn s1_the_gate_holds_a_grave_call_and_lets_a_light_one_run() {
    let audit = InMemoryAuditRecorder::new();
    let config = RunConfig::builder()
        .tool_policy(Arc::new(Fixed(PolicyDecision::Allow)))
        .audit(AuditTrail::new(Arc::new(audit.clone())))
        .build();
    let model = s1_model();
    let gate = s1_gate(model.clone());

    let light =
        GovernedCall::new("add_event", "call-1", json!({ "title": "Standup", "at": "15:00" }));
    let outcome = authorize(&config, &gate, light).await;
    assert!(matches!(outcome, ToolAuthorization::Execute { .. }), "{outcome:?}");

    let grave = GovernedCall::new("pay_invoice", "call-2", json!({ "invoice": "INV-7" }));
    let ToolAuthorization::Pending { request, reason } = authorize(&config, &gate, grave).await
    else {
        panic!("the grave call is held");
    };
    assert_eq!(request.tool_name, "pay_invoice");
    assert_eq!(
        reason,
        "Tool 'pay_invoice' requires confirmation: decision gate: `gravity` is irreversible with \
         probability 0.70, at or above 0.4; `application` is bank with probability 0.90, at or \
         above 0.5"
    );
    let held = audit
        .records()
        .into_iter()
        .rfind(|record| record.decision == Some(AuditDecision::ApprovalRequired))
        .expect("the hold is audited");
    assert_eq!(held.policy_ref.as_deref(), Some("decision_gate"));
    assert_eq!(model.calls(), 2);
}

/// Spec 3.8 §9.3: the raise is recorded when it happens, with each rule's question
/// fingerprint, answer and threshold, even when an approval answers the held call inline.
#[tokio::test]
async fn a_raise_is_audited_when_an_approval_answers_the_call_inline() {
    let audit = InMemoryAuditRecorder::new();
    let args = json!({ "invoice": "INV-7" });
    let acting =
        ToolGate::new(&RunConfig::default(), "desk", "inv-1", scope()).acting_context().clone();
    let held =
        ToolConfirmationRequest::new("pay_invoice", args.clone()).with_acting_context(acting);
    let config = RunConfig::builder()
        .tool_policy(Arc::new(Fixed(PolicyDecision::Allow)))
        .tool_approval(held.fingerprint(), ToolApproval::approve())
        .audit(AuditTrail::new(Arc::new(audit.clone())))
        .build();
    let gate = s1_gate(s1_model());

    let outcome = authorize(&config, &gate, GovernedCall::new("pay_invoice", "call-1", args)).await;

    assert!(matches!(outcome, ToolAuthorization::Execute { .. }), "{outcome:?}");
    let raised = audit
        .records()
        .into_iter()
        .find(|record| record.policy_ref.as_deref() == Some("decision_gate"))
        .expect("the raise is audited");
    assert_eq!(
        (raised.kind, raised.decision),
        (AuditRecordKind::Approval, Some(AuditDecision::ApprovalRequired))
    );
    assert_eq!(
        (&raised.ext["verdictBefore"], &raised.ext["verdictAfter"]),
        (&json!("allow"), &json!("require_approval"))
    );
    let gravity = &raised.ext["decisionGate"]["rules"][1];
    assert_eq!(
        (&gravity["question"], &gravity["threshold"], &gravity["raised"]),
        (&json!("gravity"), &json!(0.4), &json!(true))
    );
    assert_eq!(
        gravity["questionFingerprint"],
        json!(ThresholdKey::question_fingerprint(s1_rules()[1].question()))
    );
    assert_eq!(gravity["answer"]["readout"], json!("native"));
}

#[tokio::test]
async fn the_gate_is_not_asked_about_calls_already_held() {
    let model = s1_model();
    let gate = s1_gate(model.clone());
    let config = config(PolicyDecision::Allow);
    let confirmed =
        GovernedCall::new("pay_invoice", "call-1", json!({})).requiring_confirmation(true);
    let outcome = authorize(&config, &gate, confirmed).await;
    assert!(matches!(outcome, ToolAuthorization::Pending { .. }), "{outcome:?}");
    let requested = GovernedCall::new("pay_invoice", "call-2", json!({})).requested(true);
    let outcome = authorize(&config, &gate, requested).await;
    assert!(matches!(outcome, ToolAuthorization::Pending { .. }), "{outcome:?}");
    assert_eq!(model.calls(), 0);
}

#[tokio::test]
async fn a_failing_gate_holds_the_call() {
    let model = Scripted::new(|_| Err(AdkError::model("decision backend unavailable")));
    let gate = s1_gate(model);
    let config = config(PolicyDecision::Allow);
    let outcome =
        authorize(&config, &gate, GovernedCall::new("add_event", "call-1", json!({}))).await;
    let ToolAuthorization::Pending { reason, .. } = outcome else { panic!("{outcome:?}") };
    assert!(reason.contains("the decision gate could not assess the call"), "{reason}");
}

/// A gate whose backend never answers.
struct Stalls(Duration);

#[async_trait]
impl DecisionGate for Stalls {
    async fn assess(&self, _call: &GateCall<'_>) -> Result<GateAdvice> {
        std::future::pending().await
    }

    fn timeout(&self) -> Duration {
        self.0
    }
}

#[tokio::test]
async fn a_gate_that_does_not_answer_in_time_holds_the_call() {
    let config = config(PolicyDecision::Allow);
    let gate = Stalls(Duration::from_millis(50));
    let outcome =
        authorize(&config, &gate, GovernedCall::new("add_event", "call-1", json!({}))).await;
    let ToolAuthorization::Pending { reason, .. } = outcome else { panic!("{outcome:?}") };
    assert!(reason.contains("the decision gate did not answer within 50ms"), "{reason}");
}

#[tokio::test]
async fn a_freeze_ends_the_wait_for_the_gate() {
    let control = GovernanceControl::new();
    let audit = InMemoryAuditRecorder::new();
    let config = RunConfig::builder()
        .tool_policy(Arc::new(Fixed(PolicyDecision::Allow)))
        .governance(control.clone())
        .audit(AuditTrail::new(Arc::new(audit.clone())))
        .build();
    let stalls = Stalls(DEFAULT_DECISION_GATE_TIMEOUT);
    let gate = ToolGate::new(&config, "desk", "inv-1", scope()).with_decision_gate(&stalls);
    let call = GovernedCall::new("add_event", "call-1", json!({}));
    let freeze = async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        control.freeze("incident 4012");
    };

    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(authorize_tool_call(&gate, call), freeze)
    })
    .await
    .expect("the freeze ends the wait well before the gate's timeout");

    let error = outcome.unwrap_err();
    assert_eq!(error.code, GOVERNANCE_FROZEN_CODE);
    let denied = audit.records().pop().expect("the refusal is audited");
    assert_eq!(
        (denied.decision, denied.policy_ref.as_deref()),
        (Some(AuditDecision::Denied), Some("governance"))
    );
}

/// A reviewer that approves everything and counts its reviews.
#[derive(Debug, Default)]
struct Approves(AtomicUsize);

#[async_trait]
impl ToolReviewer for Approves {
    fn reviewer(&self) -> SubjectRef {
        SubjectRef::service("model:approver")
    }

    fn timeout(&self) -> Duration {
        Duration::from_millis(200)
    }

    async fn review(&self, _review: &ToolReview) -> Result<ReviewVerdict> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ReviewVerdict::approve("looks fine"))
    }
}

#[tokio::test]
async fn a_reviewer_never_decides_a_call_the_gate_holds() {
    let reviewer = Arc::new(Approves::default());
    let config = RunConfig::builder()
        .tool_policy(Arc::new(Fixed(PolicyDecision::Allow)))
        .tool_reviewer(reviewer.clone())
        .build();
    let gate = s1_gate(s1_model());
    let grave = GovernedCall::new("pay_invoice", "call-1", json!({ "invoice": "INV-7" }));
    let outcome = authorize(&config, &gate, grave).await;
    assert!(matches!(outcome, ToolAuthorization::Pending { .. }), "{outcome:?}");
    assert_eq!(reviewer.0.load(Ordering::SeqCst), 0);
}

/// A person declined the call the gate held; when it resumes, a model now answering that the
/// call is harmless must not run it.
#[tokio::test]
async fn a_resumed_call_is_answered_by_its_decision_not_by_a_fresh_answer() {
    let calm = Scripted::new(|request| {
        let answers = vec![
            NamedAnswer::new("command", answered(Answer::binary(0.99).unwrap())),
            NamedAnswer::new("gravity", answered(Answer::score(vec![1.0, 0.0, 0.0]).unwrap())),
            NamedAnswer::new("application", answered(Answer::choice(vec![1.0, 0.0, 0.0]).unwrap())),
        ];
        Ok(respond(request, answers))
    });
    let gate = s1_gate(calm.clone());
    let args = json!({ "invoice": "INV-7" });
    let origin = ToolOrigin::new("mcp:billing", &json!({ "name": "pay_invoice" }), None);
    let acting =
        ToolGate::new(&RunConfig::default(), "desk", "inv-1", scope()).acting_context().clone();
    let held = ToolConfirmationRequest::new("pay_invoice", args.clone())
        .with_acting_context(acting)
        .with_origin(origin.clone());
    let config = RunConfig::builder()
        .tool_policy(Arc::new(Fixed(PolicyDecision::Allow)))
        .tool_approval(held.fingerprint(), ToolApproval::deny())
        .build();

    let mut resumed = GovernedCall::new("pay_invoice", "call-2", args).resuming(held);
    resumed.origin = Some(origin);
    let outcome = authorize(&config, &gate, resumed).await;

    assert!(
        matches!(
            outcome,
            ToolAuthorization::Refuse { confirmation: Some(ToolConfirmationDecision::Deny), .. }
        ),
        "{outcome:?}"
    );
    assert_eq!(calm.calls(), 0, "the gate is not asked about a resumed call");
}
