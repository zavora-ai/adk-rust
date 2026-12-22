//! Which guardrails see a user's message before the runner saves it when a graph is the root.
//!
//! The nodes certain to receive the message screen it first. Every other node screens its own
//! input when it runs, before its model sees it, so a guardrail never refuses a message that
//! its node does not get.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use adk_agent::guardrails::{ContentFilter, GuardrailSet, PiiRedactor};
use adk_agent::{ConditionalAgent, LlmAgentBuilder, SequentialAgent};
use adk_core::{Agent, Content, FinishReason, Llm, LlmRequest, LlmResponse, LlmResponseStream};
use adk_graph::agent::{GraphAgent, GraphAgentBuilder};
use adk_graph::checkpoint::MemoryCheckpointer;
use adk_graph::edge::{END, START};
use adk_graph::graph::{CompiledGraph, StateGraph};
use adk_graph::node::{AgentNode, NodeOutput};
use adk_graph::subgraph::SubgraphNode;
use adk_runner::Runner;
use adk_session::{CreateRequest, GetRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::json;

const SSN: &str = "078-05-1120";
const COOKING: &[&str] = &["pasta", "oven"];
const TRAVEL: &[&str] = &["flight", "hotel"];

/// Answers every request with `reply` and keeps what it was sent.
struct Model {
    reply: &'static str,
    requests: Mutex<Vec<String>>,
}

impl Model {
    fn new(reply: &'static str) -> Arc<Self> {
        Arc::new(Self { reply, requests: Mutex::default() })
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Llm for Model {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn generate_content(
        &self,
        request: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        self.requests.lock().unwrap().push(serde_json::to_string(&request.contents).unwrap());
        let response = LlmResponse {
            content: Some(Content::new("model").with_text(self.reply)),
            finish_reason: Some(FinishReason::Stop),
            turn_complete: true,
            ..LlmResponse::default()
        };
        Ok(Box::pin(futures::stream::iter([Ok(response)])))
    }
}

fn agent(name: &str, model: &Arc<Model>, guardrails: GuardrailSet) -> Arc<dyn Agent> {
    let agent = LlmAgentBuilder::new(name).model(model.clone()).input_guardrails(guardrails);
    Arc::new(agent.build().unwrap())
}

/// Lets through only a message that names one of `words`.
fn only(topic: &str, words: &[&str]) -> GuardrailSet {
    let words = words.iter().map(ToString::to_string).collect();
    GuardrailSet::new().with(ContentFilter::on_topic(topic, words))
}

fn redacts() -> GuardrailSet {
    GuardrailSet::new().with(PiiRedactor::new())
}

/// A conversation with a graph at the root.
struct Chat {
    runner: Runner,
    sessions: Arc<InMemorySessionService>,
}

impl Chat {
    async fn new(graph: GraphAgentBuilder) -> Self {
        let sessions = Arc::new(InMemorySessionService::new());
        sessions
            .create(CreateRequest {
                app_name: "app".to_string(),
                user_id: "user".to_string(),
                session_id: Some("session".to_string()),
                state: HashMap::new(),
            })
            .await
            .unwrap();
        let runner = Runner::builder()
            .app_name("app")
            .agent(Arc::new(graph.build().unwrap()))
            .session_service(sessions.clone())
            .build()
            .unwrap();
        Self { runner, sessions }
    }

    /// Runs one turn and returns the first error it reports.
    async fn say(&self, text: &str) -> Result<(), String> {
        let message = Content::new("user").with_text(text);
        let mut events = self.runner.run_str("user", "session", message).await.unwrap();
        while let Some(event) = events.next().await {
            event.map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// The user's messages the session holds.
    async fn saved(&self) -> Vec<String> {
        let session = self
            .sessions
            .get(GetRequest {
                app_name: "app".to_string(),
                user_id: "user".to_string(),
                session_id: "session".to_string(),
                num_recent_events: None,
                after: None,
            })
            .await
            .unwrap();
        let events = session.events().all();
        events
            .iter()
            .filter(|event| event.author == "user")
            .filter_map(|event| event.content())
            .map(|content| content.parts.iter().filter_map(|part| part.text()).collect())
            .collect()
    }
}

/// `route` sends a message that names a flight to `travel`, and any other to `cooking`.
fn router(cooking: Arc<dyn Agent>, travel: Arc<dyn Agent>) -> GraphAgentBuilder {
    GraphAgent::builder("desk")
        .channels(&["messages"])
        .node_fn("route", |_ctx| async { Ok(NodeOutput::new()) })
        .node(AgentNode::new(cooking))
        .node(AgentNode::new(travel))
        .edge(START, "route")
        .conditional_edge(
            "route",
            |state| {
                let text = state.get("input").and_then(|v| v.as_str()).unwrap_or_default();
                if text.contains("flight") { "travel".into() } else { "cooking".into() }
            },
            [("cooking", "cooking"), ("travel", "travel")],
        )
        .edge("cooking", END)
        .edge("travel", END)
}

#[tokio::test]
async fn a_specialist_screens_only_the_messages_routed_to_it() {
    let (cook, agency) = (Model::new("Boil it."), Model::new("Booked."));
    let chat = Chat::new(router(
        agent("cooking", &cook, only("cooking", COOKING)),
        agent("travel", &agency, only("travel", TRAVEL)),
    ))
    .await;

    assert_eq!(chat.say("how long does pasta take?").await, Ok(()));
    assert_eq!(chat.say("find me a flight").await, Ok(()));
    assert_eq!((cook.requests().len(), agency.requests().len()), (1, 1));

    // Its own guardrail still stops a message that is routed to it, before its model runs.
    let refused = chat.say("fix my car").await.unwrap_err();
    assert!(refused.contains("on_topic_cooking"), "{refused}");
    assert_eq!(cook.requests().len(), 1, "the refused message did not reach the model");
}

#[tokio::test]
async fn a_node_behind_a_condition_redacts_what_its_model_sees_and_not_what_is_saved() {
    let (cook, agency) = (Model::new("Boil it."), Model::new("Booked."));
    let chat = Chat::new(router(
        agent("cooking", &cook, redacts()),
        agent("travel", &agency, GuardrailSet::new()),
    ))
    .await;

    chat.say(&format!("pasta for {SSN}")).await.unwrap();

    let [request] = &cook.requests()[..] else { panic!("one request: {:?}", cook.requests()) };
    assert!(request.contains("pasta for") && !request.contains(SSN), "{request}");
    assert_eq!(chat.saved().await, [format!("pasta for {SSN}")]);
}

#[tokio::test]
async fn an_entry_node_screens_the_message_before_it_is_saved() {
    let model = Model::new("ok");
    let entry = |guardrails| {
        GraphAgent::builder("desk")
            .channels(&["messages"])
            .node(AgentNode::new(agent("cooking", &model, guardrails)))
            .edge(START, "cooking")
            .edge("cooking", END)
    };

    let redacting = Chat::new(entry(redacts())).await;
    redacting.say(&format!("pasta for {SSN}")).await.unwrap();
    let saved = redacting.saved().await;
    assert!(saved.len() == 1 && !saved[0].contains(SSN), "{saved:?}");

    let refusing = Chat::new(entry(only("cooking", COOKING))).await;
    refusing.say("fix my car").await.unwrap_err();
    assert_eq!(refusing.saved().await, Vec::<String>::new());
}

/// `write` runs on the answer of `research`, not on the user's message.
#[tokio::test]
async fn a_node_after_another_agent_does_not_screen_the_users_message() {
    let (researcher, writer) = (Model::new("Findings: the oven is hot."), Model::new("Done."));
    let chat = Chat::new(
        GraphAgent::builder("pipeline")
            .channels(&["messages"])
            .node(AgentNode::new(agent("research", &researcher, GuardrailSet::new())))
            .node(AgentNode::new(agent("write", &writer, only("cooking", COOKING))))
            .edge(START, "research")
            .edge("research", "write")
            .edge("write", END),
    )
    .await;

    assert_eq!(chat.say("look into my kitchen").await, Ok(()));
    assert_eq!(writer.requests().len(), 1);
}

#[tokio::test]
async fn a_mapped_node_screens_the_text_its_mapper_gives_it() {
    let model = Model::new("ok");
    let mapped = |text: &'static str| {
        AgentNode::new(agent("cooking", &model, only("cooking", COOKING)))
            .with_input_mapper(move |_state| Content::new("user").with_text(text))
    };
    let graph = |node| {
        GraphAgent::builder("desk")
            .channels(&["messages"])
            .node(node)
            .edge(START, "cooking")
            .edge("cooking", END)
    };

    let accepted = Chat::new(graph(mapped("Describe pasta."))).await;
    assert_eq!(accepted.say("go").await, Ok(()));
    assert_eq!(model.requests().len(), 1);

    let refused = Chat::new(graph(mapped("Describe cars."))).await;
    assert!(refused.say("pasta").await.unwrap_err().contains("on_topic_cooking"));
    assert_eq!(model.requests().len(), 1, "the mapped text did not reach the model");
}

/// A graph whose own input mapper decides what its nodes read.
#[tokio::test]
async fn a_graph_with_an_input_mapper_leaves_the_message_to_its_nodes() {
    let model = Model::new("ok");
    let chat = Chat::new(
        GraphAgent::builder("desk")
            .channels(&["messages"])
            .input_mapper(|_ctx| {
                [("input".to_string(), json!("Describe pasta."))].into_iter().collect()
            })
            .node(AgentNode::new(agent("cooking", &model, only("cooking", COOKING))))
            .edge(START, "cooking")
            .edge("cooking", END),
    )
    .await;

    assert_eq!(chat.say("go").await, Ok(()));
    assert_eq!(model.requests().len(), 1);
}

/// `START -> cooking -> END` as a graph of its own.
fn kitchen(cooking: Arc<dyn Agent>) -> Arc<CompiledGraph> {
    Arc::new(
        StateGraph::with_channels(&["messages", "question"])
            .add_node(AgentNode::new(cooking))
            .add_edge(START, "cooking")
            .add_edge("cooking", END)
            .compile()
            .unwrap(),
    )
}

#[tokio::test]
async fn a_nested_graph_screens_with_the_nodes_the_message_reaches() {
    let model = Model::new("ok");
    let nested = |node: SubgraphNode| {
        GraphAgent::builder("desk")
            .channels(&["messages", "input"])
            .node_fn("route", |_ctx| async { Ok(NodeOutput::new()) })
            .node(node)
            .edge("nested", END)
    };

    // The message reaches the nested entry node, so it is screened before it is saved.
    let shared = SubgraphNode::new("nested", kitchen(agent("cooking", &model, redacts())));
    let chat = Chat::new(nested(shared).edge(START, "nested").edge("route", END)).await;
    chat.say(&format!("pasta for {SSN}")).await.unwrap();
    let saved = chat.saved().await;
    assert!(saved.len() == 1 && !saved[0].contains(SSN), "{saved:?}");

    // Behind a condition that does not hold, the nested node never gets the message.
    let strict = || kitchen(agent("cooking", &model, only("cooking", COOKING)));
    let conditional = nested(SubgraphNode::new("nested", strict()))
        .edge(START, "route")
        .conditional_edge("route", |_state| END.to_string(), [("nested", "nested"), (END, END)]);
    assert_eq!(Chat::new(conditional).await.say("fix my car").await, Ok(()));

    // Fed from another channel, its agent does not read the message as its input.
    let mapped = SubgraphNode::new("nested", strict()).isolated().with_input("input", "question");
    let graph = nested(mapped).edge(START, "nested").edge("route", END).build().unwrap();
    let message = Content::new("user").with_text("fix my car");
    assert!(graph.screen_user_input(&message).await.unwrap().is_none());
}

#[tokio::test]
async fn every_branch_of_a_fan_out_screens_the_message_it_receives() {
    let model = Model::new("ok");
    let fan_out = |right: GuardrailSet| {
        GraphAgent::builder("desk")
            .channels(&["messages"])
            .node(AgentNode::new(agent("left", &model, GuardrailSet::new())))
            .node(AgentNode::new(agent("right", &model, right)))
            .edge(START, "left")
            .edge(START, "right")
            .edge("left", END)
            .edge("right", END)
    };

    let redacting = Chat::new(fan_out(redacts())).await;
    redacting.say(&format!("pasta for {SSN}")).await.unwrap();
    let saved = redacting.saved().await;
    assert!(saved.len() == 1 && !saved[0].contains(SSN), "{saved:?}");
    assert!(model.requests().iter().all(|request| !request.contains(SSN)));

    // A branch that refuses the message would fail the run, so nothing is saved or sent.
    let sent = model.requests().len();
    let refusing = Chat::new(fan_out(only("cooking", COOKING))).await;
    assert!(refusing.say("fix my car").await.unwrap_err().contains("on_topic_cooking"));
    assert_eq!((refusing.saved().await.len(), model.requests().len()), (0, sent));
}

/// The answer to a pause goes to the paused node, and the entry node does not run again.
#[tokio::test]
async fn the_answer_to_a_pause_is_not_screened_by_the_entry_node() {
    let model = Model::new("Pasta tonight?");
    let chat = Chat::new(
        GraphAgent::builder("menu")
            .channels(&["messages", "output"])
            .node(AgentNode::new(agent("cooking", &model, only("cooking", COOKING))))
            .node_fn("approve", |ctx| async move {
                let answer = ctx.resume_value().and_then(|v| v.as_str()).map(str::to_string);
                Ok(match answer {
                    Some(answer) => NodeOutput::new().with_update("output", json!(answer)),
                    None => NodeOutput::interrupt("serve it?"),
                })
            })
            .edge(START, "cooking")
            .edge("cooking", "approve")
            .edge("approve", END)
            .checkpointer(MemoryCheckpointer::new()),
    )
    .await;

    assert_eq!(chat.say("plan a pasta dinner").await, Ok(()));
    assert_eq!(chat.say("yes").await, Ok(()), "the answer was refused as off topic");
    assert_eq!(model.requests().len(), 1);
}

/// Only the branch a conditional agent takes gets the message, also inside a node.
#[tokio::test]
async fn the_sub_agents_of_an_entry_node_screen_what_they_receive() {
    let (cook, agency) = (Model::new("Boil it."), Model::new("Booked."));
    let desk = ConditionalAgent::new(
        "desk",
        |ctx| {
            ctx.user_content().parts.iter().any(|p| p.text().is_some_and(|t| t.contains("pasta")))
        },
        agent("cooking", &cook, only("cooking", COOKING)),
    )
    .with_else(agent("travel", &agency, only("travel", TRAVEL)));
    let graph = |entry: Arc<dyn Agent>| {
        GraphAgent::builder("front")
            .channels(&["messages"])
            .node(AgentNode::new(entry).with_name("entry"))
            .edge(START, "entry")
            .edge("entry", END)
    };

    let chat = Chat::new(graph(Arc::new(desk))).await;
    assert_eq!(chat.say("how long does pasta take?").await, Ok(()));
    assert_eq!((cook.requests().len(), agency.requests().len()), (1, 0));

    let steps =
        SequentialAgent::new("steps", vec![agent("cooking", &cook, only("cooking", COOKING))]);
    let refused = Chat::new(graph(Arc::new(steps))).await.say("fix my car").await.unwrap_err();
    assert!(refused.contains("on_topic_cooking"), "{refused}");
    assert_eq!(cook.requests().len(), 1);
}
