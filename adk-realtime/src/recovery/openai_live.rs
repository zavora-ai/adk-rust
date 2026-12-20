//! Recovery of a GPT-Live sideband by reattaching it.

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;

use super::hook::{Attachment, RealtimeRecovery, RecoveryContext, RecoveryDecision, SessionEnd};
use super::policy::RecoveryPolicy;
use super::supervisor::RecoverySupervisor;
use crate::error::{RealtimeError, Result};
use crate::openai::live::{CloseReason, LiveSession, LiveSideband};
use crate::session::RealtimeSession;

/// Recovers a GPT-Live sideband (`openai-live`) — the server's socket on a session a browser
/// (WebRTC) or a phone call (SIP) carries — by attaching it again.
///
/// Every attach of one [`LiveSideband`] shares its delivered event IDs, delegations and
/// [`LiveMeter`](crate::openai::live::LiveMeter), so the replay after a reattach delivers
/// nothing twice and the session stays metered as one uninterrupted call. A replaced socket
/// is detached — dropped without `session.close` — so the call goes on.
///
/// | End | Decision |
/// |-----|----------|
/// | The socket dropped ([`CloseReason::ConnectionLost`]) | Recover |
/// | A connection, I/O or timeout error | Recover |
/// | The session closed: requested, expired, content or remote hang-up | Terminal |
///
/// The primary GPT-Live WebSocket ([`OpenAILiveModel`](crate::openai::live::OpenAILiveModel))
/// has no resumption handle: when it drops, the session ends, so it stays manual.
///
/// # Example
///
/// ```rust,no_run
/// use std::sync::Arc;
///
/// use adk_realtime::RealtimeSession;
/// use adk_realtime::openai::live::{LiveSessions, LiveSideband};
/// use adk_realtime::recovery::{LiveSidebandRecovery, RecoveryPolicy};
///
/// # async fn run(call_session_id: String) -> adk_realtime::Result<()> {
/// let sessions = LiveSessions::new(std::env::var("OPENAI_API_KEY").unwrap_or_default());
/// let hook = Arc::new(LiveSidebandRecovery::new(LiveSideband::new(sessions, call_session_id)));
/// let sideband = hook.supervise(RecoveryPolicy::new()).await?;
/// while let Some(event) = sideband.next_event().await {
///     let _event = event?;
/// }
/// # Ok(()) }
/// ```
pub struct LiveSidebandRecovery {
    sideband: LiveSideband,
    current: Mutex<Option<Arc<LiveSession>>>,
}

impl std::fmt::Debug for LiveSidebandRecovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSidebandRecovery")
            .field("session_id", &self.sideband.session_id())
            .field("attached", &self.current.lock().is_some())
            .finish()
    }
}

impl LiveSidebandRecovery {
    /// A hook that reattaches `sideband`.
    pub fn new(sideband: LiveSideband) -> Self {
        Self { sideband, current: Mutex::new(None) }
    }

    /// Attaches the sideband, detached — not closed — when a later attach replaces it.
    ///
    /// # Errors
    ///
    /// As [`LiveSideband::attach`].
    pub async fn attach(&self) -> Result<Attachment> {
        let live = Arc::new(self.sideband.attach().await?);
        *self.current.lock() = Some(Arc::clone(&live));
        let detached = Arc::clone(&live);
        Ok(Attachment::shared(live as Arc<dyn RealtimeSession>)
            .with_detach(move || async move { detached.close().await }))
    }

    /// Attaches the sideband and supervises it under `policy`.
    ///
    /// # Errors
    ///
    /// As [`LiveSideband::attach`]; the first attach is not retried.
    pub async fn supervise(self: Arc<Self>, policy: RecoveryPolicy) -> Result<RecoverySupervisor> {
        let first = self.attach().await?;
        Ok(RecoverySupervisor::new(first, self, policy))
    }

    /// The socket attached last, for GPT-Live's own controls — context appends, delegation
    /// results, DTMF — on the current attach.
    pub fn current(&self) -> Option<Arc<LiveSession>> {
        self.current.lock().clone()
    }

    /// The sideband this hook reattaches.
    pub fn sideband(&self) -> &LiveSideband {
        &self.sideband
    }
}

#[async_trait]
impl RealtimeRecovery for LiveSidebandRecovery {
    fn classify(&self, end: &SessionEnd<'_>) -> RecoveryDecision {
        let recoverable = match end {
            SessionEnd::Closed { reason } => {
                reason.is_none_or(|reason| reason.reason == CloseReason::ConnectionLost.as_str())
            }
            SessionEnd::Error(error) => matches!(
                error,
                RealtimeError::ConnectionError(_)
                    | RealtimeError::IoError(_)
                    | RealtimeError::Timeout(_)
                    | RealtimeError::NotConnected
            ),
        };
        if recoverable { RecoveryDecision::Recover } else { RecoveryDecision::Terminal }
    }

    /// A sideband carries no tool calls of its own, so nothing a replacement owes is lost.
    fn preserves_in_flight_calls(&self) -> bool {
        true
    }

    async fn recover(&self, _context: &RecoveryContext<'_>) -> Result<Attachment> {
        self.attach().await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use adk_core::{
        InMemoryReceiptSink, InMemorySpendLedger, ModelCallScope, SpendKey, SpendLedger,
        SpendLimits, SpendPeriod,
    };
    use futures::SinkExt;
    use serde_json::{Value, json};
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    use super::*;
    use crate::openai::live::{LiveMeter, LiveSessions};
    use crate::recovery::RecoveryOutcome;
    use crate::session::DisconnectReason;

    /// Serves one attach of `live_web1` per script: sends its events, then drops the socket.
    async fn attaches(scripts: Vec<Vec<Value>>) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v1/live/sessions", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for script in scripts {
                let (stream, _) = listener.accept().await.unwrap();
                let mut peer =
                    accept_hdr_async(stream, |_: &Request, response: Response| Ok(response))
                        .await
                        .unwrap();
                for event in script {
                    peer.send(Message::text(event.to_string())).await.unwrap();
                }
                let _ = peer.close(None).await;
            }
        });
        (url, server)
    }

    #[test]
    fn a_dropped_socket_is_recovered_and_a_closed_session_is_not() {
        let hook = LiveSidebandRecovery::new(LiveSideband::new(
            LiveSessions::new("sk-local"),
            "live_web1",
        ));
        let closed = |reason: CloseReason| {
            let reason = DisconnectReason { code: None, reason: reason.as_str().to_string() };
            hook.classify(&SessionEnd::Closed { reason: Some(&reason) })
        };
        assert_eq!(closed(CloseReason::ConnectionLost), RecoveryDecision::Recover);
        for reason in [
            CloseReason::Requested,
            CloseReason::Expired,
            CloseReason::Content,
            CloseReason::RemoteHangup,
        ] {
            assert_eq!(closed(reason), RecoveryDecision::Terminal, "{reason:?}");
        }
        assert_eq!(
            hook.classify(&SessionEnd::Error(&RealtimeError::connection("reset"))),
            RecoveryDecision::Recover
        );
        assert_eq!(
            hook.classify(&SessionEnd::Error(&RealtimeError::server("expired", "gone"))),
            RecoveryDecision::Terminal
        );
    }

    /// A supervised sideband that drops twice is reattached by the supervisor and bills
    /// exactly what one uninterrupted sideband bills: the meter belongs to the session and is
    /// never restarted by a recovery.
    #[tokio::test]
    async fn a_supervised_sideband_that_drops_twice_bills_as_an_uninterrupted_call() {
        let usage = |id: &str, seconds: u64| {
            json!({"type": "session.usage.updated", "event_id": id,
                "usage": {"seconds": seconds, "active_seconds": seconds, "paused_seconds": 0}})
        };
        let transcript = |id: &str, delta: &str| {
            json!({"type": "session.output_transcript.delta", "event_id": id, "delta": delta,
                "start_ms": 0, "end_ms": 1})
        };
        let closed = json!({"type": "session.closed", "event_id": "c1", "reason": "remote_hangup",
            "usage": {"seconds": 130, "active_seconds": 130, "paused_seconds": 0}});
        // Each attach replays what the last delivered; the time detached is in the next total.
        let interrupted = vec![
            vec![usage("u1", 30), transcript("t1", "Your order "), usage("u2", 61)],
            vec![usage("u2", 61), transcript("t2", "ships today."), usage("u3", 100)],
            vec![usage("u3", 100), closed.clone()],
        ];
        let uninterrupted = vec![vec![
            usage("u1", 30),
            transcript("t1", "Your order "),
            usage("u2", 61),
            transcript("t2", "ships today."),
            usage("u3", 100),
            closed,
        ]];
        let mut runs = Vec::new();
        for scripts in [interrupted, uninterrupted] {
            let (url, server) = attaches(scripts).await;
            let limits =
                SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), 10_000_000);
            let ledger = Arc::new(InMemorySpendLedger::new(limits));
            let sink = Arc::new(InMemoryReceiptSink::new());
            let scope = ModelCallScope::new()
                .with_spend_ledger(ledger.clone(), "acme")
                .with_receipt_sink(sink.clone());
            let sideband =
                LiveSideband::new(LiveSessions::new("sk-local").with_base_url(&url), "live_web1")
                    .with_meter(LiveMeter::new(scope, "gpt-live-1.2"));
            let hook = Arc::new(LiveSidebandRecovery::new(sideband));
            let policy = RecoveryPolicy::new()
                .with_backoff(Duration::from_millis(1), Duration::from_millis(5));
            let supervisor = Arc::clone(&hook).supervise(policy).await.unwrap();
            let mut transcript = String::new();
            let read = tokio::time::timeout(Duration::from_secs(10), async {
                while let Some(event) = supervisor.next_event().await {
                    if let crate::events::ServerEvent::TranscriptDelta { delta, .. } =
                        event.unwrap()
                    {
                        transcript.push_str(&delta);
                    }
                }
            });
            read.await.expect("the session ends");
            let status = supervisor.status();
            assert_eq!(status.outcome, Some(RecoveryOutcome::Terminal), "the hang-up ends it");
            assert_eq!(supervisor.session_id(), "live_web1");
            drop(supervisor);
            drop(hook);
            tokio::task::yield_now().await;
            tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
            let spent = ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap();
            let billed: u64 = sink
                .receipts()
                .await
                .iter()
                .map(|receipt| receipt.usage.duration_active_ms + receipt.usage.duration_standby_ms)
                .sum();
            runs.push((transcript, status.recoveries, spent, billed));
        }
        assert_eq!(
            runs,
            vec![
                ("Your order ships today.".to_string(), 2, 108_334, 130_000),
                ("Your order ships today.".to_string(), 0, 108_334, 130_000),
            ]
        );
    }
}
