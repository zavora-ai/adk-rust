//! `DecisionNode` on a `DecisionModel`: the most probable option routes the graph, and the
//! answer's readout and confidence kind are recorded beside the decision (spec 3.8 §7.3).

use std::sync::{Arc, Mutex};

use adk_core::{
    Answer, AnswerStatus, Confidence, ConfidenceKind, DecisionModel, DecisionOutcome,
    DecisionProfile, DecisionRequest, DecisionResponse, Llm, LlmRequest, LlmResponseStream,
    NamedAnswer, QuestionKind, Readout, Receipt,
};
use adk_graph::node::FunctionNode;
use adk_graph::state::State;
use adk_graph::{
    CompiledGraph, DecisionNode, END, ExecutionConfig, GraphError, NodeOutput, Router, START,
    StateGraph, StateSchema,
};
use async_trait::async_trait;
use serde_json::json;

/// Answers the decision with `status`, keeping each request.
struct Scripted {
    status: AnswerStatus,
    seen: Mutex<Vec<DecisionRequest>>,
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
        self.seen.lock().unwrap().push(request);
        Ok(DecisionResponse::new(DecisionOutcome::Answered, answers, receipt))
    }
}

/// The node's own model, which a decision-model node never prompts.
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
        panic!("a decision-model node never prompts its model")
    }
}

fn scripted(status: AnswerStatus) -> Arc<Scripted> {
    Arc::new(Scripted { status, seen: Mutex::new(Vec::new()) })
}

fn native(weights: [f64; 2]) -> (Answer, Confidence, Readout) {
    let confidence = weights.iter().copied().fold(0.0, f64::max);
    (
        Answer::choice(weights.to_vec()).unwrap(),
        Confidence::new(confidence, ConfidenceKind::MaxProbability),
        Readout::Native,
    )
}

fn graph(triage: DecisionNode) -> CompiledGraph {
    let mark = |name: &'static str| {
        FunctionNode::new(name, move |_| async move {
            Ok(NodeOutput::new().with_update("handled_by", json!(name)))
        })
    };
    StateGraph::new(StateSchema::simple(&["ticket", "route", "route_decision", "handled_by"]))
        .add_node(triage)
        .add_node(mark("billing"))
        .add_node(mark("technical"))
        .add_node(mark("general"))
        .add_edge(START, "triage")
        .add_conditional_edges(
            "triage",
            Router::by_field("route"),
            [("billing", "billing"), ("technical", "technical"), ("general", "general")],
        )
        .add_edge("billing", END)
        .add_edge("technical", END)
        .add_edge("general", END)
        .compile()
        .unwrap()
}

fn triage(decisions: Arc<Scripted>) -> DecisionNode {
    DecisionNode::new("triage", Arc::new(Unused))
        .decision_model(decisions)
        .instruction("Route the support ticket.")
        .option("billing", "Invoices, refunds and payment problems")
        .option("technical", "Errors, outages and how-to questions")
        .input_key("ticket")
        .output_key("route")
}

fn ticket() -> State {
    let mut state = State::new();
    state.insert("ticket".to_string(), json!("The dashboard is down"));
    state
}

#[tokio::test]
async fn the_most_probable_option_routes_and_its_provenance_is_recorded() {
    let (answer, confidence, readout) = native([0.2, 0.8]);
    let decisions = scripted(AnswerStatus::answered(answer, confidence, readout));

    let state = graph(triage(decisions.clone()))
        .invoke(ticket(), ExecutionConfig::new("m1"))
        .await
        .unwrap();

    assert_eq!(state["handled_by"], json!("technical"));
    assert_eq!(
        state["route_decision"],
        json!({
            "option": "technical",
            "rationale": "an outage",
            "confidence": 0.8,
            "followed": true,
            "readout": "native",
            "confidence_kind": "max_probability",
        })
    );
    let request = &decisions.seen.lock().unwrap()[0];
    assert_eq!(request.state[0].text(), Some("The dashboard is down"));
    let QuestionKind::Choice { options, .. } = &request.questions[0].kind else {
        panic!("the decision is a choice question");
    };
    let options: Vec<String> = options.iter().map(ToString::to_string).collect();
    assert_eq!(options, ["billing", "technical"]);
}

#[tokio::test]
async fn an_unsure_answer_below_the_floor_takes_the_fallback() {
    let (answer, confidence, readout) = native([0.6, 0.4]);
    let decisions = scripted(AnswerStatus::unsure(answer, confidence, readout));
    let node = triage(decisions).min_confidence(0.7).fallback("general");

    let state = graph(node).invoke(ticket(), ExecutionConfig::new("m2")).await.unwrap();

    assert_eq!(state["handled_by"], json!("general"));
    assert_eq!(state["route_decision"]["option"], json!("billing"));
    assert_eq!(state["route_decision"]["followed"], json!(false));
    assert_eq!(state["route_decision"]["readout"], json!("native"));
    assert_eq!(state["route_decision"]["unsure"], json!(true));
}

/// A stored threshold takes effect whatever the node's own floor: an unsure answer is never
/// followed as a confident one.
#[tokio::test]
async fn an_unsure_answer_takes_the_fallback_whatever_its_confidence() {
    let (answer, confidence, readout) = native([0.1, 0.9]);
    let decisions = scripted(AnswerStatus::unsure(answer, confidence, readout));

    let state = graph(triage(decisions.clone()).fallback("general"))
        .invoke(ticket(), ExecutionConfig::new("m4"))
        .await
        .unwrap();
    assert_eq!(state["handled_by"], json!("general"));
    assert_eq!(
        state["route_decision"],
        json!({
            "option": "technical",
            "rationale": "an outage",
            "confidence": 0.9,
            "followed": false,
            "unsure": true,
            "readout": "native",
            "confidence_kind": "max_probability",
        })
    );

    let error =
        graph(triage(decisions)).invoke(ticket(), ExecutionConfig::new("m5")).await.unwrap_err();
    assert!(error.to_string().contains("below the threshold stored for its question"), "{error}");
}

#[tokio::test]
async fn a_refused_decision_fails_the_node() {
    let decisions = scripted(AnswerStatus::refused("policy"));

    let error =
        graph(triage(decisions)).invoke(ticket(), ExecutionConfig::new("m3")).await.unwrap_err();

    assert!(matches!(error, GraphError::AgentFailed { .. }), "{error}");
    assert_eq!(adk_core::AdkError::from(error).code, "decision.refused");
}
