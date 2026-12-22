//! When the user interrupts, the provider is told how much of the model's speech they heard.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use adk_realtime::audio::{AudioChunk, AudioFormat};
use adk_realtime::config::VadConfig;
use adk_realtime::events::{ClientEvent, ToolResponse};
use adk_realtime::session::{BoxedSession, ContextMutationOutcome};
use adk_realtime::{
    RealtimeConfig, RealtimeModel, RealtimeRunner, RealtimeSession, Result as RtResult, ServerEvent,
};
use async_trait::async_trait;
use futures::Stream;
use parking_lot::Mutex;
use tokio::sync::mpsc;

/// Bytes of PCM16 at 24 kHz that play for a second.
const SECOND: usize = 48_000;

/// A cut the provider was told of: the item, its content part and what was heard of it.
type Truncation = (String, u32, Duration);

#[derive(Clone)]
struct Provider {
    events: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<ServerEvent>>>,
    truncations: Arc<Mutex<Vec<Truncation>>>,
}

#[async_trait]
impl RealtimeSession for Provider {
    fn session_id(&self) -> &str {
        "session"
    }
    fn is_connected(&self) -> bool {
        true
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
    async fn send_tool_response(&self, _response: ToolResponse) -> RtResult<()> {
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
    async fn truncate_audio(
        &self,
        item_id: &str,
        content_index: u32,
        heard: Duration,
    ) -> RtResult<()> {
        self.truncations.lock().push((item_id.to_string(), content_index, heard));
        Ok(())
    }
    async fn send_event(&self, _event: ClientEvent) -> RtResult<()> {
        Ok(())
    }
    async fn next_event(&self) -> Option<RtResult<ServerEvent>> {
        self.events.lock().await.recv().await.map(Ok)
    }
    fn events(&self) -> Pin<Box<dyn Stream<Item = RtResult<ServerEvent>> + Send + '_>> {
        Box::pin(futures::stream::empty())
    }
    async fn close(&self) -> RtResult<()> {
        Ok(())
    }
    async fn mutate_context(&self, _config: RealtimeConfig) -> RtResult<ContextMutationOutcome> {
        Ok(ContextMutationOutcome::Applied)
    }
}

struct ProviderModel(Provider);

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
        Ok(Box::new(self.0.clone()))
    }
}

struct Call {
    runner: RealtimeRunner,
    events: mpsc::UnboundedSender<ServerEvent>,
    truncations: Arc<Mutex<Vec<Truncation>>>,
}

impl Call {
    async fn connected(config: RealtimeConfig) -> Self {
        let (events, incoming) = mpsc::unbounded_channel();
        let truncations = Arc::default();
        let provider = Provider {
            events: Arc::new(tokio::sync::Mutex::new(incoming)),
            truncations: Arc::clone(&truncations),
        };
        let runner = RealtimeRunner::builder()
            .model(Arc::new(ProviderModel(provider)))
            .config(config)
            .build()
            .unwrap();
        runner.connect().await.unwrap();
        Self { runner, events, truncations }
    }

    /// The provider sends `event`, and the runner has handled it.
    async fn receives(&self, event: ServerEvent) {
        self.events.send(event).unwrap();
        tokio::time::timeout(Duration::from_secs(5), self.runner.next_event())
            .await
            .expect("the runner is stalled")
            .expect("the session ended")
            .unwrap();
    }
}

fn speech(item_id: &str, bytes: usize) -> ServerEvent {
    ServerEvent::AudioDelta {
        event_id: "evt".to_string(),
        response_id: "r".to_string(),
        item_id: item_id.to_string(),
        output_index: 0,
        content_index: 0,
        delta: vec![0; bytes],
    }
}

fn user_speaks() -> ServerEvent {
    ServerEvent::SpeechStarted { event_id: "evt".to_string(), audio_start_ms: 0 }
}

/// Between `from` and the few seconds a slow machine may add to it.
fn assert_heard(heard: Duration, from: Duration) {
    assert!((from..from + Duration::from_secs(5)).contains(&heard), "{heard:?}, not {from:?}");
}

#[tokio::test]
async fn an_interrupted_reply_is_truncated_to_what_was_heard() {
    let call = Call::connected(RealtimeConfig::default()).await;
    call.receives(speech("reply", 30 * SECOND)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    call.receives(user_speaks()).await;

    let truncations = call.truncations.lock().clone();
    let [(item_id, content_index, heard)] = truncations.as_slice() else {
        panic!("{truncations:?}");
    };
    assert_eq!((item_id.as_str(), *content_index), ("reply", 0));
    assert_heard(*heard, Duration::from_millis(50));

    // What still arrives of it, and a second interruption, change nothing.
    call.receives(speech("reply", SECOND)).await;
    call.receives(user_speaks()).await;
    assert_eq!(call.truncations.lock().len(), 1);
}

#[tokio::test]
async fn the_reported_position_is_used() {
    let call = Call::connected(RealtimeConfig::default()).await;
    call.receives(speech("reply", 30 * SECOND)).await;
    call.runner.report_playback("reply", Duration::from_secs(12));
    call.receives(user_speaks()).await;
    let heard = call.truncations.lock()[0].2;
    assert_heard(heard, Duration::from_secs(12));
}

#[tokio::test]
async fn a_reply_heard_to_its_end_is_left_alone() {
    let call = Call::connected(RealtimeConfig::default()).await;
    call.receives(speech("reply", SECOND / 100)).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    call.receives(user_speaks()).await;
    assert_eq!(*call.truncations.lock(), []);
}

/// With `interrupt_response: false` the reply goes on while the user speaks; the application
/// interrupts it.
#[tokio::test]
async fn speech_that_does_not_interrupt_truncates_nothing() {
    let vad = VadConfig::server_vad().with_interrupt(false);
    let call = Call::connected(RealtimeConfig::default().with_vad(vad)).await;
    call.receives(speech("reply", 30 * SECOND)).await;
    call.receives(user_speaks()).await;
    assert_eq!(*call.truncations.lock(), []);

    call.runner.interrupt().await.unwrap();
    assert_eq!(call.truncations.lock().len(), 1);
}
