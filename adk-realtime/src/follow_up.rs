//! When the one response owed after tool results may be requested.
//!
//! Tools run while the provider's events are read, so their results arrive at any point of
//! the conversation. Every runner asks [`FollowUp`] before it requests the response that
//! answers them: a provider refuses a request while a response is active, and a caller who is
//! speaking gets an answer of their own.

use std::collections::HashSet;

use crate::events::ServerEvent;

/// OpenAI's error code for a `response.create` sent while a response is active.
const ACTIVE_RESPONSE: &str = "conversation_already_has_active_response";

/// Whether `event` refuses a requested response because another is active. It is no failure:
/// [`FollowUp`] makes the request again once that response is over.
pub(crate) fn refuses_a_second_response(event: &ServerEvent) -> bool {
    matches!(event, ServerEvent::Error { error, .. }
        if error.code.as_deref() == Some(ACTIVE_RESPONSE))
}

/// Tracks the tools that are running, the results no response has answered, and who has the
/// floor.
#[derive(Debug, Default)]
pub(crate) struct FollowUp {
    /// Calls dispatched and not finished.
    running: usize,
    /// Results were sent that no response has answered.
    owed: bool,
    /// Results the provider has not confirmed as part of the conversation.
    unconfirmed: HashSet<String>,
    /// A response is active, or was requested.
    active: bool,
    /// The caller is speaking, or stopped and awaits the provider's own answer.
    caller_speaking: bool,
    /// A response was requested here and has not finished or been refused.
    requested: bool,
}

impl FollowUp {
    /// Follows the conversation's state through `event`.
    pub(crate) fn observe(&mut self, event: &ServerEvent) {
        match event {
            ServerEvent::ResponseCreated { .. } => {
                self.active = true;
                self.caller_speaking = false;
                // A response the provider started by itself answers the results only when
                // they were in the conversation before it.
                if self.unconfirmed.is_empty() {
                    self.owed = false;
                    self.requested = false;
                }
            }
            ServerEvent::FunctionCallDone { .. } => self.active = true,
            ServerEvent::ResponseDone { .. } => self.response_done(),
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
                self.owed |= self.requested;
                self.requested = false;
                self.active = true;
            }
            _ => {}
        }
    }

    /// The active response is over.
    pub(crate) fn response_done(&mut self) {
        self.active = false;
        if self.requested {
            self.requested = false;
            self.unconfirmed.clear();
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

    /// The result of `call_id` was sent to the provider.
    pub(crate) fn result_sent(&mut self, call_id: &str) {
        self.owed = true;
        self.unconfirmed.insert(call_id.to_string());
    }

    /// A dispatched call finished, whether or not its result was sent.
    pub(crate) fn tool_finished(&mut self) {
        self.running = self.running.saturating_sub(1);
    }

    /// Whether a dispatched call is still running.
    pub(crate) fn is_running(&self) -> bool {
        self.running > 0
    }

    /// Whether the turn is over: nothing runs, nothing is owed and no response is active.
    pub(crate) fn is_settled(&self) -> bool {
        !self.is_running() && !self.owed && !self.active
    }

    /// Another session took over, which knows nothing of this one's calls.
    pub(crate) fn session_replaced(&mut self) {
        *self = Self { running: self.running, ..Self::default() };
    }

    /// Whether to request the owed response now. `true` is returned once per request.
    pub(crate) fn take_request(&mut self) -> bool {
        let request = self.owed && !self.is_running() && !self.active && !self.caller_speaking;
        if request {
            self.owed = false;
            self.active = true;
            self.requested = true;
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
            state.result_sent(call);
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
        state.result_sent("a");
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
}
