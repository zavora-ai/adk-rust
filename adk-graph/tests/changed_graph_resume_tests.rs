//! A thread resumed on a graph that no longer has a node the thread waits on fails with a
//! coded error, runs nothing and stays resumable.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use adk_graph::checkpoint::{Checkpointer, MemoryCheckpointer};
use adk_graph::edge::{END, START};
use adk_graph::error::GraphError;
use adk_graph::graph::{CompiledGraph, StateGraph};
use adk_graph::node::{ExecutionConfig, NodeOutput};
use adk_graph::state::State;
use adk_graph::stream::StreamMode;
use futures::StreamExt;
use serde_json::json;

const MODES: [StreamMode; 5] = [
    StreamMode::Values,
    StreamMode::Updates,
    StreamMode::Messages,
    StreamMode::Custom,
    StreamMode::Debug,
];

/// What the second node does the first time it runs.
#[derive(Clone, Copy)]
enum First {
    Succeeds,
    Fails,
    Asks,
}

/// `draft -> {second} -> END`, counting the runs of `second`.
struct Workflow {
    store: Arc<MemoryCheckpointer>,
    runs: Arc<AtomicUsize>,
}

impl Workflow {
    fn new() -> Self {
        Self { store: Arc::new(MemoryCheckpointer::new()), runs: Arc::default() }
    }

    fn graph(&self, second: &str, first: First) -> CompiledGraph {
        let runs = Arc::clone(&self.runs);
        let fresh = Arc::new(AtomicBool::new(true));
        StateGraph::with_channels(&["draft", "decision"])
            .add_node_fn("draft", |_ctx| async {
                Ok(NodeOutput::new().with_update("draft", json!("v1")))
            })
            .add_node_fn(second, move |_ctx| {
                let runs = Arc::clone(&runs);
                let fresh = Arc::clone(&fresh);
                async move {
                    match first {
                        First::Fails if fresh.swap(false, Ordering::SeqCst) => {
                            Err(GraphError::NodeExecutionFailed {
                                node: "second".into(),
                                message: "down".into(),
                            })
                        }
                        First::Asks if fresh.swap(false, Ordering::SeqCst) => {
                            Ok(NodeOutput::interrupt("approve?"))
                        }
                        First::Succeeds | First::Fails | First::Asks => {
                            runs.fetch_add(1, Ordering::SeqCst);
                            Ok(NodeOutput::new().with_update("decision", json!("approved")))
                        }
                    }
                }
            })
            .add_edge(START, "draft")
            .add_edge("draft", second)
            .add_edge(second, END)
            .compile()
            .expect("the graph compiles")
            .with_checkpointer_arc(self.store.clone())
    }

    /// Checks that every way to resume `config` on `changed` fails, naming `approve`, and
    /// that none of them ran a node or stored a checkpoint.
    async fn assert_refused(&self, changed: &CompiledGraph, config: ExecutionConfig) {
        let before = self.store.list(&config.thread_id).await.unwrap().len();

        let error = changed.invoke(State::new(), config.clone()).await.expect_err("invoke");
        assert_names_approve(&error, &config.thread_id);
        for mode in MODES {
            let events: Vec<_> =
                changed.stream(State::new(), config.clone(), mode).collect::<Vec<_>>().await;
            assert_eq!(events.len(), 1, "{mode:?}: only the error is reported: {events:?}");
            let error = events[0].as_ref().expect_err("the stream fails");
            assert_names_approve(error, &config.thread_id);
        }

        assert_eq!(self.runs.load(Ordering::SeqCst), 0, "no node ran");
        let after = self.store.list(&config.thread_id).await.unwrap().len();
        assert_eq!(after, before, "the refused resume stored nothing");
    }
}

fn assert_names_approve(error: &GraphError, thread: &str) {
    let GraphError::PendingNodesNotFound { thread_id, nodes, .. } = error else {
        panic!("expected the missing node to be reported, got {error}");
    };
    assert_eq!((thread_id.as_str(), nodes.as_slice()), (thread, &["approve".to_string()][..]));
}

#[tokio::test]
async fn a_failed_node_that_was_renamed_is_not_skipped() {
    let workflow = Workflow::new();
    let original = workflow.graph("approve", First::Fails);
    original.invoke(State::new(), ExecutionConfig::new("t")).await.expect_err("the node is down");

    let renamed = workflow.graph("sign_off", First::Succeeds);
    workflow.assert_refused(&renamed, ExecutionConfig::new("t")).await;

    // The thread is untouched, so the graph it was started on still finishes it.
    let state = original.invoke(State::new(), ExecutionConfig::new("t")).await.unwrap();
    assert_eq!(state.get("decision"), Some(&json!("approved")));
    assert_eq!(workflow.runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_pause_before_a_renamed_node_is_not_skipped() {
    let workflow = Workflow::new();
    let original = workflow.graph("approve", First::Succeeds).with_interrupt_before(&["approve"]);
    let error = original.invoke(State::new(), ExecutionConfig::new("t")).await.unwrap_err();
    let GraphError::Interrupted(pause) = error else { panic!("expected a pause, got {error}") };

    let renamed = workflow.graph("sign_off", First::Succeeds);
    workflow.assert_refused(&renamed, ExecutionConfig::new("t")).await;
    let by_id = ExecutionConfig::new("t").with_resume_from(&pause.checkpoint_id);
    workflow.assert_refused(&renamed, by_id).await;
}

#[tokio::test]
async fn a_node_that_paused_itself_and_was_renamed_is_not_skipped() {
    let workflow = Workflow::new();
    let original = workflow.graph("approve", First::Asks);
    let error = original.invoke(State::new(), ExecutionConfig::new("t")).await.unwrap_err();
    assert!(matches!(error, GraphError::Interrupted(_)), "expected a pause, got {error}");

    workflow
        .assert_refused(&workflow.graph("sign_off", First::Succeeds), ExecutionConfig::new("t"))
        .await;
}

#[cfg(feature = "time-travel")]
#[tokio::test]
async fn a_fork_before_a_renamed_node_is_not_skipped() {
    let workflow = Workflow::new();
    let original = workflow.graph("approve", First::Fails);
    original.invoke(State::new(), ExecutionConfig::new("t")).await.expect_err("the node is down");
    let after_draft = workflow.store.list("t").await.unwrap()[0].step;
    original.time_travel("t").unwrap().fork_at(after_draft, "fork").await.unwrap();

    workflow
        .assert_refused(&workflow.graph("sign_off", First::Succeeds), ExecutionConfig::new("fork"))
        .await;
}

/// The error reaches a runner's caller with the code of a missing node.
#[test]
fn the_error_names_the_checkpoint_and_carries_a_code() {
    let error = adk_core::AdkError::from(GraphError::PendingNodesNotFound {
        thread_id: "t".into(),
        checkpoint_id: "cp-1".into(),
        nodes: vec!["approve".into(), "send".into()],
    });
    assert_eq!(error.code, "graph.node_not_found");
    assert!(error.message.contains("'cp-1'"), "{}", error.message);
    assert!(error.message.contains("'approve', 'send'"), "{}", error.message);
}

/// Keeping the old name with an edge to its replacement lets old threads finish.
#[tokio::test]
async fn an_old_name_kept_with_an_edge_to_its_replacement_resumes() {
    let workflow = Workflow::new();
    let original = workflow.graph("approve", First::Fails);
    original.invoke(State::new(), ExecutionConfig::new("t")).await.expect_err("the node is down");

    let signed = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&signed);
    let migrated = StateGraph::with_channels(&["draft", "decision"])
        .add_node_fn("draft", |_ctx| async { Ok(NodeOutput::new()) })
        .add_node_fn("approve", |_ctx| async { Ok(NodeOutput::new()) })
        .add_node_fn("sign_off", move |_ctx| {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(NodeOutput::new().with_update("decision", json!("signed")))
            }
        })
        .add_edge(START, "draft")
        .add_edge("draft", "sign_off")
        .add_edge("approve", "sign_off")
        .add_edge("sign_off", END)
        .compile()
        .unwrap()
        .with_checkpointer_arc(workflow.store.clone());

    let state = migrated.invoke(State::new(), ExecutionConfig::new("t")).await.unwrap();
    assert_eq!(state.get("decision"), Some(&json!("signed")));
    assert_eq!(signed.load(Ordering::SeqCst), 1);
}

/// `START -> left, right`, `right -> slow`, and `left` and `slow` into `join`. `slow` fails
/// once, so `join` waits in the checkpoint with `left`'s arrival.
fn joined(
    store: &Arc<MemoryCheckpointer>,
    join: &str,
    both: bool,
    slow_fails: bool,
    joins: &Arc<AtomicUsize>,
) -> CompiledGraph {
    let joins = Arc::clone(joins);
    let mut graph = StateGraph::with_channels(&["joined"])
        .add_node_fn("left", |_ctx| async { Ok(NodeOutput::new()) })
        .add_node_fn("right", |_ctx| async { Ok(NodeOutput::new()) })
        .add_node_fn("slow", move |_ctx| async move {
            if slow_fails {
                return Err(GraphError::Other("down".into()));
            }
            Ok(NodeOutput::new())
        })
        .add_node_fn(join, move |_ctx| {
            let joins = Arc::clone(&joins);
            async move {
                joins.fetch_add(1, Ordering::SeqCst);
                Ok(NodeOutput::new().with_update("joined", json!(true)))
            }
        })
        .add_edge(START, "left")
        .add_edge(START, "right")
        .add_edge("right", "slow")
        .add_edge("slow", join)
        .add_edge(join, END);
    graph = if both { graph.add_edge("left", join) } else { graph.add_edge("left", END) };
    graph.compile().unwrap().with_checkpointer_arc(store.clone())
}

#[tokio::test]
async fn a_waiting_join_that_was_renamed_is_not_dropped() {
    let store = Arc::new(MemoryCheckpointer::new());
    let joins = Arc::new(AtomicUsize::new(0));
    let original = joined(&store, "join", true, true, &joins);
    original.invoke(State::new(), ExecutionConfig::new("t")).await.expect_err("slow is down");

    let renamed = joined(&store, "merge", true, false, &joins);
    let error = renamed.invoke(State::new(), ExecutionConfig::new("t")).await.unwrap_err();
    let GraphError::PendingNodesNotFound { nodes, .. } = &error else { panic!("got {error}") };
    assert_eq!(nodes, &["join".to_string()]);
    assert_eq!(joins.load(Ordering::SeqCst), 0);
}

/// A join that lost all but one of its edges is a plain node of the changed graph.
#[tokio::test]
async fn a_waiting_join_left_with_one_edge_runs_once() {
    let store = Arc::new(MemoryCheckpointer::new());
    let joins = Arc::new(AtomicUsize::new(0));
    let original = joined(&store, "join", true, true, &joins);
    original.invoke(State::new(), ExecutionConfig::new("t")).await.expect_err("slow is down");

    let changed = joined(&store, "join", false, false, &joins);
    let state = changed.invoke(State::new(), ExecutionConfig::new("t")).await.unwrap();
    assert_eq!(state.get("joined"), Some(&json!(true)));
    assert_eq!(joins.load(Ordering::SeqCst), 1, "the join ran once");
}

/// A finished thread waits on nothing, so any graph may read it.
#[tokio::test]
async fn a_finished_thread_is_read_by_a_changed_graph() {
    let workflow = Workflow::new();
    let original = workflow.graph("approve", First::Succeeds);
    original.invoke(State::new(), ExecutionConfig::new("t")).await.unwrap();

    let renamed = workflow.graph("sign_off", First::Succeeds);
    let state = renamed.invoke(State::new(), ExecutionConfig::new("t")).await.unwrap();
    assert_eq!(state.get("decision"), Some(&json!("approved")));
    assert_eq!(workflow.runs.load(Ordering::SeqCst), 1, "nothing ran again");
}
