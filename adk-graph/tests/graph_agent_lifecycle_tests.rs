//! A `GraphAgent` reaches the agents its nodes run, inside a subgraph included: their input
//! guardrails see the user's message before the runner saves it, and they are prewarmed and
//! closed with the graph.

use std::sync::{Arc, Mutex};

use adk_core::{Agent, Content, EventStream, InvocationContext, Result};
use adk_graph::agent::GraphAgent;
use adk_graph::edge::{END, START};
use adk_graph::graph::StateGraph;
use adk_graph::node::AgentNode;
use adk_graph::subgraph::SubgraphNode;
use async_trait::async_trait;

type Log = Arc<Mutex<Vec<String>>>;

struct Recording {
    name: &'static str,
    log: Log,
}

impl Recording {
    fn note(&self, what: &str) {
        self.log.lock().unwrap().push(format!("{what} {}", self.name));
    }
}

#[async_trait]
impl Agent for Recording {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "records its lifecycle"
    }
    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }
    async fn prewarm(&self) -> Result<()> {
        self.note("prewarm");
        Ok(())
    }
    async fn close(&self) {
        self.note("close");
    }
    async fn screen_user_input(&self, content: &Content) -> Result<Option<Content>> {
        self.note("screen");
        let text = content.parts.iter().filter_map(|part| part.text()).collect::<String>();
        Ok(Some(Content::new("user").with_text(format!("{text}, seen by {}", self.name))))
    }
    async fn run(&self, _ctx: Arc<dyn InvocationContext>) -> Result<EventStream> {
        Ok(Box::pin(futures::stream::empty()))
    }
}

#[tokio::test]
async fn a_graph_reaches_the_agents_of_its_nodes() {
    let log = Log::default();
    let agent = |name| Arc::new(Recording { name, log: log.clone() });
    let inner = StateGraph::with_channels(&["messages"])
        .add_node(AgentNode::new(agent("inner")))
        .add_edge(START, "inner")
        .add_edge("inner", END)
        .compile()
        .unwrap();
    let graph = GraphAgent::builder("flow")
        .channels(&["messages"])
        .node(AgentNode::new(agent("first")))
        .node(SubgraphNode::new("nested", Arc::new(inner)))
        .edge(START, "first")
        .edge("first", "nested")
        .edge("nested", END)
        .build()
        .unwrap();

    let screened = graph.screen_user_input(&Content::new("user").with_text("hi")).await.unwrap();
    graph.prewarm().await.unwrap();
    graph.close().await;

    let expected = Content::new("user").with_text("hi, seen by first, seen by inner");
    assert_eq!(screened.map(|content| content.parts), Some(expected.parts));
    assert_eq!(
        *log.lock().unwrap(),
        [
            "screen first",
            "screen inner",
            "prewarm first",
            "prewarm inner",
            "close first",
            "close inner"
        ]
    );
}
