//! The live interaction's state, driven by server frames and the client's tool results, with
//! no I/O.

use std::collections::{HashMap, HashSet, VecDeque};

use base64::Engine;
use serde_json::{Value, json};

use super::usage::InteractionUsage;
use super::wire::{ErrorBody, ServerFrame, WireUsage};
use crate::events::{ErrorInfo, ServerEvent};

/// Calls awaiting a result at once; a call past it is answered with an error, never dropped.
pub(crate) const MAX_PENDING_CALLS: usize = 64;
/// Settled call IDs remembered, so a late or repeated result is dropped, not sent: the service
/// accepts a result for a call it already has and starts another paid turn.
const MAX_SETTLED_CALLS: usize = 256;
/// Transcripts open at once; the oldest is closed past it.
const MAX_OPEN_TRANSCRIPTS: usize = 16;
/// Text one transcript accumulates for its done event; deltas past it are still emitted.
const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024;

/// Where the interaction is, as its status updates report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Idle,
    InProgress,
    RequiresAction,
    /// Completed, cancelled or failed: the service closes the socket next.
    Ended,
}

/// How the interaction ended, when the service said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    Completed,
    Cancelled,
    Failed,
}

impl Ending {
    fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

/// What one frame did.
#[derive(Debug, Default)]
pub(crate) struct Outcome {
    pub events: Vec<ServerEvent>,
    /// The interaction's running usage totals, when the frame reported them.
    pub usage: Option<InteractionUsage>,
    /// A call past [`MAX_PENDING_CALLS`], to answer with an error: `(call_id, name)`.
    pub refused_call: Option<(String, String)>,
    /// The interaction ended.
    pub ending: Option<Ending>,
}

/// What to do with a tool result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResultDisposition {
    /// Send it, naming the call's function.
    Send { name: String },
    /// The call was already answered, or ended unanswered: drop the result.
    Stale,
    /// No call has this ID.
    Unknown,
}

#[derive(Debug)]
enum CallState {
    Pending,
    /// A result is being written; a second result for the call is stale.
    Sending,
}

#[derive(Debug)]
struct Call {
    name: String,
    state: CallState,
}

#[derive(Debug)]
struct Transcript {
    item_id: String,
    user: bool,
    text: String,
}

/// The pure state of one live interaction.
#[derive(Debug)]
pub(crate) struct Protocol {
    interaction_id: String,
    model: String,
    metered: bool,
    status: Status,
    calls: HashMap<String, Call>,
    settled: HashSet<String>,
    settled_order: VecDeque<String>,
    transcripts: HashMap<String, Transcript>,
    transcript_order: VecDeque<String>,
    audio_item: Option<String>,
    response_id: Option<String>,
    sequence: u64,
    usage_total: InteractionUsage,
    usage_at_response: InteractionUsage,
    /// Output or calls since the last usage report.
    unreported: bool,
    reconnect: Option<Option<String>>,
}

impl Protocol {
    pub(crate) fn new(interaction_id: &str, model: &str, metered: bool) -> Self {
        Self {
            interaction_id: interaction_id.to_string(),
            model: model.to_string(),
            metered,
            status: Status::Idle,
            calls: HashMap::new(),
            settled: HashSet::new(),
            settled_order: VecDeque::new(),
            transcripts: HashMap::new(),
            transcript_order: VecDeque::new(),
            audio_item: None,
            response_id: None,
            sequence: 0,
            usage_total: InteractionUsage::default(),
            usage_at_response: InteractionUsage::default(),
            unreported: false,
            reconnect: None,
        }
    }

    pub(crate) fn status(&self) -> Status {
        self.status
    }

    /// The running usage totals reported so far.
    pub(crate) fn usage_total(&self) -> InteractionUsage {
        self.usage_total
    }

    /// Whether output or calls happened after the last usage report.
    pub(crate) fn has_unreported_activity(&self) -> bool {
        self.unreported
    }

    /// `Some(time_left)` once the service asked for a reconnection.
    pub(crate) fn reconnection(&self) -> Option<Option<&str>> {
        self.reconnect.as_ref().map(Option::as_deref)
    }

    /// Whether `interaction.update` is accepted now: the service applied one while idle and
    /// while awaiting a tool result.
    pub(crate) fn accepts_update(&self) -> bool {
        matches!(self.status, Status::Idle | Status::RequiresAction)
    }

    fn next_id(&mut self, prefix: &str) -> String {
        self.sequence += 1;
        format!("{prefix}_{}", self.sequence)
    }

    fn event_id(&mut self) -> String {
        self.next_id("evt")
    }

    fn response_id(&mut self) -> String {
        if self.response_id.is_none() {
            self.response_id = Some(self.next_id("resp"));
        }
        self.response_id.clone().unwrap_or_default()
    }

    fn observe_usage(&mut self, wire: &WireUsage, outcome: &mut Outcome) {
        self.usage_total = self.usage_total.max(&InteractionUsage::from_wire(wire));
        self.unreported = false;
        outcome.usage = Some(self.usage_total);
    }

    fn settle(&mut self, call_id: String) {
        if self.settled.insert(call_id.clone()) {
            self.settled_order.push_back(call_id);
        }
        while self.settled_order.len() > MAX_SETTLED_CALLS {
            if let Some(old) = self.settled_order.pop_front() {
                self.settled.remove(&old);
            }
        }
    }

    /// Calls still awaiting a result when the service stopped waiting for them.
    fn abandon_calls(&mut self) {
        let abandoned: Vec<String> = self.calls.drain().map(|(id, _)| id).collect();
        if !abandoned.is_empty() {
            tracing::debug!(
                calls = abandoned.len(),
                "gemini interactions calls ended unanswered; later results are dropped"
            );
        }
        for id in abandoned {
            self.settle(id);
        }
    }

    /// Closes the open response, with the usage it added, as `response.done`.
    fn finish_response(&mut self, status: &str, outcome: &mut Outcome) {
        let usage = self.usage_total.saturating_sub(&self.usage_at_response);
        if self.response_id.is_none() && usage.is_empty() {
            return;
        }
        let id = self.response_id();
        self.response_id = None;
        self.usage_at_response = self.usage_total;
        let mut response = json!({
            "id": id,
            "status": status,
            "interactionId": self.interaction_id,
            "usageMetadata": usage.usage_metadata(),
        });
        if self.metered {
            // The session committed this usage itself; the runner's response meter sees the
            // marker and does not commit it again.
            response["adk"] = json!({"sessionMetered": true});
        }
        let event_id = self.event_id();
        outcome.events.push(ServerEvent::ResponseDone { event_id, response });
    }

    fn close_transcripts(&mut self, outcome: &mut Outcome) {
        let open: Vec<String> = self.transcript_order.drain(..).collect();
        for id in open {
            self.close_transcript(&id, outcome);
        }
    }

    fn close_transcript(&mut self, transcript_id: &str, outcome: &mut Outcome) {
        let Some(transcript) = self.transcripts.remove(transcript_id) else { return };
        self.transcript_order.retain(|id| id != transcript_id);
        if transcript.user {
            outcome.events.push(ServerEvent::InputTranscriptCompleted {
                item_id: transcript.item_id,
                content_index: 0,
                transcript: transcript.text,
            });
        } else {
            let event_id = self.event_id();
            let response_id = self.response_id();
            outcome.events.push(ServerEvent::TranscriptDone {
                event_id,
                response_id,
                item_id: transcript.item_id,
                output_index: 0,
                content_index: 0,
                transcript: transcript.text,
            });
        }
    }

    fn open_transcript(&mut self, transcript_id: String, user: bool, outcome: &mut Outcome) {
        if self.transcripts.contains_key(&transcript_id) {
            return;
        }
        if self.transcript_order.len() >= MAX_OPEN_TRANSCRIPTS
            && let Some(oldest) = self.transcript_order.front().cloned()
        {
            self.close_transcript(&oldest, outcome);
        }
        let item_id = self.next_id("item");
        self.transcripts
            .insert(transcript_id.clone(), Transcript { item_id, user, text: String::new() });
        self.transcript_order.push_back(transcript_id);
    }

    fn end(&mut self, ending: Ending, usage: Option<&WireUsage>, outcome: &mut Outcome) {
        if let Some(usage) = usage {
            self.observe_usage(usage, outcome);
        }
        self.close_transcripts(outcome);
        self.abandon_calls();
        self.finish_response(ending.as_str(), outcome);
        self.status = Status::Ended;
        outcome.ending = Some(ending);
    }

    fn error_event(&mut self, error: Option<ErrorBody>, outcome: &mut Outcome) {
        let error = error.unwrap_or_default();
        tracing::warn!(
            error.code = error.code.as_deref().unwrap_or("unknown"),
            "gemini interactions reported an error"
        );
        let event_id = self.event_id();
        outcome.events.push(ServerEvent::Error {
            event_id,
            error: ErrorInfo {
                error_type: "error".to_string(),
                code: error.code,
                message: error.message.unwrap_or_default(),
                param: None,
            },
        });
    }

    /// Takes one frame from the service.
    pub(crate) fn on_frame(&mut self, frame: ServerFrame) -> Outcome {
        let mut outcome = Outcome::default();
        match frame {
            ServerFrame::Connected {} | ServerFrame::Created { .. } | ServerFrame::Unknown => {}
            ServerFrame::StatusUpdate { status, usage } => {
                if let Some(usage) = &usage {
                    self.observe_usage(usage, &mut outcome);
                }
                match status.as_deref() {
                    Some("in_progress") => self.status = Status::InProgress,
                    Some("requires_action") => self.status = Status::RequiresAction,
                    Some("idle") => {
                        self.status = Status::Idle;
                        self.close_transcripts(&mut outcome);
                        self.abandon_calls();
                        self.finish_response("completed", &mut outcome);
                    }
                    Some("completed") => self.end(Ending::Completed, None, &mut outcome),
                    Some("cancelled" | "canceled") => {
                        self.end(Ending::Cancelled, None, &mut outcome)
                    }
                    Some("failed") => self.end(Ending::Failed, None, &mut outcome),
                    Some(other) => {
                        tracing::debug!(status = other, "gemini interactions status not tracked")
                    }
                    None => {}
                }
            }
            ServerFrame::Completed { usage } => {
                self.end(Ending::Completed, usage.as_ref(), &mut outcome)
            }
            ServerFrame::Cancelled { usage } | ServerFrame::Canceled { usage } => {
                self.end(Ending::Cancelled, usage.as_ref(), &mut outcome);
            }
            ServerFrame::RequiresReconnection { time_left } => {
                tracing::info!("gemini interactions asked for a reconnection");
                let mut session = super::request::session_value(&self.interaction_id, &self.model);
                session["requiresReconnection"] = json!(true);
                if let Some(time_left) = &time_left {
                    session["timeLeft"] = json!(time_left);
                }
                self.reconnect = Some(time_left);
                let event_id = self.event_id();
                outcome.events.push(ServerEvent::SessionUpdated { event_id, session });
            }
            ServerFrame::AudioStart { .. } => {
                self.unreported = true;
                self.audio_item = Some(self.next_id("item"));
            }
            ServerFrame::AudioAppend { data, .. } => {
                self.unreported = true;
                match base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) {
                    Ok(delta) => {
                        let item_id = match &self.audio_item {
                            Some(item) => item.clone(),
                            None => {
                                let item = self.next_id("item");
                                self.audio_item = Some(item.clone());
                                item
                            }
                        };
                        let event_id = self.event_id();
                        let response_id = self.response_id();
                        outcome.events.push(ServerEvent::AudioDelta {
                            event_id,
                            response_id,
                            item_id,
                            output_index: 0,
                            content_index: 0,
                            delta,
                        });
                    }
                    Err(_) => tracing::warn!(
                        bytes = data.len(),
                        "gemini interactions audio was not base64; dropped"
                    ),
                }
            }
            ServerFrame::AudioStop { .. } => {
                if let Some(item_id) = self.audio_item.take() {
                    let event_id = self.event_id();
                    let response_id = self.response_id();
                    outcome.events.push(ServerEvent::AudioDone {
                        event_id,
                        response_id,
                        item_id,
                        output_index: 0,
                        content_index: 0,
                    });
                }
            }
            ServerFrame::TranscriptStart { transcript_id, source } => {
                let user = source.as_deref() == Some("user");
                if !user {
                    self.unreported = true;
                }
                self.open_transcript(transcript_id.unwrap_or_default(), user, &mut outcome);
            }
            ServerFrame::TranscriptDelta { transcript_id, source, text, transcription_type } => {
                let transcript_id = transcript_id.unwrap_or_default();
                let text = text.unwrap_or_default();
                if !self.transcripts.contains_key(&transcript_id) {
                    self.open_transcript(
                        transcript_id.clone(),
                        source.as_deref() == Some("user"),
                        &mut outcome,
                    );
                }
                let interim = transcription_type.as_deref() == Some("interim");
                let Some(transcript) = self.transcripts.get_mut(&transcript_id) else {
                    return outcome;
                };
                if !interim && transcript.text.len() + text.len() <= MAX_TRANSCRIPT_BYTES {
                    transcript.text.push_str(&text);
                }
                let (item_id, user) = (transcript.item_id.clone(), transcript.user);
                if text.is_empty() || interim {
                    return outcome;
                }
                if user {
                    outcome.events.push(ServerEvent::InputTranscriptDelta {
                        item_id,
                        content_index: 0,
                        delta: text,
                    });
                } else {
                    self.unreported = true;
                    let event_id = self.event_id();
                    let response_id = self.response_id();
                    outcome.events.push(ServerEvent::TranscriptDelta {
                        event_id,
                        response_id,
                        item_id,
                        output_index: 0,
                        content_index: 0,
                        delta: text,
                    });
                }
            }
            ServerFrame::TranscriptStop { transcript_id } => {
                self.close_transcript(&transcript_id.unwrap_or_default(), &mut outcome);
            }
            ServerFrame::Interrupted {} => {
                // The user's speech cut the model off: reported as speech starting, as the
                // Gemini Live session reports `interrupted`.
                let event_id = self.event_id();
                outcome.events.push(ServerEvent::SpeechStarted { event_id, audio_start_ms: 0 });
            }
            ServerFrame::FunctionCall { call_id, name, arguments } => {
                self.unreported = true;
                if self.calls.contains_key(&call_id) || self.settled.contains(&call_id) {
                    tracing::debug!(call.id = %call_id, "gemini interactions repeated a call; ignored");
                    return outcome;
                }
                if self.calls.len() >= MAX_PENDING_CALLS {
                    tracing::warn!(call.id = %call_id, "too many gemini interactions calls awaiting results; answering with an error");
                    self.settle(call_id.clone());
                    outcome.refused_call = Some((call_id, name));
                    return outcome;
                }
                let arguments = match arguments {
                    Some(Value::String(text)) => text,
                    Some(value) => value.to_string(),
                    None => "{}".to_string(),
                };
                self.calls.insert(
                    call_id.clone(),
                    Call { name: name.clone(), state: CallState::Pending },
                );
                let event_id = self.event_id();
                let response_id = self.response_id();
                outcome.events.push(ServerEvent::FunctionCallDone {
                    event_id,
                    response_id,
                    item_id: call_id.clone(),
                    output_index: 0,
                    call_id,
                    name,
                    arguments,
                });
            }
            ServerFrame::UsageUpdate { usage } => {
                // Documented as the turn's usage so far; folded into the running totals so a
                // report counted both ways is counted once.
                if let Some(usage) = usage {
                    let turn = InteractionUsage::from_wire(&usage);
                    self.usage_total =
                        self.usage_total.max(&self.usage_at_response.saturating_add(&turn));
                    self.unreported = false;
                    outcome.usage = Some(self.usage_total);
                }
            }
            ServerFrame::Error { error } => self.error_event(error, &mut outcome),
        }
        outcome
    }

    /// Claims a tool result for sending. A claimed call is settled with
    /// [`result_sent`](Self::result_sent), or returned with
    /// [`result_failed`](Self::result_failed) when the write fails.
    pub(crate) fn claim_result(&mut self, call_id: &str) -> ResultDisposition {
        match self.calls.get_mut(call_id) {
            Some(call) => match call.state {
                CallState::Pending => {
                    call.state = CallState::Sending;
                    ResultDisposition::Send { name: call.name.clone() }
                }
                CallState::Sending => ResultDisposition::Stale,
            },
            None if self.settled.contains(call_id) => ResultDisposition::Stale,
            None => ResultDisposition::Unknown,
        }
    }

    pub(crate) fn result_sent(&mut self, call_id: &str) {
        if self.calls.remove(call_id).is_some() {
            self.settle(call_id.to_string());
        }
    }

    pub(crate) fn result_failed(&mut self, call_id: &str) {
        if let Some(call) = self.calls.get_mut(call_id) {
            call.state = CallState::Pending;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gemini::interactions::wire::{Parsed, parse_frame};

    fn frame(value: Value) -> ServerFrame {
        match parse_frame(&value.to_string()) {
            Parsed::Frame(frame) => frame,
            other => panic!("{other:?}"),
        }
    }

    fn run(protocol: &mut Protocol, frames: &[Value]) -> Vec<ServerEvent> {
        frames.iter().flat_map(|value| protocol.on_frame(frame(value.clone())).events).collect()
    }

    fn usage(input: u64, output: u64) -> Value {
        json!({"total_tokens": input + output, "total_input_tokens": input,
            "input_tokens_by_modality": [{"modality": "text", "tokens": input}],
            "total_output_tokens": output,
            "output_tokens_by_modality": [{"modality": "audio", "tokens": output}]})
    }

    #[test]
    fn a_turn_maps_to_audio_transcript_and_one_response_done() {
        let mut protocol = Protocol::new("v1_x", "gemini-live-1", true);
        let events = run(
            &mut protocol,
            &[
                json!({"event_type": "interaction.status_update", "status": "in_progress"}),
                json!({"event_type": "output.audio.start", "stream_id": "out_0"}),
                json!({"event_type": "output.transcript.start", "transcript_id": "tr_0", "source": "model"}),
                json!({"event_type": "output.transcript.delta", "transcript_id": "tr_0", "text": "Hi ", "transcription_type": "final"}),
                json!({"event_type": "output.audio.append", "stream_id": "out_0", "data": "AAEC"}),
                json!({"event_type": "output.transcript.delta", "transcript_id": "tr_0", "text": "there.", "transcription_type": "final"}),
                json!({"event_type": "output.transcript.stop", "transcript_id": "tr_0"}),
                json!({"event_type": "output.audio.stop", "stream_id": "out_0"}),
                json!({"event_type": "interaction.status_update", "status": "in_progress", "usage": usage(100, 20)}),
                json!({"event_type": "interaction.status_update", "status": "idle"}),
            ],
        );
        let kinds: Vec<&str> = events.iter().map(kind).collect();
        assert_eq!(
            kinds,
            [
                "transcript.delta",
                "audio.delta",
                "transcript.delta",
                "transcript.done",
                "audio.done",
                "response.done"
            ]
        );
        assert!(matches!(&events[1], ServerEvent::AudioDelta { delta, .. } if delta == &[0, 1, 2]));
        assert!(
            matches!(&events[3], ServerEvent::TranscriptDone { transcript, .. } if transcript == "Hi there.")
        );
        let ServerEvent::ResponseDone { response, .. } = &events[5] else { unreachable!() };
        assert_eq!(response["usageMetadata"]["promptTokenCount"], 100);
        assert_eq!(response["usageMetadata"]["responseTokenCount"], 20);
        assert_eq!(response["adk"]["sessionMetered"], true);
        assert_eq!(protocol.status(), Status::Idle);
        assert!(!protocol.has_unreported_activity());
    }

    #[test]
    fn each_response_carries_only_the_usage_it_added() {
        let mut protocol = Protocol::new("v1_x", "gemini-live-1", false);
        let first = run(
            &mut protocol,
            &[
                json!({"event_type": "interaction.status_update", "status": "in_progress", "usage": usage(100, 20)}),
                json!({"event_type": "interaction.status_update", "status": "idle"}),
            ],
        );
        let second = run(
            &mut protocol,
            &[
                json!({"event_type": "interaction.status_update", "status": "in_progress", "usage": usage(250, 50)}),
                json!({"event_type": "interaction.status_update", "status": "idle"}),
            ],
        );
        let tokens = |events: &[ServerEvent]| match events.last() {
            Some(ServerEvent::ResponseDone { response, .. }) => {
                assert!(response.get("adk").is_none());
                response["usageMetadata"]["totalTokenCount"].as_u64()
            }
            other => panic!("{other:?}"),
        };
        assert_eq!((tokens(&first), tokens(&second)), (Some(120), Some(180)));
    }

    #[test]
    fn a_call_is_surfaced_once_and_its_result_is_claimed_once() {
        let mut protocol = Protocol::new("v1_x", "gemini-live-1", false);
        let call = json!({"event_type": "function_call", "call_id": "call_1", "name": "get_time", "arguments": {"city": "Paris"}});
        let events = run(&mut protocol, &[call.clone(), call]);
        assert_eq!(events.len(), 1);
        assert!(
            matches!(&events[0], ServerEvent::FunctionCallDone { call_id, name, arguments, .. }
            if call_id == "call_1" && name == "get_time" && arguments == r#"{"city":"Paris"}"#)
        );
        assert_eq!(
            protocol.claim_result("call_1"),
            ResultDisposition::Send { name: "get_time".into() }
        );
        assert_eq!(protocol.claim_result("call_1"), ResultDisposition::Stale);
        protocol.result_failed("call_1");
        assert_eq!(
            protocol.claim_result("call_1"),
            ResultDisposition::Send { name: "get_time".into() }
        );
        protocol.result_sent("call_1");
        assert_eq!(protocol.claim_result("call_1"), ResultDisposition::Stale);
        assert_eq!(protocol.claim_result("call_9"), ResultDisposition::Unknown);
    }

    #[test]
    fn a_barge_in_is_speech_started_and_calls_left_at_idle_go_stale() {
        let mut protocol = Protocol::new("v1_x", "gemini-live-1", false);
        let events = run(
            &mut protocol,
            &[
                json!({"event_type": "function_call", "call_id": "call_1", "name": "get_time", "arguments": {}}),
                json!({"event_type": "output.transcript.start", "transcript_id": "tr_1", "source": "user"}),
                json!({"event_type": "output.interrupted"}),
                json!({"event_type": "output.transcript.delta", "transcript_id": "tr_1", "text": "Stop.", "transcription_type": "final"}),
                json!({"event_type": "output.transcript.stop", "transcript_id": "tr_1"}),
                json!({"event_type": "interaction.status_update", "status": "idle"}),
            ],
        );
        let kinds: Vec<&str> = events.iter().map(kind).collect();
        assert_eq!(
            kinds,
            [
                "function_call.done",
                "speech_started",
                "input_transcript.delta",
                "input_transcript.completed",
                "response.done"
            ]
        );
        assert_eq!(protocol.claim_result("call_1"), ResultDisposition::Stale);
    }

    #[test]
    fn both_cancel_spellings_end_the_interaction_with_their_usage() {
        for event_type in ["interaction.cancelled", "interaction.canceled"] {
            let mut protocol = Protocol::new("v1_x", "gemini-live-1", false);
            let outcome =
                protocol.on_frame(frame(json!({"event_type": event_type, "usage": usage(10, 5)})));
            assert_eq!(outcome.ending, Some(Ending::Cancelled));
            assert_eq!(outcome.usage.map(|u| u.total_tokens()), Some(15));
            assert!(
                matches!(outcome.events.last(), Some(ServerEvent::ResponseDone { response, .. }) if response["status"] == "cancelled")
            );
            assert_eq!(protocol.status(), Status::Ended);
        }
    }

    #[test]
    fn unknown_frames_change_nothing() {
        let mut protocol = Protocol::new("v1_x", "gemini-live-1", false);
        let outcome = protocol.on_frame(frame(json!({"event_type": "step.delta", "x": 1})));
        assert!(outcome.events.is_empty() && outcome.usage.is_none() && outcome.ending.is_none());
        assert_eq!(protocol.status(), Status::Idle);
    }

    #[test]
    fn a_reconnection_request_is_a_session_update() {
        let mut protocol = Protocol::new("v1_x", "gemini-live-1", false);
        let events = run(
            &mut protocol,
            &[json!({"event_type": "interaction.requires_reconnection", "time_left": "30s"})],
        );
        assert!(matches!(&events[0], ServerEvent::SessionUpdated { session, .. }
            if session["requiresReconnection"] == true && session["interactionId"] == "v1_x" && session["timeLeft"] == "30s"));
        assert_eq!(protocol.reconnection(), Some(Some("30s")));
    }

    #[test]
    fn calls_past_the_cap_are_refused_not_dropped() {
        let mut protocol = Protocol::new("v1_x", "gemini-live-1", false);
        for n in 0..MAX_PENDING_CALLS {
            protocol.on_frame(frame(
                json!({"event_type": "function_call", "call_id": format!("c{n}"), "name": "f"}),
            ));
        }
        let outcome = protocol.on_frame(frame(
            json!({"event_type": "function_call", "call_id": "late", "name": "f"}),
        ));
        assert_eq!(outcome.refused_call, Some(("late".into(), "f".into())));
        assert!(outcome.events.is_empty());
        assert_eq!(protocol.claim_result("late"), ResultDisposition::Stale);
    }

    #[test]
    fn updates_are_accepted_while_idle_or_awaiting_a_result() {
        let mut protocol = Protocol::new("v1_x", "gemini-live-1", false);
        assert!(protocol.accepts_update());
        protocol.on_frame(frame(
            json!({"event_type": "interaction.status_update", "status": "in_progress"}),
        ));
        assert!(!protocol.accepts_update());
        protocol.on_frame(frame(
            json!({"event_type": "interaction.status_update", "status": "requires_action"}),
        ));
        assert!(protocol.accepts_update());
    }

    fn kind(event: &ServerEvent) -> &'static str {
        match event {
            ServerEvent::AudioDelta { .. } => "audio.delta",
            ServerEvent::AudioDone { .. } => "audio.done",
            ServerEvent::TranscriptDelta { .. } => "transcript.delta",
            ServerEvent::TranscriptDone { .. } => "transcript.done",
            ServerEvent::InputTranscriptDelta { .. } => "input_transcript.delta",
            ServerEvent::InputTranscriptCompleted { .. } => "input_transcript.completed",
            ServerEvent::FunctionCallDone { .. } => "function_call.done",
            ServerEvent::SpeechStarted { .. } => "speech_started",
            ServerEvent::ResponseDone { .. } => "response.done",
            _ => "other",
        }
    }
}
