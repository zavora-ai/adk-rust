//! `DecisionAgent` on a `DecisionModel`: the most probable route runs, and the answer's readout
//! and confidence kind are recorded beside the decision (spec 3.8 §7.3).

use std::sync::Arc;

use adk_agent::{DecisionAgent, LlmAgentBuilder};
use adk_core::{
    Agent, Answer, AnswerStatus, Confidence, ConfidenceKind, Content, DecisionModel,
    DecisionOutcome, DecisionProfile, DecisionRequest, DecisionResponse, Event, Llm, LlmRequest,
    LlmResponseStream, NamedAnswer, Readout, Receipt, SessionId, UserId,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_runner::Runner;
use adk_session::{CreateRequest, GetRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};

/// Answers the decision with `status`.
struct Scripted {
    status: AnswerStatus,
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
        let answers = request
            .questions
            .iter()
            .map(|question| {
                NamedAnswer::new(question.name.clone(), self.status.clone())
                    .with_rationale("an outage")
            })
            .collect();
        let receipt = Receipt::new("scripted-decisions", request.input_digest());
        Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
    }
}

/// The router's own model, which a decision-model router never prompts.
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
        panic!("a decision-model router never prompts its model")
    }
}

fn answering(name: &str, reply: &str) -> (Arc<dyn Agent>, Arc<ScriptedLlm>) {
    let model = Arc::new(ScriptedLlm::new(name, vec![ScriptedResponse::text(reply)]));
    let agent = LlmAgentBuilder::new(name).model(model.clone()).build().unwrap();
    (Arc::new(agent), model)
}

fn triage(status: AnswerStatus) -> (DecisionAgent, Arc<ScriptedLlm>, Arc<ScriptedLlm>) {
    let (billing, billing_model) = answering("billing", "Refund issued.");
    let (technical, technical_model) = answering("technical", "Restart it.");
    let agent = DecisionAgent::builder("triage", Arc::new(Unused))
        .decision_model(Arc::new(Scripted { status }))
        .route("billing", "Invoices, refunds and payment problems", billing)
        .route("technical", "Errors, outages and how-to questions", technical)
        .output_key("triage")
        .build()
        .unwrap();
    (agent, billing_model, technical_model)
}

async fn run(agent: DecisionAgent) -> (Vec<adk_core::Result<Event>>, Option<Value>) {
    let sessions = Arc::new(InMemorySessionService::new());
    let session = sessions
        .create(CreateRequest {
            app_name: "app".into(),
            user_id: "alice".into(),
            session_id: None,
            state: Default::default(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("app")
        .agent(Arc::new(agent))
        .session_service(sessions.clone())
        .build()
        .unwrap();
    let events = runner
        .run(
            UserId::try_from("alice").unwrap(),
            SessionId::try_from(session.id()).unwrap(),
            Content::new("user").with_text("The dashboard is down"),
        )
        .await
        .unwrap()
        .collect()
        .await;
    let state = sessions
        .get(GetRequest {
            app_name: "app".into(),
            user_id: "alice".into(),
            session_id: session.id().to_string(),
            num_recent_events: None,
            after: None,
        })
        .await
        .unwrap()
        .state()
        .get("triage");
    (events, state)
}

#[tokio::test]
async fn the_most_probable_route_runs_and_its_provenance_is_recorded() {
    let status = AnswerStatus::answered(
        Answer::choice(vec![0.15, 0.85]).unwrap(),
        Confidence::new(0.85, ConfidenceKind::MaxProbability),
        Readout::Native,
    );
    let (agent, billing_model, technical_model) = triage(status);

    let (events, state) = run(agent).await;

    assert!(events.iter().all(Result::is_ok));
    let authors: Vec<&str> =
        events.iter().filter_map(|event| event.as_ref().ok()).map(|e| e.author.as_str()).collect();
    assert_eq!(authors, ["triage", "technical"]);
    assert_eq!(
        state.unwrap(),
        json!({
            "option": "technical",
            "rationale": "an outage",
            "confidence": 0.85,
            "followed": true,
            "route": "technical",
            "readout": "native",
            "confidence_kind": "max_probability",
        })
    );
    assert_eq!((billing_model.remaining(), technical_model.remaining()), (1, 0));
}

#[tokio::test]
async fn a_refused_decision_fails_the_run() {
    let (agent, billing_model, technical_model) = triage(AnswerStatus::refused("policy"));

    let (events, state) = run(agent).await;

    let error = events.iter().find_map(|event| event.as_ref().err()).expect("refused");
    assert_eq!(error.code, "decision.refused");
    assert_eq!(state, None);
    assert_eq!((billing_model.remaining(), technical_model.remaining()), (1, 1));
}

/// A stored threshold takes effect whatever the router's own floor: an unsure answer runs the
/// fallback, and without one the run fails.
#[tokio::test]
async fn an_unsure_answer_runs_the_fallback_whatever_its_confidence() {
    let unsure = || {
        AnswerStatus::unsure(
            Answer::choice(vec![0.1, 0.9]).unwrap(),
            Confidence::new(0.9, ConfidenceKind::MaxProbability),
            Readout::Native,
        )
    };
    let (billing, billing_model) = answering("billing", "Refund issued.");
    let (technical, technical_model) = answering("technical", "Restart it.");
    let (general, general_model) = answering("general", "A person will follow up.");
    let agent = DecisionAgent::builder("triage", Arc::new(Unused))
        .decision_model(Arc::new(Scripted { status: unsure() }))
        .route("billing", "Invoices, refunds and payment problems", billing)
        .route("technical", "Errors, outages and how-to questions", technical)
        .fallback(general)
        .output_key("triage")
        .build()
        .unwrap();

    let (events, state) = run(agent).await;

    assert!(events.iter().all(Result::is_ok));
    assert_eq!(
        state.unwrap(),
        json!({
            "option": "technical",
            "rationale": "an outage",
            "confidence": 0.9,
            "followed": false,
            "unsure": true,
            "route": "general",
            "readout": "native",
            "confidence_kind": "max_probability",
        })
    );
    let remaining =
        (billing_model.remaining(), technical_model.remaining(), general_model.remaining());
    assert_eq!(remaining, (1, 1, 0));

    let (agent, _, technical_model) = triage(unsure());
    let (events, _) = run(agent).await;
    let error = events.iter().find_map(|event| event.as_ref().err()).expect("no fallback");
    assert_eq!(error.code, "decision.low_confidence");
    assert_eq!(technical_model.remaining(), 1);
}
