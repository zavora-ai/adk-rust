#![cfg(feature = "muse-voice")]
//! Muse Realtime Voice against sessions recorded live on 2026-12-20 and replayed on a local
//! socket, and `#[ignore]`d live tests that read `META_API_KEY`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::{
    Agent, Content, DeclarativePolicy, InMemoryReceiptSink, InMemorySpendLedger, Llm, LlmRequest,
    LlmResponse, LlmResponseStream, ModelCallScope, Part, SessionId, SpendKey, SpendLedger,
    SpendLimits, SpendPeriod, Tool, ToolApproval, ToolContext, UserId,
};
use adk_realtime::muse::{
    DelegationUsage, MuseDelegation, MuseDelegationBridge, MuseResponsesBackend, MuseToolDriver,
    MuseToolModel, MuseVoiceConfig, MuseVoiceEvent, MuseVoiceMeter, MuseVoiceSession,
    MuseVoiceSessions, TurnDetection,
};
use adk_realtime::{RealtimeError, RealtimeSession, RealtimeSessionExt, ServerEvent};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::{WebSocketStream, accept_async};

type Peer = WebSocketStream<TcpStream>;

/// The recorded call the Responses fixture's backend made.
const RECORDED_CALL: &str = "call_0df3e4b0-3132-46c9-b349-6250ed5b4add";
/// What the recorded caller said in the Responses session.
const RECORDED_UTTERANCE: &str = "Can you check the status of order 1042 for me?";
/// What the recorded caller said in the client-delegation session.
const RECORDED_CLIENT_UTTERANCE: &str =
    "Please ask the back end to look up the delivery window for order 1042.";

fn fixture(name: &str) -> Vec<Value> {
    let path = format!("{}/tests/fixtures/muse_voice/{name}.jsonl", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The recorded handshake's session, which a config built the same way must reproduce.
fn recorded_session(name: &str) -> Value {
    fixture(name)[0]["frame"]["session"].clone()
}

async fn next_text(peer: &mut Peer) -> Option<Value> {
    loop {
        match peer.next().await? {
            Ok(Message::Text(text)) => return Some(serde_json::from_str(&text).unwrap()),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

/// The client's next frame that is not an audio append, within ten seconds.
async fn next_control(peer: &mut Peer) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let frame = next_text(peer).await.expect("the client sent a control frame");
            if frame["type"] != "input_audio_buffer.append" {
                return frame;
            }
        }
    })
    .await
    .expect("the client answered in time")
}

/// Replays fixture `name` to one client: the server's frames in order, waiting at each
/// recorded client frame of a type in `awaited` for the client's own, then the recorded close.
/// Returns the client's handshake and the frames it waited for.
async fn replay(name: &str, awaited: &'static [&'static str]) -> (String, JoinHandle<Vec<Value>>) {
    let records = fixture(name);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut peer = accept_async(stream).await.unwrap();
        let mut seen = Vec::new();
        for record in records {
            let frame = &record["frame"];
            match record["dir"].as_str().unwrap() {
                "out" if frame.get("authorization").is_some() => {
                    seen.push(next_text(&mut peer).await.expect("the client sent its handshake"));
                }
                "out" => {
                    let kind = frame["type"].as_str().unwrap();
                    if awaited.contains(&kind) {
                        let ours = next_control(&mut peer).await;
                        assert_eq!(ours["message"]["type"], kind, "the client's next frame");
                        seen.push(ours);
                    }
                }
                "in" => peer.send(Message::Text(frame.to_string().into())).await.unwrap(),
                _ if record["event"] == "reader ended" => {
                    let code = u16::try_from(record["close_code"].as_u64().unwrap()).unwrap();
                    let reason = record["close_reason"].as_str().unwrap_or_default().to_string();
                    let _ = peer
                        .close(Some(CloseFrame { code: code.into(), reason: reason.into() }))
                        .await;
                    while let Ok(Some(_)) =
                        tokio::time::timeout(Duration::from_secs(2), peer.next()).await
                    {
                    }
                    break;
                }
                _ => {}
            }
        }
        seen
    });
    (url, server)
}

fn client(url: &str) -> MuseVoiceSessions {
    MuseVoiceSessions::new("test-key").with_url(url)
}

/// The probe's Responses configuration, as an application builds it.
fn responses_config() -> MuseVoiceConfig {
    let backend = MuseResponsesBackend::new("muse-spark-1.3")
        .with_instructions("Use get_order_status to answer order questions. Answer in one sentence.")
        .with_effort(adk_core::EffortLevel::Low)
        .with_tools(vec![
            json!({
                "type": "function",
                "name": "get_order_status",
                "description": "Looks up the shipping status of an order by its number.",
                "parameters": {
                    "type": "object",
                    "properties": {"order_id": {"type": "string", "description": "The order number"}},
                    "required": ["order_id"],
                },
            }),
            json!({"type": "web_search"}),
        ]);
    base_config()
        .with_delegation(MuseDelegation::Responses(backend))
        .with_delegation_instructions("The backend can look up the status of any order.")
}

/// The probe's client-delegation configuration.
fn client_config() -> MuseVoiceConfig {
    base_config().with_delegation(MuseDelegation::Client).with_delegation_instructions(
        "The backend can look up delivery windows and order status. Delegate every order question.",
    )
}

fn base_config() -> MuseVoiceConfig {
    MuseVoiceConfig::new(
        "You are a brief order-support voice agent. Keep replies to one short sentence.",
    )
    .with_voice("jade")
    .with_turn_detection(TurnDetection::NativeVad { endpointing_delay_ms: Some(600) })
    .with_max_output_tokens(200)
}

/// A tool that records its calls and answers `result`.
struct Recorder {
    calls: Arc<Mutex<Vec<Value>>>,
    result: Value,
}

#[async_trait]
impl Tool for Recorder {
    fn name(&self) -> &str {
        "get_order_status"
    }

    fn description(&self) -> &str {
        "Looks up the shipping status of an order by its number."
    }

    async fn execute(&self, _ctx: Arc<dyn ToolContext>, args: Value) -> adk_core::Result<Value> {
        self.calls.lock().unwrap().push(args);
        Ok(self.result.clone())
    }
}

fn recorder() -> (Arc<Recorder>, Arc<Mutex<Vec<Value>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let result = json!({"order_id": "1042", "status": "out for delivery", "eta": "3 pm today"});
    (Arc::new(Recorder { calls: calls.clone(), result }), calls)
}

/// The client-delegation agent's model: calls `get_order_status` for order 1042, then
/// answers from its result. It keeps every request.
struct Desk {
    requests: Arc<Mutex<Vec<LlmRequest>>>,
}

#[async_trait]
impl Llm for Desk {
    fn name(&self) -> &str {
        "desk-model"
    }

    async fn generate_content(
        &self,
        request: LlmRequest,
        _stream: bool,
    ) -> adk_core::Result<LlmResponseStream> {
        let answered = request.contents.last().is_some_and(|content| {
            content.parts.iter().any(|part| matches!(part, Part::FunctionResponse { .. }))
        });
        self.requests.lock().unwrap().push(request);
        let content = if answered {
            Content::new("model").with_text("Order 1042 is out for delivery and arrives by 3 pm.")
        } else {
            Content {
                role: "model".to_string(),
                parts: vec![Part::FunctionCall {
                    name: "get_order_status".to_string(),
                    args: json!({"order_id": "1042"}),
                    id: Some("call_desk_1".to_string()),
                    thought_signature: None,
                }],
            }
        };
        Ok(Box::pin(futures::stream::iter(vec![Ok(LlmResponse::new(content))])))
    }
}

async fn runner(agent: impl Agent + 'static, policy: Option<DeclarativePolicy>) -> Arc<Runner> {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "desk".into(),
            user_id: "caller".into(),
            session_id: Some("call-1".into()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let mut builder = Runner::builder()
        .app_name("desk")
        .agent(Arc::new(agent) as Arc<dyn Agent>)
        .session_service(sessions as Arc<dyn SessionService>);
    if let Some(policy) = policy {
        builder = builder.tool_policy(Arc::new(policy));
    }
    Arc::new(builder.build().unwrap())
}

fn ids() -> (UserId, SessionId) {
    (
        UserId::try_from("caller".to_string()).unwrap(),
        SessionId::try_from("call-1".to_string()).unwrap(),
    )
}

/// A Responses driver on a runner whose agent has the recording tool.
async fn tool_driver(
    policy: Option<DeclarativePolicy>,
) -> (Arc<MuseToolDriver>, Arc<Mutex<Vec<Value>>>) {
    let model = MuseToolModel::new("muse-spark-1.3");
    let (tool, calls) = recorder();
    let agent =
        LlmAgentBuilder::new("backend").model(Arc::new(model.clone())).tool(tool).build().unwrap();
    let runner = runner(agent, policy).await;
    let (user, session) = ids();
    (Arc::new(MuseToolDriver::new(runner, &model, user, session).unwrap()), calls)
}

/// Reads `session` to its close, returning every event.
async fn read_all(session: &MuseVoiceSession) -> Vec<MuseVoiceEvent> {
    let mut events = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Ok(event) = session.next_event().await {
            let closed = matches!(event, MuseVoiceEvent::Closed { .. });
            events.push(event);
            if closed {
                break;
            }
        }
    })
    .await
    .expect("the session closed");
    events
}

#[tokio::test]
async fn a_recorded_responses_delegation_runs_the_tool_through_the_governed_path() {
    let (url, server) =
        replay("responses_delegation", &["delegation.item.create", "delegation.response.create"])
            .await;
    let (driver, calls) = tool_driver(None).await;
    let session = Arc::new(client(&url).connect(responses_config()).await.unwrap());
    let follower = driver.attach(session.clone());
    let events = read_all(&session).await;
    follower.await.unwrap();
    let seen = server.await.unwrap();

    let mut handshake = seen[0].clone();
    assert_eq!(handshake["authorization"]["access_token"], "test-key");
    handshake["authorization"]["access_token"] = json!("<redacted>");
    assert_eq!(handshake, fixture("responses_delegation")[0]["frame"], "the recorded handshake");
    let output = &seen[1]["message"]["item"];
    assert_eq!(output["type"], "function_call_output");
    assert_eq!(output["call_id"], RECORDED_CALL);
    assert_eq!(output["output"]["type"], "text");
    let value: Value = serde_json::from_str(output["output"]["value"].as_str().unwrap()).unwrap();
    assert_eq!(value["status"], "out for delivery");
    assert_eq!(*calls.lock().unwrap(), vec![json!({"order_id": "1042"})]);

    let usage: Vec<DelegationUsage> = events
        .iter()
        .filter_map(|event| match event {
            MuseVoiceEvent::DelegationDone { usage, .. } => *usage,
            _ => None,
        })
        .collect();
    assert_eq!(usage.len(), 2, "one delegation.response.done per backend step");
    assert!(events.iter().any(|event| matches!(event,
        MuseVoiceEvent::DelegationDone { output_text: Some(text), .. } if text.contains("1042"))));
    assert!(matches!(events.last(), Some(MuseVoiceEvent::Closed { code: Some(1000), .. })));
    assert!(session.transcript().messages().any(|item| item.text == RECORDED_UTTERANCE));
}

#[tokio::test]
async fn a_backend_call_the_policy_denies_never_runs_and_is_answered() {
    let (url, server) =
        replay("responses_delegation", &["delegation.item.create", "delegation.response.create"])
            .await;
    let policy =
        DeclarativePolicy::builder().deny("get_order_status", "orders stay closed").build();
    let (driver, calls) = tool_driver(Some(policy)).await;
    let session = Arc::new(client(&url).connect(responses_config()).await.unwrap());
    let follower = driver.attach(session.clone());
    read_all(&session).await;
    follower.await.unwrap();
    let seen = server.await.unwrap();
    assert!(calls.lock().unwrap().is_empty(), "a denied call never runs");
    let output = &seen[1]["message"]["item"];
    assert_eq!(output["call_id"], RECORDED_CALL);
    let value = output["output"]["value"].as_str().unwrap();
    assert!(!value.contains("out for delivery") && !value.is_empty(), "{value}");
    assert_eq!(
        seen[2]["message"]["type"], "delegation.response.create",
        "the backend is not left waiting"
    );
}

#[tokio::test]
async fn a_recorded_client_delegation_runs_the_conversation_and_has_the_result_spoken() {
    let (url, server) =
        replay("client_delegation", &["conversation.item.create", "response.create"]).await;
    let (tool, calls) = recorder();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let agent = LlmAgentBuilder::new("desk")
        .model(Arc::new(Desk { requests: requests.clone() }))
        .tool(tool)
        .build()
        .unwrap();
    let (user, adk_session) = ids();
    let bridge =
        Arc::new(MuseDelegationBridge::new(runner(agent, None).await, user, adk_session).unwrap());
    let session = Arc::new(client(&url).connect(client_config()).await.unwrap());
    let delegations = bridge.attach(session.clone());
    let events = read_all(&session).await;
    delegations.await.unwrap();
    let seen = server.await.unwrap();

    let mut handshake = seen[0].clone();
    handshake["authorization"]["access_token"] = json!("<redacted>");
    assert_eq!(handshake, fixture("client_delegation")[0]["frame"], "the recorded handshake");
    let delegation_id = events
        .iter()
        .find_map(|event| match event {
            MuseVoiceEvent::DelegationCreated { delegation_id } => Some(delegation_id.clone()),
            _ => None,
        })
        .unwrap();
    assert!(delegation_id.starts_with("fallback_resp-"));
    assert_eq!(
        seen[1]["message"]["item"],
        json!({
            "type": "commentary",
            "role": "delegation_output",
            "delegation_id": delegation_id,
            "content": [{"type": "input_text", "text": "Order 1042 is out for delivery and arrives by 3 pm."}],
        })
    );
    assert_eq!(
        seen[2]["message"]["type"], "response.create",
        "a commentary is spoken only when asked"
    );
    assert_eq!(
        *calls.lock().unwrap(),
        vec![json!({"order_id": "1042"})],
        "the governed tool ran once"
    );
    let first = requests.lock().unwrap()[0].clone();
    let task: String = first
        .contents
        .iter()
        .flat_map(|content| content.parts.iter())
        .filter_map(Part::text)
        .collect();
    assert!(task.contains(&format!("caller: {RECORDED_CLIENT_UTTERANCE}")), "{task}");
    assert!(events.iter().any(|event| matches!(event,
        MuseVoiceEvent::OutputTranscriptDone { transcript, .. } if transcript.contains("1042"))));
}

#[tokio::test]
async fn a_held_backend_call_stays_open_and_resumes_through_the_held_call_path() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut peer = accept_async(stream).await.unwrap();
        next_text(&mut peer).await.unwrap();
        let records = fixture("responses_delegation");
        let send = |kind: &str| {
            records.iter().find(|record| record["frame"]["type"] == kind).unwrap()["frame"]
                .to_string()
        };
        for kind in ["session.created", "conversation.delegation.created", "delegation.tool_call"] {
            peer.send(Message::Text(send(kind).into())).await.unwrap();
        }
        let notice = next_control(&mut peer).await;
        assert_eq!(notice["message"]["item"]["type"], "instruction");
        assert!(
            notice["message"]["item"]["content"][0]["text"].as_str().unwrap().contains("approval")
        );
        assert_eq!(next_control(&mut peer).await["message"]["type"], "response.create");
        let output = next_control(&mut peer).await;
        assert_eq!(output["message"]["item"]["call_id"], RECORDED_CALL);
        assert!(
            output["message"]["item"]["output"]["value"]
                .as_str()
                .unwrap()
                .contains("out for delivery")
        );
        assert_eq!(next_control(&mut peer).await["message"]["type"], "delegation.response.create");
        let _ = peer.close(None).await;
    });
    let policy = DeclarativePolicy::builder()
        .require_approval("get_order_status", "order lookups need a person")
        .build();
    let (driver, calls) = tool_driver(Some(policy)).await;
    let session = Arc::new(client(&url).connect(responses_config()).await.unwrap());
    let follower = driver.attach(session.clone());
    let reader = {
        let session = session.clone();
        tokio::spawn(async move { read_all(&session).await })
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while driver.held().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the call is held");
    assert!(calls.lock().unwrap().is_empty(), "a held call has not run");
    assert_eq!(driver.held()[0].tool_name, "get_order_status");
    driver.resume(RECORDED_CALL, ToolApproval::approve()).await.unwrap();
    let again = driver.resume(RECORDED_CALL, ToolApproval::approve()).await;
    assert!(matches!(again, Err(error) if error.code == "realtime.muse.no_held_call"));
    reader.await.unwrap();
    follower.await.unwrap();
    server.await.unwrap();
    assert_eq!(calls.lock().unwrap().len(), 1, "the approved call ran once");
}

fn capped_scope(
    limit: u64,
) -> (ModelCallScope, Arc<InMemorySpendLedger>, Arc<InMemoryReceiptSink>) {
    let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), limit);
    let ledger = Arc::new(InMemorySpendLedger::new(limits));
    let sink = Arc::new(InMemoryReceiptSink::new());
    let scope = ModelCallScope::new()
        .with_spend_ledger(ledger.clone(), "acme")
        .with_receipt_sink(sink.clone());
    (scope, ledger, sink)
}

#[tokio::test]
async fn a_capped_session_stops_at_the_cap_and_records_what_it_spent() {
    let (url, server) = replay("responses_delegation", &["delegation.item.create"]).await;
    // The first minute (20,000) fits; the backend's first step, priced at 10,000, does not.
    let (scope, ledger, sink) = capped_scope(25_000);
    let meter = MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0")
        .with_delegation_pricing(|_| Some(10_000));
    let (driver, _calls) = tool_driver(None).await;
    let session =
        Arc::new(client(&url).connect_with_meter(responses_config(), meter).await.unwrap());
    let follower = driver.attach(session.clone());
    let mut refused = false;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match session.next_event().await {
                Err(RealtimeError::SpendRefused(_)) => refused = true,
                Ok(MuseVoiceEvent::Closed { .. }) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await
    .expect("the session ends");
    session.close().await.ok();
    follower.await.unwrap();
    server.abort();
    assert!(refused, "reads after the cap return the refusal");
    let spent = ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap();
    assert!(spent >= 10_000, "the backend step that crossed the cap is recorded: {spent}");
    let receipts = sink.receipts().await;
    assert!(receipts.iter().any(|receipt| receipt.requested_model == "muse-spark-1.3"
        && receipt.usage.input_text == 1346
        && receipt.cost_micro_usd == Some(10_000)));
    assert!(receipts.iter().any(|receipt| receipt.requested_model == "muse-realtime-voice-1.0"
        && receipt.usage.duration_active_ms > 0));
}

#[tokio::test]
async fn a_capped_session_that_cannot_be_metered_never_connects() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    // The first minute does not fit the cap.
    let (scope, ledger, _) = capped_scope(10_000);
    let meter = MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0");
    let refused = client(&url).connect_with_meter(base_config(), meter).await;
    assert!(matches!(refused, Err(RealtimeError::SpendRefused(_))), "{refused:?}");
    // A Responses backend the meter cannot price under a cap.
    let (scope, _, _) = capped_scope(1_000_000);
    let meter = MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0");
    let refused = client(&url).connect_with_meter(responses_config(), meter).await;
    assert!(
        matches!(&refused, Err(RealtimeError::SpendRefused(message)) if message.contains("with_delegation_pricing"))
    );
    let connected = tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
    assert!(connected.is_err(), "no socket was opened");
    assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap(), 0);
}

#[tokio::test]
async fn recorded_error_events_reach_the_application_and_the_session_stays_open() {
    let (url, server) = replay("error_events", &[]).await;
    let session = client(&url).connect(MuseVoiceConfig::new("x")).await.unwrap();
    assert!(session.commit_audio().await.is_err(), "commits under native VAD are refused locally");
    let mut errors = Vec::new();
    while let Some(event) = RealtimeSession::next_event(&session).await {
        if let ServerEvent::Error { error, .. } = event.unwrap() {
            errors.push((error.error_type, error.message));
        }
    }
    server.await.unwrap();
    assert_eq!(
        errors,
        vec![
            (
                "invalid_request_error".to_string(),
                "Client audio buffer commits are unsupported when VAD is enabled.".to_string()
            ),
            (
                "invalid_request_error".to_string(),
                "unsupported event type 'no.such.event'".to_string()
            ),
            ("invalid_request_error".to_string(), "unsupported event type ''".to_string()),
        ]
    );
    assert_eq!(session.disconnect_reason().map(|reason| reason.code), Some(Some(1000)));
}

#[tokio::test]
async fn a_recorded_refused_handshake_is_a_server_error_naming_the_field() {
    let (url, server) = replay("bad_handshake", &[]).await;
    let refused = client(&url).connect(MuseVoiceConfig::new("x")).await.unwrap_err();
    server.await.unwrap();
    assert!(
        matches!(&refused, RealtimeError::ServerError { code, message }
            if code == "model.muse.realtime_rejected"
                && message.contains("session.delegation.responses.tools[0].type")),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_recorded_instruction_is_spoken_on_request_and_a_reply_can_be_cancelled() {
    let (url, server) = replay(
        "instruction_and_cancel",
        &["conversation.item.create", "response.create", "response.cancel"],
    )
    .await;
    let session = client(&url).connect(MuseVoiceConfig::new("x")).await.unwrap();
    // The trait's text turn: one instruction and one response.create, in that order.
    let first = RealtimeSessionExt::send_text_and_wait(
        &session,
        "Tell the caller, in one sentence, that order 1042 ships today.",
    )
    .await
    .unwrap();
    assert!(matches!(first.last(), Some(ServerEvent::ResponseDone { .. })));
    session.instruct("Read the caller a long list of ten shipping tips.").await.unwrap();
    RealtimeSession::create_response(&session).await.unwrap();
    let mut statuses = Vec::new();
    while let Ok(event) = session.next_event().await {
        match event {
            MuseVoiceEvent::ResponseCreated { .. } => {
                RealtimeSession::interrupt(&session).await.unwrap();
            }
            MuseVoiceEvent::ResponseDone { status, .. } => {
                statuses.push(status.unwrap_or_default())
            }
            MuseVoiceEvent::Closed { .. } => break,
            _ => {}
        }
    }
    let seen = server.await.unwrap();
    assert_eq!(seen[1]["message"]["item"]["type"], "instruction");
    assert_eq!(seen[1]["message"]["item"]["role"], "developer");
    assert_eq!(statuses, vec!["cancelled".to_string()]);
}

#[tokio::test]
async fn the_recorded_session_echo_names_the_backend_model() {
    let (url, server) = replay("responses_delegation", &[]).await;
    let session = client(&url).connect(responses_config()).await.unwrap();
    assert_eq!(session.info().delegation_model.as_deref(), Some("muse-spark-1.3"));
    assert_eq!(session.info().delegation_type.as_deref(), Some("RESPONSES"));
    assert_eq!(session.info().voice.as_deref(), Some("jade"));
    assert!(session.id().starts_with("voyager/model_api/realtime/"));
    assert_eq!(recorded_session("responses_delegation")["delegation"]["type"], "RESPONSES");
    drop(session);
    server.abort();
}

/// The key from `META_API_KEY`, never printed.
fn live_key() -> String {
    std::env::var("META_API_KEY").expect("set META_API_KEY to run the live Muse tests")
}

/// Streams 100 ms of silence every 100 ms, as Muse expects audio in real time.
fn stream_silence(session: Arc<MuseVoiceSession>) -> JoinHandle<()> {
    tokio::spawn(async move {
        while session.append_audio(&[0; 4_800]).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
}

#[tokio::test]
#[ignore = "calls the live Muse Realtime Voice API; set META_API_KEY"]
async fn live_an_instruction_is_spoken_and_the_session_time_metered() {
    let (scope, ledger, sink) = capped_scope(1_000_000);
    let meter = MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0");
    let session = Arc::new(
        MuseVoiceSessions::new(live_key()).connect_with_meter(base_config(), meter).await.unwrap(),
    );
    let silence = stream_silence(session.clone());
    session
        .instruct("Tell the caller, in one short sentence, that order 1042 ships today.")
        .await
        .unwrap();
    session.create_response().await.unwrap();
    let mut audio = 0;
    let mut said = String::new();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match session.next_event().await.unwrap() {
                MuseVoiceEvent::OutputAudio { delta, .. } => audio += delta.len(),
                MuseVoiceEvent::OutputTranscriptDone { transcript, .. } => said = transcript,
                MuseVoiceEvent::ResponseDone { status, .. } => {
                    assert_eq!(status.as_deref(), Some("completed"));
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("Muse replied");
    session.close().await.unwrap();
    silence.abort();
    assert!(audio > 0 && said.contains("1042"), "{said}");
    let spent = ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap();
    assert!(spent > 0);
    assert!(sink.receipts().await.iter().any(|receipt| receipt.usage.duration_active_ms > 0));
}

#[tokio::test]
#[ignore = "calls the live Muse Realtime Voice API; set META_API_KEY"]
async fn live_a_responses_delegation_runs_a_governed_tool() {
    let (driver, calls) = tool_driver(None).await;
    let session =
        Arc::new(MuseVoiceSessions::new(live_key()).connect(responses_config()).await.unwrap());
    let follower = driver.attach(session.clone());
    let silence = stream_silence(session.clone());
    session
        .instruct("The caller asks: what is the status of order 1042? Delegate the lookup to the backend now.")
        .await
        .unwrap();
    session.create_response().await.unwrap();
    let mut answered = false;
    let _ = tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            match session.next_event().await {
                Ok(MuseVoiceEvent::DelegationDone { output_text: Some(_), .. }) => answered = true,
                Ok(MuseVoiceEvent::ResponseDone { .. }) if answered => break,
                Ok(MuseVoiceEvent::Closed { .. }) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await;
    session.close().await.unwrap();
    silence.abort();
    follower.await.unwrap();
    assert_eq!(*calls.lock().unwrap(), vec![json!({"order_id": "1042"})]);
    assert!(answered, "the backend answered after the tool result");
}

#[tokio::test]
#[ignore = "calls the live Muse Realtime Voice API; set META_API_KEY"]
async fn live_a_client_delegation_is_answered_and_spoken() {
    let (tool, calls) = recorder();
    let agent = LlmAgentBuilder::new("desk")
        .model(Arc::new(Desk { requests: Arc::new(Mutex::new(Vec::new())) }))
        .tool(tool)
        .build()
        .unwrap();
    let (user, adk_session) = ids();
    let bridge =
        Arc::new(MuseDelegationBridge::new(runner(agent, None).await, user, adk_session).unwrap());
    let session =
        Arc::new(MuseVoiceSessions::new(live_key()).connect(client_config()).await.unwrap());
    let delegations = bridge.attach(session.clone());
    let silence = stream_silence(session.clone());
    session
        .instruct(
            "The caller asks when order 1042 arrives. Delegate the lookup to the backend now.",
        )
        .await
        .unwrap();
    session.create_response().await.unwrap();
    let mut delegated = false;
    let mut said: Vec<String> = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            match session.next_event().await {
                Ok(MuseVoiceEvent::DelegationCreated { .. }) => delegated = true,
                Ok(MuseVoiceEvent::OutputTranscriptDone { transcript, .. }) if delegated => {
                    said.push(transcript);
                }
                // The filler reply, then the reply speaking the result.
                Ok(MuseVoiceEvent::ResponseDone { .. }) if said.len() >= 2 => break,
                Ok(MuseVoiceEvent::Closed { .. }) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await;
    println!("spoken after the delegation: {said:?}");
    session.close().await.unwrap();
    silence.abort();
    delegations.await.unwrap();
    assert!(delegated, "the voice model delegated");
    assert_eq!(*calls.lock().unwrap(), vec![json!({"order_id": "1042"})]);
    assert!(said.len() >= 2, "the delegated result was spoken after the filler: {said:?}");
}
