//! Recovery of Gemini Live sessions through session resumption.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{Value, json};

use super::hook::{
    Attachment, RealtimeRecovery, RecoveryContext, RecoveryDecision, RecoverySignal, SessionEnd,
};
use crate::error::{RealtimeError, Result};
use crate::events::ServerEvent;

/// Recovers a Gemini Live session (`gemini`, `vertex-live`) through session resumption.
///
/// The server issues a resumption handle while the session can be resumed, and announces a
/// connection's end with `goAway`. The hook keeps the latest handle — never logged — and
/// reconnects the same model with it, so the conversation carries on.
///
/// | Situation | Decision |
/// |-----------|----------|
/// | No handle yet | Terminal: reconnecting would start a new conversation |
/// | The transport dropped with no close frame, or with code 1001, 1006, 1011, 1012, 1013 or 1014 | Recover |
/// | A normal close (1000) after `goAway` | Recover |
/// | A normal close without `goAway`, or a protocol or policy close (1002, 1003, 1007–1010) | Terminal |
/// | A connection, I/O or timeout error | Recover |
/// | `goAway` | A planned rotation once the session is idle |
///
/// Gemini issues no handle while a tool call or a generation is in progress, so the
/// supervisor does not recover a loss while a tool call awaits its output
/// ([`RecoveryOutcome::CallsInFlight`](super::RecoveryOutcome::CallsInFlight)); a loss during
/// a generation resumes from the handle before it, and that turn is not replayed.
///
/// One hook serves one session at a time: it holds that session's handle.
///
/// # Example
///
/// ```rust,no_run
/// use std::sync::Arc;
///
/// use adk_realtime::RealtimeRunner;
/// use adk_realtime::gemini::GeminiRealtimeModel;
/// use adk_realtime::recovery::{GeminiLiveRecovery, RecoveryPolicy};
///
/// # fn build(model: GeminiRealtimeModel) -> adk_realtime::Result<RealtimeRunner> {
/// let runner = RealtimeRunner::builder()
///     .model(Arc::new(model))
///     .recovery(RecoveryPolicy::new(), Arc::new(GeminiLiveRecovery::new()))
///     .build()?;
/// # Ok(runner) }
/// ```
#[derive(Default)]
pub struct GeminiLiveRecovery {
    handle: Mutex<Option<String>>,
    go_away: AtomicBool,
}

impl std::fmt::Debug for GeminiLiveRecovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiLiveRecovery")
            .field("has_handle", &self.has_handle())
            .field("go_away", &self.go_away.load(Ordering::Acquire))
            .finish()
    }
}

impl GeminiLiveRecovery {
    /// A hook with no handle yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the server has issued a resumption handle.
    pub fn has_handle(&self) -> bool {
        self.handle.lock().is_some()
    }
}

/// `goAway.timeLeft`, a protobuf duration such as `"9.5s"`.
fn time_left(go_away: &Value) -> Option<Duration> {
    let left = go_away.get("timeLeft")?.as_str()?.strip_suffix('s')?;
    left.parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(Duration::from_secs_f64)
}

#[async_trait]
impl RealtimeRecovery for GeminiLiveRecovery {
    fn classify(&self, end: &SessionEnd<'_>) -> RecoveryDecision {
        if !self.has_handle() {
            return RecoveryDecision::Terminal;
        }
        let recoverable = match end {
            SessionEnd::Closed { reason } => match reason.and_then(|reason| reason.code) {
                None | Some(1001 | 1006 | 1011 | 1012 | 1013 | 1014) => true,
                Some(1000) => self.go_away.load(Ordering::Acquire),
                Some(_) => false,
            },
            SessionEnd::Error(error) => matches!(
                error,
                RealtimeError::ConnectionError(_)
                    | RealtimeError::IoError(_)
                    | RealtimeError::Timeout(_)
                    | RealtimeError::NotConnected
                    | RealtimeError::SessionClosed
            ),
        };
        if recoverable { RecoveryDecision::Recover } else { RecoveryDecision::Terminal }
    }

    fn observe(&self, event: &ServerEvent) -> Option<RecoverySignal> {
        let ServerEvent::SessionUpdated { session, .. } = event else { return None };
        if let Some(handle) = session.get("resumeToken").and_then(Value::as_str) {
            *self.handle.lock() = Some(handle.to_string());
        }
        let go_away = session.get("goAway")?;
        self.go_away.store(true, Ordering::Release);
        Some(RecoverySignal::RotationRequested { time_left: time_left(go_away) })
    }

    async fn recover(&self, context: &RecoveryContext<'_>) -> Result<Attachment> {
        let (Some(model), Some(config)) = (context.model(), context.config()) else {
            return Err(RealtimeError::config(
                "GeminiLiveRecovery reconnects the model a session was connected from; supervise \
                 it with RecoverySupervisor::connect, RecoveringModel or \
                 RealtimeRunnerBuilder::recovery",
            ));
        };
        let Some(handle) = self.handle.lock().clone() else {
            return Err(RealtimeError::config(
                "the Gemini Live session issued no resumption handle, so it cannot be resumed",
            ));
        };
        let mut config = config.clone();
        let mut extra = match config.extra.take() {
            Some(extra @ Value::Object(_)) => extra,
            Some(_) | None => json!({}),
        };
        extra["resumeToken"] = Value::String(handle);
        config.extra = Some(extra);
        let session = model.connect(config).await?;
        self.go_away.store(false, Ordering::Release);
        Ok(Attachment::new(session))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::DisconnectReason;

    fn updated(session: Value) -> ServerEvent {
        ServerEvent::SessionUpdated { event_id: "e".into(), session }
    }

    #[test]
    fn without_a_handle_nothing_is_recovered() {
        let hook = GeminiLiveRecovery::new();
        assert_eq!(hook.classify(&SessionEnd::Closed { reason: None }), RecoveryDecision::Terminal);
        assert_eq!(
            hook.classify(&SessionEnd::Error(&RealtimeError::connection("reset"))),
            RecoveryDecision::Terminal
        );
    }

    #[test]
    fn close_codes_and_errors_are_classified_once_a_handle_exists() {
        let hook = GeminiLiveRecovery::new();
        assert_eq!(hook.observe(&updated(json!({"resumeToken": "handle-1"}))), None);
        assert!(hook.has_handle());
        let close = |code: Option<u16>| {
            let reason =
                code.map(|code| DisconnectReason { code: Some(code), reason: String::new() });
            hook.classify(&SessionEnd::Closed { reason: reason.as_ref() })
        };
        let decisions: Vec<(Option<u16>, RecoveryDecision)> = [
            None,
            Some(1000),
            Some(1001),
            Some(1006),
            Some(1007),
            Some(1008),
            Some(1011),
            Some(4000),
        ]
        .into_iter()
        .map(|code| (code, close(code)))
        .collect();
        use RecoveryDecision::{Recover, Terminal};
        assert_eq!(
            decisions,
            vec![
                (None, Recover),
                (Some(1000), Terminal),
                (Some(1001), Recover),
                (Some(1006), Recover),
                (Some(1007), Terminal),
                (Some(1008), Terminal),
                (Some(1011), Recover),
                (Some(4000), Terminal),
            ]
        );
        assert_eq!(hook.classify(&SessionEnd::Error(&RealtimeError::connection("reset"))), Recover);
        assert_eq!(
            hook.classify(&SessionEnd::Error(&RealtimeError::server("400", "bad"))),
            Terminal
        );

        // After `goAway` the server's normal close is the rotation it announced.
        let signal = hook.observe(&updated(json!({"goAway": {"timeLeft": "9.5s"}})));
        assert_eq!(
            signal,
            Some(RecoverySignal::RotationRequested {
                time_left: Some(Duration::from_millis(9_500))
            })
        );
        assert_eq!(close(Some(1000)), Recover);
    }

    #[test]
    fn the_handle_is_kept_out_of_debug_output() {
        let hook = GeminiLiveRecovery::new();
        let _ = hook.observe(&updated(json!({"resumeToken": "secret-handle"})));
        let debug = format!("{hook:?}");
        assert!(!debug.contains("secret-handle"), "{debug}");
        assert!(debug.contains("has_handle: true"), "{debug}");
    }

    #[test]
    fn a_malformed_time_left_is_ignored() {
        assert_eq!(time_left(&json!({"timeLeft": "abc"})), None);
        assert_eq!(time_left(&json!({"timeLeft": "-1s"})), None);
        assert_eq!(time_left(&json!({})), None);
        assert_eq!(time_left(&json!({"timeLeft": "30s"})), Some(Duration::from_secs(30)));
    }
}
