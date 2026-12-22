//! A running tool never holds back audio, transcripts or an interruption on any runner, and
//! parallel tool results are answered by one response.
//!
//! The provider here follows OpenAI's rule that a conversation has one active response: it
//! refuses a second `response.create` with `conversation_already_has_active_response`.

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Content, Event, Part, Tool, ToolContext};
use adk_realtime::audio::{AudioChunk, AudioFormat};
use adk_realtime::config::ToolDefinition;
use adk_realtime::events::{ClientEvent, ErrorInfo, ToolCall, ToolResponse};
use adk_realtime::runner::{EventHandler, ToolHandler};
use adk_realtime::session::{BoxedSession, ContextMutationOutcome};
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
use tokio::sync::{Notify, mpsc};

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
        self.0.incoming.lock().await.recv().await.flatten().map(Ok)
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

/// A tool that starts, waits until it is released, and answers with its own name.
struct GatedTool {
    name: &'static str,
    started: Arc<Notify>,
    release: Arc<Notify>,
    finished: Arc<Mutex<Vec<&'static str>>>,
}

impl GatedTool {
    fn new(name: &'static str) -> Self {
        Self { name, started: Arc::default(), release: Arc::default(), finished: Arc::default() }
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
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        self.started.notify_one();
        self.release.notified().await;
        self.finished.lock().push(self.name);
        Ok(json!({ "from": self.name }))
    }
}

/// Runs `agent` for one user turn and returns its events as a stream.
async fn agent_events(
    agent: RealtimeAgent,
) -> Pin<Box<dyn Stream<Item = adk_core::Result<Event>> + Send>> {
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
        .build()
        .unwrap();
    Box::pin(runner.run_str("ana", "s1", Content::new("user").with_text("go")).await.unwrap())
}

fn response_ids(event: &Event) -> Vec<String> {
    event
        .llm_response
        .content
        .iter()
        .flat_map(|content| &content.parts)
        .filter_map(|part| match part {
            Part::FunctionResponse { id, .. } => id.clone(),
            _ => None,
        })
        .collect()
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
    let (first, second) = (Arc::new(GatedTool::new("first")), Arc::new(GatedTool::new("second")));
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
            second.started.notified().await;
            second.release.notify_one();
            tokio::time::sleep(Duration::from_millis(20)).await;
            first.release.notify_one();
        }
    });

    let events: Vec<_> = tokio::time::timeout(STALL, agent_events(agent).await.collect::<Vec<_>>())
        .await
        .expect("the second call waited for the first");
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

/// Counts how many of its calls run at once.
#[derive(Clone, Default)]
struct Crowd {
    /// Those running now, and the most there were.
    running: Arc<Mutex<(usize, usize)>>,
}

impl Crowd {
    async fn call(&self) -> Value {
        {
            let mut running = self.running.lock();
            running.0 += 1;
            running.1 = running.1.max(running.0);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.running.lock().0 -= 1;
        json!({})
    }

    fn most(&self) -> usize {
        self.running.lock().1
    }
}

#[async_trait]
impl Tool for Crowd {
    fn name(&self) -> &str {
        "crowd"
    }
    fn description(&self) -> &str {
        "counts itself"
    }
    async fn execute(&self, _ctx: Arc<dyn ToolContext>, _args: Value) -> adk_core::Result<Value> {
        Ok(self.call().await)
    }
}

#[async_trait]
impl ToolHandler for Crowd {
    async fn execute(&self, _call: &ToolCall) -> RtResult<Value> {
        Ok(self.call().await)
    }
}

/// One call delivered twice, beside another one.
fn redelivered() -> [ServerEvent; 3] {
    [call("c1", "crowd"), call("c1", "crowd"), call("c2", "crowd")]
}

/// A call the provider delivers again while its tool runs waits for that run, so the action
/// ledger can answer it. Another call runs beside it.
#[tokio::test]
async fn a_redelivered_call_waits_for_the_first_on_the_agent() {
    let provider = Provider::new(vec![redelivered().into(), vec![said("done")]]);
    let crowd = Crowd::default();
    let agent = RealtimeAgent::builder("voice")
        .model(Arc::new(ProviderModel(provider.clone())))
        .tool(Arc::new(crowd.clone()))
        .build()
        .unwrap();
    let events = within("the run", agent_events(agent).await.collect::<Vec<_>>()).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(crowd.most(), 2, "c1 and c2, but never c1 twice");
}

#[tokio::test]
async fn a_redelivered_call_waits_for_the_first_on_the_runner() {
    let provider = Provider::new(vec![vec![said("done")]]);
    let crowd = Crowd::default();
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
    assert_eq!(crowd.most(), 2, "c1 and c2, but never c1 twice");
}

#[cfg(feature = "integration")]
mod integrated {
    use super::*;
    use adk_realtime::integration::{IntegratedRealtimeRunner, IntegratedRealtimeRunnerBuilder};
    use adk_realtime::runner::RunnerConfig;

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
        let crowd = Crowd::default();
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
        assert_eq!(crowd.most(), 2);
        assert_eq!(provider.outputs.lock().len(), 6);
        assert_eq!(provider.responses_requested(), 1);
    }

    #[tokio::test]
    async fn a_redelivered_call_waits_for_the_first() {
        let provider = Provider::new(vec![vec![said("done")]]);
        let crowd = Crowd::default();
        let runner = runner(&provider, vec![Arc::new(crowd.clone())], |builder| builder).await;
        provider.emit(created());
        redelivered().into_iter().for_each(|event| provider.emit(event));
        provider.emit(done());
        within("the calls", async { while runner.next_event().await.is_some() {} }).await;
        assert_eq!(crowd.most(), 2, "c1 and c2, but never c1 twice");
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
