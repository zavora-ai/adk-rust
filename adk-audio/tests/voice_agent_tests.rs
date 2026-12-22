//! A voice agent pipeline runs its agent on each thing the caller says and speaks the answer.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use adk_audio::pipeline::presets::ivr_pipeline;
use adk_audio::{
    AudioFrame, AudioPipelineBuilder, AudioProcessor, AudioResult, FxChain, PipelineHandle,
    PipelineInput, PipelineOutput, SpeechSegment, SttOptions, SttProvider, Transcript, TtsProvider,
    TtsRequest, VadProcessor, Voice,
};
use adk_core::identity::{SessionId, UserId};
use adk_core::{AdkError, Agent, Content, Event, EventStream, InvocationContext, Part};
use adk_runner::Runner;
use adk_session::{CreateRequest, GetRequest, InMemorySessionService, SessionService};
use async_trait::async_trait;
use futures::Stream;

const CALLER_SAID: &str = "where is my order";
const SPEECH_RATE: u32 = 16_000;
const SILENCE_RATE: u32 = 8_000;

/// Takes a frame at `SPEECH_RATE` for speech and any other for silence.
struct RateVad;

impl VadProcessor for RateVad {
    fn is_speech(&self, frame: &AudioFrame) -> bool {
        frame.sample_rate == SPEECH_RATE
    }
    fn segment(&self, _frame: &AudioFrame) -> Vec<SpeechSegment> {
        vec![]
    }
}

struct FixedStt;

#[async_trait]
impl SttProvider for FixedStt {
    async fn transcribe(&self, _audio: &AudioFrame, _opts: &SttOptions) -> AudioResult<Transcript> {
        Ok(Transcript { text: CALLER_SAID.into(), ..Default::default() })
    }
}

struct SilentTts;

#[async_trait]
impl TtsProvider for SilentTts {
    async fn synthesize(&self, _: &TtsRequest) -> AudioResult<AudioFrame> {
        Ok(AudioFrame::silence(24_000, 1, 100))
    }
    async fn synthesize_stream(
        &self,
        _: &TtsRequest,
    ) -> AudioResult<Pin<Box<dyn Stream<Item = AudioResult<AudioFrame>> + Send>>> {
        Ok(Box::pin(futures::stream::empty()))
    }
    fn voice_catalog(&self) -> &[Voice] {
        &[]
    }
}

/// How the test agent answers what it is asked.
enum Answers {
    /// With the question and the number of messages it sees in the session.
    WithHistory,
    /// Streamed, with thinking, and closed by an event that repeats the text.
    Streamed,
    /// With a sentence, half of another and an error for the first run, and "Back again."
    /// after.
    FailsOnce(std::sync::atomic::AtomicBool),
}

struct TestAgent(Answers);

fn says(invocation_id: &str, parts: Vec<Part>, partial: bool) -> Event {
    let mut event = Event::new(invocation_id);
    event.author = "helper".to_string();
    event.llm_response.content = Some(Content { role: "model".to_string(), parts });
    event.llm_response.partial = partial;
    event
}

fn text(text: &str) -> Part {
    Part::Text { text: text.to_string() }
}

#[async_trait]
impl Agent for TestAgent {
    fn name(&self) -> &str {
        "helper"
    }
    fn description(&self) -> &str {
        "answers the caller"
    }
    fn sub_agents(&self) -> &[Arc<dyn Agent>] {
        &[]
    }
    async fn run(&self, ctx: Arc<dyn InvocationContext>) -> adk_core::Result<EventStream> {
        let id = ctx.invocation_id();
        let events = match &self.0 {
            Answers::WithHistory => {
                let asked: String =
                    ctx.user_content().parts.iter().filter_map(Part::text).collect();
                let seen = ctx.session().conversation_history().len();
                vec![Ok(says(
                    id,
                    vec![text(&format!("You asked {asked}, message {seen}."))],
                    false,
                ))]
            }
            Answers::Streamed => {
                let thinking = Part::Thinking { thinking: "Look it up.".into(), signature: None };
                let mut whole = says(id, vec![text("It left today. It arrives Friday.")], false);
                whole.llm_response.turn_complete = true;
                let mut first = says(id, vec![thinking], true);
                let mut second = says(id, vec![text("It left today. It arr")], true);
                let mut third = says(id, vec![text("ives Friday.")], true);
                for event in [&mut first, &mut second, &mut third] {
                    event.id = whole.id.clone();
                }
                vec![Ok(first), Ok(second), Ok(third), Ok(whole)]
            }
            Answers::FailsOnce(failed) => {
                if failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    vec![Ok(says(id, vec![text("Back again.")], false))]
                } else {
                    let begun = says(id, vec![text("One moment. Your order is")], true);
                    vec![Ok(begun), Err(AdkError::agent("the model is away"))]
                }
            }
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

fn builder() -> AudioPipelineBuilder {
    AudioPipelineBuilder::new()
        .tts(Arc::new(SilentTts))
        .stt(Arc::new(FixedStt))
        .vad(Arc::new(RateVad))
}

/// The caller speaks, then is silent for long enough to end the turn.
async fn speak(handle: &PipelineHandle) {
    let frames = std::iter::once(SPEECH_RATE).chain(std::iter::repeat_n(SILENCE_RATE, 5));
    for rate in frames {
        let frame = AudioFrame::silence(rate, 1, 20);
        handle.input_tx.send(PipelineInput::Audio(frame)).await.unwrap();
    }
}

/// The next output, or a panic when the pipeline stays silent.
async fn next(handle: &mut PipelineHandle) -> PipelineOutput {
    tokio::time::timeout(Duration::from_secs(5), handle.output_rx.recv())
        .await
        .expect("the pipeline is silent")
        .expect("the pipeline ended")
}

/// The sentences spoken until `count` have been, each of which must be followed by its audio.
async fn spoken(handle: &mut PipelineHandle, count: usize) -> Vec<String> {
    let mut sentences = Vec::new();
    while sentences.len() < count {
        match next(handle).await {
            PipelineOutput::AgentText(sentence) => {
                assert!(matches!(next(handle).await, PipelineOutput::Audio(_)), "{sentence}");
                sentences.push(sentence);
            }
            PipelineOutput::Transcript(transcript) => assert_eq!(transcript.text, CALLER_SAID),
            PipelineOutput::Audio(_) => panic!("audio without its text"),
            PipelineOutput::Metrics(_) => {}
        }
    }
    sentences
}

#[tokio::test]
async fn the_agent_answers_and_remembers_the_conversation() {
    let mut handle =
        builder().agent(Arc::new(TestAgent(Answers::WithHistory))).build_voice_agent().unwrap();
    speak(&handle).await;
    assert_eq!(spoken(&mut handle, 1).await, ["You asked where is my order, message 1."]);
    speak(&handle).await;
    assert_eq!(spoken(&mut handle, 1).await, ["You asked where is my order, message 3."]);
    handle.shutdown();
}

#[tokio::test]
async fn the_ivr_preset_runs_its_agent() {
    let mut handle = ivr_pipeline(
        Arc::new(SilentTts),
        Arc::new(FixedStt),
        Arc::new(RateVad),
        Arc::new(TestAgent(Answers::WithHistory)),
    )
    .unwrap();
    speak(&handle).await;
    assert_eq!(spoken(&mut handle, 1).await, ["You asked where is my order, message 1."]);
    handle.shutdown();
}

#[tokio::test]
async fn text_input_is_a_turn() {
    let mut handle =
        builder().agent(Arc::new(TestAgent(Answers::WithHistory))).build_voice_agent().unwrap();
    handle.input_tx.send(PipelineInput::Text("are you open".into())).await.unwrap();
    assert_eq!(spoken(&mut handle, 1).await, ["You asked are you open, message 1."]);
    handle.shutdown();
}

#[tokio::test]
async fn a_streamed_answer_is_spoken_once_without_its_thinking() {
    let mut handle =
        builder().agent(Arc::new(TestAgent(Answers::Streamed))).build_voice_agent().unwrap();
    handle.input_tx.send(PipelineInput::Text("where is it".into())).await.unwrap();
    // The second turn shows that nothing more was said in the first.
    handle.input_tx.send(PipelineInput::Text("where is it".into())).await.unwrap();
    let answer = ["It left today.", "It arrives Friday."];
    assert_eq!(spoken(&mut handle, 4).await, [answer, answer].concat());
    handle.shutdown();
}

/// A sentence that was complete before the failure has been heard; what follows it is not
/// spoken.
#[tokio::test]
async fn a_failed_run_says_no_more_and_the_next_turn_runs() {
    let agent = TestAgent(Answers::FailsOnce(false.into()));
    let mut handle = builder().agent(Arc::new(agent)).build_voice_agent().unwrap();
    handle.input_tx.send(PipelineInput::Text("hello".into())).await.unwrap();
    handle.input_tx.send(PipelineInput::Text("hello".into())).await.unwrap();
    assert_eq!(spoken(&mut handle, 2).await, ["One moment.", "Back again."]);
    handle.shutdown();
}

/// Marks what passes through it with an unusual sample rate.
struct Mark;

#[async_trait]
impl AudioProcessor for Mark {
    async fn process(&self, _frame: &AudioFrame) -> AudioResult<AudioFrame> {
        Ok(AudioFrame::silence(11_025, 1, 100))
    }
}

#[tokio::test]
async fn the_post_processing_chain_is_applied_to_the_answer() {
    let mut handle = builder()
        .agent(Arc::new(TestAgent(Answers::WithHistory)))
        .post_fx(FxChain::new().push(Mark))
        .build_voice_agent()
        .unwrap();
    handle.input_tx.send(PipelineInput::Text("hello".into())).await.unwrap();
    assert!(matches!(next(&mut handle).await, PipelineOutput::AgentText(_)));
    let PipelineOutput::Audio(frame) = next(&mut handle).await else {
        panic!("the answer has no audio");
    };
    assert_eq!(frame.sample_rate, 11_025);
    handle.shutdown();
}

#[tokio::test]
async fn a_runner_of_your_own_keeps_the_conversation() {
    let sessions = Arc::new(InMemorySessionService::new());
    sessions
        .create(CreateRequest {
            app_name: "shop".into(),
            user_id: "ana".into(),
            session_id: Some("call-7".into()),
            state: HashMap::new(),
        })
        .await
        .unwrap();
    let runner = Runner::builder()
        .app_name("shop")
        .agent(Arc::new(TestAgent(Answers::WithHistory)) as Arc<dyn Agent>)
        .session_service(sessions.clone() as Arc<dyn SessionService>)
        .build()
        .unwrap();

    let mut handle = builder()
        .runner(Arc::new(runner), UserId::new("ana").unwrap(), SessionId::new("call-7").unwrap())
        .build_voice_agent()
        .unwrap();
    handle.input_tx.send(PipelineInput::Text("hello".into())).await.unwrap();
    assert_eq!(spoken(&mut handle, 1).await, ["You asked hello, message 1."]);
    handle.shutdown();

    let saved = sessions
        .get(GetRequest {
            app_name: "shop".into(),
            user_id: "ana".into(),
            session_id: "call-7".into(),
            num_recent_events: None,
            after: None,
        })
        .await
        .unwrap()
        .events()
        .all();
    assert_eq!(saved.iter().map(|e| e.author.as_str()).collect::<Vec<_>>(), ["user", "helper"]);
}

#[tokio::test]
async fn an_agent_and_a_runner_are_refused_together() {
    let agent: Arc<dyn Agent> = Arc::new(TestAgent(Answers::WithHistory));
    let runner = Runner::builder()
        .app_name("shop")
        .agent(agent.clone())
        .session_service(Arc::new(InMemorySessionService::new()) as Arc<dyn SessionService>)
        .build()
        .unwrap();
    let refusal = builder()
        .agent(agent)
        .runner(Arc::new(runner), UserId::new("ana").unwrap(), SessionId::generate())
        .build_voice_agent()
        .err()
        .expect("one of the two would be ignored");
    assert!(refusal.to_string().contains("not both"), "{refusal}");
}
