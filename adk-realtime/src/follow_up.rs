//! When the one response owed after tool results may be requested.
//!
//! Tools run while the provider's events are read, so their results arrive at any point of
//! the conversation. Every runner asks [`FollowUp`] before it requests the response that
//! answers them: a provider refuses a request while a response is active, and a caller who is
//! speaking gets an answer of their own.

use std::collections::HashSet;
use std::time::Duration;

use tokio::time::Instant;

use crate::events::ServerEvent;

/// OpenAI's error code for a `response.create` sent while a response is active.
const ACTIVE_RESPONSE: &str = "conversation_already_has_active_response";

/// How long an answer the provider does not announce may take to begin. Gemini Live begins one
/// within a second in the recorded sessions, and to a non-blocking call it may give none.
const UNANNOUNCED_ANSWER_WAIT: Duration = Duration::from_secs(5);

/// Whether `event` refuses a requested response because another is active. It is no failure:
/// [`FollowUp`] makes the request again once that response is over.
pub(crate) fn refuses_a_second_response(event: &ServerEvent) -> bool {
    matches!(event, ServerEvent::Error { error, .. }
        if error.code.as_deref() == Some(ACTIVE_RESPONSE))
}

/// Tracks the tools that are running, the results no response has answered, and who has the
/// floor.
///
/// OpenAI and Muse announce each response before it begins. Gemini Live announces none: it
/// answers on its own, ignores a request, and reports only its output and the end of its turn.
/// There, output means that a response is active, and the end of a turn settles everything that
/// was sent before it. GPT-Live has no turns at all, so its output makes no response active.
#[derive(Debug, Default)]
pub(crate) struct FollowUp {
    /// Calls dispatched and not finished.
    running: usize,
    /// Results on their way to the provider, which a response requested now would miss.
    sending: usize,
    /// The calls whose results no response has answered.
    owed: HashSet<String>,
    /// The calls whose results the response requested here is to answer.
    requested: HashSet<String>,
    /// A response was requested here and has not finished or been refused.
    awaiting: bool,
    /// Results the provider has not confirmed as part of the conversation.
    unconfirmed: HashSet<String>,
    /// A response is active, or was requested from a provider that announces its responses.
    active: bool,
    /// A provider that does not announce its responses is giving one. It ignores a request, so
    /// this holds back only what must not cut the response short.
    speaking: bool,
    /// The caller is speaking, or stopped and awaits the provider's own answer.
    caller_speaking: bool,
    /// The provider announces its responses.
    announces: bool,
    /// The provider reports the end of its responses.
    ends_responses: bool,
    /// An unannounced response closed after the owed results were in, so it answered them.
    covered: bool,
    /// Until when an unannounced answer to results that came after the turn may still begin.
    answer_due: Option<Instant>,
}

impl FollowUp {
    /// The state of a new conversation. `takes_turns` is `false` for a model that decides on
    /// its own when to speak ([`RealtimeModel::answers_on_its_own`]), which may not report the
    /// end of a response; the first one it reports shows that it does.
    ///
    /// [`RealtimeModel::answers_on_its_own`]: crate::RealtimeModel::answers_on_its_own
    pub(crate) fn new(takes_turns: bool) -> Self {
        Self { ends_responses: takes_turns, ..Self::default() }
    }

    /// Follows the conversation's state through `event`.
    pub(crate) fn observe(&mut self, event: &ServerEvent) {
        match event {
            // A new provider session, the first or one that recovers a lost session, has no
            // response active. What was sent to it stays owed.
            ServerEvent::SessionCreated { .. } => {
                self.active = false;
                self.speaking = false;
                self.caller_speaking = false;
                self.awaiting = false;
                self.answer_due = None;
                self.requested.clear();
            }
            ServerEvent::ResponseCreated { .. } => {
                self.announces = true;
                self.active = true;
                self.speaking = false;
                self.caller_speaking = false;
                // A response the provider started by itself answers the results only when
                // they were in the conversation before it.
                if self.unconfirmed.is_empty() {
                    self.owed.clear();
                    self.requested.clear();
                }
            }
            ServerEvent::FunctionCallDone { .. } => {
                self.active = true;
                self.answer_due = None;
            }
            ServerEvent::AudioDelta { .. }
            | ServerEvent::TextDelta { .. }
            | ServerEvent::TranscriptDelta { .. }
                if self.ends_responses && !self.announces =>
            {
                self.speaking = true;
                self.answer_due = None;
            }
            ServerEvent::ResponseDone { .. } => {
                self.ends_responses = true;
                self.response_done();
            }
            ServerEvent::SpeechStarted { .. } => self.caller_speaking = true,
            // The provider starts no second response while one is active.
            ServerEvent::SpeechStopped { .. } if self.active => self.caller_speaking = false,
            ServerEvent::ItemCreated { item, .. } => {
                if item.get("type").and_then(|kind| kind.as_str()) == Some("function_call_output")
                    && let Some(call_id) = item.get("call_id").and_then(|id| id.as_str())
                {
                    self.unconfirmed.remove(call_id);
                }
            }
            event if refuses_a_second_response(event) => {
                if std::mem::take(&mut self.awaiting) {
                    self.owed.extend(self.requested.drain());
                }
                self.active = true;
            }
            _ => {}
        }
    }

    /// Whether `event` refuses a response requested here, which is requested again once the
    /// active one is over, so it is no failure to report. Asked before
    /// [`observe`](Self::observe).
    pub(crate) fn repeats(&self, event: &ServerEvent) -> bool {
        self.awaiting && refuses_a_second_response(event)
    }

    /// The active response is over.
    fn response_done(&mut self) {
        self.active = false;
        self.speaking = false;
        if std::mem::take(&mut self.awaiting) {
            self.requested.clear();
            self.unconfirmed.clear();
        }
        if !self.announces {
            self.caller_speaking = false;
            self.answer_due = None;
            self.unconfirmed.clear();
            self.covered = self.sending == 0;
        }
    }

    /// The application stopped the model, so the next answer is the application's to request.
    pub(crate) fn interrupted(&mut self) {
        self.caller_speaking = true;
    }

    /// A call was dispatched.
    pub(crate) fn tool_started(&mut self) {
        self.running += 1;
    }

    /// The result of `call_id` is about to be sent. Recorded before the send: the provider's
    /// confirmation may be read before the send returns.
    pub(crate) fn sending_result(&mut self, call_id: &str) {
        self.sending += 1;
        self.covered = false;
        self.owed.insert(call_id.to_string());
        self.unconfirmed.insert(call_id.to_string());
    }

    /// The send of `call_id`'s result returned. One that was not delivered owes no response.
    pub(crate) fn result_sent(&mut self, call_id: &str, delivered: bool) {
        self.sending = self.sending.saturating_sub(1);
        if !delivered {
            self.owed.remove(call_id);
            self.unconfirmed.remove(call_id);
        }
    }

    /// A dispatched call finished, whether or not its result was sent.
    pub(crate) fn tool_finished(&mut self) {
        self.running = self.running.saturating_sub(1);
    }

    /// Whether the turn is over: nothing runs, nothing is owed, and no response is active or
    /// about to begin.
    pub(crate) fn is_settled(&self) -> bool {
        self.is_quiet() && self.answer_due.is_none_or(|due| Instant::now() >= due)
    }

    fn is_quiet(&self) -> bool {
        self.running == 0
            && self.sending == 0
            && (self.owed.is_empty() || self.covered)
            && !self.active
            && !self.speaking
    }

    /// Until when an answer the provider does not announce may still begin, when that is all
    /// the turn waits for.
    pub(crate) fn answer_due(&self) -> Option<Instant> {
        self.answer_due.filter(|_| self.is_quiet())
    }

    /// No answer began in time, so none is expected.
    pub(crate) fn answer_overdue(&mut self) {
        self.answer_due = None;
    }

    /// Another session of the same provider took over, which knows nothing of this one's calls.
    pub(crate) fn session_replaced(&mut self) {
        *self = Self {
            running: self.running,
            sending: self.sending,
            announces: self.announces,
            ends_responses: self.ends_responses,
            ..Self::default()
        };
    }

    /// Whether to request the owed response now. `true` is returned once per request.
    pub(crate) fn take_request(&mut self) -> bool {
        let request = !self.owed.is_empty()
            && self.running == 0
            && self.sending == 0
            && !self.active
            && !self.caller_speaking;
        if request {
            self.requested = std::mem::take(&mut self.owed);
            self.awaiting = true;
            if self.announces {
                self.active = true;
            } else if !std::mem::take(&mut self.covered) {
                self.answer_due = Some(Instant::now() + UNANNOUNCED_ANSWER_WAIT);
            }
        }
        request
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::ErrorInfo;
    use serde_json::json;

    fn created() -> ServerEvent {
        ServerEvent::ResponseCreated { event_id: String::new(), response: json!({}) }
    }

    fn done() -> ServerEvent {
        ServerEvent::ResponseDone { event_id: String::new(), response: json!({}) }
    }

    fn started() -> ServerEvent {
        ServerEvent::SpeechStarted { event_id: String::new(), audio_start_ms: 0 }
    }

    fn stopped() -> ServerEvent {
        ServerEvent::SpeechStopped { event_id: String::new(), audio_end_ms: 0 }
    }

    fn confirmed(call_id: &str) -> ServerEvent {
        ServerEvent::ItemCreated {
            event_id: String::new(),
            item: json!({ "type": "function_call_output", "call_id": call_id }),
        }
    }

    fn refused() -> ServerEvent {
        ServerEvent::Error {
            event_id: String::new(),
            error: ErrorInfo {
                error_type: "invalid_request_error".to_string(),
                code: Some(ACTIVE_RESPONSE.to_string()),
                message: String::new(),
                param: None,
            },
        }
    }

    fn called() -> ServerEvent {
        ServerEvent::FunctionCallDone {
            event_id: String::new(),
            response_id: String::new(),
            item_id: String::new(),
            output_index: 0,
            call_id: "a".to_string(),
            name: "lookup".to_string(),
            arguments: String::new(),
        }
    }

    fn spoke() -> ServerEvent {
        ServerEvent::AudioDelta {
            event_id: String::new(),
            response_id: String::new(),
            item_id: String::new(),
            output_index: 0,
            content_index: 0,
            delta: vec![0, 0],
        }
    }

    fn send(state: &mut FollowUp, call_id: &str) {
        state.sending_result(call_id);
        assert!(!state.take_request(), "the result is not in the conversation yet");
        state.result_sent(call_id, true);
    }

    /// One response dispatched `calls` and closed; every result was sent.
    fn answered(calls: &[&str]) -> FollowUp {
        let mut state = FollowUp::default();
        state.observe(&created());
        for _ in calls {
            state.tool_started();
        }
        state.observe(&done());
        for call in calls {
            assert!(!state.take_request(), "a tool is running");
            send(&mut state, call);
            state.tool_finished();
        }
        state
    }

    #[test]
    fn parallel_results_are_requested_once() {
        let mut state = answered(&["a", "b"]);
        assert!(state.take_request());
        assert!(!state.take_request());
        state.observe(&confirmed("a"));
        state.observe(&confirmed("b"));
        state.observe(&created());
        state.observe(&done());
        assert!(!state.take_request());
    }

    /// A provider that confirms no items still has its results answered once.
    #[test]
    fn unconfirmed_results_are_not_requested_again() {
        let mut state = answered(&["a"]);
        assert!(state.take_request());
        state.observe(&created());
        state.observe(&done());
        assert!(!state.take_request());
    }

    #[test]
    fn a_request_the_provider_refuses_is_made_again() {
        let mut state = answered(&["a"]);
        assert!(state.take_request());
        // The provider's own response crossed the request and started before the result.
        state.observe(&created());
        state.observe(&confirmed("a"));
        state.observe(&refused());
        assert!(!state.take_request(), "the other response is active");
        state.observe(&done());
        assert!(state.take_request());
    }

    #[test]
    fn a_response_that_saw_the_results_answers_them() {
        let mut state = answered(&["a"]);
        assert!(state.take_request());
        state.observe(&confirmed("a"));
        state.observe(&created());
        state.observe(&refused());
        state.observe(&done());
        assert!(!state.take_request());
    }

    /// With `interrupt_response: false` the active response outlives the caller's turn, and
    /// the provider starts no answer of its own.
    #[test]
    fn speech_over_a_response_that_continues_does_not_block_the_request() {
        let mut state = FollowUp::default();
        state.observe(&created());
        state.tool_started();
        state.observe(&started());
        state.observe(&stopped());
        send(&mut state, "a");
        state.tool_finished();
        state.observe(&done());
        assert!(state.take_request());
    }

    #[test]
    fn an_interruption_leaves_the_next_answer_to_the_application() {
        let mut state = answered(&["a"]);
        state.interrupted();
        assert!(!state.take_request());
        state.observe(&confirmed("a"));
        state.observe(&created());
        state.observe(&done());
        assert!(!state.take_request());
    }

    /// The provider's confirmation, and the response that saw the result, may be read before
    /// the send returns; the result is not asked about again.
    #[test]
    fn a_result_answered_before_its_send_returns_is_not_requested() {
        let mut state = FollowUp::default();
        state.observe(&created());
        state.tool_started();
        state.observe(&done());
        state.sending_result("a");
        state.observe(&confirmed("a"));
        state.observe(&created());
        state.result_sent("a", true);
        state.tool_finished();
        state.observe(&done());
        assert!(!state.take_request());
        assert!(state.is_settled());
    }

    #[test]
    fn a_result_that_was_not_delivered_owes_nothing() {
        let mut state = answered(&["a"]);
        state.sending_result("b");
        state.result_sent("b", false);
        assert!(state.take_request(), "the other result is still owed");
        state.observe(&created());
        state.observe(&done());
        state.sending_result("c");
        state.result_sent("c", false);
        assert!(!state.take_request());
        assert!(state.is_settled());
    }

    #[test]
    fn only_a_request_made_here_is_repeated() {
        let mut state = answered(&["a"]);
        assert!(!state.repeats(&refused()), "the application asked");
        assert!(state.take_request());
        assert!(state.repeats(&refused()));
        state.observe(&refused());
        assert!(!state.repeats(&refused()));
    }

    /// The session that recovers a lost one has no response active.
    #[test]
    fn a_new_provider_session_is_asked_for_the_owed_response() {
        let mut state = FollowUp::default();
        state.observe(&created());
        state.tool_started();
        send(&mut state, "a");
        state.tool_finished();
        assert!(!state.take_request(), "the lost session's response");
        state.observe(&ServerEvent::SessionCreated { event_id: String::new(), session: json!({}) });
        assert!(state.take_request());
    }

    /// Gemini Live waits for the result, answers, and ends the turn, spoken to or typed to.
    #[test]
    fn an_unannounced_turn_is_settled_when_it_ends() {
        for spoken in [false, true] {
            let mut state = FollowUp::new(true);
            if spoken {
                state.observe(&started());
                state.observe(&stopped());
            }
            state.observe(&called());
            state.tool_started();
            send(&mut state, "a");
            state.tool_finished();
            assert!(!state.is_settled(), "the answer is still to come");
            state.observe(&spoke());
            state.observe(&done());
            assert!(state.is_settled(), "spoken: {spoken}");
            // A provider this crate does not know may need the request.
            assert!(state.take_request());
            assert!(state.is_settled(), "spoken: {spoken}");
        }
    }

    #[test]
    fn an_interrupted_unannounced_reply_is_settled_when_it_ends() {
        let mut state = FollowUp::new(true);
        state.observe(&spoke());
        assert!(!state.is_settled(), "the model speaks");
        state.observe(&started());
        state.observe(&done());
        assert!(state.is_settled());
    }

    /// Speech a provider did not announce holds back a swap, not a request, which such a
    /// provider ignores.
    #[test]
    fn unannounced_speech_does_not_hold_the_request_back() {
        let mut state = FollowUp::new(true);
        state.observe(&called());
        state.tool_started();
        state.observe(&done());
        state.observe(&spoke());
        send(&mut state, "a");
        state.tool_finished();
        assert!(state.take_request());
        assert!(!state.is_settled(), "the model speaks");
        state.observe(&done());
        assert!(state.is_settled());
    }

    /// GPT-Live reports no end of a response, so its speech must not hold an update back.
    #[test]
    fn speech_without_turns_makes_no_response_active() {
        let mut state = FollowUp::new(false);
        state.observe(&spoke());
        assert!(state.is_settled());
        state.observe(&done());
        state.observe(&spoke());
        assert!(!state.is_settled(), "this provider does report the end");
    }

    /// A non-blocking call's turn ends before its result, which the model may answer or not.
    #[tokio::test(start_paused = true)]
    async fn an_unannounced_answer_after_the_turn_is_awaited_for_a_while() {
        let late_result = || {
            let mut state = FollowUp::default();
            state.observe(&called());
            state.tool_started();
            state.observe(&done());
            send(&mut state, "a");
            state.tool_finished();
            assert!(state.take_request());
            assert!(!state.is_settled(), "an answer may begin");
            state
        };
        let mut speaks = late_result();
        speaks.observe(&spoke());
        let silent = late_result();
        tokio::time::advance(UNANNOUNCED_ANSWER_WAIT).await;
        assert!(silent.is_settled());
        assert!(!speaks.is_settled(), "the answer is active");
        speaks.observe(&done());
        assert!(speaks.is_settled());
    }
}
