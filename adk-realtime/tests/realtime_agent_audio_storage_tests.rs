//! `RealtimeAgent` streams the model's speech as partial events and stores each spoken reply
//! once, whole.

#![cfg(feature = "scripted")]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Content, Event, Part};
use adk_realtime::scripted::{self, ScriptedRealtimeModel, ScriptedReply};
use adk_realtime::{RealtimeAgent, ServerEvent};
use adk_runner::Runner;
use adk_session::{CreateRequest, GetRequest, InMemorySessionService, SessionService};
use futures::StreamExt;
use serde_json::json;

const APP: &str = "voice-app";
const USER: &str = "ana";
const SESSION: &str = "s1";

/// The size of the WAV header ahead of the samples.
const WAV_HEADER: usize = 44;

fn speech(item_id: &str, samples: [u8; 2]) -> ServerEvent {
    ServerEvent::AudioDelta {
        event_id: "evt".to_string(),
        response_id: String::new(),
        item_id: item_id.to_string(),
        output_index: 0,
        content_index: 0,
        delta: samples.to_vec(),
    }
}

fn speech_done(item_id: &str) -> ServerEvent {
    ServerEvent::AudioDone {
        event_id: "evt".to_string(),
        response_id: String::new(),
        item_id: item_id.to_string(),
        output_index: 0,
        content_index: 0,
    }
}

fn done() -> ServerEvent {
    scripted::response_done(json!({}))
}

/// Every piece of audio in `events`, with its MIME type.
fn audio(events: &[Event]) -> Vec<(String, Vec<u8>)> {
    events
        .iter()
        .filter_map(|event| event.llm_response.content.as_ref())
        .flat_map(|content| &content.parts)
        .filter_map(|part| match part {
            Part::InlineData { mime_type, data, .. } => Some((mime_type.clone(), data.clone())),
            _ => None,
        })
        .collect()
}

/// Runs the agent once over `script` and returns what it streamed and what was stored.
async fn run(script: Vec<ServerEvent>) -> (Vec<Event>, Vec<Event>) {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: APP.to_string(),
            user_id: USER.to_string(),
            session_id: Some(SESSION.to_string()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let model = ScriptedRealtimeModel::new(vec![ScriptedReply::new(script).on_text()])
        .with_idle_timeout(Duration::from_millis(100));
    let agent = RealtimeAgent::builder("voice").model(Arc::new(model)).build().unwrap();
    let runner = Runner::builder()
        .app_name(APP)
        .agent(Arc::new(agent))
        .session_service(sessions.clone() as Arc<dyn SessionService>)
        .build()
        .unwrap();
    let streamed = runner
        .run_str(USER, SESSION, Content::new("user").with_text("Hello"))
        .await
        .unwrap()
        .map(Result::unwrap)
        .collect()
        .await;
    let stored = sessions
        .get(GetRequest {
            app_name: APP.to_string(),
            user_id: USER.to_string(),
            session_id: SESSION.to_string(),
            num_recent_events: None,
            after: None,
        })
        .await
        .unwrap()
        .events()
        .all();
    (streamed, stored)
}

/// The stored replies: one WAV each, and no raw chunk.
fn assert_stored(stored: &[Event], replies: &[&[u8]]) {
    let stored = audio(stored);
    assert!(stored.iter().all(|(mime_type, _)| mime_type == "audio/wav"), "{stored:?}");
    let samples: Vec<&[u8]> = stored.iter().map(|(_, wav)| &wav[WAV_HEADER..]).collect();
    assert_eq!(samples, replies);
}

#[tokio::test]
async fn each_reply_is_stored_once_and_its_chunks_are_not() {
    let (streamed, stored) = run(vec![
        speech("a", [1, 2]),
        speech("a", [3, 4]),
        speech_done("a"),
        done(),
        speech("b", [5, 6]),
        speech_done("b"),
        done(),
    ])
    .await;

    let chunks: Vec<_> =
        audio(&streamed).into_iter().filter(|(mime_type, _)| mime_type == "audio/pcm").collect();
    assert_eq!(chunks.len(), 3, "every chunk still reaches the client: {chunks:?}");
    assert_stored(&stored, &[&[1, 2, 3, 4], &[5, 6]]);
}

/// Gemini Live names no item and sends no `AudioDone`: a reply ends with its response.
#[tokio::test]
async fn a_reply_without_an_end_of_audio_is_stored_when_its_response_ends() {
    let (_, stored) =
        run(vec![speech("", [1, 2]), speech("", [3, 4]), done(), speech("", [5, 6]), done()]).await;
    assert_stored(&stored, &[&[1, 2, 3, 4], &[5, 6]]);
}
