//! A server's sideband on a session another transport carries (`/attach`).

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use super::config::{LiveAudioFormat, LiveConfig};
use super::decisions::DecisionSets;
use super::events::LiveSessionInfo;
use super::rest::check_resource_id;
use super::session::{LiveSession, LiveSessions, Shape, UNKNOWN_DELEGATION};
use crate::error::Result;

/// Event IDs a sideband remembers; the replay after an attach covers three seconds.
const DELIVERED_MEMORY: usize = 4_096;

/// The event IDs already delivered, oldest dropped first.
#[derive(Debug, Default)]
pub(crate) struct EventIds {
    order: VecDeque<String>,
    seen: HashSet<String>,
}

impl EventIds {
    /// Records `id` and returns whether it is new.
    pub(crate) fn first(&mut self, id: &str) -> bool {
        if self.seen.contains(id) {
            return false;
        }
        if self.order.len() == DELIVERED_MEMORY
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.order.push_back(id.to_string());
        self.seen.insert(id.to_string());
        true
    }
}

/// A server's connection to a session that a browser (WebRTC), a phone call (SIP) or another
/// WebSocket carries (`wss://…/v1/live/sessions/{id}/attach`).
///
/// The server observes the session and controls it — context appends, delegation updates,
/// mute, close, DTMF on a call — while the API key and the business logic stay off the page.
/// Each [`attach`](Self::attach) returns a [`LiveSession`] that reads the same [`LiveEvent`]s,
/// plus [`LiveEvent::ReflectedAudio`].
///
/// | Rule | Behaviour |
/// |------|-----------|
/// | Replay | An attach replays the last three seconds; every event already delivered by an earlier attach of this sideband is skipped by its `event_id`, so a delegation is not run twice |
/// | Audio | A sideband sends none: `append_audio` and `play_fixture` are refused. Reflected audio carries no `event_id` and is never deduplicated |
/// | Ownership | Give each action one owner, the browser or the server, so it does not run twice |
/// | Delegation type | Not reported to a sideband, so delegation IDs are never refused before sending |
/// | End | Reading [`LiveEvent::Closed`] with [`CloseReason::ConnectionLost`](super::CloseReason::ConnectionLost) means this socket dropped, not necessarily the session: attach again |
///
/// # Example
///
/// ```no_run
/// use adk_realtime::openai::live::{LiveContext, LiveEvent, LiveSessions, LiveSideband};
///
/// # async fn run(session_id: String) -> Result<(), Box<dyn std::error::Error>> {
/// let sessions = LiveSessions::new(std::env::var("OPENAI_API_KEY")?);
/// let sideband = LiveSideband::new(sessions, session_id);
/// loop {
///     let live = sideband.attach().await?;
///     while let Ok(event) = live.next_event().await {
///         if let LiveEvent::DelegationCreated { delegation, .. } = event {
///             live.append_context(LiveContext::Thinking, "Looking it up.", Some(&delegation.id)).await?;
///         }
///     }
///     if live.close_reason() != Some(adk_realtime::openai::live::CloseReason::ConnectionLost) {
///         break;
///     }
/// }
/// # Ok(()) }
/// ```
///
/// [`LiveEvent`]: super::LiveEvent
/// [`LiveEvent::ReflectedAudio`]: super::LiveEvent::ReflectedAudio
/// [`LiveEvent::Closed`]: super::LiveEvent::Closed
#[derive(Debug, Clone)]
pub struct LiveSideband {
    sessions: LiveSessions,
    session_id: String,
    delivered: Arc<Mutex<EventIds>>,
    decisions: DecisionSets,
}

impl LiveSideband {
    /// A sideband on session `session_id`, through `sessions`' key and endpoint.
    pub fn new(sessions: LiveSessions, session_id: impl Into<String>) -> Self {
        Self {
            sessions,
            session_id: session_id.into(),
            delivered: Arc::new(Mutex::new(EventIds::default())),
            decisions: DecisionSets::default(),
        }
    }

    /// Reads `decision.event`s against the Decisions delegation and triggers of `config`, the
    /// configuration the session was created or accepted with. Without it they read as
    /// [`LiveEvent::Other`](super::LiveEvent::Other).
    #[must_use]
    pub fn with_config(mut self, config: &LiveConfig) -> Self {
        self.decisions = DecisionSets::from_config(config);
        self
    }

    /// The session the sideband attaches to.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Attaches to the session. Call it again after the socket drops: events this sideband
    /// already delivered are not delivered again.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::ConfigError`](crate::RealtimeError::ConfigError) for a malformed session
    /// ID; otherwise as [`LiveSessions::connect`]'s handshake.
    pub async fn attach(&self) -> Result<LiveSession> {
        check_resource_id("session ID", &self.session_id)?;
        let url = format!("{}/{}/attach", self.sessions.base_url(), self.session_id);
        let transport = self.sessions.socket(&url).await?;
        let info = LiveSessionInfo { id: self.session_id.clone(), ..LiveSessionInfo::default() };
        let shape = Shape { format: LiveAudioFormat::Pcm24k, delegation: UNKNOWN_DELEGATION };
        tracing::debug!(session.id = %self.session_id, "gpt-live sideband attached");
        let session = LiveSession::new(transport, info, shape, Some(Arc::clone(&self.delivered)));
        session.remember_decisions(self.decisions.clone());
        Ok(session)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures::SinkExt;
    use proptest::prelude::*;
    use serde_json::{Value, json};
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    use super::*;
    use crate::error::RealtimeError;
    use crate::openai::live::session::tests::{client, receive};
    use crate::openai::live::{AudioDirection, LiveContext, LiveEvent};

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Any run of events, each attach replaying a tail of what came before, delivers every
        /// ID once, in first-seen order.
        #[test]
        fn replays_deliver_every_event_once(
            ids in proptest::collection::vec(0u16..400, 1..200),
            replays in proptest::collection::vec(0usize..40, 0..6),
        ) {
            let mut stream: Vec<String> = Vec::new();
            let mut sent = 0;
            for (round, tail) in replays.iter().enumerate() {
                let end = (ids.len() * (round + 1) / (replays.len() + 1)).max(sent);
                stream.extend(ids[sent..end].iter().map(|id| format!("evt_{id}")));
                let replay_from = stream.len().saturating_sub(*tail);
                let replay: Vec<String> = stream[replay_from..].to_vec();
                stream.extend(replay);
                sent = end;
            }
            stream.extend(ids[sent..].iter().map(|id| format!("evt_{id}")));

            let mut delivered = EventIds::default();
            let kept: Vec<&String> = stream.iter().filter(|id| delivered.first(id)).collect();
            let mut expected: Vec<&String> = Vec::new();
            for id in &stream {
                if !expected.contains(&id) {
                    expected.push(id);
                }
            }
            prop_assert_eq!(kept, expected);
        }
    }

    #[test]
    fn the_memory_is_bounded() {
        let mut delivered = EventIds::default();
        for id in 0..=DELIVERED_MEMORY {
            assert!(delivered.first(&id.to_string()));
        }
        assert_eq!(delivered.order.len(), DELIVERED_MEMORY);
        assert!(delivered.first("0"), "the oldest ID was forgotten");
        assert!(!delivered.first(&DELIVERED_MEMORY.to_string()));
    }

    async fn send(
        peer: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        event: Value,
    ) {
        peer.send(Message::text(event.to_string())).await.unwrap();
    }

    #[tokio::test]
    async fn an_attach_skips_what_an_earlier_attach_delivered() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v1/live/sessions", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let transcript = |id: &str, delta: &str| json!({"type": "session.input_transcript.delta", "event_id": id, "delta": delta, "start_ms": 0, "end_ms": 1});
            for attach in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let check = |request: &Request, response: Response| {
                    assert_eq!(request.uri().path(), "/v1/live/sessions/live_web1/attach");
                    Ok(response)
                };
                let mut peer = accept_hdr_async(stream, check).await.unwrap();
                if attach == 0 {
                    send(&mut peer, transcript("evt_1", "Where is ")).await;
                    send(
                        &mut peer,
                        json!({"type": "session.delegation.created", "event_id": "evt_2",
                        "delegation": {"id": "del_1", "type": "delegation", "target": "client"}}),
                    )
                    .await;
                    send(&mut peer, json!({"type": "session.input_audio.append", "audio": "AAE="}))
                        .await;
                    send(&mut peer, json!({"type": "session.paused", "event_id": "evt_3"})).await;
                    let append = receive(&mut peer).await;
                    assert_eq!(
                        (append["type"].as_str(), append["delegation_id"].as_str()),
                        (Some("session.thinking.append"), Some("del_1"))
                    );
                } else {
                    // The replay repeats the last events, then the session goes on.
                    send(
                        &mut peer,
                        json!({"type": "session.delegation.created", "event_id": "evt_2",
                        "delegation": {"id": "del_1", "type": "delegation", "target": "client"}}),
                    )
                    .await;
                    send(&mut peer, json!({"type": "session.paused", "event_id": "evt_3"})).await;
                    send(&mut peer, json!({"type": "session.resumed", "event_id": "evt_4"})).await;
                    send(&mut peer, json!({"type": "session.output_audio.delta", "delta": "AAE=", "start_ms": 5, "end_ms": 9})).await;
                }
                peer.close(None).await.unwrap();
            }
        });
        let sideband = LiveSideband::new(client(&url), "live_web1");
        let first = sideband.attach().await.unwrap();
        assert!(first.is_sideband());
        assert!(matches!(first.append_audio(&[0, 0]).await, Err(RealtimeError::ConfigError(_))));
        assert!(matches!(first.play_fixture(&[0, 0]).await, Err(RealtimeError::ConfigError(_))));
        assert!(matches!(first.next_event().await.unwrap(), LiveEvent::InputTranscript { .. }));
        assert!(matches!(first.next_event().await.unwrap(), LiveEvent::DelegationCreated { .. }));
        assert!(matches!(
            first.next_event().await.unwrap(),
            LiveEvent::ReflectedAudio { direction: AudioDirection::Input, .. }
        ));
        assert_eq!(first.next_event().await.unwrap(), LiveEvent::Paused);
        first.append_context(LiveContext::Thinking, "Checking.", Some("del_1")).await.unwrap();
        assert!(first.next_event().await.is_err());

        let second = sideband.attach().await.unwrap();
        assert_eq!(second.next_event().await.unwrap(), LiveEvent::Resumed);
        assert!(matches!(
            second.next_event().await.unwrap(),
            LiveEvent::ReflectedAudio {
                direction: AudioDirection::Output,
                start_ms: Some(5),
                end_ms: Some(9),
                ..
            }
        ));
        tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
        assert!(matches!(
            LiveSideband::new(client(&url), "live_a/b").attach().await,
            Err(RealtimeError::ConfigError(_))
        ));
    }
}
