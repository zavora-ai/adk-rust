//! A running tool never holds back audio, transcripts or an interruption on any runner, only
//! tools that allow it overlap, and parallel tool results are answered by one response. A tool
//! that panics is answered with an error, and one that runs when the session fails is finished
//! and recorded.
//!
//! The provider here follows OpenAI's rule that a conversation has one active response: it
//! refuses a second `response.create` with `conversation_already_has_active_response`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use adk_core::{BatchGroup, Content, Event, Part, RunConfig, Tool, ToolContext};
use adk_realtime::audio::{AudioChunk, AudioFormat};
use adk_realtime::config::ToolDefinition;
use adk_realtime::events::{ClientEvent, ErrorInfo, ToolCall, ToolResponse};
use adk_realtime::runner::{EventHandler, RunnerConfig, ToolHandler};
use adk_realtime::session::{BoxedSession, ContextMutationOutcome, DisconnectReason};
use adk_realtime::{
    RealtimeAgent, RealtimeConfig, RealtimeModel, RealtimeRunner, RealtimeSession,
    Result as RtResult, ServerEvent,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{Barrier, Notify, mpsc};

/// How long a test waits before it reports a stall.
const STALL: Duration = Duration::from_secs(5);

/// What one provider session saw and what it says next.
struct Provider {
    /// What the client sent, in order: `output:<call>`, `response.create`, `text`.
    wire: Mutex<Vec<String>>,
    outputs: Mutex<HashMap<String, Value>>,
    /// Whether a response is active, by OpenAI's rule.
    active: Mutex<bool>,
    /// What each accepted response says; the provider hangs up after the last one.
    replies: Mutex<VecDeque<Vec<ServerEvent>>>,
    events: mpsc::UnboundedSender<Option<ServerEvent>>,
    incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<Option<ServerEvent>>>,
    connected: Mutex<bool>,
    /// The error the stream ends with, instead of ending quietly.
    breaks: Mutex<Option<adk_realtime::RealtimeError>>,
    /// Why the provider closed the session, when it says so.
    closed: Mutex<Option<DisconnectReason>>,
    /// Whether an output is acknowledged with `conversation.item.created`.
    acknowledges: bool,
}

impl Provider {
    fn new(replies: Vec<Vec<ServerEvent>>) -> Arc<Self> {
        Self::build(replies, false)
    }

    fn build(replies: Vec<Vec<ServerEvent>>, acknowledges: bool) -> Arc<Self> {
        let (events, incoming) = mpsc::unbounded_channel();
        Arc::new(Self {
            wire: Mutex::default(),
            outputs: Mutex::default(),
            active: Mutex::new(false),
            replies: Mutex::new(replies.into()),
            events,
            incoming: tokio::sync::Mutex::new(incoming),
            connected: Mutex::new(true),
            breaks: Mutex::default(),
            closed: Mutex::default(),
            acknowledges,
        })
    }

    fn emit(&self, event: ServerEvent) {
        match event {
            ServerEvent::ResponseCreated { .. } => *self.active.lock() = true,
            ServerEvent::ResponseDone { .. } => *self.active.lock() = false,
            _ => {}
        }
        let _ = self.events.send(Some(event));
    }

    /// Ends the provider's side of the session.
    fn hang_up(&self) {
        *self.connected.lock() = false;
        let _ = self.events.send(None);
    }

    fn wire(&self) -> Vec<String> {
        self.wire.lock().clone()
    }

    fn responses_requested(&self) -> usize {
        self.wire.lock().iter().filter(|sent| *sent == "response.create").count()
    }
}

struct ProviderSession(Arc<Provider>);

#[async_trait]
impl RealtimeSession for ProviderSession {
    fn session_id(&self) -> &str {
        "provider-session"
    }
    fn is_connected(&self) -> bool {
        *self.0.connected.lock()
    }
    async fn send_audio(&self, _audio: &AudioChunk) -> RtResult<()> {
        Ok(())
    }
    async fn send_audio_base64(&self, _audio: &str) -> RtResult<()> {
        Ok(())
    }
    async fn send_text(&self, _text: &str) -> RtResult<()> {
        self.0.wire.lock().push("text".to_string());
        Ok(())
    }
    async fn send_tool_response(&self, response: ToolResponse) -> RtResult<()> {
        self.send_tool_output(response).await?;
        self.create_response().await
    }
    async fn send_tool_output(&self, response: ToolResponse) -> RtResult<()> {
        if !self.is_connected() {
            return Err(adk_realtime::RealtimeError::connection("the socket is closed"));
        }
        self.0.wire.lock().push(format!("output:{}", response.call_id));
        if self.0.acknowledges {
            self.0.emit(ServerEvent::ItemCreated {
                event_id: "ack".to_string(),
                item: json!({ "type": "function_call_output", "call_id": response.call_id }),
            });
        }
        self.0.outputs.lock().insert(response.call_id, response.output);
        Ok(())
    }
    async fn commit_audio(&self) -> RtResult<()> {
        Ok(())
    }
    async fn clear_audio(&self) -> RtResult<()> {
        Ok(())
    }
    async fn create_response(&self) -> RtResult<()> {
        self.0.wire.lock().push("response.create".to_string());
        if *self.0.active.lock() {
            self.0.emit(refused());
            return Ok(());
        }
        let (reply, last) = {
            let mut replies = self.0.replies.lock();
            (replies.pop_front().unwrap_or_default(), replies.is_empty())
        };
        self.0.emit(created());
        // The response stays active for a while, as a spoken one does.
        let provider = self.0.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            for event in reply {
                provider.emit(event);
            }
            provider.emit(done());
            if last {
                provider.hang_up();
            }
        });
        Ok(())
    }
    async fn interrupt(&self) -> RtResult<()> {
        self.0.wire.lock().push("response.cancel".to_string());
        Ok(())
    }
    async fn send_event(&self, _event: ClientEvent) -> RtResult<()> {
        Ok(())
    }
    async fn next_event(&self) -> Option<RtResult<ServerEvent>> {
        match self.0.incoming.lock().await.recv().await.flatten() {
            Some(event) => Some(Ok(event)),
            None => {
                // A stream that has ended says so each time it is asked.
                let _ = self.0.events.send(None);
                self.0.breaks.lock().take().map(Err)
            }
        }
    }
    fn disconnect_reason(&self) -> Option<DisconnectReason> {
        self.0.closed.lock().clone()
    }
    fn events(&self) -> Pin<Box<dyn Stream<Item = RtResult<ServerEvent>> + Send + '_>> {
        Box::pin(futures::stream::empty())
    }
    async fn close(&self) -> RtResult<()> {
        self.0.hang_up();
        Ok(())
    }
    async fn mutate_context(&self, _config: RealtimeConfig) -> RtResult<ContextMutationOutcome> {
        Ok(ContextMutationOutcome::Applied)
    }
}

struct ProviderModel(Arc<Provider>);

#[async_trait]
impl RealtimeModel for ProviderModel {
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
    async fn connect(&self, _config: RealtimeConfig) -> RtResult<BoxedSession> {
        Ok(Box::new(ProviderSession(self.0.clone())))
    }
}

fn created() -> ServerEvent {
    ServerEvent::ResponseCreated { event_id: "evt".to_string(), response: json!({ "id": "r" }) }
}

fn done() -> ServerEvent {
    ServerEvent::ResponseDone { event_id: "evt".to_string(), response: json!({ "id": "r" }) }
}

fn refused() -> ServerEvent {
    ServerEvent::Error {
        event_id: "evt".to_string(),
        error: ErrorInfo {
            error_type: "invalid_request_error".to_string(),
            code: Some("conversation_already_has_active_response".to_string()),
            message: "Conversation already has an active response in progress".to_string(),
            param: None,
        },
    }
}

fn provider_error() -> ServerEvent {
    ServerEvent::Error {
        event_id: "evt".to_string(),
        error: ErrorInfo {
            error_type: "server_error".to_string(),
            code: Some("server_error".to_string()),
            message: "try again".to_string(),
            param: None,
        },
    }
}

fn call(call_id: &str, name: &str) -> ServerEvent {
    ServerEvent::FunctionCallDone {
        event_id: "evt".to_string(),
        response_id: "r".to_string(),
        item_id: format!("item-{call_id}"),
        output_index: 0,
        call_id: call_id.to_string(),
        name: name.to_string(),
        arguments: "{}".to_string(),
    }
}

fn audio(bytes: &[u8]) -> ServerEvent {
    ServerEvent::AudioDelta {
        event_id: "evt".to_string(),
        response_id: "r".to_string(),
        item_id: "speech".to_string(),
        output_index: 0,
        content_index: 0,
        delta: bytes.to_vec(),
    }
}

fn said(text: &str) -> ServerEvent {
    ServerEvent::TranscriptDone {
        event_id: "evt".to_string(),
        response_id: "r".to_string(),
        item_id: "speech".to_string(),
        output_index: 0,
        content_index: 0,
        transcript: text.to_string(),
    }
}

fn speech_started() -> ServerEvent {
    ServerEvent::SpeechStarted { event_id: "evt".to_string(), audio_start_ms: 10 }
}

fn speech_stopped() -> ServerEvent {
    ServerEvent::SpeechStopped { event_id: "evt".to_string(), audio_end_ms: 900 }
}

/// A tool that starts, waits until it is released, and answers with its own name. It declares
/// nothing about running beside others.
struct GatedTool {
    name: &'static str,
    overlaps: bool,
    started: Arc<Notify>,
    release: Arc<Notify>,
    finished: Arc<Mutex<Vec<&'static str>>>,
}

impl GatedTool {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            overlaps: false,
            started: Arc::default(),
            release: Arc::default(),
            finished: Arc::default(),
        }
    }

    /// As [`new`](Self::new), and safe beside other tools.
    fn beside_others(name: &'static str) -> Self {
        Self { overlaps: true, ..Self::new(name) }
    }
}

#[async_trait]
impl Tool for GatedTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "waits to be released"
    }
    fn is_read_only(&self) -> bool {
        self.overlaps
    }
    fn is_concurrency_safe(&self) -> bool {
        self.overlaps
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        self.started.notify_one();
        self.release.notified().await;
        self.finished.lock().push(self.name);
        Ok(json!({ "from": self.name }))
    }
}

type AgentEvents = Pin<Box<dyn Stream<Item = adk_core::Result<Event>> + Send>>;

/// Runs `agent` for one user turn and returns its events as a stream.
async fn agent_events(agent: RealtimeAgent) -> AgentEvents {
    agent_events_with(agent, RunConfig::default()).await
}

async fn agent_events_with(agent: RealtimeAgent, config: RunConfig) -> AgentEvents {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "voice".to_string(),
            user_id: "ana".to_string(),
            session_id: Some("s1".to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("voice")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .run_config(config)
        .build()
        .unwrap();
    Box::pin(runner.run_str("ana", "s1", Content::new("user").with_text("go")).await.unwrap())
}

/// The answers `event` records, by call ID.
fn answers(event: &Event) -> Vec<(String, Value)> {
    event
        .llm_response
        .content
        .iter()
        .flat_map(|content| &content.parts)
        .filter_map(|part| match part {
            Part::FunctionResponse { id: Some(id), function_response, .. } => {
                Some((id.clone(), function_response.response.clone()))
            }
            _ => None,
        })
        .collect()
}

fn response_ids(event: &Event) -> Vec<String> {
    answers(event).into_iter().map(|(call_id, _)| call_id).collect()
}

fn has_audio(event: &Event) -> bool {
    event
        .llm_response
        .content
        .iter()
        .flat_map(|content| &content.parts)
        .any(|part| matches!(part, Part::InlineData { mime_type, .. } if mime_type == "audio/pcm"))
}

/// The tool is released only once the audio behind it has been heard, so an agent that awaits
/// the tool before it reads on never gets there.
#[tokio::test]
async fn a_running_tool_does_not_hold_back_the_agents_audio() {
    let provider = Provider::new(vec![
        vec![call("c1", "slow"), audio(&[1, 2])],
        vec![said("The slow one is in.")],
    ]);
    let tool = Arc::new(GatedTool::new("slow"));
    let agent = RealtimeAgent::builder("voice")
        .model(Arc::new(ProviderModel(provider.clone())))
        .tool(tool.clone())
        .build()
        .unwrap();

    let mut events = agent_events(agent).await;
    let answered = tokio::time::timeout(STALL, async {
        let mut heard_audio = false;
        let mut answered = Vec::new();
        while let Some(event) = events.next().await {
            let event = event.unwrap();
            if has_audio(&event) {
                heard_audio = true;
                tool.release.notify_one();
            }
            if !response_ids(&event).is_empty() {
                assert!(heard_audio, "the audio came after the tool");
                answered.extend(response_ids(&event));
            }
        }
        answered
    })
    .await
    .expect("the running tool held back the audio behind it");

    assert_eq!(answered, ["c1"]);
    assert_eq!(provider.wire(), ["text", "response.create", "output:c1", "response.create"]);
}

/// Two calls in one response: both outputs, each under its own call ID, then one request.
#[tokio::test]
async fn parallel_calls_on_the_agent_get_one_response() {
    let provider = Provider::new(vec![
        vec![call("c1", "first"), call("c2", "second")],
        vec![said("Both are in.")],
    ]);
    let first = Arc::new(GatedTool::beside_others("first"));
    let second = Arc::new(GatedTool::beside_others("second"));
    let agent = RealtimeAgent::builder("voice")
        .model(Arc::new(ProviderModel(provider.clone())))
        .tool(first.clone())
        .tool(second.clone())
        .build()
        .unwrap();
    // Finish in the opposite order, so a result matched by position would be swapped.
    tokio::spawn({
        let (first, second) = (first.clone(), second.clone());
        async move {
            // Both run at once, or this waits for good.
            tokio::join!(first.started.notified(), second.started.notified());
            second.release.notify_one();
            while second.finished.lock().is_empty() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            first.release.notify_one();
        }
    });

    let events: Vec<_> = tokio::time::timeout(STALL, agent_events(agent).await.collect::<Vec<_>>())
        .await
        .expect("the calls did not run at once");
    let errors: Vec<_> = events.iter().filter_map(|event| event.as_ref().err()).collect();
    assert!(errors.is_empty(), "{errors:?}");

    assert_eq!(
        provider.wire(),
        ["text", "response.create", "output:c2", "output:c1", "response.create"]
    );
    let outputs = provider.outputs.lock().clone();
    assert_eq!(
        outputs,
        HashMap::from([
            ("c1".to_string(), json!({ "from": "first" })),
            ("c2".to_string(), json!({ "from": "second" })),
        ])
    );
}

/// A tool that is running when the provider ends the session finishes and is recorded; its
/// result has nowhere to go and is not an error.
#[tokio::test]
async fn a_tool_running_when_the_agents_session_ends_is_still_recorded() {
    let provider = Provider::new(vec![vec![call("c1", "slow")], vec![]]);
    let tool = Arc::new(GatedTool::new("slow"));
    let agent = RealtimeAgent::builder("voice")
        .model(Arc::new(ProviderModel(provider.clone())))
        .tool(tool.clone())
        .build()
        .unwrap();
    tokio::spawn({
        let (tool, provider) = (tool.clone(), provider.clone());
        async move {
            tool.started.notified().await;
            provider.hang_up();
            tokio::time::sleep(Duration::from_millis(20)).await;
            tool.release.notify_one();
        }
    });

    let events: Vec<_> = tokio::time::timeout(STALL, agent_events(agent).await.collect::<Vec<_>>())
        .await
        .expect("the run did not end");
    let events: Vec<Event> = events.into_iter().collect::<Result<_, _>>().unwrap();
    assert_eq!(events.iter().flat_map(response_ids).collect::<Vec<_>>(), ["c1"]);
    assert_eq!(provider.wire(), ["text", "response.create"]);
}

/// A transfer ends the run only once the tools already running have finished.
#[tokio::test]
async fn a_transfer_waits_for_the_tools_already_running() {
    let provider = Provider::new(vec![
        vec![
            call("c1", "slow"),
            ServerEvent::FunctionCallDone {
                event_id: "evt".to_string(),
                response_id: "r".to_string(),
                item_id: "item".to_string(),
                output_index: 1,
                call_id: "c2".to_string(),
                name: "transfer_to_agent".to_string(),
                arguments: json!({ "agent_name": "billing" }).to_string(),
            },
        ],
        vec![],
    ]);
    let tool = Arc::new(GatedTool::new("slow"));
    let agent = RealtimeAgent::builder("voice")
        .model(Arc::new(ProviderModel(provider.clone())))
        .tool(tool.clone())
        .build()
        .unwrap();
    tokio::spawn({
        let tool = tool.clone();
        async move {
            tool.started.notified().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            tool.release.notify_one();
        }
    });

    let events: Vec<_> = tokio::time::timeout(STALL, agent_events(agent).await.collect::<Vec<_>>())
        .await
        .expect("the run did not end");
    assert_eq!(*tool.finished.lock(), ["slow"]);
    let recorded: Vec<_> = events.iter().flatten().flat_map(response_ids).collect();
    assert_eq!(recorded, ["c1"]);
    assert!(
        events
            .iter()
            .flatten()
            .any(|event| { event.actions.transfer_to_agent.as_deref() == Some("billing") })
    );
}

/// Records what the runner hands the application.
#[derive(Default)]
struct Heard {
    audio: Notify,
    speech: Notify,
    responses_done: Notify,
    errors: Mutex<Vec<String>>,
    disconnected: Mutex<bool>,
}

#[async_trait]
impl EventHandler for Heard {
    async fn on_audio(&self, _audio: &[u8], _item_id: &str) -> RtResult<()> {
        self.audio.notify_one();
        Ok(())
    }
    async fn on_speech_started(&self, _audio_start_ms: u64) -> RtResult<()> {
        self.speech.notify_one();
        Ok(())
    }
    async fn on_response_done(&self) -> RtResult<()> {
        self.responses_done.notify_one();
        Ok(())
    }
    async fn on_error(&self, error: &adk_realtime::RealtimeError) -> RtResult<()> {
        self.errors.lock().push(error.to_string());
        Ok(())
    }
    async fn on_disconnect(&self) -> RtResult<()> {
        *self.disconnected.lock() = true;
        Ok(())
    }
}

struct GatedHandler {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl ToolHandler for GatedHandler {
    async fn execute(&self, _call: &ToolCall) -> RtResult<Value> {
        self.started.notify_one();
        self.release.notified().await;
        Ok(json!({ "from": "slow" }))
    }
}

/// A runner with one gated tool, and the handler and tool to drive it with.
struct Driven {
    runner: Arc<RealtimeRunner>,
    heard: Arc<Heard>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

async fn driven(provider: &Arc<Provider>) -> Driven {
    let heard = Arc::new(Heard::default());
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let handler = GatedHandler { started: started.clone(), release: release.clone() };
    let runner = Arc::new(
        RealtimeRunner::builder()
            .model(Arc::new(ProviderModel(provider.clone())))
            .event_handler_arc(heard.clone())
            .tool(ToolDefinition::new("slow"), handler)
            .build()
            .unwrap(),
    );
    runner.connect().await.unwrap();
    Driven { runner, heard, started, release }
}

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(STALL, future).await.unwrap_or_else(|_| panic!("stalled: {what}"))
}

/// The caller speaks over a running tool. The provider answers the caller by itself, so the
/// runner adds the result and requests nothing while that response is active.
#[tokio::test]
async fn a_result_that_arrives_while_the_caller_speaks_requests_no_response() {
    let provider = Provider::build(vec![], true);
    let driven = driven(&provider).await;
    let run = tokio::spawn({
        let runner = driven.runner.clone();
        async move { runner.run().await }
    });

    provider.emit(created());
    provider.emit(call("c1", "slow"));
    within("the tool", driven.started.notified()).await;
    provider.emit(speech_started());
    provider.emit(done());
    within("the interruption", driven.heard.speech.notified()).await;
    within("the cancelled response", driven.heard.responses_done.notified()).await;

    driven.release.notify_one();
    within("the result", async {
        while provider.wire().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(provider.wire(), ["output:c1"], "the caller has the floor");

    // The provider's own answer to the caller was created with the result in the conversation.
    provider.emit(speech_stopped());
    provider.emit(created());
    provider.emit(done());
    within("the answer", driven.heard.responses_done.notified()).await;
    provider.hang_up();
    within("the run", run).await.unwrap().unwrap();
    assert_eq!(provider.wire(), ["output:c1"]);
    assert_eq!(*driven.heard.errors.lock(), Vec::<String>::new());
}

/// A result that lands while another response is being spoken waits for that response to end.
#[tokio::test]
async fn a_result_that_arrives_during_another_response_is_answered_after_it() {
    let provider = Provider::new(vec![vec![said("The slow one is in.")]]);
    let driven = driven(&provider).await;
    let run = tokio::spawn({
        let runner = driven.runner.clone();
        async move { runner.run().await }
    });

    provider.emit(created());
    provider.emit(call("c1", "slow"));
    provider.emit(speech_started());
    provider.emit(done());
    provider.emit(speech_stopped());
    provider.emit(created());
    provider.emit(audio(&[1, 2]));
    within("the second response", driven.heard.audio.notified()).await;

    driven.release.notify_one();
    within("the result", async {
        while provider.wire().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(provider.wire(), ["output:c1"], "a response is active");

    provider.emit(done());
    within("the run", run).await.unwrap().unwrap();
    assert_eq!(provider.wire(), ["output:c1", "response.create"]);
    assert_eq!(*driven.heard.errors.lock(), Vec::<String>::new());
}

/// The provider refuses the request because it started a response of its own at the same
/// moment; the request is made again once that response is over.
#[tokio::test]
async fn a_refused_request_is_repeated_after_the_active_response() {
    let provider = Provider::new(vec![vec![said("The slow one is in.")]]);
    let driven = driven(&provider).await;
    let run = tokio::spawn({
        let runner = driven.runner.clone();
        async move { runner.run().await }
    });

    provider.emit(created());
    provider.emit(call("c1", "slow"));
    provider.emit(done());
    within("the first response", driven.heard.responses_done.notified()).await;
    // Active on the provider's side, not yet told to the client.
    *provider.active.lock() = true;
    driven.release.notify_one();
    within("the refused request", async {
        while provider.responses_requested() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    provider.emit(created());
    provider.emit(done());

    within("the run", run).await.unwrap().unwrap();
    assert_eq!(provider.wire(), ["output:c1", "response.create", "response.create"]);
    let errors = driven.heard.errors.lock().clone();
    assert!(errors.is_empty(), "the runner repeats the request by itself: {errors:?}");
}

/// The provider drops while a tool runs: the loop reports the disconnect, not a failed send.
#[tokio::test]
async fn a_drop_during_a_tool_is_reported_as_a_disconnect() {
    let provider = Provider::new(vec![]);
    let driven = driven(&provider).await;
    let run = tokio::spawn({
        let runner = driven.runner.clone();
        async move { runner.run().await }
    });
    provider.emit(created());
    provider.emit(call("c1", "slow"));
    within("the tool", driven.started.notified()).await;
    provider.hang_up();
    tokio::time::sleep(Duration::from_millis(20)).await;
    driven.release.notify_one();

    within("the run", run).await.unwrap().unwrap();
    assert!(*driven.heard.disconnected.lock());
    assert_eq!(provider.wire(), Vec::<String>::new());
}

/// A tool that records which of its calls run at once.
///
/// The first calls wait for each other, so an overlap a test expects does not depend on how
/// fast the machine is; without it the test stalls. After that each call stays for a moment,
/// in which one that must not run beside it would show.
#[derive(Clone)]
struct Crowd {
    name: &'static str,
    read_only: bool,
    concurrency_safe: bool,
    batch: bool,
    lane: Option<&'static str>,
    /// How many calls wait for each other.
    expected: usize,
    meeting: Arc<Barrier>,
    seen: Arc<Mutex<Seen>>,
}

#[derive(Default)]
struct Seen {
    running: Vec<String>,
    /// The most calls that ran at once.
    most: usize,
    /// The calls in the order they started.
    started: Vec<String>,
    /// The calls that were started while they ran already.
    repeated: HashSet<String>,
}

impl Crowd {
    /// A tool that is safe beside others and whose calls run `expected` at once.
    fn of(expected: usize) -> Self {
        Self {
            name: "crowd",
            read_only: true,
            concurrency_safe: true,
            batch: false,
            lane: None,
            expected,
            meeting: Arc::new(Barrier::new(expected)),
            seen: Arc::default(),
        }
    }

    async fn call(&self, call_id: &str) -> Value {
        let arrived = {
            let mut seen = self.seen.lock();
            if seen.running.iter().any(|running| running == call_id) {
                seen.repeated.insert(call_id.to_string());
            }
            seen.running.push(call_id.to_string());
            seen.started.push(call_id.to_string());
            seen.most = seen.most.max(seen.running.len());
            seen.started.len()
        };
        if arrived <= self.expected {
            self.meeting.wait().await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut seen = self.seen.lock();
        if let Some(index) = seen.running.iter().position(|running| running == call_id) {
            seen.running.remove(index);
        }
        json!({})
    }

    /// Asserts that `calls` ran in this order, exactly as many at once as expected and none
    /// beside itself.
    fn assert_ran(&self, calls: &[&str]) {
        let seen = self.seen.lock();
        assert_eq!(seen.started, calls);
        assert_eq!(seen.most, self.expected, "calls at once");
        assert_eq!(seen.repeated, HashSet::new());
    }
}

#[async_trait]
impl Tool for Crowd {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "counts itself"
    }
    fn is_read_only(&self) -> bool {
        self.read_only
    }
    fn is_concurrency_safe(&self) -> bool {
        self.concurrency_safe
    }
    fn batch_group(&self) -> Option<BatchGroup> {
        self.batch.then(|| BatchGroup::new("desktop", "Not executed: an earlier action failed."))
    }
    fn resource_lane(&self) -> Option<&str> {
        self.lane
    }
    async fn execute(&self, ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        Ok(self.call(ctx.function_call_id()).await)
    }
}

#[async_trait]
impl ToolHandler for Crowd {
    async fn execute(&self, call: &ToolCall) -> RtResult<Value> {
        Ok(self.call(&call.call_id).await)
    }
}

/// The tools that may not run beside another call: one that declares nothing, one that only
/// says it is read-only, one that only says it is safe, and one whose calls are a batch.
fn tools_that_run_alone() -> [Crowd; 4] {
    [
        Crowd { read_only: false, concurrency_safe: false, ..Crowd::of(1) },
        Crowd { concurrency_safe: false, ..Crowd::of(1) },
        Crowd { read_only: false, ..Crowd::of(1) },
        Crowd { batch: true, ..Crowd::of(1) },
    ]
}

/// Two tools that may run beside each other but for the lane they share.
fn tools_on_one_lane(lane: &'static str) -> [Crowd; 2] {
    let first = Crowd { lane: Some(lane), ..Crowd::of(1) };
    let second = Crowd { name: "other", ..first.clone() };
    [first, second]
}

fn three_calls() -> [ServerEvent; 3] {
    [call("c1", "crowd"), call("c2", "crowd"), call("c3", "crowd")]
}

/// One call delivered twice, beside another one.
fn redelivered() -> [ServerEvent; 3] {
    [call("c1", "crowd"), call("c1", "crowd"), call("c2", "crowd")]
}

/// Runs an agent with `tools` whose provider makes `calls` in one response.
async fn run_agent_with(tools: Vec<Arc<dyn Tool>>, calls: Vec<ServerEvent>) -> Arc<Provider> {
    let provider = Provider::new(vec![calls, vec![said("done")]]);
    let mut agent =
        RealtimeAgent::builder("voice").model(Arc::new(ProviderModel(provider.clone())));
    for tool in tools {
        agent = agent.tool(tool);
    }
    let events = agent_events(agent.build().unwrap()).await.collect::<Vec<_>>();
    let events = within("the run", events).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    provider
}

/// Calls of a tool that did not say it is safe beside others run one after another, in the
/// order the model made them.
#[tokio::test]
async fn calls_that_may_not_overlap_run_one_at_a_time_on_the_agent() {
    for tool in tools_that_run_alone() {
        run_agent_with(vec![Arc::new(tool.clone())], three_calls().into()).await;
        tool.assert_ran(&["c1", "c2", "c3"]);
    }
}

#[tokio::test]
async fn tools_that_share_a_lane_run_one_at_a_time_on_the_agent() {
    let [first, second] = tools_on_one_lane("tool-concurrency-tests:agent");
    let calls = vec![call("c1", "crowd"), call("c2", "other")];
    run_agent_with(vec![Arc::new(first.clone()), Arc::new(second)], calls).await;
    first.assert_ran(&["c1", "c2"]);
}

/// A call the provider delivers again while its tool runs waits for that run, so the action
/// ledger can answer it. Another call of a tool that allows it runs beside it.
#[tokio::test]
async fn a_redelivered_call_waits_for_the_first_on_the_agent() {
    let crowd = Crowd::of(2);
    run_agent_with(vec![Arc::new(crowd.clone())], redelivered().into()).await;
    crowd.assert_ran(&["c1", "c2", "c1"]);
}

#[tokio::test]
async fn a_redelivered_call_waits_for_the_first_on_the_runner() {
    let provider = Provider::new(vec![vec![said("done")]]);
    let crowd = Crowd::of(2);
    let runner = RealtimeRunner::builder()
        .model(Arc::new(ProviderModel(provider.clone())))
        .tool(ToolDefinition::new("crowd"), crowd.clone())
        .build()
        .unwrap();
    runner.connect().await.unwrap();
    provider.emit(created());
    redelivered().into_iter().for_each(|event| provider.emit(event));
    provider.emit(done());
    within("the run", runner.run()).await.unwrap();
    crowd.assert_ran(&["c1", "c2", "c1"]);
}

/// A tool that panics.
struct Boom;

#[async_trait]
impl Tool for Boom {
    fn name(&self) -> &str {
        "boom"
    }
    fn description(&self) -> &str {
        "panics"
    }
    fn is_read_only(&self) -> bool {
        true
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        panic!("the tool panicked")
    }
}

#[async_trait]
impl ToolHandler for Boom {
    async fn execute(&self, _call: &ToolCall) -> RtResult<Value> {
        panic!("the tool panicked")
    }
}

/// What the model is told about a call to [`Boom`], and how the conversation goes on.
fn assert_answered_after_the_panic(provider: &Provider) {
    let sent = provider.wire().into_iter().filter(|sent| sent != "text").collect::<Vec<_>>();
    assert_eq!(sent[sent.len() - 2..], ["output:c1", "response.create"], "{sent:?}");
    let answer = provider.outputs.lock()["c1"]["error"].as_str().map(str::to_string);
    assert_eq!(answer.as_deref(), Some("Tool 'boom' panicked"));
}

#[tokio::test]
async fn a_panicking_tool_is_answered_with_an_error_on_the_agent() {
    let provider = run_agent_with(vec![Arc::new(Boom)], vec![call("c1", "boom")]).await;
    assert_answered_after_the_panic(&provider);
}

#[tokio::test]
async fn a_panicking_tool_is_answered_with_an_error_on_the_runner() {
    let provider = Provider::new(vec![vec![said("That failed.")]]);
    let runner = RealtimeRunner::builder()
        .model(Arc::new(ProviderModel(provider.clone())))
        .tool(ToolDefinition::new("boom"), Boom)
        .build()
        .unwrap();
    runner.connect().await.unwrap();
    provider.emit(created());
    provider.emit(call("c1", "boom"));
    provider.emit(done());
    within("the run", runner.run()).await.unwrap();
    assert_answered_after_the_panic(&provider);
}

/// A run that fails lets the running tool finish and starts no other.
#[tokio::test]
async fn the_running_tool_finishes_when_the_run_fails_on_the_runner() {
    struct Fails;
    #[async_trait]
    impl EventHandler for Fails {
        async fn on_audio(&self, _audio: &[u8], _item_id: &str) -> RtResult<()> {
            Err(adk_realtime::RealtimeError::audio("the speaker is gone"))
        }
    }
    let provider = Provider::new(vec![]);
    let crowd = Crowd::of(1);
    let runner = RealtimeRunner::builder()
        .model(Arc::new(ProviderModel(provider.clone())))
        .event_handler(Fails)
        .runner_config(RunnerConfig { max_concurrent_tools: 1, ..Default::default() })
        .tool(ToolDefinition::new("crowd"), crowd.clone())
        .build()
        .unwrap();
    runner.connect().await.unwrap();
    provider.emit(created());
    provider.emit(call("c1", "crowd"));
    provider.emit(call("c2", "crowd"));
    provider.emit(audio(&[1, 2]));
    let error = within("the run", runner.run()).await.unwrap_err();
    assert!(error.to_string().contains("the speaker is gone"), "{error}");
    crowd.assert_ran(&["c1"]);
    assert!(crowd.seen.lock().running.is_empty(), "the call was dropped in the middle");
    assert_eq!(provider.wire(), ["output:c1"], "the result, and no request for an answer");
}

/// How a run ends while its tool is running.
struct Ended {
    /// The calls recorded in the session, with their answers, by call ID.
    recorded: Vec<(String, Value)>,
    error: String,
}

/// Runs an agent whose provider makes the calls `c1` and `c2` of a tool that runs alone, and
/// then says `last`.
async fn run_that_fails(
    last: Vec<ServerEvent>,
    config: RunConfig,
    configure: impl FnOnce(adk_realtime::RealtimeAgentBuilder) -> adk_realtime::RealtimeAgentBuilder,
) -> Ended {
    let calls = [call("c1", "slow"), call("c2", "slow")];
    let provider = Provider::new(vec![calls.into_iter().chain(last).collect(), vec![]]);
    run_that_fails_on(provider, config, configure).await
}

/// Runs an agent on `provider`, whose tool `slow` is released a moment after each call starts.
async fn run_that_fails_on(
    provider: Arc<Provider>,
    config: RunConfig,
    configure: impl FnOnce(adk_realtime::RealtimeAgentBuilder) -> adk_realtime::RealtimeAgentBuilder,
) -> Ended {
    let tool = Arc::new(GatedTool::new("slow"));
    let agent =
        RealtimeAgent::builder("voice").model(Arc::new(ProviderModel(provider))).tool(tool.clone());
    let release = tokio::spawn({
        let tool = tool.clone();
        async move {
            loop {
                tool.started.notified().await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                tool.release.notify_one();
            }
        }
    });
    let events = agent_events_with(configure(agent).build().unwrap(), config).await;
    let mut events = within("the run", events.collect::<Vec<_>>()).await;
    release.abort();
    let error = events.pop().expect("the run has events").expect_err("the error comes last");
    let mut recorded: Vec<_> =
        events.iter().flat_map(|event| answers(event.as_ref().unwrap())).collect();
    recorded.sort_by(|(first, _), (second, _)| first.cmp(second));
    Ended { recorded, error: error.to_string() }
}

/// The running call is recorded with its answer, and the one behind it as not run.
fn assert_only_the_first_ran(ended: &Ended, error: &str) {
    assert!(ended.error.contains(error), "{}", ended.error);
    let [(first, answer), (second, not_run)] = ended.recorded.as_slice() else {
        panic!("{:?}", ended.recorded);
    };
    assert_eq!((first.as_str(), answer), ("c1", &json!({ "from": "slow" })));
    assert_eq!(second, "c2");
    let error = not_run["error"].as_str().unwrap_or_default();
    assert!(error.contains("was not run"), "{not_run}");
}

/// The runner drops the agent's stream at the error, so a call that has not started is not
/// started for it, although the session goes on.
#[tokio::test]
async fn running_tools_are_recorded_before_a_provider_error() {
    let ended = run_that_fails(vec![provider_error()], RunConfig::default(), |agent| agent).await;
    assert_only_the_first_ran(&ended, "try again");
}

/// The stream breaks, or the provider closes it with a code that reports a failure.
#[tokio::test]
async fn running_tools_are_recorded_before_a_failed_session() {
    let provider = || Provider::new(vec![vec![call("c1", "slow"), call("c2", "slow")]]);

    let broken = provider();
    *broken.breaks.lock() = Some(adk_realtime::RealtimeError::connection("reset by peer"));
    let ended = run_that_fails_on(broken, RunConfig::default(), |agent| agent).await;
    assert_only_the_first_ran(&ended, "reset by peer");

    let closed = provider();
    *closed.closed.lock() =
        Some(DisconnectReason { code: Some(1011), reason: "internal error".to_string() });
    let ended = run_that_fails_on(closed, RunConfig::default(), |agent| agent).await;
    assert_only_the_first_ran(&ended, "internal error");
}

/// The spend ledger refuses the next response where it starts, and where a provider that
/// announces none reports its end.
#[tokio::test]
async fn running_tools_are_recorded_before_a_spend_refusal() {
    use adk_core::{InMemorySpendLedger, LlmSpendEstimate, SpendKey, SpendLimits};

    for next_response in [created(), done()] {
        let limits = SpendLimits::new().limit(SpendKey::org("voice"), 1_000);
        let config = RunConfig::builder()
            .spend_ledger(Arc::new(InMemorySpendLedger::new(limits)))
            .llm_spend_estimate(LlmSpendEstimate::per_call(600))
            .build();
        let ended = run_that_fails(vec![done(), next_response], config, |agent| agent).await;
        assert_only_the_first_ran(&ended, "spend");
    }
}

/// An output guardrail blocks the reply in each event that completes one.
#[cfg(feature = "guardrails")]
#[tokio::test]
async fn running_tools_are_recorded_before_a_guardrail_block() {
    use adk_guardrail::{Guardrail, GuardrailResult, GuardrailSet, Severity};

    struct NoCodename;
    #[async_trait]
    impl Guardrail for NoCodename {
        fn name(&self) -> &str {
            "no_codename"
        }
        async fn validate(&self, _content: &Content) -> GuardrailResult {
            GuardrailResult::fail("the codename must not be spoken", Severity::High)
        }
    }

    let written = ServerEvent::TextDone {
        event_id: "evt".to_string(),
        response_id: "r".to_string(),
        item_id: "text".to_string(),
        output_index: 0,
        content_index: 0,
        text: "Bluebird".to_string(),
    };
    let streamed = ServerEvent::TranscriptDelta {
        event_id: "evt".to_string(),
        response_id: "r".to_string(),
        item_id: "speech".to_string(),
        output_index: 0,
        content_index: 0,
        delta: "Bluebird".to_string(),
    };
    for reply in [vec![written], vec![said("Bluebird")], vec![streamed, done()]] {
        let ended = run_that_fails(reply, RunConfig::default(), |agent| {
            agent.output_guardrails(GuardrailSet::new().with(NoCodename))
        })
        .await;
        assert_only_the_first_ran(&ended, "the codename must not be spoken");
    }
}

/// A call that waits for something without a timeout, here a callback, does not keep a failed
/// run open for good. What became of it is unknown.
#[tokio::test(start_paused = true)]
async fn a_failed_run_waits_for_its_tools_for_a_bounded_time() {
    let provider = Provider::new(vec![vec![call("c1", "slow"), provider_error()], vec![]]);
    let agent = RealtimeAgent::builder("voice")
        .model(Arc::new(ProviderModel(provider)))
        .tool(Arc::new(GatedTool::new("slow")))
        .tool_timeout(Duration::from_secs(20))
        .before_tool_callback(Box::new(|_ctx| Box::pin(std::future::pending())))
        .build()
        .unwrap();
    let events = agent_events(agent).await.collect::<Vec<_>>();
    let events =
        tokio::time::timeout(Duration::from_secs(30), events).await.expect("the run never ends");
    let recorded = events.iter().flatten().flat_map(answers).collect::<Vec<_>>();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].0, "c1");
    assert!(adk_core::is_outcome_unknown(&recorded[0].1), "{recorded:?}");
    assert!(events.last().unwrap().is_err());
}

/// `Duration::MAX` stands for no tool timeout.
#[tokio::test]
async fn a_session_without_a_tool_timeout_ends() {
    let provider = Provider::new(vec![vec![call("c1", "crowd")], vec![]]);
    let agent = RealtimeAgent::builder("voice")
        .model(Arc::new(ProviderModel(provider)))
        .tool(Arc::new(Crowd::of(1)))
        .tool_timeout(Duration::MAX)
        .build()
        .unwrap();
    let events = within("the agent", agent_events(agent).await.collect::<Vec<_>>()).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");

    let provider = Provider::new(vec![]);
    let runner = RealtimeRunner::builder()
        .model(Arc::new(ProviderModel(provider.clone())))
        .tool(ToolDefinition::new("crowd"), Crowd::of(1))
        .tool_timeout(Duration::MAX)
        .build()
        .unwrap();
    runner.connect().await.unwrap();
    provider.emit(call("c1", "crowd"));
    provider.hang_up();
    within("the runner", runner.run()).await.unwrap();
}

#[cfg(feature = "integration")]
mod integrated {
    use super::*;
    use adk_core::{ToolConfirmationDecision, ToolConfirmationHandler, ToolConfirmationRequest};
    use adk_realtime::integration::{IntegratedRealtimeRunner, IntegratedRealtimeRunnerBuilder};
    use futures::FutureExt;

    async fn runner(
        provider: &Arc<Provider>,
        tools: Vec<Arc<dyn Tool>>,
        configure: impl FnOnce(IntegratedRealtimeRunnerBuilder) -> IntegratedRealtimeRunnerBuilder,
    ) -> IntegratedRealtimeRunner {
        let mut builder = IntegratedRealtimeRunner::builder()
            .model(Arc::new(ProviderModel(provider.clone())))
            .identity("voice", "ana", "s1");
        for tool in tools {
            builder = builder.adk_tool(tool);
        }
        let runner = configure(builder).build().unwrap();
        runner.connect().await.unwrap();
        runner
    }

    /// With the defaults, audio behind a call is returned while the tool still runs.
    #[tokio::test]
    async fn a_running_tool_does_not_hold_back_audio_by_default() {
        let provider = Provider::new(vec![vec![said("The slow one is in.")]]);
        let tool = Arc::new(GatedTool::new("slow"));
        let runner = runner(&provider, vec![tool.clone()], |builder| builder).await;
        provider.emit(created());
        provider.emit(call("c1", "slow"));
        provider.emit(audio(&[1, 2]));
        provider.emit(done());

        let transcript = within("audio behind a running tool", async {
            let mut transcript = String::new();
            while let Some(event) = runner.next_event().await {
                match event.unwrap() {
                    ServerEvent::AudioDelta { .. } => tool.release.notify_one(),
                    ServerEvent::TranscriptDone { transcript: text, .. } => transcript = text,
                    _ => {}
                }
            }
            transcript
        })
        .await;
        assert_eq!(transcript, "The slow one is in.");
        assert_eq!(provider.wire(), ["output:c1", "response.create"]);
    }

    /// `max_concurrent_tools` bounds the integrated runner's dispatches too.
    #[tokio::test]
    async fn dispatches_respect_the_configured_bound() {
        let provider = Provider::new(vec![vec![said("done")]]);
        let crowd = Crowd::of(2);
        let runner = runner(&provider, vec![Arc::new(crowd.clone())], |b| {
            b.runner_config(RunnerConfig { max_concurrent_tools: 2, ..Default::default() })
        })
        .await;
        provider.emit(created());
        for index in 0..6 {
            provider.emit(call(&format!("c{index}"), "crowd"));
        }
        provider.emit(done());
        within("the calls", async { while runner.next_event().await.is_some() {} }).await;
        assert_eq!(crowd.seen.lock().most, 2);
        assert_eq!(provider.outputs.lock().len(), 6);
        assert_eq!(provider.responses_requested(), 1);
    }

    #[tokio::test]
    async fn a_redelivered_call_waits_for_the_first() {
        let provider = Provider::new(vec![vec![said("done")]]);
        let crowd = Crowd::of(2);
        let runner = runner(&provider, vec![Arc::new(crowd.clone())], |builder| builder).await;
        pull(&provider, &runner, redelivered().into()).await;
        let seen = crowd.seen.lock();
        assert_eq!((seen.started.len(), seen.most), (3, 2));
        assert_eq!(seen.repeated, HashSet::new());
    }

    /// Has the provider make `calls` in one response, and reads the stream to its end.
    async fn pull(
        provider: &Provider,
        runner: &IntegratedRealtimeRunner,
        calls: Vec<ServerEvent>,
    ) -> Vec<RtResult<ServerEvent>> {
        provider.emit(created());
        calls.into_iter().for_each(|event| provider.emit(event));
        provider.emit(done());
        within("the calls", async {
            let mut events = Vec::new();
            while let Some(event) = runner.next_event().await {
                events.push(event);
            }
            events
        })
        .await
    }

    #[tokio::test]
    async fn calls_that_may_not_overlap_run_one_at_a_time() {
        for tool in tools_that_run_alone() {
            let provider = Provider::new(vec![vec![said("done")]]);
            let runner = runner(&provider, vec![Arc::new(tool.clone())], |builder| builder).await;
            pull(&provider, &runner, three_calls().into()).await;
            tool.assert_ran(&["c1", "c2", "c3"]);
        }
    }

    #[tokio::test]
    async fn tools_that_share_a_lane_run_one_at_a_time() {
        let [first, second] = tools_on_one_lane("tool-concurrency-tests:integrated");
        let provider = Provider::new(vec![vec![said("done")]]);
        let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(first.clone()), Arc::new(second)];
        let runner = runner(&provider, tools, |builder| builder).await;
        pull(&provider, &runner, vec![call("c1", "crowd"), call("c2", "other")]).await;
        let seen = first.seen.lock();
        assert_eq!((seen.started.len(), seen.most), (2, 1));
    }

    /// The call is answered with an error, beside the event loop and on it, and the stream
    /// ends when the provider hangs up.
    #[tokio::test]
    async fn a_panicking_tool_is_answered_with_an_error() {
        for concurrent in [true, false] {
            let provider = Provider::new(vec![vec![said("That failed.")]]);
            let runner = runner(&provider, vec![Arc::new(Boom)], |builder| {
                builder.concurrent_tool_dispatch(concurrent)
            })
            .await;
            let events = pull(&provider, &runner, vec![call("c1", "boom")]).await;
            assert!(events.iter().all(Result::is_ok), "{events:?}");
            assert_answered_after_the_panic(&provider);
        }
    }

    /// The runner makes a refused request again by itself, so the refusal is no error of the
    /// stream.
    #[tokio::test]
    async fn a_refused_request_is_not_returned() {
        let provider = Provider::new(vec![vec![said("The slow one is in.")]]);
        let tool = Arc::new(GatedTool::new("slow"));
        let runner = Arc::new(runner(&provider, vec![tool.clone()], |builder| builder).await);
        provider.emit(created());
        provider.emit(call("c1", "slow"));
        provider.emit(done());
        let events = tokio::spawn({
            let runner = runner.clone();
            async move {
                let mut events = Vec::new();
                while let Some(event) = runner.next_event().await {
                    events.push(event.unwrap());
                }
                events
            }
        });
        within("the tool", tool.started.notified()).await;
        // Active on the provider's side, not yet told to the client.
        *provider.active.lock() = true;
        tool.release.notify_one();
        within("the refused request", async {
            while provider.responses_requested() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        provider.emit(created());
        provider.emit(done());
        let events = within("the stream", events).await.unwrap();
        assert!(!events.iter().any(|event| matches!(event, ServerEvent::Error { .. })));
        assert_eq!(provider.wire(), ["output:c1", "response.create", "response.create"]);
    }

    /// The stream ends only once the tools it dispatched are in, so an application that stops
    /// at `None` has every result recorded.
    #[tokio::test]
    async fn the_stream_ends_after_the_tools_it_dispatched() {
        let provider = Provider::new(vec![]);
        let tool = Arc::new(GatedTool::new("slow"));
        let runner = runner(&provider, vec![tool.clone()], |builder| builder).await;
        provider.emit(created());
        provider.emit(call("c1", "slow"));
        provider.hang_up();
        tokio::spawn({
            let tool = tool.clone();
            async move {
                tool.started.notified().await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                tool.release.notify_one();
            }
        });
        within("the stream", async { while runner.next_event().await.is_some() {} }).await;
        assert_eq!(*tool.finished.lock(), ["slow"]);
    }

    /// A call nobody decides does not keep the stream open after the caller hung up, whether
    /// the application waits for the next event alone or beside something else.
    #[tokio::test(start_paused = true)]
    async fn the_stream_ends_although_a_call_is_never_approved() {
        #[derive(Debug, Default)]
        struct Approver {
            asked: Notify,
            answer: Notify,
        }
        #[async_trait]
        impl ToolConfirmationHandler for Approver {
            async fn decide(
                &self,
                _request: &ToolConfirmationRequest,
            ) -> adk_core::Result<ToolConfirmationDecision> {
                self.asked.notify_one();
                self.answer.notified().await;
                Ok(ToolConfirmationDecision::Approve)
            }
        }

        for beside_something_else in [false, true] {
            let provider = Provider::new(vec![]);
            let tool = Arc::new(GatedTool::new("refund"));
            let approver = Arc::new(Approver::default());
            let governance =
                RunConfig::builder().tool_confirmation_handler(approver.clone()).build();
            let runner = runner(&provider, vec![tool.clone()], |builder| {
                builder
                    .tool_governance(governance)
                    .require_tool_confirmation("refund")
                    .tool_timeout(Duration::from_secs(20))
            })
            .await;
            provider.emit(created());
            provider.emit(call("c1", "refund"));
            provider.hang_up();

            let stream = async {
                loop {
                    let next = runner.next_event();
                    let event = if beside_something_else {
                        tokio::select! {
                            event = next => event,
                            () = tokio::time::sleep(Duration::from_secs(1)) => continue,
                        }
                    } else {
                        next.await
                    };
                    if event.is_none() {
                        break;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(30), stream).await.unwrap_or_else(|_| {
                panic!("the stream never ends (beside something else: {beside_something_else})")
            });
            assert!(approver.asked.notified().now_or_never().is_some());

            // The call was dropped, so an approval that comes now starts nothing.
            approver.answer.notify_one();
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert!(tool.started.notified().now_or_never().is_none(), "the refund was made");
        }
    }

    /// `Duration::MAX` stands for no tool timeout.
    #[tokio::test]
    async fn a_session_without_a_tool_timeout_ends() {
        let provider = Provider::new(vec![]);
        let runner = runner(&provider, vec![Arc::new(Crowd::of(1))], |builder| {
            builder.tool_timeout(Duration::MAX)
        })
        .await;
        provider.emit(call("c1", "crowd"));
        provider.hang_up();
        within("the stream", async { while runner.next_event().await.is_some() {} }).await;
    }

    /// A call held for approval is surfaced at once, although the provider says nothing more.
    #[tokio::test]
    async fn a_hold_is_surfaced_while_the_provider_is_silent() {
        let provider = Provider::new(vec![]);
        let tool = Arc::new(GatedTool::new("slow"));
        // A call is held only where a decision can reach it: in a session.
        let sessions = Arc::new(InMemorySessionService::new());
        let runner = runner(&provider, vec![tool], |builder| {
            builder
                .session_service(sessions)
                .require_tool_confirmation("slow")
                .runner_config(RunnerConfig { auto_respond_tools: false, ..Default::default() })
        })
        .await;
        provider.emit(created());
        provider.emit(call("c1", "slow"));
        let held = within("the hold", async {
            loop {
                if let ServerEvent::ToolConfirmationRequested { call_id, .. } =
                    runner.next_event().await.unwrap().unwrap()
                {
                    break call_id;
                }
            }
        })
        .await;
        assert_eq!(held, "c1");
    }
}
