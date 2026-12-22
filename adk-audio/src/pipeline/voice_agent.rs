//! Voice agent pipeline loop: Audio → VAD → STT → Agent → SentenceChunker → TTS → Audio.

use std::sync::Arc;
use std::time::Instant;

use adk_core::identity::{SessionId, UserId};
use adk_core::{Content, EventTextDeltas, Part};
use adk_runner::Runner;
use futures::StreamExt;
use tokio::sync::{RwLock, mpsc, oneshot};

use crate::frame::{AudioFrame, merge_frames};
use crate::pipeline::chunker::SentenceChunker;
use crate::pipeline::types::{PipelineControl, PipelineInput, PipelineMetrics, PipelineOutput};
use crate::traits::{
    AudioProcessor, FxChain, SttOptions, SttProvider, TtsProvider, TtsRequest, VadProcessor,
};

/// Consecutive silent frames that end the caller's turn.
const SILENT_FRAMES_TO_END_TURN: u32 = 5;

/// Sentences the agent may be ahead of the speech synthesis.
const SENTENCE_QUEUE: usize = 16;

/// The conversation the agent's turns belong to.
pub(crate) struct Conversation {
    pub(crate) runner: Arc<Runner>,
    pub(crate) user_id: UserId,
    pub(crate) session_id: SessionId,
}

/// A cascaded voice agent: each thing the caller says is one agent run, whose words are
/// synthesized sentence by sentence.
pub(crate) struct VoiceAgent {
    pub(crate) stt: Arc<dyn SttProvider>,
    pub(crate) tts: Arc<dyn TtsProvider>,
    pub(crate) vad: Arc<dyn VadProcessor>,
    pub(crate) conversation: Conversation,
    pub(crate) pre_fx: Option<FxChain>,
    pub(crate) post_fx: Option<FxChain>,
    pub(crate) metrics: Arc<RwLock<PipelineMetrics>>,
    pub(crate) output_tx: mpsc::Sender<PipelineOutput>,
}

impl VoiceAgent {
    /// Serves turns until the input ends, a `Stop` arrives, or the pipeline is shut down,
    /// which also ends a turn under way.
    pub(crate) async fn run(
        self,
        input_rx: mpsc::Receiver<PipelineInput>,
        shutdown_rx: oneshot::Receiver<()>,
    ) {
        tokio::select! {
            _ = shutdown_rx => tracing::debug!("voice agent pipeline shut down"),
            () = self.converse(input_rx) => {}
        }
    }

    async fn converse(&self, mut input_rx: mpsc::Receiver<PipelineInput>) {
        let mut speech: Vec<AudioFrame> = Vec::new();
        let mut silent_frames = 0u32;
        let (mut total_frames, mut speech_frames) = (0u64, 0u64);

        while let Some(input) = input_rx.recv().await {
            match input {
                PipelineInput::Audio(frame) => {
                    total_frames += 1;
                    let frame = processed(self.pre_fx.as_ref(), frame).await;
                    if self.vad.is_speech(&frame) {
                        speech_frames += 1;
                        silent_frames = 0;
                        speech.push(frame);
                        continue;
                    }
                    silent_frames += 1;
                    if silent_frames < SILENT_FRAMES_TO_END_TURN || speech.is_empty() {
                        continue;
                    }

                    let turn = merge_frames(&speech);
                    speech.clear();
                    let started = Instant::now();
                    let transcript = match self.stt.transcribe(&turn, &SttOptions::default()).await
                    {
                        Ok(transcript) => transcript,
                        Err(error) => {
                            tracing::warn!(error = %error, "transcription failed, turn dropped");
                            continue;
                        }
                    };
                    {
                        let mut metrics = self.metrics.write().await;
                        metrics.stt_latency_ms = started.elapsed().as_secs_f64() * 1000.0;
                        metrics.vad_speech_ratio = speech_frames as f32 / total_frames as f32;
                    }
                    let text = transcript.text.clone();
                    let _ = self.output_tx.send(PipelineOutput::Transcript(transcript)).await;
                    self.turn(&text).await;
                }
                PipelineInput::Text(text) => self.turn(&text).await,
                PipelineInput::Control(PipelineControl::Stop) => break,
                PipelineInput::Control(PipelineControl::Pause | PipelineControl::Resume) => {}
            }
        }
    }

    /// Runs the agent on what the caller said and speaks its answer. The agent keeps
    /// generating while a sentence is synthesized.
    async fn turn(&self, said: &str) {
        if said.trim().is_empty() {
            return;
        }
        let (sentences_tx, sentences_rx) = mpsc::channel(SENTENCE_QUEUE);
        tokio::join!(self.answer(said, sentences_tx), self.speak(sentences_rx));
    }

    /// Runs the agent and passes on its text, one sentence at a time. A run that fails says no
    /// more: what is left of its text is part of a sentence, so it is dropped.
    async fn answer(&self, said: &str, sentences: mpsc::Sender<String>) {
        let started = Instant::now();
        let Conversation { runner, user_id, session_id } = &self.conversation;
        let content = Content::new("user").with_text(said);
        let mut events = match runner.run(user_id.clone(), session_id.clone(), content).await {
            Ok(events) => events,
            Err(error) => {
                tracing::error!(error = %error, "voice agent run did not start");
                return;
            }
        };

        let mut deltas = EventTextDeltas::default();
        let mut chunker = SentenceChunker::new();
        let mut spoke = false;
        while let Some(event) = events.next().await {
            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    tracing::error!(error = %error, "voice agent run failed");
                    return;
                }
            };
            // A tool's progress output is not something the agent says.
            if event.tool_progress_stream().is_some() {
                continue;
            }
            let delta = deltas.push(&event);
            let text: String =
                delta.content().iter().flat_map(|c| &c.parts).filter_map(Part::text).collect();
            if !spoke && !text.trim().is_empty() {
                spoke = true;
                self.metrics.write().await.llm_latency_ms =
                    started.elapsed().as_secs_f64() * 1000.0;
            }
            let mut ready = chunker.push(&text);
            if !event.llm_response.partial {
                ready.extend(chunker.flush());
            }
            for sentence in ready {
                let _ = sentences.send(sentence).await;
            }
        }
        if let Some(rest) = chunker.flush() {
            let _ = sentences.send(rest).await;
        }
    }

    /// Synthesizes each sentence and emits it with its text.
    async fn speak(&self, mut sentences: mpsc::Receiver<String>) {
        while let Some(sentence) = sentences.recv().await {
            let _ = self.output_tx.send(PipelineOutput::AgentText(sentence.clone())).await;

            let started = Instant::now();
            let request = TtsRequest { text: sentence, ..Default::default() };
            let frame = match self.tts.synthesize(&request).await {
                Ok(frame) => frame,
                Err(error) => {
                    tracing::warn!(error = %error, "speech synthesis failed, sentence not spoken");
                    continue;
                }
            };
            let tts_latency_ms = started.elapsed().as_secs_f64() * 1000.0;
            let frame = processed(self.post_fx.as_ref(), frame).await;
            {
                let mut metrics = self.metrics.write().await;
                metrics.tts_latency_ms = tts_latency_ms;
                metrics.total_audio_ms += u64::from(frame.duration_ms);
            }
            let _ = self.output_tx.send(PipelineOutput::Audio(frame)).await;
        }
    }
}

/// `frame` after the chain, or as it was when there is none or a stage fails.
async fn processed(fx: Option<&FxChain>, frame: AudioFrame) -> AudioFrame {
    let Some(fx) = fx else { return frame };
    match fx.process(&frame).await {
        Ok(processed) => processed,
        Err(error) => {
            tracing::debug!(error = %error, "audio processing failed, frame passed through");
            frame
        }
    }
}
