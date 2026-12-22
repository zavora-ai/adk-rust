//! `update_session` on a provider that takes a new connection for new settings (Gemini Live)
//! swaps the session under a running event loop, which goes on with the new one.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use adk_realtime::audio::{AudioChunk, AudioFormat};
use adk_realtime::config::{SessionUpdateConfig, ToolDefinition};
use adk_realtime::events::{ClientEvent, ToolCall, ToolResponse};
use adk_realtime::runner::{EventHandler, ToolHandler};
use adk_realtime::session::{BoxedSession, ContextMutationOutcome};
use adk_realtime::{
    RealtimeConfig, RealtimeError, RealtimeModel, RealtimeRunner, RealtimeSession,
    Result as RtResult, ServerEvent,
};
use async_trait::async_trait;
use futures::Stream;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

const STALL: Duration = Duration::from_secs(5);

/// One connection: what its provider says, and what the client sent on it.
struct Line {
    events: mpsc::UnboundedSender<Option<ServerEvent>>,
    incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<Option<ServerEvent>>>,
    outputs: Mutex<Vec<String>>,
    connected: Mutex<bool>,
}

impl Line {
    fn new() -> Arc<Self> {
        let (events, incoming) = mpsc::unbounded_channel();
        Arc::new(Self {
            events,
            incoming: tokio::sync::Mutex::new(incoming),
            outputs: Mutex::default(),
            connected: Mutex::new(true),
        })
    }

    fn emit(&self, event: ServerEvent) {
        let _ = self.events.send(Some(event));
    }

    fn hang_up(&self) {
        *self.connected.lock() = false;
        let _ = self.events.send(None);
    }

    fn is_open(&self) -> bool {
        *self.connected.lock()
    }
}

/// Every connection reports the same ID, as a provider that resumes a session may.
struct LineSession(Arc<Line>);

#[async_trait]
impl RealtimeSession for LineSession {
    fn session_id(&self) -> &str {
        "the-session"
    }
    fn is_connected(&self) -> bool {
        self.0.is_open()
    }
    async fn send_audio(&self, _audio: &AudioChunk) -> RtResult<()> {
        Ok(())
    }
    async fn send_audio_base64(&self, _audio: &str) -> RtResult<()> {
        Ok(())
    }
    async fn send_text(&self, _text: &str) -> RtResult<()> {
        Ok(())
    }
    async fn send_tool_response(&self, response: ToolResponse) -> RtResult<()> {
        self.0.outputs.lock().push(response.call_id);
        Ok(())
    }
    async fn commit_audio(&self) -> RtResult<()> {
        Ok(())
    }
    async fn clear_audio(&self) -> RtResult<()> {
        Ok(())
    }
    async fn create_response(&self) -> RtResult<()> {
        Ok(())
    }
    async fn interrupt(&self) -> RtResult<()> {
        Ok(())
    }
    async fn send_event(&self, _event: ClientEvent) -> RtResult<()> {
        Ok(())
    }
    async fn next_event(&self) -> Option<RtResult<ServerEvent>> {
        self.0.incoming.lock().await.recv().await.flatten().map(Ok)
    }
    fn events(&self) -> Pin<Box<dyn Stream<Item = RtResult<ServerEvent>> + Send + '_>> {
        Box::pin(futures::stream::empty())
    }
    async fn close(&self) -> RtResult<()> {
        self.0.hang_up();
        Ok(())
    }
    async fn mutate_context(&self, config: RealtimeConfig) -> RtResult<ContextMutationOutcome> {
        Ok(ContextMutationOutcome::RequiresResumption(Box::new(config)))
    }
}

/// What the next connection attempt does.
enum Attempt {
    Connects(Arc<Line>),
    /// Connects once released.
    Waits(Arc<Line>, Arc<Notify>),
    Fails,
}

#[derive(Default)]
struct Exchange {
    attempts: Mutex<VecDeque<Attempt>>,
    configs: Mutex<Vec<RealtimeConfig>>,
}

struct ExchangeModel(Arc<Exchange>);

#[async_trait]
impl RealtimeModel for ExchangeModel {
    fn provider(&self) -> &str {
        "mock"
    }
    fn model_id(&self) -> &str {
        "mock-realtime"
    }
    fn supported_input_formats(&self) -> Vec<AudioFormat> {
        vec![]
    }
    fn supported_output_formats(&self) -> Vec<AudioFormat> {
        vec![]
    }
    fn available_voices(&self) -> Vec<&str> {
        vec![]
    }
    async fn connect(&self, config: RealtimeConfig) -> RtResult<BoxedSession> {
        self.0.configs.lock().push(config);
        let attempt = self.0.attempts.lock().pop_front();
        match attempt {
            Some(Attempt::Connects(line)) => Ok(Box::new(LineSession(line))),
            Some(Attempt::Waits(line, release)) => {
                release.notified().await;
                Ok(Box::new(LineSession(line)))
            }
            Some(Attempt::Fails) | None => Err(RealtimeError::connection("no route to provider")),
        }
    }
}

#[derive(Default)]
struct Heard {
    texts: Mutex<Vec<String>>,
    text: Notify,
    disconnects: Mutex<usize>,
}

#[async_trait]
impl EventHandler for Heard {
    async fn on_text(&self, text: &str, _item_id: &str) -> RtResult<()> {
        self.texts.lock().push(text.to_string());
        self.text.notify_one();
        Ok(())
    }
    async fn on_disconnect(&self) -> RtResult<()> {
        *self.disconnects.lock() += 1;
        Ok(())
    }
}

/// A tool that answers once it is released.
struct Gated {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl ToolHandler for Gated {
    async fn execute(&self, _call: &ToolCall) -> RtResult<Value> {
        self.started.notify_one();
        self.release.notified().await;
        Ok(json!({}))
    }
}

struct Call {
    runner: Arc<RealtimeRunner>,
    exchange: Arc<Exchange>,
    heard: Arc<Heard>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

async fn connected(attempts: Vec<Attempt>) -> Call {
    let exchange =
        Arc::new(Exchange { attempts: Mutex::new(attempts.into()), ..Default::default() });
    let heard = Arc::new(Heard::default());
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let runner = Arc::new(
        RealtimeRunner::builder()
            .model(Arc::new(ExchangeModel(exchange.clone())))
            .event_handler_arc(heard.clone())
            .tool(
                ToolDefinition::new("slow"),
                Gated { started: started.clone(), release: release.clone() },
            )
            .build()
            .unwrap(),
    );
    runner.connect().await.unwrap();
    Call { runner, exchange, heard, started, release }
}

fn persona(instruction: &str) -> SessionUpdateConfig {
    SessionUpdateConfig(RealtimeConfig::default().with_instruction(instruction))
}

fn text(delta: &str) -> ServerEvent {
    ServerEvent::TextDelta {
        event_id: "evt".to_string(),
        response_id: "r".to_string(),
        item_id: "i".to_string(),
        output_index: 0,
        content_index: 0,
        delta: delta.to_string(),
    }
}

fn done() -> ServerEvent {
    ServerEvent::ResponseDone { event_id: "evt".to_string(), response: json!({}) }
}

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(STALL, future).await.unwrap_or_else(|_| panic!("stalled: {what}"))
}

fn run(runner: &Arc<RealtimeRunner>) -> tokio::task::JoinHandle<RtResult<()>> {
    let runner = runner.clone();
    tokio::spawn(async move { runner.run().await })
}

/// The loop sees the old session end while the new one is still connecting.
#[tokio::test]
async fn the_loop_waits_for_the_new_session() {
    let (first, second, release) = (Line::new(), Line::new(), Arc::new(Notify::new()));
    let call = connected(vec![
        Attempt::Connects(first.clone()),
        Attempt::Waits(second.clone(), release.clone()),
    ])
    .await;
    let running = run(&call.runner);
    first.emit(text("one"));
    within("the first session", call.heard.text.notified()).await;

    let update = tokio::spawn({
        let runner = call.runner.clone();
        async move { runner.update_session(persona("a pirate")).await }
    });
    within("the old session to close", async {
        while first.is_open() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    // Long enough for a loop that does not wait to give up.
    tokio::time::sleep(Duration::from_millis(60)).await;
    release.notify_one();
    within("the update", update).await.unwrap().unwrap();

    second.emit(text("two"));
    within("the new session", call.heard.text.notified()).await;
    assert_eq!(*call.heard.texts.lock(), ["one", "two"]);
    assert_eq!(*call.heard.disconnects.lock(), 0);

    second.hang_up();
    within("the end", running).await.unwrap().unwrap();
    assert_eq!(*call.heard.disconnects.lock(), 1);
    assert_eq!(call.exchange.configs.lock()[1].instruction.as_deref(), Some("a pirate"));
}

/// A caller that pulls events is told nothing of the swap either.
#[tokio::test]
async fn a_pulled_stream_goes_on_with_the_new_session() {
    let (first, second, release) = (Line::new(), Line::new(), Arc::new(Notify::new()));
    let call = connected(vec![
        Attempt::Connects(first.clone()),
        Attempt::Waits(second.clone(), release.clone()),
    ])
    .await;
    let update = tokio::spawn({
        let runner = call.runner.clone();
        async move { runner.update_session(persona("a pirate")).await }
    });
    let pulled = tokio::spawn({
        let runner = call.runner.clone();
        async move { runner.next_event().await }
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    release.notify_one();
    second.emit(text("two"));
    within("the update", update).await.unwrap().unwrap();
    let event = within("the event", pulled).await.unwrap();
    assert!(
        matches!(&event, Some(Ok(ServerEvent::TextDelta { delta, .. })) if delta == "two"),
        "{event:?}"
    );
}

/// A reconnection that fails is retried by the loop, and the update is not lost.
#[tokio::test]
async fn a_failed_swap_is_retried() {
    let (first, second) = (Line::new(), Line::new());
    let call = connected(vec![
        Attempt::Connects(first.clone()),
        Attempt::Fails,
        Attempt::Connects(second.clone()),
    ])
    .await;
    let running = run(&call.runner);
    let error = call.runner.update_session(persona("a pirate")).await.unwrap_err();
    assert!(error.to_string().contains("no route to provider"), "{error}");

    second.emit(text("two"));
    within("the new session", call.heard.text.notified()).await;
    assert_eq!(*call.heard.disconnects.lock(), 0);
    assert_eq!(call.exchange.configs.lock()[2].instruction.as_deref(), Some("a pirate"));
    second.hang_up();
    within("the end", running).await.unwrap().unwrap();
}

/// Retries are bounded: a provider that stays away is reported as a disconnect.
#[tokio::test]
async fn a_swap_that_keeps_failing_ends_as_a_disconnect() {
    let first = Line::new();
    let call = connected(vec![Attempt::Connects(first.clone())]).await;
    let running = run(&call.runner);
    first.emit(text("one"));
    within("the first session", call.heard.text.notified()).await;
    call.runner.update_session(persona("a pirate")).await.unwrap_err();
    within("the end", running).await.unwrap().unwrap();
    assert_eq!(*call.heard.disconnects.lock(), 1);
    assert_eq!(call.exchange.configs.lock().len(), 1 + 3, "one connection and three attempts");
}

/// Closing the runner while it reconnects leaves no session behind.
#[tokio::test]
async fn closing_during_a_swap_closes_the_new_session() {
    let (first, second, release) = (Line::new(), Line::new(), Arc::new(Notify::new()));
    let call = connected(vec![
        Attempt::Connects(first.clone()),
        Attempt::Waits(second.clone(), release.clone()),
    ])
    .await;
    let running = run(&call.runner);
    let update = tokio::spawn({
        let runner = call.runner.clone();
        async move { runner.update_session(persona("a pirate")).await }
    });
    within("the old session to close", async {
        while first.is_open() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    within("close", call.runner.close()).await.unwrap();
    release.notify_one();
    assert!(within("the update", update).await.unwrap().is_err());
    within("the end", running).await.unwrap().unwrap();
    assert!(!second.is_open());
    assert!(!call.runner.is_connected().await);
}

/// A result belongs to the session that made the call, so a swap waits for it.
#[tokio::test]
async fn a_swap_waits_for_the_tools_of_the_old_session() {
    let (first, second) = (Line::new(), Line::new());
    let call =
        connected(vec![Attempt::Connects(first.clone()), Attempt::Connects(second.clone())]).await;
    let running = run(&call.runner);
    first.emit(ServerEvent::FunctionCallDone {
        event_id: "evt".to_string(),
        response_id: "r".to_string(),
        item_id: "i".to_string(),
        output_index: 0,
        call_id: "c1".to_string(),
        name: "slow".to_string(),
        arguments: "{}".to_string(),
    });
    first.emit(done());
    first.emit(text("one"));
    within("the tool", call.started.notified()).await;
    within("the end of the turn", call.heard.text.notified()).await;

    call.runner.update_session(persona("a pirate")).await.unwrap();
    assert!(first.is_open(), "a tool of this session is running");
    call.release.notify_one();
    within("the result", async {
        while first.outputs.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    // The provider answers the result, and the swap follows that turn.
    first.emit(done());
    second.emit(text("two"));
    within("the new session", call.heard.text.notified()).await;
    assert_eq!(*first.outputs.lock(), ["c1"]);
    assert!(second.outputs.lock().is_empty());
    second.hang_up();
    within("the end", running).await.unwrap().unwrap();
}
