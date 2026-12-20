//! The per-subscriber queues behind [`LiveSession::subscribe`](super::LiveSession::subscribe).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;

use super::events::LiveEvent;

/// Data events a subscriber can fall behind by before the oldest are dropped.
const DATA_LIMIT: usize = 1_024;
/// Control events a subscriber can fall behind by before it is cut off.
const CONTROL_LIMIT: usize = 4_096;

/// Whether losing `event` loses only data a later event refreshes or completes without it:
/// transcript and backend deltas, video chunks and running usage totals. Every other event
/// controls the session — delegations, decisions, call progress, errors, the close — and is
/// never dropped.
fn is_data(event: &LiveEvent) -> bool {
    match event {
        LiveEvent::OutputTranscript { .. }
        | LiveEvent::InputTranscript { .. }
        | LiveEvent::VideoChunk { .. }
        | LiveEvent::UsageUpdated { .. } => true,
        LiveEvent::ResponseEvent { event, .. } => event
            .get("type")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kind| kind.ends_with(".delta")),
        _ => false,
    }
}

#[derive(Default)]
struct QueueState {
    events: VecDeque<LiveEvent>,
    /// Data events among `events`.
    data: usize,
    /// Events dropped since the subscriber last heard of it.
    lagged: u64,
    closed: bool,
}

#[derive(Default)]
struct Queue {
    state: Mutex<QueueState>,
    ready: Notify,
}

impl Queue {
    fn state(&self) -> std::sync::MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `event`; `false` when the subscriber fell so far behind on control events
    /// that it was cut off.
    fn push(&self, event: LiveEvent) -> bool {
        let mut state = self.state();
        if state.closed {
            return true;
        }
        if is_data(&event) {
            state.data += 1;
        }
        state.events.push_back(event);
        if state.data > DATA_LIMIT
            && let Some(oldest) = state.events.iter().position(is_data)
        {
            state.events.remove(oldest);
            state.data -= 1;
            state.lagged += 1;
        }
        let cut_off = state.events.len() - state.data > CONTROL_LIMIT;
        if cut_off {
            state.lagged += u64::try_from(state.events.len()).unwrap_or(u64::MAX);
            state.events.clear();
            state.data = 0;
            state.closed = true;
        }
        drop(state);
        self.ready.notify_one();
        !cut_off
    }

    fn close(&self) {
        self.state().closed = true;
        self.ready.notify_one();
    }
}

/// The subscribers of one session.
#[derive(Default)]
pub(crate) struct Tap {
    subscribers: Mutex<Vec<Weak<Queue>>>,
    /// Set once the session ended, so a later subscription ends at once.
    closed: AtomicBool,
}

impl Tap {
    pub(crate) fn subscribe(&self) -> LiveSubscription {
        let queue = Arc::new(Queue::default());
        let mut subscribers = self.subscribers.lock().unwrap_or_else(PoisonError::into_inner);
        if self.closed.load(Ordering::SeqCst) {
            queue.close();
        } else {
            subscribers.push(Arc::downgrade(&queue));
        }
        LiveSubscription { queue }
    }

    pub(crate) fn has_subscribers(&self) -> bool {
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|queue| queue.strong_count() > 0)
    }

    /// Gives `event` to every subscriber; `false` when one was cut off for falling too far
    /// behind, which loses control events, so the session has to end.
    pub(crate) fn send(&self, event: &LiveEvent) -> bool {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(PoisonError::into_inner);
        subscribers.retain(|queue| queue.strong_count() > 0);
        let mut kept = true;
        for queue in subscribers.iter().filter_map(Weak::upgrade) {
            kept &= queue.push(event.clone());
        }
        kept
    }

    /// Ends every subscription once its queue is read, and every later one at once.
    pub(crate) fn close(&self) {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(PoisonError::into_inner);
        self.closed.store(true, Ordering::SeqCst);
        for queue in subscribers.drain(..).filter_map(|queue| queue.upgrade()) {
            queue.close();
        }
    }
}

/// The events of one [`LiveSession`](super::LiveSession) a reader takes, from the moment of
/// [`subscribe`](super::LiveSession::subscribe), each in order, audio excepted.
///
/// Control events — delegations, decisions, call progress, errors, the close — are never
/// dropped. When the subscriber falls more than 1,024 data events behind (transcript and
/// backend deltas, video chunks, usage totals), the oldest are dropped and the next
/// [`recv`](Self::recv) returns [`RecvError::Lagged`] with their number. A subscriber more
/// than 4,096 control events behind is cut off: it receives `Lagged` and then
/// [`RecvError::Closed`], the error is logged, and the session is asked to close, since its
/// delegations can no longer be served.
///
/// # Example
///
/// ```no_run
/// use adk_realtime::openai::live::{LiveConfig, LiveEvent, LiveSessions};
/// use tokio::sync::broadcast::error::RecvError;
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let live = LiveSessions::new(std::env::var("OPENAI_API_KEY")?)
///     .connect(LiveConfig::new("Be brief."))
///     .await?;
/// let mut events = live.subscribe();
/// tokio::spawn(async move {
///     loop {
///         match events.recv().await {
///             Ok(LiveEvent::DelegationCreated { delegation, .. }) => {
///                 tracing::info!(delegation.id = %delegation.id, "delegated");
///             }
///             Ok(_) => {}
///             Err(RecvError::Lagged(missed)) => tracing::warn!(missed, "data events dropped"),
///             Err(RecvError::Closed) => break,
///         }
///     }
/// });
/// # Ok(()) }
/// ```
pub struct LiveSubscription {
    queue: Arc<Queue>,
}

impl std::fmt::Debug for LiveSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.queue.state();
        f.debug_struct("LiveSubscription")
            .field("queued", &state.events.len())
            .field("closed", &state.closed)
            .finish()
    }
}

impl LiveSubscription {
    /// Waits for the next event.
    ///
    /// # Errors
    ///
    /// [`RecvError::Lagged`] with the number of events dropped since the last call, before
    /// the events after them; [`RecvError::Closed`] once the session ended and every event
    /// before the end was taken, or after the subscriber was cut off.
    pub async fn recv(&mut self) -> Result<LiveEvent, RecvError> {
        loop {
            {
                let mut state = self.queue.state();
                if state.lagged > 0 {
                    return Err(RecvError::Lagged(std::mem::take(&mut state.lagged)));
                }
                if let Some(event) = state.events.pop_front() {
                    if is_data(&event) {
                        state.data -= 1;
                    }
                    return Ok(event);
                }
                if state.closed {
                    return Err(RecvError::Closed);
                }
            }
            // One reader per queue, so a notification sent before this wait is kept for it.
            self.queue.ready.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::openai::live::events::LiveUsage;

    fn transcript(n: usize) -> LiveEvent {
        LiveEvent::InputTranscript { event_id: None, delta: n.to_string(), start_ms: 0, end_ms: 0 }
    }

    fn control(n: usize) -> LiveEvent {
        LiveEvent::Other { event_type: format!("control.{n}") }
    }

    #[tokio::test]
    async fn a_lagging_subscriber_loses_data_but_never_control_events() {
        let tap = Tap::default();
        let mut events = tap.subscribe();
        for n in 0..3_000 {
            assert!(tap.send(&transcript(n)));
            if n % 10 == 0 {
                assert!(tap.send(&control(n)));
            }
        }
        tap.close();
        let mut controls = Vec::new();
        let mut lagged = 0;
        loop {
            match events.recv().await {
                Ok(LiveEvent::Other { event_type }) => controls.push(event_type),
                Ok(_) => {}
                Err(RecvError::Lagged(missed)) => lagged += missed,
                Err(RecvError::Closed) => break,
            }
        }
        let expected: Vec<String> =
            (0..3_000).step_by(10).map(|n| format!("control.{n}")).collect();
        assert_eq!(controls, expected);
        assert_eq!(lagged, 3_000 - DATA_LIMIT as u64);
    }

    #[tokio::test]
    async fn a_subscriber_too_far_behind_on_control_events_is_cut_off() {
        let tap = Tap::default();
        let mut events = tap.subscribe();
        for n in 0..CONTROL_LIMIT {
            assert!(tap.send(&control(n)));
        }
        assert!(!tap.send(&control(CONTROL_LIMIT)), "the sender learns of the cut-off");
        assert!(matches!(events.recv().await, Err(RecvError::Lagged(_))));
        assert!(matches!(events.recv().await, Err(RecvError::Closed)));
        assert!(tap.send(&control(0)), "a closed subscriber takes nothing more");
    }

    #[tokio::test]
    async fn a_subscription_after_the_end_ends_at_once() {
        let tap = Tap::default();
        tap.close();
        assert!(matches!(tap.subscribe().recv().await, Err(RecvError::Closed)));
    }

    #[tokio::test]
    async fn backend_deltas_and_usage_are_data_and_the_rest_control() {
        let delta = LiveEvent::ResponseEvent {
            delegation_id: None,
            event: json!({"type": "response.output_text.delta"}),
        };
        let done = LiveEvent::ResponseEvent {
            delegation_id: None,
            event: json!({"type": "response.done"}),
        };
        let usage =
            LiveEvent::UsageUpdated { usage: LiveUsage::new(1), context_window_usage_ratio: None };
        assert_eq!(
            [is_data(&delta), is_data(&usage), is_data(&done), is_data(&LiveEvent::Paused)],
            [true, true, false, false]
        );
    }

    #[tokio::test]
    async fn a_waiting_subscriber_wakes_for_the_next_event_and_dropped_ones_go() {
        let tap = Arc::new(Tap::default());
        let mut events = tap.subscribe();
        let sender = Arc::clone(&tap);
        let waiting = tokio::spawn(async move { events.recv().await });
        tokio::task::yield_now().await;
        sender.send(&LiveEvent::Paused);
        assert_eq!(waiting.await.unwrap().unwrap(), LiveEvent::Paused);
        assert!(!tap.has_subscribers());
    }
}
