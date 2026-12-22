//! Realtime session recovery (#1623).
//!
//! Without a recovery policy a lost transport ends the run and nothing reconnects; the first
//! test holds that contract with the `recovery` feature on or off. The rest, behind the
//! feature, drive a `RecoverySupervisor` over a scripted transport whose every session can
//! end, fail or hang on cue.

// The transport's waits, failures and write log serve the feature-gated tests.
#![cfg_attr(not(feature = "recovery"), allow(dead_code))]

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use adk_realtime::audio::{AudioChunk, AudioFormat};
use adk_realtime::runner::EventHandler;
use adk_realtime::session::ContextMutationOutcome;
use adk_realtime::{
    BoxedSession, ClientEvent, DisconnectReason, RealtimeConfig, RealtimeError, RealtimeModel,
    RealtimeRunner, RealtimeSession, Result, ServerEvent, ToolResponse,
};
use async_trait::async_trait;
use futures::Stream;
use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::watch;

/// One step of a scripted session.
#[derive(Clone)]
enum Step {
    /// Delivers the event.
    Event(Box<ServerEvent>),
    /// Waits for the next text the client sends.
    WaitText,
    /// Waits for the next tool output or tool response the client sends.
    WaitToolOutput,
    /// Ends the stream; `Some(code)` is the close frame, `None` a dropped transport.
    Eof(Option<u16>),
    /// Returns the error and loses the transport.
    Fail(fn() -> RealtimeError),
    /// Waits until the session is closed.
    Hang,
}

impl Step {
    // Boxed so one large event does not size every scripted step.
    fn event(event: ServerEvent) -> Self {
        Self::Event(Box::new(event))
    }
}

/// What one connect does.
enum Connect {
    Session { id: &'static str, steps: Vec<Step> },
    Fail(fn() -> RealtimeError),
}

/// A write a client made, by the session it reached.
#[derive(Debug, Clone, PartialEq)]
enum Write {
    Text(String),
    Output { call_id: String, output: Value },
    CreateResponse,
    Close,
}

type Log = Arc<Mutex<Vec<(String, Write)>>>;

struct ScriptModel {
    connects: Mutex<VecDeque<Connect>>,
    count: AtomicUsize,
    log: Log,
    close_delay: Duration,
}

impl ScriptModel {
    fn new(connects: Vec<Connect>) -> Arc<Self> {
        Self::with_close_delay(connects, Duration::ZERO)
    }

    fn with_close_delay(connects: Vec<Connect>, close_delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            connects: Mutex::new(connects.into()),
            count: AtomicUsize::new(0),
            log: Log::default(),
            close_delay,
        })
    }

    fn connects(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    fn writes(&self) -> Vec<(String, Write)> {
        self.log.lock().clone()
    }

    fn outputs(&self) -> Vec<(String, String, Value)> {
        self.writes()
            .into_iter()
            .filter_map(|(session, write)| match write {
                Write::Output { call_id, output } => Some((session, call_id, output)),
                Write::Text(_) | Write::CreateResponse | Write::Close => None,
            })
            .collect()
    }
}

#[async_trait]
impl RealtimeModel for ScriptModel {
    fn provider(&self) -> &str {
        "script"
    }

    fn model_id(&self) -> &str {
        "gpt-realtime"
    }

    fn supported_input_formats(&self) -> Vec<AudioFormat> {
        Vec::new()
    }

    fn supported_output_formats(&self) -> Vec<AudioFormat> {
        Vec::new()
    }

    fn available_voices(&self) -> Vec<&str> {
        Vec::new()
    }

    async fn connect(&self, _config: RealtimeConfig) -> Result<BoxedSession> {
        self.count.fetch_add(1, Ordering::SeqCst);
        let next = self.connects.lock().pop_front();
        match next {
            Some(Connect::Session { id, steps }) => Ok(Box::new(ScriptSession {
                id: id.to_string(),
                steps: Mutex::new(steps.into()),
                connected: AtomicBool::new(true),
                reason: Mutex::new(None),
                texts: watch::Sender::new(0),
                outputs: watch::Sender::new(0),
                consumed: Mutex::new((0, 0)),
                closed: watch::Sender::new(false),
                log: Arc::clone(&self.log),
                close_delay: self.close_delay,
            })),
            Some(Connect::Fail(error)) => Err(error()),
            None => Err(RealtimeError::connection("no session scripted")),
        }
    }
}

/// A scripted session. Reading is cancel-safe: a step is consumed only once it completes.
struct ScriptSession {
    id: String,
    steps: Mutex<VecDeque<Step>>,
    connected: AtomicBool,
    reason: Mutex<Option<DisconnectReason>>,
    texts: watch::Sender<usize>,
    outputs: watch::Sender<usize>,
    /// Texts and outputs the script has waited for.
    consumed: Mutex<(usize, usize)>,
    closed: watch::Sender<bool>,
    log: Log,
    close_delay: Duration,
}

impl ScriptSession {
    fn record(&self, write: Write) {
        self.log.lock().push((self.id.clone(), write));
    }

    async fn until_closed(&self) {
        let mut closed = self.closed.subscribe();
        let _ = closed.wait_for(|closed| *closed).await;
    }

    fn output(&self, response: ToolResponse) {
        self.record(Write::Output { call_id: response.call_id, output: response.output });
        self.outputs.send_modify(|count| *count += 1);
    }
}

#[async_trait]
impl RealtimeSession for ScriptSession {
    fn session_id(&self) -> &str {
        &self.id
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn disconnect_reason(&self) -> Option<DisconnectReason> {
        self.reason.lock().clone()
    }

    async fn send_audio(&self, _audio: &AudioChunk) -> Result<()> {
        Ok(())
    }

    async fn send_audio_base64(&self, _audio_base64: &str) -> Result<()> {
        Ok(())
    }

    async fn send_text(&self, text: &str) -> Result<()> {
        self.record(Write::Text(text.to_string()));
        self.texts.send_modify(|count| *count += 1);
        Ok(())
    }

    async fn send_tool_response(&self, response: ToolResponse) -> Result<()> {
        self.output(response);
        Ok(())
    }

    async fn send_tool_output(&self, response: ToolResponse) -> Result<()> {
        self.output(response);
        Ok(())
    }

    async fn commit_audio(&self) -> Result<()> {
        Ok(())
    }

    async fn clear_audio(&self) -> Result<()> {
        Ok(())
    }

    async fn create_response(&self) -> Result<()> {
        self.record(Write::CreateResponse);
        Ok(())
    }

    async fn interrupt(&self) -> Result<()> {
        Ok(())
    }

    async fn send_event(&self, _event: ClientEvent) -> Result<()> {
        Ok(())
    }

    async fn next_event(&self) -> Option<Result<ServerEvent>> {
        loop {
            let step = self.steps.lock().front().cloned();
            match step {
                Some(Step::Event(event)) => {
                    self.steps.lock().pop_front();
                    return Some(Ok(*event));
                }
                Some(Step::WaitText) => {
                    let wanted = self.consumed.lock().0 + 1;
                    let mut texts = self.texts.subscribe();
                    tokio::select! {
                        _ = texts.wait_for(|count| *count >= wanted) => {}
                        () = self.until_closed() => return None,
                    }
                    self.consumed.lock().0 = wanted;
                    self.steps.lock().pop_front();
                }
                Some(Step::WaitToolOutput) => {
                    let wanted = self.consumed.lock().1 + 1;
                    let mut outputs = self.outputs.subscribe();
                    tokio::select! {
                        _ = outputs.wait_for(|count| *count >= wanted) => {}
                        () = self.until_closed() => return None,
                    }
                    self.consumed.lock().1 = wanted;
                    self.steps.lock().pop_front();
                }
                Some(Step::Eof(code)) => {
                    self.steps.lock().clear();
                    self.connected.store(false, Ordering::SeqCst);
                    *self.reason.lock() = code
                        .map(|code| DisconnectReason { code: Some(code), reason: String::new() });
                    return None;
                }
                Some(Step::Fail(error)) => {
                    self.steps.lock().pop_front();
                    self.connected.store(false, Ordering::SeqCst);
                    return Some(Err(error()));
                }
                Some(Step::Hang) | None => {
                    self.until_closed().await;
                    return None;
                }
            }
        }
    }

    fn events(&self) -> std::pin::Pin<Box<dyn Stream<Item = Result<ServerEvent>> + Send + '_>> {
        Box::pin(async_stream::stream! {
            while let Some(event) = self.next_event().await {
                yield event;
            }
        })
    }

    async fn close(&self) -> Result<()> {
        self.record(Write::Close);
        self.connected.store(false, Ordering::SeqCst);
        self.closed.send_replace(true);
        tokio::time::sleep(self.close_delay).await;
        Ok(())
    }

    async fn mutate_context(&self, _config: RealtimeConfig) -> Result<ContextMutationOutcome> {
        Ok(ContextMutationOutcome::Applied)
    }
}

fn transcript(text: &str) -> ServerEvent {
    ServerEvent::TranscriptDelta {
        event_id: format!("evt-{text}"),
        response_id: "resp".to_string(),
        item_id: "item".to_string(),
        output_index: 0,
        content_index: 0,
        delta: text.to_string(),
    }
}

type OnTranscript = Box<dyn Fn(&str) + Send + Sync>;

/// Counts what a runner reports.
#[derive(Default)]
struct Seen {
    transcripts: Mutex<Vec<String>>,
    disconnects: AtomicUsize,
    on_transcript: Option<OnTranscript>,
}

#[async_trait]
impl EventHandler for Seen {
    async fn on_transcript(&self, transcript: &str, _item_id: &str) -> Result<()> {
        self.transcripts.lock().push(transcript.to_string());
        if let Some(react) = &self.on_transcript {
            react(transcript);
        }
        Ok(())
    }

    async fn on_disconnect(&self) -> Result<()> {
        self.disconnects.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

async fn run(runner: &RealtimeRunner) -> Result<()> {
    runner.connect().await?;
    tokio::time::timeout(Duration::from_secs(10), runner.run()).await.expect("the run ends")
}

/// The default contract, whatever features are compiled: a lost transport ends the run with
/// `on_disconnect`, `run` returns `Ok`, and nothing reconnects although another session is
/// scripted. A change that recovers by default fails here.
#[tokio::test]
async fn without_a_policy_a_lost_transport_ends_the_run_and_nothing_reconnects() {
    let model = ScriptModel::new(vec![
        Connect::Session {
            id: "s1",
            steps: vec![Step::event(transcript("Hello")), Step::Eof(None)],
        },
        Connect::Session { id: "s2", steps: vec![Step::event(transcript("again")), Step::Hang] },
    ]);
    let seen = Arc::new(Seen::default());
    let runner = RealtimeRunner::builder()
        .model(model.clone())
        .event_handler_arc(seen.clone())
        .build()
        .unwrap();
    #[cfg(feature = "recovery")]
    assert!(runner.recovery().is_none(), "no recovery without a policy");

    run(&runner).await.unwrap();

    assert_eq!(model.connects(), 1, "nothing reconnects");
    assert_eq!(seen.disconnects.load(Ordering::SeqCst), 1);
    assert_eq!(*seen.transcripts.lock(), vec!["Hello".to_string()]);
    assert_eq!(runner.session_id().await.as_deref(), Some("s1"));
}

#[cfg(feature = "recovery")]
mod recovery {
    use adk_core::{
        ApprovalScope, ApprovalStore, DeclarativePolicy, GovernanceControl, InMemoryApprovalStore,
        InMemorySpendLedger, LlmSpendEstimate, PolicyDecision, RunConfig, SpendKey, SpendLedger,
        SpendLimits, SpendPeriod, ToolPolicy, ToolPolicyRequest,
    };
    use adk_realtime::config::ToolDefinition;
    use adk_realtime::recovery::{
        Attachment, GenerationPhase, RealtimeRecovery, RecoveryContext, RecoveryDecision,
        RecoveryOutcome, RecoveryPolicy, RecoverySignal, RecoverySupervisor, SessionEnd,
    };
    use adk_realtime::runner::ToolHandler;
    use adk_realtime::{BoxedModel, ToolCall};
    use serde_json::json;

    use super::*;

    /// Reconnects the same model. A normal close (1000) and any error but a connection error
    /// are terminal, unless `recover_everything`; `goAway` asks for a rotation.
    #[derive(Debug, Default)]
    struct Reconnect {
        preserves: bool,
        recover_everything: bool,
    }

    #[async_trait]
    impl RealtimeRecovery for Reconnect {
        fn classify(&self, end: &SessionEnd<'_>) -> RecoveryDecision {
            if self.recover_everything {
                return RecoveryDecision::Recover;
            }
            match end {
                SessionEnd::Closed { reason }
                    if reason.and_then(|reason| reason.code) == Some(1000) =>
                {
                    RecoveryDecision::Terminal
                }
                SessionEnd::Closed { .. }
                | SessionEnd::Error(RealtimeError::ConnectionError(_)) => RecoveryDecision::Recover,
                _ => RecoveryDecision::Terminal,
            }
        }

        fn observe(&self, event: &ServerEvent) -> Option<RecoverySignal> {
            match event {
                ServerEvent::SessionUpdated { session, .. } if session.get("goAway").is_some() => {
                    Some(RecoverySignal::RotationRequested { time_left: None })
                }
                _ => None,
            }
        }

        fn preserves_in_flight_calls(&self) -> bool {
            self.preserves
        }

        async fn recover(&self, context: &RecoveryContext<'_>) -> Result<Attachment> {
            let (Some(model), Some(config)) = (context.model(), context.config()) else {
                return Err(RealtimeError::config("model-backed sessions only"));
            };
            Ok(Attachment::new(model.connect(config.clone()).await?))
        }
    }

    fn policy() -> RecoveryPolicy {
        RecoveryPolicy::new()
            .with_backoff(Duration::from_millis(1), Duration::from_millis(5))
            .with_close_timeout(Duration::from_millis(500))
    }

    fn go_away() -> ServerEvent {
        ServerEvent::SessionUpdated {
            event_id: "go-away".into(),
            session: json!({"goAway": {"timeLeft": "30s"}}),
        }
    }

    fn response_created() -> ServerEvent {
        ServerEvent::ResponseCreated { event_id: "created".into(), response: json!({"id": "r"}) }
    }

    fn response_done() -> ServerEvent {
        ServerEvent::ResponseDone {
            event_id: "done".into(),
            response: json!({ "response": { "usage": {
                "input_tokens": 10, "output_tokens": 10, "total_tokens": 20,
                "input_token_details": { "text_tokens": 10, "audio_tokens": 0, "cached_tokens": 0 },
                "output_token_details": { "text_tokens": 0, "audio_tokens": 10 }
            } } }),
        }
    }

    fn call(call_id: &str, name: &str) -> ServerEvent {
        ServerEvent::FunctionCallDone {
            event_id: format!("evt-{call_id}"),
            response_id: "resp".into(),
            item_id: format!("item-{call_id}"),
            output_index: 0,
            call_id: call_id.into(),
            name: name.into(),
            arguments: "{}".into(),
        }
    }

    fn runner(model: &Arc<ScriptModel>, hook: Reconnect, seen: &Arc<Seen>) -> RealtimeRunner {
        RealtimeRunner::builder()
            .model(model.clone())
            .event_handler_arc(seen.clone())
            .recovery(policy(), Arc::new(hook))
            .build()
            .unwrap()
    }

    async fn supervise(
        model: &Arc<ScriptModel>,
        hook: Reconnect,
        policy: RecoveryPolicy,
    ) -> RecoverySupervisor {
        RecoverySupervisor::connect(
            model.clone() as BoxedModel,
            RealtimeConfig::default(),
            Arc::new(hook),
            policy,
        )
        .await
        .unwrap()
    }

    async fn eventually(what: &str, condition: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// A slow tool that counts its runs.
    struct Slow {
        runs: Arc<AtomicUsize>,
        delay: Duration,
    }

    #[async_trait]
    impl ToolHandler for Slow {
        async fn execute(&self, _call: &ToolCall) -> Result<Value> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            Ok(json!({"ok": true}))
        }
    }

    /// Allows every call and counts the decisions.
    #[derive(Debug, Default)]
    struct Counting(AtomicUsize);

    #[async_trait]
    impl ToolPolicy for Counting {
        async fn evaluate(&self, _request: &ToolPolicyRequest) -> PolicyDecision {
            self.0.fetch_add(1, Ordering::SeqCst);
            PolicyDecision::Allow
        }
    }

    /// A transport lost mid-call is recovered once: the conversation continues on the next
    /// generation, a write made after it reaches that generation, the runner keeps one session
    /// ID, and `on_disconnect` runs only when the session finally ends.
    #[tokio::test]
    async fn a_lost_transport_recovers_once_and_the_conversation_continues() {
        let model = ScriptModel::new(vec![
            Connect::Session {
                id: "s1",
                steps: vec![Step::event(transcript("Hello, ")), Step::Eof(None)],
            },
            Connect::Session {
                id: "s2",
                steps: vec![
                    Step::event(transcript("how can I help?")),
                    Step::WaitText,
                    Step::event(transcript(" Booked.")),
                    Step::Eof(Some(1000)),
                ],
            },
        ]);
        let seen = Arc::new(Seen::default());
        let runner = Arc::new(runner(&model, Reconnect::default(), &seen));
        runner.connect().await.unwrap();
        let running = tokio::spawn({
            let runner = Arc::clone(&runner);
            async move { runner.run().await }
        });
        eventually("the second generation's greeting", || seen.transcripts.lock().len() == 2).await;
        runner.send_text("Book it").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), running).await.unwrap().unwrap().unwrap();

        assert_eq!(model.connects(), 2);
        assert_eq!(seen.transcripts.lock().concat(), "Hello, how can I help? Booked.");
        assert_eq!(seen.disconnects.load(Ordering::SeqCst), 1);
        assert!(model.writes().contains(&("s2".to_string(), Write::Text("Book it".into()))));
        assert_eq!(runner.session_id().await.as_deref(), Some("s1"), "one session ID");
        let status = runner.recovery().unwrap().status().unwrap();
        assert_eq!(
            (status.generation, status.recoveries, status.outcome),
            (2, 1, Some(RecoveryOutcome::Terminal))
        );
    }

    /// A provider's `goAway` rotates the idle session to a new generation: the old one is
    /// let go of first, nothing is lost between them, and a rotation is not a recovery.
    #[tokio::test]
    async fn a_planned_rotation_opens_the_next_generation() {
        let model = ScriptModel::new(vec![
            Connect::Session {
                id: "s1",
                steps: vec![
                    Step::event(response_created()),
                    Step::event(transcript("one ")),
                    Step::event(response_done()),
                    Step::event(go_away()),
                    Step::Hang,
                ],
            },
            Connect::Session {
                id: "s2",
                steps: vec![Step::event(transcript("two")), Step::Eof(Some(1000))],
            },
        ]);
        let supervisor = supervise(&model, Reconnect::default(), policy()).await;
        let mut said = String::new();
        let read = async {
            while let Some(event) = supervisor.next_event().await {
                if let ServerEvent::TranscriptDelta { delta, .. } = event.unwrap() {
                    said.push_str(&delta);
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), read).await.unwrap();

        assert_eq!(said, "one two");
        assert_eq!(model.connects(), 2);
        assert!(
            model.writes().contains(&("s1".to_string(), Write::Close)),
            "the old generation is closed"
        );
        let status = supervisor.status();
        assert_eq!(
            (status.generation, status.recoveries, status.outcome),
            (2, 0, Some(RecoveryOutcome::Terminal))
        );
    }

    /// A rotation requested while a tool call is in flight waits for its output: the output
    /// reaches the generation that issued the call, and only then is that generation closed.
    #[tokio::test]
    async fn a_rotation_waits_for_a_call_in_flight() {
        let model = ScriptModel::new(vec![
            Connect::Session {
                id: "s1",
                steps: vec![
                    Step::event(response_created()),
                    Step::event(call("c1", "lookup")),
                    Step::event(response_done()),
                    Step::event(go_away()),
                    Step::WaitToolOutput,
                    Step::Hang,
                ],
            },
            Connect::Session {
                id: "s2",
                steps: vec![Step::event(transcript("after")), Step::Eof(Some(1000))],
            },
        ]);
        let runs = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Seen::default());
        let runner = RealtimeRunner::builder()
            .model(model.clone())
            .event_handler_arc(seen.clone())
            .tool(
                ToolDefinition::new("lookup"),
                Slow { runs: Arc::clone(&runs), delay: Duration::from_millis(150) },
            )
            .recovery(policy(), Arc::new(Reconnect::default()))
            .build()
            .unwrap();
        run(&runner).await.unwrap();

        assert_eq!(runs.load(Ordering::SeqCst), 1);
        let writes = model.writes();
        let output = writes
            .iter()
            .position(|(session, write)| {
                session == "s1" && matches!(write, Write::Output { call_id, .. } if call_id == "c1")
            })
            .expect("the output reaches the generation that issued the call");
        let closed = writes
            .iter()
            .position(|(session, write)| session == "s1" && *write == Write::Close)
            .expect("the old generation is closed");
        assert!(output < closed, "{writes:?}");
        assert_eq!(*seen.transcripts.lock(), vec!["after".to_string()]);
        assert_eq!(model.connects(), 2);
    }

    /// A close that races the stream's end is a graceful end: the reader's EOF, which the
    /// hook would recover, does not reconnect.
    #[tokio::test]
    async fn a_graceful_end_racing_a_reader_eof_is_not_recovered() {
        let model = ScriptModel::with_close_delay(
            vec![
                Connect::Session {
                    id: "s1",
                    steps: vec![Step::event(transcript("hi")), Step::Hang],
                },
                Connect::Session { id: "s2", steps: vec![Step::Hang] },
            ],
            Duration::from_millis(100),
        );
        let supervisor = Arc::new(supervise(&model, Reconnect::default(), policy()).await);
        assert!(supervisor.next_event().await.unwrap().is_ok());
        let reader = tokio::spawn({
            let supervisor = Arc::clone(&supervisor);
            async move { supervisor.next_event().await.map(|event| event.is_ok()) }
        });
        tokio::task::yield_now().await;
        // The close ends the stream first, then takes 100 ms to return.
        supervisor.close().await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), reader).await.unwrap().unwrap(),
            None
        );
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(model.connects(), 1, "the EOF during the close is not recovered");
        let status = supervisor.status();
        assert_eq!(
            (status.phase, status.outcome),
            (GenerationPhase::GracefulEnded, Some(RecoveryOutcome::Closed))
        );
        assert!(!supervisor.is_connected());
    }

    /// The other order: the stream ends first and a close during the backoff stops recovery
    /// before any attempt.
    #[tokio::test]
    async fn a_close_during_the_backoff_stops_recovery() {
        let model = ScriptModel::new(vec![
            Connect::Session { id: "s1", steps: vec![Step::Eof(None)] },
            Connect::Session { id: "s2", steps: vec![Step::Hang] },
        ]);
        let slow = policy().with_backoff(Duration::from_millis(200), Duration::from_millis(200));
        let supervisor = Arc::new(supervise(&model, Reconnect::default(), slow).await);
        let reader = tokio::spawn({
            let supervisor = Arc::clone(&supervisor);
            async move { supervisor.next_event().await.map(|event| event.is_ok()) }
        });
        eventually("the recovery to start", || supervisor.status().recovering).await;
        supervisor.close().await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), reader).await.unwrap().unwrap(),
            None
        );
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert_eq!(model.connects(), 1, "no attempt after the close");
        assert_eq!(supervisor.status().outcome, Some(RecoveryOutcome::Closed));
    }

    /// A fatal provider error is not retried and reaches the caller unchanged, whether the
    /// stream returns it or a recovery attempt does.
    #[tokio::test]
    async fn a_fatal_terminal_error_is_surfaced_unchanged_and_not_retried() {
        fn expired() -> RealtimeError {
            RealtimeError::server("interaction_expired", "the interaction expired")
        }
        let is_expired = |result: &Result<()>| matches!(result, Err(RealtimeError::ServerError { code, .. }) if code == "interaction_expired");

        // From the stream.
        let model = ScriptModel::new(vec![
            Connect::Session { id: "s1", steps: vec![Step::Fail(expired), Step::Eof(None)] },
            Connect::Session { id: "s2", steps: vec![Step::Hang] },
        ]);
        let seen = Arc::new(Seen::default());
        let result = run(&runner(&model, Reconnect::default(), &seen)).await;
        assert!(is_expired(&result), "{result:?}");
        assert_eq!(model.connects(), 1);

        // From a recovery attempt.
        let model = ScriptModel::new(vec![
            Connect::Session { id: "s1", steps: vec![Step::Eof(None)] },
            Connect::Fail(expired),
            Connect::Session { id: "s3", steps: vec![Step::Hang] },
        ]);
        let runner = runner(&model, Reconnect::default(), &seen);
        let result = run(&runner).await;
        assert!(is_expired(&result), "{result:?}");
        assert_eq!(model.connects(), 2, "the terminal attempt is the last");
        assert_eq!(
            runner.recovery().unwrap().status().unwrap().outcome,
            Some(RecoveryOutcome::Terminal)
        );
    }

    /// Attempts stop at the policy's bound, and the stream ends as it would have without
    /// recovery.
    #[tokio::test]
    async fn retries_stop_at_the_bound() {
        fn refused() -> RealtimeError {
            RealtimeError::connection("connection refused")
        }
        let model = ScriptModel::new(vec![
            Connect::Session { id: "s1", steps: vec![Step::Eof(None)] },
            Connect::Fail(refused),
            Connect::Fail(refused),
            Connect::Fail(refused),
            Connect::Session { id: "s5", steps: vec![Step::Hang] },
        ]);
        let seen = Arc::new(Seen::default());
        let runner = runner(&model, Reconnect::default(), &seen);
        run(&runner).await.unwrap();

        assert_eq!(model.connects(), 1 + 3, "the first connection and three attempts");
        assert_eq!(seen.disconnects.load(Ordering::SeqCst), 1);
        let status = runner.recovery().unwrap().status().unwrap();
        assert_eq!((status.outcome, status.recoveries), (Some(RecoveryOutcome::Exhausted), 0));
    }

    /// A call in flight across a reconnect keeps its call ID, is authorized once and runs
    /// once: the replay the next generation sends is suppressed, and the output reaches that
    /// generation under the original ID.
    #[tokio::test]
    async fn an_in_flight_call_keeps_its_id_and_runs_once() {
        let model = ScriptModel::new(vec![
            Connect::Session {
                id: "s1",
                steps: vec![
                    Step::event(response_created()),
                    Step::event(call("c1", "lookup")),
                    Step::Eof(None),
                ],
            },
            Connect::Session {
                id: "s2",
                steps: vec![
                    Step::event(call("c1", "lookup")),
                    Step::WaitToolOutput,
                    Step::event(transcript("done")),
                    Step::Eof(Some(1000)),
                ],
            },
        ]);
        let runs = Arc::new(AtomicUsize::new(0));
        let decisions = Arc::new(Counting::default());
        let seen = Arc::new(Seen::default());
        let runner = RealtimeRunner::builder()
            .model(model.clone())
            .event_handler_arc(seen.clone())
            .tool(
                ToolDefinition::new("lookup"),
                Slow { runs: Arc::clone(&runs), delay: Duration::from_millis(200) },
            )
            .tool_governance(
                RunConfig::builder().tool_policy(decisions.clone()).build(),
                ApprovalScope::new("voice", "ana", "s1"),
            )
            .recovery(policy(), Arc::new(Reconnect { preserves: true, ..Reconnect::default() }))
            .build()
            .unwrap();
        run(&runner).await.unwrap();

        assert_eq!(runs.load(Ordering::SeqCst), 1, "the call runs once");
        assert_eq!(decisions.0.load(Ordering::SeqCst), 1, "the call is authorized once");
        assert_eq!(
            model.outputs(),
            vec![("s2".to_string(), "c1".to_string(), json!({"ok": true}))],
            "one output, under the original call ID, to the generation that took over"
        );
        assert_eq!(*seen.transcripts.lock(), vec!["done".to_string()]);
    }

    /// A tool that finishes while the session reconnects has its result delivered to the
    /// session that takes over, which is then asked for the answer. The lost session's
    /// response, still active when it was lost, does not hold the request back.
    #[tokio::test]
    async fn a_result_during_the_reconnect_is_answered_by_the_session_that_takes_over() {
        let connected = |id: &str| ServerEvent::SessionCreated {
            event_id: "session".into(),
            session: json!({ "id": id }),
        };
        let model = ScriptModel::new(vec![
            Connect::Session {
                id: "s1",
                steps: vec![
                    Step::event(connected("s1")),
                    Step::event(response_created()),
                    Step::event(call("c1", "lookup")),
                    Step::Eof(None),
                ],
            },
            Connect::Fail(|| RealtimeError::connection("connection refused")),
            Connect::Session {
                id: "s2",
                steps: vec![
                    Step::event(connected("s2")),
                    Step::WaitToolOutput,
                    Step::event(transcript("done")),
                    Step::Hang,
                ],
            },
        ]);
        let seen = Arc::new(Seen::default());
        let slow_backoff =
            policy().with_backoff(Duration::from_millis(400), Duration::from_millis(400));
        let runner = Arc::new(
            RealtimeRunner::builder()
                .model(model.clone())
                .event_handler_arc(seen.clone())
                .tool(
                    ToolDefinition::new("lookup"),
                    Slow { runs: Arc::default(), delay: Duration::from_millis(20) },
                )
                .recovery(
                    slow_backoff,
                    Arc::new(Reconnect { preserves: true, ..Reconnect::default() }),
                )
                .build()
                .unwrap(),
        );
        runner.connect().await.unwrap();
        let running = tokio::spawn({
            let runner = Arc::clone(&runner);
            async move { runner.run().await }
        });
        let asked = ("s2".to_string(), Write::CreateResponse);
        eventually("the request for the answer", || model.writes().contains(&asked)).await;
        eventually("the answer", || !seen.transcripts.lock().is_empty()).await;
        running.abort();
        assert_eq!(
            model.outputs(),
            vec![("s2".to_string(), "c1".to_string(), json!({"ok": true}))]
        );
    }

    /// A call held for approval stays held across a reconnect: the replay is answered with
    /// the held answer, no second approval request is recorded, and the tool never runs.
    #[tokio::test]
    async fn a_held_call_stays_held_across_a_reconnect() {
        let model = ScriptModel::new(vec![
            Connect::Session {
                id: "s1",
                steps: vec![
                    Step::event(response_created()),
                    Step::event(call("c1", "pay")),
                    Step::event(response_done()),
                    Step::WaitToolOutput,
                    Step::Eof(None),
                ],
            },
            Connect::Session {
                id: "s2",
                steps: vec![
                    Step::event(call("c1", "pay")),
                    Step::WaitToolOutput,
                    Step::Eof(Some(1000)),
                ],
            },
        ]);
        let runs = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(InMemoryApprovalStore::new());
        let scope = ApprovalScope::new("voice", "ana", "s1");
        let config = RunConfig::builder()
            .tool_policy(Arc::new(
                DeclarativePolicy::builder()
                    .require_approval("pay", "payments need a person")
                    .build(),
            ))
            .approval_store(store.clone())
            .build();
        let seen = Arc::new(Seen::default());
        let runner = RealtimeRunner::builder()
            .model(model.clone())
            .event_handler_arc(seen.clone())
            .tool(
                ToolDefinition::new("pay"),
                Slow { runs: Arc::clone(&runs), delay: Duration::ZERO },
            )
            .tool_governance(config, scope.clone())
            .recovery(policy(), Arc::new(Reconnect::default()))
            .build()
            .unwrap();
        run(&runner).await.unwrap();

        assert_eq!(runs.load(Ordering::SeqCst), 0, "a held call never runs");
        assert_eq!(store.pending(&scope).await.unwrap().len(), 1, "held once");
        let outputs = model.outputs();
        let [(first, first_id, held), (second, second_id, answered)] = outputs.as_slice() else {
            panic!("the held answer, then the same answer to the replay: {outputs:?}");
        };
        assert_eq!((first.as_str(), first_id.as_str()), ("s1", "c1"));
        assert_eq!((second.as_str(), second_id.as_str()), ("s2", "c1"));
        assert_eq!(held, answered);
        assert_eq!(model.connects(), 2);
    }

    /// The spend cap carries over: the runner's meter sits above the supervisor, so a
    /// reconnect gets no fresh budget, and the refusal ends the session unrecovered.
    #[tokio::test]
    async fn the_spend_cap_carries_over_a_reconnect() {
        let model = ScriptModel::new(vec![
            Connect::Session {
                id: "s1",
                steps: vec![
                    Step::event(response_created()),
                    Step::event(response_done()),
                    Step::Eof(None),
                ],
            },
            Connect::Session {
                id: "s2",
                steps: vec![
                    Step::event(response_created()),
                    Step::event(response_done()),
                    Step::event(response_created()),
                    Step::event(response_done()),
                    Step::Eof(Some(1000)),
                ],
            },
            Connect::Session { id: "s3", steps: vec![Step::Hang] },
        ]);
        // Two responses fit under the cap; a budget per generation would fit all three.
        let ledger = Arc::new(InMemorySpendLedger::new(
            SpendLimits::new().limit(SpendKey::org("voice"), 15_000),
        ));
        let config = RunConfig::builder()
            .spend_ledger(ledger.clone())
            .llm_spend_estimate(LlmSpendEstimate::per_call(7_000))
            .build();
        let seen = Arc::new(Seen::default());
        let runner = RealtimeRunner::builder()
            .model(model.clone())
            .event_handler_arc(seen.clone())
            .tool_governance(config, ApprovalScope::new("voice", "ana", "s1"))
            .recovery(policy(), Arc::new(Reconnect::default()))
            .build()
            .unwrap();
        let result = run(&runner).await;

        assert!(matches!(result, Err(RealtimeError::SpendRefused(_))), "{result:?}");
        assert_eq!(ledger.spent(&SpendKey::org("voice"), SpendPeriod::Day).await.unwrap(), 14_000);
        assert_eq!(model.connects(), 2, "the refusal is not recovered");
    }

    /// A refusal the session itself returns is never recovered, even by a hook that would
    /// recover everything, and the generation's end after it is not recovered either.
    #[tokio::test]
    async fn a_spend_refusal_from_the_session_is_never_recovered() {
        fn refused() -> RealtimeError {
            RealtimeError::SpendRefused("the session's cap is reached".into())
        }
        let model = ScriptModel::new(vec![
            Connect::Session { id: "s1", steps: vec![Step::Fail(refused), Step::Eof(None)] },
            Connect::Session { id: "s2", steps: vec![Step::Hang] },
        ]);
        let hook = Reconnect { recover_everything: true, ..Reconnect::default() };
        let supervisor = supervise(&model, hook, policy()).await;
        let first = supervisor.next_event().await;
        assert!(matches!(first, Some(Err(RealtimeError::SpendRefused(_)))), "{first:?}");
        assert!(supervisor.next_event().await.is_none());
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(model.connects(), 1);
        assert_eq!(supervisor.status().outcome, Some(RecoveryOutcome::Terminal));
    }

    /// A frozen kill switch stops recovery: frozen before the loss, no attempt is made.
    #[tokio::test]
    async fn a_governance_freeze_stops_recovery() {
        let model = ScriptModel::new(vec![
            Connect::Session {
                id: "s1",
                steps: vec![Step::event(transcript("hi")), Step::Eof(None)],
            },
            Connect::Session { id: "s2", steps: vec![Step::Hang] },
        ]);
        let control = GovernanceControl::new();
        let freeze = control.clone();
        let seen = Arc::new(Seen {
            on_transcript: Some(Box::new(move |_| freeze.freeze("incident 7"))),
            ..Seen::default()
        });
        let runner = RealtimeRunner::builder()
            .model(model.clone())
            .event_handler_arc(seen.clone())
            .governance(control)
            .recovery(policy(), Arc::new(Reconnect::default()))
            .build()
            .unwrap();
        run(&runner).await.unwrap();

        assert_eq!(model.connects(), 1, "no attempt while frozen");
        assert_eq!(seen.disconnects.load(Ordering::SeqCst), 1);
        assert_eq!(
            runner.recovery().unwrap().status().unwrap().outcome,
            Some(RecoveryOutcome::Frozen)
        );
    }

    /// Frozen during the backoff, the waiting attempt is abandoned.
    #[tokio::test]
    async fn a_freeze_during_the_backoff_abandons_the_attempt() {
        let model = ScriptModel::new(vec![
            Connect::Session { id: "s1", steps: vec![Step::Eof(None)] },
            Connect::Session { id: "s2", steps: vec![Step::Hang] },
        ]);
        let control = GovernanceControl::new();
        let slow = policy().with_backoff(Duration::from_secs(2), Duration::from_secs(2));
        let supervisor = Arc::new(
            supervise(&model, Reconnect::default(), slow).await.with_governance(control.clone()),
        );
        let reader = tokio::spawn({
            let supervisor = Arc::clone(&supervisor);
            async move { supervisor.next_event().await.map(|event| event.is_ok()) }
        });
        eventually("the recovery to start", || supervisor.status().recovering).await;
        control.freeze("incident 8");
        let ended = tokio::time::timeout(Duration::from_millis(500), reader).await;
        assert_eq!(ended.expect("the freeze ends the wait").unwrap(), None);

        assert_eq!(model.connects(), 1);
        assert_eq!(supervisor.status().outcome, Some(RecoveryOutcome::Frozen));
    }
}
