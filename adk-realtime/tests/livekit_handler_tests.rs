//! `LiveKitEventHandler` over a stand-in for the LiveKit SDK.
//!
//! The `livekit` feature links libwebrtc, so no test that needs it runs in CI. These compile
//! the handler's source against the two SDK types it uses, which also runs its unit tests.

#![cfg(not(feature = "livekit"))]

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;

// What `handler.rs` imports from `crate` and from `livekit`.
extern crate self as livekit;
use adk_realtime::{error, runner};

#[path = "../src/livekit/handler.rs"]
mod handler;

mod webrtc {
    pub mod audio_frame {
        use std::borrow::Cow;

        #[derive(Debug, PartialEq)]
        pub struct AudioFrame<'a> {
            pub data: Cow<'a, [i16]>,
            pub sample_rate: u32,
            pub num_channels: u32,
            pub samples_per_channel: u32,
        }
    }

    pub mod audio_source {
        pub mod native {
            use std::borrow::Cow;
            use std::sync::Arc;

            use parking_lot::Mutex;

            use crate::webrtc::audio_frame::AudioFrame;

            /// Keeps the frames it is given.
            #[derive(Clone, Default)]
            pub struct NativeAudioSource {
                pub frames: Arc<Mutex<Vec<AudioFrame<'static>>>>,
            }

            impl NativeAudioSource {
                pub async fn capture_frame(
                    &self,
                    frame: &AudioFrame<'_>,
                ) -> Result<(), std::fmt::Error> {
                    self.frames.lock().push(AudioFrame {
                        data: Cow::Owned(frame.data.to_vec()),
                        sample_rate: frame.sample_rate,
                        num_channels: frame.num_channels,
                        samples_per_channel: frame.samples_per_channel,
                    });
                    Ok(())
                }
            }
        }
    }
}

use handler::LiveKitEventHandler;
use runner::EventHandler;
use webrtc::audio_frame::AudioFrame;
use webrtc::audio_source::native::NativeAudioSource;

/// Writes down every event it hears.
#[derive(Clone, Default)]
struct Heard(Arc<Mutex<Vec<String>>>);

impl Heard {
    fn note(&self, event: String) -> error::Result<()> {
        self.0.lock().push(event);
        Ok(())
    }
}

#[async_trait]
impl EventHandler for Heard {
    async fn on_audio(&self, audio: &[u8], item_id: &str) -> error::Result<()> {
        self.note(format!("audio {item_id} {audio:?}"))
    }
    async fn on_text(&self, text: &str, item_id: &str) -> error::Result<()> {
        self.note(format!("text {item_id} {text}"))
    }
    async fn on_transcript(&self, transcript: &str, item_id: &str) -> error::Result<()> {
        self.note(format!("transcript {item_id} {transcript}"))
    }
    async fn on_speech_started(&self, audio_start_ms: u64) -> error::Result<()> {
        self.note(format!("speech started {audio_start_ms}"))
    }
    async fn on_speech_stopped(&self, audio_end_ms: u64) -> error::Result<()> {
        self.note(format!("speech stopped {audio_end_ms}"))
    }
    async fn on_response_done(&self) -> error::Result<()> {
        self.note("response done".to_string())
    }
    async fn on_disconnect(&self) -> error::Result<()> {
        self.note("disconnect".to_string())
    }
    async fn on_error(&self, error: &error::RealtimeError) -> error::Result<()> {
        self.note(format!("error {error}"))
    }
}

/// The application's handler hears each event as if nothing wrapped it, the end of the session
/// included.
#[tokio::test]
async fn every_event_reaches_the_inner_handler() {
    async fn play(handler: &impl EventHandler) {
        handler.on_audio(&[1, 0, 2, 0], "item").await.unwrap();
        handler.on_text("hello", "item").await.unwrap();
        handler.on_transcript("hello", "item").await.unwrap();
        handler.on_speech_started(10).await.unwrap();
        handler.on_speech_stopped(20).await.unwrap();
        handler.on_response_done().await.unwrap();
        handler.on_error(&error::RealtimeError::connection("lost")).await.unwrap();
        handler.on_disconnect().await.unwrap();
    }
    let (direct, wrapped) = (Heard::default(), Heard::default());
    let source = NativeAudioSource::default();
    play(&direct).await;
    play(&LiveKitEventHandler::new(wrapped.clone(), source.clone(), 24_000, 1)).await;

    assert_eq!(direct.0.lock().len(), 8);
    assert_eq!(*wrapped.0.lock(), *direct.0.lock());
    let frame = AudioFrame {
        data: vec![1, 2].into(),
        sample_rate: 24_000,
        num_channels: 1,
        samples_per_channel: 2,
    };
    assert_eq!(*source.frames.lock(), [frame]);
}
