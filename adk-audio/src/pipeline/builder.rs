//! Audio pipeline builder for composing processing topologies.

use std::collections::HashMap;
use std::sync::Arc;

use adk_core::identity::{SessionId, UserId};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService};
use tokio::sync::{RwLock, mpsc, oneshot};

use crate::error::{AudioError, AudioResult};
use crate::pipeline::handle::PipelineHandle;
use crate::pipeline::types::{PipelineInput, PipelineMetrics, PipelineOutput};
use crate::pipeline::voice_agent::{Conversation, VoiceAgent};
use crate::traits::{
    AudioProcessor, FxChain, MusicProvider, SttProvider, TtsProvider, TtsRequest, VadProcessor,
};

/// The app name and user of the conversation [`AudioPipelineBuilder::agent`] starts.
const APP_NAME: &str = "adk-audio";
const USER_ID: &str = "caller";

/// Builder for constructing audio pipelines.
///
/// # Example
///
/// ```ignore
/// let handle = AudioPipelineBuilder::new()
///     .tts(my_tts)
///     .stt(my_stt)
///     .vad(my_vad)
///     .agent(my_agent)
///     .build_voice_agent()?;
/// ```
pub struct AudioPipelineBuilder {
    tts: Option<Arc<dyn TtsProvider>>,
    stt: Option<Arc<dyn SttProvider>>,
    music: Option<Arc<dyn MusicProvider>>,
    vad: Option<Arc<dyn VadProcessor>>,
    pre_fx: Option<FxChain>,
    post_fx: Option<FxChain>,
    agent: Option<Arc<dyn adk_core::Agent>>,
    conversation: Option<Conversation>,
    buffer_size: usize,
    /// Desktop audio capture source (microphone).
    #[cfg(feature = "desktop-audio")]
    capture: Option<crate::desktop::capture::AudioCapture>,
    /// Desktop audio playback sink (speaker).
    #[cfg(feature = "desktop-audio")]
    playback: Option<crate::desktop::playback::AudioPlayback>,
}

impl AudioPipelineBuilder {
    /// Create a new builder with default settings.
    pub fn new() -> Self {
        Self {
            tts: None,
            stt: None,
            music: None,
            vad: None,
            pre_fx: None,
            post_fx: None,
            agent: None,
            conversation: None,
            buffer_size: 32,
            #[cfg(feature = "desktop-audio")]
            capture: None,
            #[cfg(feature = "desktop-audio")]
            playback: None,
        }
    }

    /// Set the TTS provider.
    pub fn tts(mut self, tts: Arc<dyn TtsProvider>) -> Self {
        self.tts = Some(tts);
        self
    }

    /// Set the STT provider.
    pub fn stt(mut self, stt: Arc<dyn SttProvider>) -> Self {
        self.stt = Some(stt);
        self
    }

    /// Set the music generation provider.
    pub fn music(mut self, music: Arc<dyn MusicProvider>) -> Self {
        self.music = Some(music);
        self
    }

    /// Set the VAD processor.
    pub fn vad(mut self, vad: Arc<dyn VadProcessor>) -> Self {
        self.vad = Some(vad);
        self
    }

    /// Set the pre-processing FX chain (applied before STT/VAD).
    pub fn pre_fx(mut self, fx: FxChain) -> Self {
        self.pre_fx = Some(fx);
        self
    }

    /// Set the post-processing FX chain (applied after TTS).
    pub fn post_fx(mut self, fx: FxChain) -> Self {
        self.post_fx = Some(fx);
        self
    }

    /// Set the agent for voice agent pipelines.
    ///
    /// The agent runs in a conversation of its own, kept in memory for as long as the
    /// pipeline runs. Use [`runner`](Self::runner) to keep the conversation in your session
    /// service or to govern the runs.
    pub fn agent(mut self, agent: Arc<dyn adk_core::Agent>) -> Self {
        self.agent = Some(agent);
        self
    }

    /// Runs the voice agent through your own `Runner`, in place of [`agent`](Self::agent).
    ///
    /// Each turn is one run in the session `session_id` of `user_id`, which must exist in the
    /// runner's session service, under the runner's policies, budget and ledgers.
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use adk_audio::AudioPipelineBuilder;
    /// use adk_core::identity::{SessionId, UserId};
    /// use adk_runner::Runner;
    ///
    /// fn for_caller(runner: Arc<Runner>, user: UserId, session: SessionId) -> AudioPipelineBuilder {
    ///     AudioPipelineBuilder::new().runner(runner, user, session)
    /// }
    /// ```
    pub fn runner(mut self, runner: Arc<Runner>, user_id: UserId, session_id: SessionId) -> Self {
        self.conversation = Some(Conversation { runner, user_id, session_id });
        self
    }

    /// Set the channel buffer size (default: 32).
    pub fn buffer_size(mut self, size: usize) -> Self {
        self.buffer_size = size;
        self
    }

    /// Set the audio capture source for desktop pipelines.
    ///
    /// When both `capture` and `playback` are configured, `build_voice_agent()`
    /// will store them for the caller to wire into the pipeline's input/output
    /// channels.
    ///
    /// Only available when the `desktop-audio` feature is enabled.
    #[cfg(feature = "desktop-audio")]
    pub fn capture(mut self, capture: crate::desktop::capture::AudioCapture) -> Self {
        self.capture = Some(capture);
        self
    }

    /// Set the audio playback sink for desktop pipelines.
    ///
    /// When both `capture` and `playback` are configured, `build_voice_agent()`
    /// will store them for the caller to wire into the pipeline's input/output
    /// channels.
    ///
    /// Only available when the `desktop-audio` feature is enabled.
    #[cfg(feature = "desktop-audio")]
    pub fn playback(mut self, playback: crate::desktop::playback::AudioPlayback) -> Self {
        self.playback = Some(playback);
        self
    }

    /// Build a TTS-only pipeline (Text → TTS → Audio).
    pub fn build_tts(self) -> AudioResult<PipelineHandle> {
        let tts = self.tts.ok_or_else(|| {
            AudioError::PipelineClosed("TTS pipeline requires a TtsProvider".into())
        })?;

        let (input_tx, mut input_rx) = mpsc::channel::<PipelineInput>(self.buffer_size);
        let (output_tx, output_rx) = mpsc::channel::<PipelineOutput>(self.buffer_size);
        let metrics = Arc::new(RwLock::new(PipelineMetrics::default()));
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();

        let m = metrics.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    input = input_rx.recv() => {
                        let Some(PipelineInput::Text(text)) = input else {
                            if input.is_none() { break; }
                            continue;
                        };
                        let request = TtsRequest { text, ..Default::default() };
                        if let Ok(frame) = tts.synthesize(&request).await {
                            let mut metrics = m.write().await;
                            metrics.total_audio_ms += frame.duration_ms as u64;
                            let _ = output_tx.send(PipelineOutput::Audio(frame)).await;
                        }
                    }
                }
            }
        });

        Ok(PipelineHandle::new(input_tx, output_rx, metrics, shutdown_tx))
    }

    /// Build an STT-only pipeline (Audio → STT → Transcript).
    pub fn build_stt(self) -> AudioResult<PipelineHandle> {
        let stt = self.stt.ok_or_else(|| {
            AudioError::PipelineClosed("STT pipeline requires an SttProvider".into())
        })?;

        let (input_tx, mut input_rx) = mpsc::channel::<PipelineInput>(self.buffer_size);
        let (output_tx, output_rx) = mpsc::channel::<PipelineOutput>(self.buffer_size);
        let metrics = Arc::new(RwLock::new(PipelineMetrics::default()));
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();

        let m = metrics.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    input = input_rx.recv() => {
                        let Some(PipelineInput::Audio(frame)) = input else {
                            if input.is_none() { break; }
                            continue;
                        };
                        let opts = crate::traits::SttOptions::default();
                        if let Ok(transcript) = stt.transcribe(&frame, &opts).await {
                            let mut metrics = m.write().await;
                            metrics.total_audio_ms += frame.duration_ms as u64;
                            let _ = output_tx.send(PipelineOutput::Transcript(transcript)).await;
                        }
                    }
                }
            }
        });

        Ok(PipelineHandle::new(input_tx, output_rx, metrics, shutdown_tx))
    }

    /// Build a voice agent pipeline (Audio → VAD → STT → Agent → TTS → Audio).
    ///
    /// Requires `tts`, `stt`, `vad`, and either `agent` or `runner` to be set.
    ///
    /// Each thing the caller says, and each [`PipelineInput::Text`], is one run of the agent
    /// in one conversation. Its text is spoken sentence by sentence as it is generated;
    /// thinking and tool output are not. When a turn fails, the failure is logged, no further
    /// sentence is spoken, and the next turn runs.
    ///
    /// Input that arrives during a turn waits for its end, so the caller cannot interrupt the
    /// agent. `adk-realtime` has voice agents that can be interrupted.
    ///
    /// When the `desktop-audio` feature is enabled and both `capture` and `playback`
    /// are configured, the caller should use the returned [`PipelineHandle`] to wire
    /// the capture stream into `input_tx` and route `output_rx` audio frames to
    /// playback. Starting capture requires a device ID and a `CaptureConfig` (with the `desktop-audio` feature),
    /// and playback requires a device ID, so the builder stores the instances and
    /// the caller completes the wiring at runtime.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::PipelineClosed`] when a required component is missing, when both
    /// `agent` and `runner` are set, or when the agent's runner cannot be built.
    pub fn build_voice_agent(self) -> AudioResult<PipelineHandle> {
        let (conversation, new_session) = match (self.agent, self.conversation) {
            (Some(_), Some(_)) => {
                return Err(AudioError::PipelineClosed(
                    "voice agent pipeline takes either an agent or a runner, not both".into(),
                ));
            }
            (Some(agent), None) => {
                let sessions = Arc::new(InMemorySessionService::new());
                let session_id = SessionId::generate();
                let request = CreateRequest {
                    app_name: APP_NAME.into(),
                    user_id: USER_ID.into(),
                    session_id: Some(session_id.to_string()),
                    state: HashMap::new(),
                };
                let runner = Runner::builder()
                    .app_name(APP_NAME)
                    .agent(agent)
                    .session_service(sessions.clone())
                    .build()
                    .map_err(|error| AudioError::PipelineClosed(error.to_string()))?;
                let conversation = Conversation {
                    runner: Arc::new(runner),
                    user_id: UserId::new_unchecked(USER_ID),
                    session_id,
                };
                (Some(conversation), Some((sessions, request)))
            }
            (None, conversation) => (conversation, None),
        };
        let missing: Vec<&str> = [
            ("tts", self.tts.is_none()),
            ("stt", self.stt.is_none()),
            ("vad", self.vad.is_none()),
            ("agent", conversation.is_none()),
        ]
        .into_iter()
        .filter_map(|(name, missing)| missing.then_some(name))
        .collect();
        let (Some(tts), Some(stt), Some(vad), Some(conversation)) =
            (self.tts, self.stt, self.vad, conversation)
        else {
            return Err(AudioError::PipelineClosed(format!(
                "voice agent pipeline requires: {}",
                missing.join(", ")
            )));
        };

        let (input_tx, input_rx) = mpsc::channel::<PipelineInput>(self.buffer_size);
        let (output_tx, output_rx) = mpsc::channel::<PipelineOutput>(self.buffer_size);
        let metrics = Arc::new(RwLock::new(PipelineMetrics::default()));
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let voice_agent = VoiceAgent {
            stt,
            tts,
            vad,
            conversation,
            pre_fx: self.pre_fx,
            post_fx: self.post_fx,
            metrics: metrics.clone(),
            output_tx,
        };
        tokio::spawn(async move {
            if let Some((sessions, request)) = new_session
                && let Err(error) = sessions.create(request).await
            {
                tracing::error!(error = %error, "voice agent session was not created");
                return;
            }
            voice_agent.run(input_rx, shutdown_rx).await;
        });

        // When desktop-audio is enabled and both capture and playback are
        // configured, wire them into the pipeline's input/output channels.
        // Starting capture requires a device_id and CaptureConfig, and
        // playback requires a device_id — these are runtime parameters.
        // The caller should:
        //   1. Call `capture.start_capture(device_id, &config)` to get an AudioStream
        //   2. Spawn a task that reads from the AudioStream and sends
        //      `PipelineInput::Audio(frame)` into `handle.input_tx`
        //   3. Spawn a task that reads `PipelineOutput::Audio(frame)` from
        //      `handle.output_rx` and calls `playback.play(device_id, &frame)`
        #[cfg(feature = "desktop-audio")]
        if self.capture.is_some() && self.playback.is_some() {
            tracing::info!(
                "desktop audio capture and playback configured — caller must wire \
                 capture stream to input_tx and output_rx to playback using device \
                 IDs at runtime"
            );
        }

        Ok(PipelineHandle::new(input_tx, output_rx, metrics, shutdown_tx))
    }

    /// Build a transform-only pipeline (Audio → FxChain → Audio).
    pub fn build_transform(self) -> AudioResult<PipelineHandle> {
        let pre_fx = self.pre_fx.unwrap_or_default();

        let (input_tx, mut input_rx) = mpsc::channel::<PipelineInput>(self.buffer_size);
        let (output_tx, output_rx) = mpsc::channel::<PipelineOutput>(self.buffer_size);
        let metrics = Arc::new(RwLock::new(PipelineMetrics::default()));
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();

        let m = metrics.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    input = input_rx.recv() => {
                        let Some(PipelineInput::Audio(frame)) = input else {
                            if input.is_none() { break; }
                            continue;
                        };
                        if let Ok(processed) = pre_fx.process(&frame).await {
                            let mut metrics = m.write().await;
                            metrics.total_audio_ms += processed.duration_ms as u64;
                            let _ = output_tx.send(PipelineOutput::Audio(processed)).await;
                        }
                    }
                }
            }
        });

        Ok(PipelineHandle::new(input_tx, output_rx, metrics, shutdown_tx))
    }

    /// Build a music generation pipeline (Text → MusicProvider → Audio).
    pub fn build_music(self) -> AudioResult<PipelineHandle> {
        let music = self.music.ok_or_else(|| {
            AudioError::PipelineClosed("Music pipeline requires a MusicProvider".into())
        })?;

        let (input_tx, mut input_rx) = mpsc::channel::<PipelineInput>(self.buffer_size);
        let (output_tx, output_rx) = mpsc::channel::<PipelineOutput>(self.buffer_size);
        let metrics = Arc::new(RwLock::new(PipelineMetrics::default()));
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();

        let m = metrics.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    input = input_rx.recv() => {
                        let Some(PipelineInput::Text(prompt)) = input else {
                            if input.is_none() { break; }
                            continue;
                        };
                        let request = crate::traits::MusicRequest {
                            prompt,
                            ..Default::default()
                        };
                        if let Ok(frame) = music.generate(&request).await {
                            let mut metrics = m.write().await;
                            metrics.total_audio_ms += frame.duration_ms as u64;
                            let _ = output_tx.send(PipelineOutput::Audio(frame)).await;
                        }
                    }
                }
            }
        });

        Ok(PipelineHandle::new(input_tx, output_rx, metrics, shutdown_tx))
    }
}

impl Default for AudioPipelineBuilder {
    fn default() -> Self {
        Self::new()
    }
}
