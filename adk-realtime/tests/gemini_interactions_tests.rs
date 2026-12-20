//! Gemini Live Interactions sessions against a scripted service: wiremock for the create
//! request and a local WebSocket for the live socket.

#![cfg(feature = "gemini-interactions")]

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    InMemoryReceiptSink, InMemorySpendLedger, ModelCallScope, SpendKey, SpendLedger, SpendLimits,
    SpendPeriod,
};
use adk_realtime::audio::AudioChunk;
use adk_realtime::gemini::interactions::{GeminiInteractionsModel, InteractionsPricing};
use adk_realtime::{
    RealtimeConfig, RealtimeError, RealtimeModel, RealtimeSession, ServerEvent, ToolResponse,
};
use base64::Engine;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::{WebSocketStream, accept_hdr_async};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "test-key-not-real";
const ID: &str = "v1_INTERACTION_TEST";

type Peer = WebSocketStream<TcpStream>;

/// A create endpoint that answers every request with `ID`.
async fn rest() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/interactions"))
        .and(header("x-goog-api-key", KEY))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"id": ID, "status": "idle", "object": "interaction", "model": "gemini-live-1"}),
        ))
        .mount(&server)
        .await;
    server
}

/// A live socket that takes one connection, checks the key header and the connect frame,
/// answers `interaction.connected`, then runs `script`.
// tungstenite's handshake callback returns its own `ErrorResponse`, an HTTP response.
#[allow(clippy::result_large_err)]
async fn live<F, Fut>(script: F) -> (String, JoinHandle<()>)
where
    F: FnOnce(Peer) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/v1beta/interactions/live", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let seen = std::sync::Mutex::new(None);
        let mut peer = accept_hdr_async(stream, |request: &Request, response: Response| {
            let key =
                request.headers().get("x-goog-api-key").map(|v| v.to_str().unwrap().to_string());
            *seen.lock().unwrap() = Some((key, request.uri().to_string()));
            Ok(response)
        })
        .await
        .unwrap();
        let (key, uri) = seen.lock().unwrap().take().unwrap();
        assert_eq!(key.as_deref(), Some(KEY));
        assert!(!uri.contains(KEY), "the key is not in the URL: {uri}");
        assert_eq!(
            receive(&mut peer).await,
            json!({"event_type": "interaction.connect", "id": ID})
        );
        send(&mut peer, json!({"event_type": "interaction.connected"})).await;
        script(peer).await;
    });
    (url, server)
}

async fn receive(peer: &mut Peer) -> Value {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), peer.next())
            .await
            .expect("a frame in time")
        {
            Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).unwrap(),
            Some(Ok(Message::Close(_))) | None => return Value::Null,
            Some(Ok(_)) => {}
            Some(Err(error)) => panic!("{error}"),
        }
    }
}

async fn send(peer: &mut Peer, frame: Value) {
    peer.send(Message::Text(frame.to_string().into())).await.unwrap();
}

async fn close(peer: &mut Peer) {
    let frame =
        CloseFrame { code: CloseCode::Normal, reason: "The operation was cancelled.".into() };
    let _ = peer.send(Message::Close(Some(frame))).await;
}

fn model(rest: &MockServer, url: &str) -> GeminiInteractionsModel {
    GeminiInteractionsModel::new(KEY, "gemini-live-1")
        .with_endpoints(format!("{}/v1beta", rest.uri()), url)
}

async fn next(session: &dyn RealtimeSession) -> ServerEvent {
    tokio::time::timeout(Duration::from_secs(5), session.next_event())
        .await
        .expect("an event in time")
        .expect("the session is open")
        .expect("no error")
}

fn usage(input_text: u64, output_audio: u64) -> Value {
    json!({"total_tokens": input_text + output_audio, "total_input_tokens": input_text,
        "input_tokens_by_modality": [{"modality": "text", "tokens": input_text}],
        "total_output_tokens": output_audio,
        "output_tokens_by_modality": [{"modality": "audio", "tokens": output_audio}]})
}

#[tokio::test]
async fn the_handshake_creates_an_unstored_interaction_and_attaches_to_it() {
    let rest = rest().await;
    let (url, server) = live(|mut peer| async move {
        close(&mut peer).await;
    })
    .await;
    let config = RealtimeConfig::default().with_instruction("Be brief.").with_voice("Kore");
    let session = model(&rest, &url).connect(config).await.unwrap();
    assert_eq!(session.session_id(), ID);
    match next(session.as_ref()).await {
        ServerEvent::SessionCreated { session, .. } => {
            assert_eq!(session["interactionId"], ID);
            assert_eq!(session["model"], "gemini-live-1");
        }
        other => panic!("{other:?}"),
    }
    let requests = rest.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["store"], false);
    assert_eq!(body["system_instruction"], "Be brief.");
    assert_eq!(body["generation_config"]["speech_config"], json!([{"voice": "Kore"}]));
    assert!(
        tokio::time::timeout(Duration::from_secs(5), session.next_event()).await.unwrap().is_none()
    );
    assert_eq!(session.disconnect_reason().and_then(|reason| reason.code), Some(1000));
    server.await.unwrap();
}

#[tokio::test]
async fn audio_goes_out_in_20_ms_frames_and_comes_back_as_deltas_with_a_transcript() {
    let rest = rest().await;
    let (url, server) = live(|mut peer| async move {
        for _ in 0..5 {
            let frame = receive(&mut peer).await;
            assert_eq!(frame["event_type"], "input.audio.append");
            let pcm = base64::engine::general_purpose::STANDARD.decode(frame["data"].as_str().unwrap()).unwrap();
            assert_eq!(pcm.len(), 640);
        }
        for frame in [
            json!({"event_type": "interaction.status_update", "status": "in_progress"}),
            json!({"event_type": "output.audio.start", "stream_id": "out_0", "mime_type": "audio/pcm;rate=24000"}),
            json!({"event_type": "output.transcript.start", "transcript_id": "tr_0", "stream_id": "out_0", "source": "model"}),
            json!({"event_type": "output.transcript.delta", "transcript_id": "tr_0", "text": "Hello.", "transcription_type": "final"}),
            json!({"event_type": "output.audio.append", "stream_id": "out_0", "data": "AQIDBA=="}),
            json!({"event_type": "output.transcript.stop", "transcript_id": "tr_0"}),
            json!({"event_type": "output.audio.stop", "stream_id": "out_0"}),
            json!({"event_type": "interaction.status_update", "status": "in_progress", "usage": usage(120, 40)}),
            json!({"event_type": "interaction.status_update", "status": "idle"}),
        ] {
            send(&mut peer, frame).await;
        }
        close(&mut peer).await;
    })
    .await;
    let session = model(&rest, &url).connect(RealtimeConfig::default()).await.unwrap();
    // 100 ms of 16 kHz PCM16 in two uneven chunks.
    session.send_audio(&AudioChunk::pcm16_16khz(vec![0; 1_000])).await.unwrap();
    session.send_audio(&AudioChunk::pcm16_16khz(vec![0; 2_200])).await.unwrap();
    assert!(matches!(
        session.send_audio(&AudioChunk::pcm16_24khz(vec![0; 960])).await,
        Err(RealtimeError::AudioFormatError(_))
    ));
    let mut events = Vec::new();
    while let Some(event) = session.next_event().await {
        events.push(event.unwrap());
    }
    let audio: Vec<u8> = events
        .iter()
        .filter_map(|e| match e {
            ServerEvent::AudioDelta { delta, .. } => Some(delta.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(audio, [1, 2, 3, 4]);
    assert!(events.iter().any(
        |e| matches!(e, ServerEvent::TranscriptDone { transcript, .. } if transcript == "Hello.")
    ));
    assert!(events.iter().any(|e| matches!(e, ServerEvent::AudioDone { .. })));
    let done: Vec<&Value> = events
        .iter()
        .filter_map(|e| match e {
            ServerEvent::ResponseDone { response, .. } => Some(response),
            _ => None,
        })
        .collect();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["usageMetadata"]["totalTokenCount"], 160);
    assert!(done[0].get("adk").is_none(), "an unmetered session leaves the runner's meter to it");
    server.await.unwrap();
}

#[tokio::test]
async fn a_tool_call_is_answered_once_and_an_error_output_is_marked() {
    let rest = rest().await;
    let (url, server) = live(|mut peer| async move {
        send(&mut peer, json!({"event_type": "function_call", "call_id": "call_1", "name": "get_time", "arguments": {"city": "Paris"}})).await;
        send(&mut peer, json!({"event_type": "interaction.status_update", "status": "requires_action"})).await;
        assert_eq!(
            receive(&mut peer).await,
            json!({"event_type": "function_result", "call_id": "call_1", "name": "get_time", "is_error": false, "result": {"time": "14:05"}})
        );
        send(&mut peer, json!({"event_type": "function_call", "call_id": "call_2", "name": "get_time", "arguments": {}})).await;
        let failed = receive(&mut peer).await;
        assert_eq!(failed["is_error"], true);
        assert!(failed.get("scheduling").is_none());
        // The repeated result for call_1 was dropped: the next frame is the sentinel.
        assert_eq!(receive(&mut peer).await["event_type"], "input");
        close(&mut peer).await;
    })
    .await;
    let session = model(&rest, &url).connect(RealtimeConfig::default()).await.unwrap();
    assert!(matches!(next(session.as_ref()).await, ServerEvent::SessionCreated { .. }));
    match next(session.as_ref()).await {
        ServerEvent::FunctionCallDone { call_id, name, arguments, .. } => {
            assert_eq!((call_id.as_str(), name.as_str()), ("call_1", "get_time"));
            assert_eq!(
                serde_json::from_str::<Value>(&arguments).unwrap(),
                json!({"city": "Paris"})
            );
        }
        other => panic!("{other:?}"),
    }
    session
        .send_tool_response(ToolResponse::new("call_1", json!({"time": "14:05"})))
        .await
        .unwrap();
    assert!(
        matches!(next(session.as_ref()).await, ServerEvent::FunctionCallDone { call_id, .. } if call_id == "call_2")
    );
    session
        .send_tool_response(ToolResponse::new("call_2", json!({"error": "clock offline"})))
        .await
        .unwrap();
    session
        .send_tool_response(ToolResponse::new("call_1", json!({"time": "14:06"})))
        .await
        .unwrap();
    assert!(matches!(
        session.send_tool_response(ToolResponse::new("call_9", json!({}))).await,
        Err(RealtimeError::ToolError(_))
    ));
    session.send_text("sentinel").await.unwrap();
    while session.next_event().await.is_some() {}
    server.await.unwrap();
}

#[tokio::test]
async fn a_barge_in_is_speech_started_and_a_result_after_it_is_dropped() {
    let rest = rest().await;
    let (url, server) = live(|mut peer| async move {
        for frame in [
            json!({"event_type": "interaction.status_update", "status": "in_progress"}),
            json!({"event_type": "function_call", "call_id": "call_1", "name": "get_time", "arguments": {}}),
            json!({"event_type": "output.transcript.start", "transcript_id": "tr_1", "source": "user"}),
            json!({"event_type": "output.interrupted"}),
            json!({"event_type": "output.transcript.delta", "transcript_id": "tr_1", "text": "Stop counting.", "transcription_type": "final"}),
            json!({"event_type": "output.transcript.stop", "transcript_id": "tr_1"}),
            json!({"event_type": "interaction.status_update", "status": "in_progress", "usage": usage(50, 10)}),
            json!({"event_type": "interaction.status_update", "status": "idle"}),
        ] {
            send(&mut peer, frame).await;
        }
        // Nothing for call_1 arrives: the first frame after the barge-in is the sentinel.
        assert_eq!(receive(&mut peer).await["event_type"], "input");
        close(&mut peer).await;
    })
    .await;
    let session = model(&rest, &url).connect(RealtimeConfig::default()).await.unwrap();
    let mut events = Vec::new();
    loop {
        let event = next(session.as_ref()).await;
        let done = matches!(event, ServerEvent::ResponseDone { .. });
        events.push(event);
        if done {
            break;
        }
    }
    assert!(events.iter().any(|e| matches!(e, ServerEvent::SpeechStarted { .. })));
    assert!(events.iter().any(|e| matches!(e, ServerEvent::InputTranscriptCompleted { transcript, .. } if transcript == "Stop counting.")));
    session.send_tool_response(ToolResponse::new("call_1", json!({"time": "late"}))).await.unwrap();
    session.send_text("sentinel").await.unwrap();
    while session.next_event().await.is_some() {}
    server.await.unwrap();
}

#[tokio::test]
async fn both_cancel_spellings_end_the_session_with_a_cancelled_response() {
    for event_type in ["interaction.cancelled", "interaction.canceled"] {
        let rest = rest().await;
        let (url, server) = live(move |mut peer| async move {
            send(
                &mut peer,
                json!({"event_type": "interaction.status_update", "status": "in_progress"}),
            )
            .await;
            send(&mut peer, json!({"event_type": event_type, "usage": usage(30, 6)})).await;
            close(&mut peer).await;
        })
        .await;
        let session = model(&rest, &url).connect(RealtimeConfig::default()).await.unwrap();
        let mut last = None;
        while let Some(event) = session.next_event().await {
            if let ServerEvent::ResponseDone { response, .. } = event.unwrap() {
                last = Some(response);
            }
        }
        let last = last.expect("a response.done");
        assert_eq!(
            (last["status"].as_str(), last["usageMetadata"]["totalTokenCount"].as_u64()),
            (Some("cancelled"), Some(36))
        );
        assert!(!session.is_connected());
        server.await.unwrap();
    }
}

#[tokio::test]
async fn unknown_and_malformed_frames_are_ignored() {
    let rest = rest().await;
    let (url, server) = live(|mut peer| async move {
        send(&mut peer, json!({"event_type": "step.start", "step": {"type": "thought"}})).await;
        send(&mut peer, json!({"event_type": "interaction.brand_new", "x": 1})).await;
        send(&mut peer, json!({"no_event_type": true})).await;
        peer.send(Message::Text("not json".into())).await.unwrap();
        peer.send(Message::Binary(vec![1, 2, 3].into())).await.unwrap();
        send(&mut peer, json!({"event_type": "function_call", "name": "missing_call_id"})).await;
        send(&mut peer, json!({"event_type": "output.transcript.delta", "transcript_id": "tr_0", "source": "model", "text": "Still here.", "transcription_type": "final"})).await;
        close(&mut peer).await;
    })
    .await;
    let session = model(&rest, &url).connect(RealtimeConfig::default()).await.unwrap();
    assert!(matches!(next(session.as_ref()).await, ServerEvent::SessionCreated { .. }));
    assert!(
        matches!(next(session.as_ref()).await, ServerEvent::TranscriptDelta { delta, .. } if delta == "Still here.")
    );
    server.await.unwrap();
}

#[tokio::test]
async fn a_reconnection_request_is_surfaced_as_a_session_update() {
    let rest = rest().await;
    let (url, server) = live(|mut peer| async move {
        send(
            &mut peer,
            json!({"event_type": "interaction.requires_reconnection", "time_left": "60s"}),
        )
        .await;
        assert_eq!(receive(&mut peer).await["event_type"], "interaction.complete");
        send(&mut peer, json!({"event_type": "interaction.completed"})).await;
        close(&mut peer).await;
    })
    .await;
    let session = model(&rest, &url).connect_session(RealtimeConfig::default()).await.unwrap();
    assert!(matches!(next(&session).await, ServerEvent::SessionCreated { .. }));
    match next(&session).await {
        ServerEvent::SessionUpdated { session, .. } => {
            assert_eq!(session["requiresReconnection"], true);
            assert_eq!(session["interactionId"], ID);
            assert_eq!(session["timeLeft"], "60s");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(session.reconnection_requested(), Some(Some("60s".to_string())));
    session.close().await.unwrap();
    server.await.unwrap();
}

/// The service answers a typed turn on its own, so `RealtimeAgent` sends the user's text once
/// and asks for no response; the reply is yielded once, and the run ends with the interaction.
#[tokio::test]
async fn a_realtime_agent_sends_a_typed_turn_once_and_yields_one_reply() {
    use adk_core::{Content, Part};
    use adk_realtime::RealtimeAgent;
    use adk_runner::Runner;
    use adk_session::{CreateRequest, InMemorySessionService, SessionService};

    let rest = rest().await;
    let (sent, frames) = oneshot::channel();
    let (url, server) = live(move |mut peer| async move {
        let mut received = vec![receive(&mut peer).await];
        for frame in [
            json!({"event_type": "interaction.status_update", "status": "in_progress"}),
            json!({"event_type": "output.transcript.start", "transcript_id": "tr_0", "source": "model"}),
            json!({"event_type": "output.transcript.delta", "transcript_id": "tr_0", "text": "Four."}),
            json!({"event_type": "output.transcript.stop", "transcript_id": "tr_0"}),
            json!({"event_type": "interaction.status_update", "status": "idle", "usage": usage(20, 8)}),
        ] {
            send(&mut peer, frame).await;
        }
        // Whatever else the client sends before the service ends the interaction.
        while let Ok(Some(Ok(message))) =
            tokio::time::timeout(Duration::from_millis(300), peer.next()).await
        {
            if let Message::Text(text) = message {
                received.push(serde_json::from_str::<Value>(&text).unwrap());
            }
        }
        send(&mut peer, json!({"event_type": "interaction.completed", "usage": usage(20, 8)}))
            .await;
        close(&mut peer).await;
        sent.send(received).unwrap();
    })
    .await;

    let model = model(&rest, &url);
    assert!(model.answers_on_its_own());
    let agent = RealtimeAgent::builder("voice").model(Arc::new(model)).build().unwrap();
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "app".into(),
            user_id: "ana".into(),
            session_id: Some("s1".into()),
            state: Default::default(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("app")
        .agent(Arc::new(agent))
        .session_service(sessions as Arc<dyn SessionService>)
        .build()
        .unwrap();
    let events: Vec<_> = tokio::time::timeout(
        Duration::from_secs(10),
        runner
            .run_str("ana", "s1", Content::new("user").with_text("What is two plus two?"))
            .await
            .unwrap()
            .collect::<Vec<_>>(),
    )
    .await
    .expect("the run ends with the interaction");
    let replies: Vec<String> = events
        .iter()
        .map(|event| event.as_ref().expect("no error"))
        .filter(|event| !event.llm_response.partial)
        .filter_map(|event| event.llm_response.content.as_ref())
        .filter(|content| content.role == "model")
        .flat_map(|content| &content.parts)
        .filter_map(|part| match part {
            Part::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(replies, ["Four."]);

    assert_eq!(
        frames.await.unwrap(),
        [
            json!({"event_type": "input", "content": [{"type": "text", "text": "What is two plus two?"}]})
        ]
    );
    server.await.unwrap();
}

fn metered(limit: u64) -> (ModelCallScope, Arc<InMemorySpendLedger>, Arc<InMemoryReceiptSink>) {
    let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), limit);
    let ledger = Arc::new(InMemorySpendLedger::new(limits));
    let sink = Arc::new(InMemoryReceiptSink::new());
    let scope = ModelCallScope::new()
        .with_spend_ledger(ledger.clone(), "acme")
        .with_receipt_sink(sink.clone());
    (scope, ledger, sink)
}

async fn spent(ledger: &InMemorySpendLedger) -> u64 {
    ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap()
}

#[tokio::test]
async fn running_totals_are_metered_once_with_receipts() {
    let rest = rest().await;
    let (url, server) = live(|mut peer| async move {
        for frame in [
            json!({"event_type": "interaction.status_update", "status": "in_progress", "usage": usage(1_000, 100)}),
            json!({"event_type": "interaction.status_update", "status": "idle"}),
            json!({"event_type": "interaction.status_update", "status": "in_progress", "usage": usage(3_000, 300)}),
            json!({"event_type": "interaction.status_update", "status": "idle"}),
        ] {
            send(&mut peer, frame).await;
        }
        assert_eq!(receive(&mut peer).await["event_type"], "interaction.complete");
        send(&mut peer, json!({"event_type": "interaction.completed", "usage": usage(3_000, 300)})).await;
        close(&mut peer).await;
    })
    .await;
    let (scope, ledger, sink) = metered(10_000_000);
    let session = model(&rest, &url)
        .with_scope(scope)
        .connect_session(RealtimeConfig::default())
        .await
        .unwrap();
    let mut done = Vec::new();
    while done.len() < 2 {
        if let ServerEvent::ResponseDone { response, .. } = next(&session).await {
            done.push(response);
        }
    }
    assert!(done.iter().all(|response| response["adk"]["sessionMetered"] == true));
    session.close().await.unwrap();
    // 3,000 × $0.75 + 300 × $12.00 per million tokens.
    let expected = InteractionsPricing::gemini_live_1().cost_micro_usd(&session.usage());
    assert_eq!((spent(&ledger).await, expected), (5_850, 5_850));
    let receipts = sink.receipts().await;
    assert_eq!(receipts.len(), 2);
    assert!(
        receipts
            .iter()
            .all(|r| r.request_id.as_deref() == Some(ID) && r.requested_model == "gemini-live-1")
    );
    server.await.unwrap();
}

#[tokio::test]
async fn a_refused_hold_ends_the_session_with_spend_refused() {
    let rest = rest().await;
    let (url, server) = live(|mut peer| async move {
        send(&mut peer, json!({"event_type": "interaction.status_update", "status": "in_progress", "usage": usage(10_000, 1_000)})).await;
        assert_eq!(receive(&mut peer).await["event_type"], "interaction.cancel");
        send(&mut peer, json!({"event_type": "interaction.cancelled", "usage": usage(10_000, 1_000)})).await;
        close(&mut peer).await;
    })
    .await;
    // Room for the first hold (49,152 micro-USD), not a second.
    let (scope, ledger, sink) = metered(60_000);
    let session = model(&rest, &url)
        .with_scope(scope)
        .connect_session(RealtimeConfig::default())
        .await
        .unwrap();
    let mut refused = false;
    while let Some(event) =
        tokio::time::timeout(Duration::from_secs(5), session.next_event()).await.unwrap()
    {
        if let Err(RealtimeError::SpendRefused(_)) = event {
            refused = true;
        }
    }
    assert!(refused);
    // The usage that happened is committed through the hold kept open.
    assert_eq!(spent(&ledger).await, 19_500);
    assert_eq!(sink.receipts().await.len(), 1);
    server.await.unwrap();
}

#[tokio::test]
async fn an_unpriced_model_under_a_cost_cap_refuses_before_creating_anything() {
    let rest = rest().await;
    let (scope, _, _) = metered(10_000_000);
    let model = GeminiInteractionsModel::new(KEY, "gemini-live-duplex-1")
        .with_endpoints(format!("{}/v1beta", rest.uri()), "ws://127.0.0.1:9/unused")
        .with_scope(scope);
    assert!(model.pricing().is_none());
    let refused = model.connect(RealtimeConfig::default()).await.err().expect("refused");
    assert!(matches!(refused, RealtimeError::SpendRefused(_)), "{refused}");
    assert!(rest.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn create_errors_keep_the_service_code() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/interactions"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": {
            "message": "store=true is not supported for this model; set store=false.", "code": "invalid_request"}})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1beta/interactions"))
        .respond_with(ResponseTemplate::new(401).set_body_json(
            json!({"error": {"message": "API key not valid.", "code": "unauthenticated"}}),
        ))
        .mount(&server)
        .await;
    let model = model(&server, "ws://127.0.0.1:9/unused");
    let refused = model.connect(RealtimeConfig::default()).await.err().unwrap();
    assert!(
        matches!(&refused, RealtimeError::ServerError { code, message } if code == "invalid_request" && message.contains("store=false")),
        "{refused}"
    );
    let refused = model.connect(RealtimeConfig::default()).await.err().unwrap();
    assert!(matches!(refused, RealtimeError::AuthError(_)), "{refused}");
    assert!(!format!("{model:?}").contains(KEY));
}

#[tokio::test]
async fn a_refused_connect_frame_fails_the_connect() {
    let rest = rest().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/live", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut peer = tokio_tungstenite::accept_async(stream).await.unwrap();
        let _connect = receive(&mut peer).await;
        send(&mut peer, json!({"event_type": "error", "error": {"message": "Unknown parameter 'interaction_id'.", "code": "parameter_unknown"}})).await;
    });
    let refused = model(&rest, &url).connect(RealtimeConfig::default()).await.err().unwrap();
    assert!(
        matches!(&refused, RealtimeError::ServerError { code, .. } if code == "parameter_unknown"),
        "{refused}"
    );
    server.await.unwrap();
}

/// A runner on the scripted service whose `get_time` handler counts its runs: the service
/// calls `get_time` once, and the script returns the result the runner sent.
async fn runner_call(
    configure: impl FnOnce(
        adk_realtime::runner::RealtimeRunnerBuilder,
    ) -> adk_realtime::runner::RealtimeRunnerBuilder,
) -> (Value, usize) {
    let rest = rest().await;
    let (sent, result) = oneshot::channel();
    let (url, server) = live(|mut peer| async move {
        send(&mut peer, json!({"event_type": "function_call", "call_id": "call_1", "name": "get_time", "arguments": {"city": "Nairobi"}})).await;
        let _ = sent.send(receive(&mut peer).await);
        close(&mut peer).await;
    })
    .await;
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&runs);
    let builder = adk_realtime::RealtimeRunner::builder()
        .model(Arc::new(model(&rest, &url)))
        .tool_fn(adk_realtime::config::ToolDefinition::new("get_time"), move |_call| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(json!({"time": "09:30"}))
        });
    let runner = configure(builder).build().unwrap();
    runner.connect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), runner.run()).await.unwrap().unwrap();
    server.await.unwrap();
    (result.await.unwrap(), runs.load(std::sync::atomic::Ordering::SeqCst))
}

#[tokio::test]
async fn a_runner_runs_an_allowed_call_through_the_governed_path() {
    let (result, runs) = runner_call(|builder| builder).await;
    assert_eq!(runs, 1);
    assert_eq!(
        result,
        json!({"event_type": "function_result", "call_id": "call_1", "name": "get_time", "is_error": false, "result": {"time": "09:30"}})
    );
}

#[tokio::test]
async fn a_runner_answers_a_call_its_policy_denies_with_an_error_result() {
    let (result, runs) = runner_call(|builder| {
        builder.tool_governance(
            adk_core::RunConfig::builder()
                .tool_policy(Arc::new(
                    adk_core::DeclarativePolicy::builder().allow("other_tool").build(),
                ))
                .build(),
            adk_core::ApprovalScope::new("voice", "user-1", "call-42"),
        )
    })
    .await;
    assert_eq!(runs, 0);
    assert_eq!(
        (result["call_id"].as_str(), result["is_error"].as_bool()),
        (Some("call_1"), Some(true))
    );
    assert!(result["result"]["error"].as_str().unwrap().contains("get_time"), "{result}");
}

/// Plays a recorded session's server frames, in order, to a fresh session.
#[tokio::test]
async fn the_recorded_tool_call_session_replays_to_the_expected_events() {
    let recorded: Vec<Value> =
        include_str!("fixtures/gemini_interactions/live_tool_call_update_complete.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
    let frames: Vec<Value> = recorded
        .iter()
        .filter(|record| {
            record["dir"] == "ws.recv" && record["frame"]["event_type"] != "interaction.connected"
        })
        .map(|record| record["frame"].clone())
        .collect();
    let rest = rest().await;
    let (url, server) = live(move |mut peer| async move {
        for frame in frames {
            send(&mut peer, frame).await;
        }
        close(&mut peer).await;
    })
    .await;
    let session = model(&rest, &url).connect(RealtimeConfig::default()).await.unwrap();
    let mut events = Vec::new();
    while let Some(event) = session.next_event().await {
        events.push(event.unwrap());
    }
    let calls: Vec<(&str, &str)> = events
        .iter()
        .filter_map(|e| match e {
            ServerEvent::FunctionCallDone { name, arguments, .. } => {
                Some((name.as_str(), arguments.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(calls, [("get_time", r#"{"city":"Paris"}"#)]);
    let transcripts: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            ServerEvent::TranscriptDone { transcript, .. } => Some(transcript.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(transcripts, ["It is fourteen oh five in Paris.", "Merci beaucoup."]);
    let totals: u64 = events
        .iter()
        .filter_map(|e| match e {
            ServerEvent::ResponseDone { response, .. } => {
                response["usageMetadata"]["totalTokenCount"].as_u64()
            }
            _ => None,
        })
        .sum();
    assert_eq!(totals, 959, "the responses' usage sums to the interaction's final total");
    server.await.unwrap();
}

/// The live checks of issue #1622 against the service. Needs `GEMINI_API_KEY` or
/// `GOOGLE_API_KEY`; spends a few hundred tokens.
#[tokio::test]
#[ignore = "calls the Gemini Live Interactions API; needs GEMINI_API_KEY or GOOGLE_API_KEY"]
async fn live_a_text_turn_answers_in_audio_with_a_transcript_and_usage() {
    let key = std::env::var("GEMINI_API_KEY")
        .or_else(|_| std::env::var("GOOGLE_API_KEY"))
        .expect("a key");
    let session = GeminiInteractionsModel::new(key, "gemini-live-1")
        .connect_session(
            RealtimeConfig::default().with_instruction("Answer in at most five words."),
        )
        .await
        .unwrap();
    session.send_text("Say hello.").await.unwrap();
    let mut audio = 0;
    let mut transcript = String::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(30), session.next_event())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            ServerEvent::AudioDelta { delta, .. } => audio += delta.len(),
            ServerEvent::TranscriptDelta { delta, .. } => transcript.push_str(&delta),
            ServerEvent::ResponseDone { response, .. } => {
                assert!(response["usageMetadata"]["totalTokenCount"].as_u64().unwrap() > 0);
                break;
            }
            _ => {}
        }
    }
    assert!(audio > 0 && !transcript.is_empty());
    session.close().await.unwrap();
    assert!(!session.is_connected());
}

#[tokio::test]
#[ignore = "calls the Gemini Live Interactions API; needs GEMINI_API_KEY or GOOGLE_API_KEY"]
async fn live_a_tool_call_round_trips() {
    let key = std::env::var("GEMINI_API_KEY")
        .or_else(|_| std::env::var("GOOGLE_API_KEY"))
        .expect("a key");
    let tool = adk_realtime::config::ToolDefinition::new("get_time")
        .with_description("Current local time in a city.")
        .with_parameters(json!({"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}));
    let session = GeminiInteractionsModel::new(key, "gemini-live-1")
        .connect_session(
            RealtimeConfig::default().with_instruction("Use tools when asked.").with_tool(tool),
        )
        .await
        .unwrap();
    session.send_text("What time is it in Paris? Use the tool.").await.unwrap();
    let mut answered = false;
    loop {
        match tokio::time::timeout(Duration::from_secs(30), session.next_event())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            ServerEvent::FunctionCallDone { call_id, name, .. } => {
                assert_eq!(name, "get_time");
                session
                    .send_tool_response(ToolResponse::new(call_id, json!({"time": "14:05"})))
                    .await
                    .unwrap();
                answered = true;
            }
            ServerEvent::ResponseDone { .. } if answered => break,
            _ => {}
        }
    }
    session.close().await.unwrap();
}
