//! The per-subscriber queues behind [`MuseVoiceSession::subscribe`](super::MuseVoiceSession::subscribe).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;

use super::events::MuseVoiceEvent;

/// Data events a subscriber can fall behind by before the oldest are dropped.
const DATA_LIMIT: usize = 1_024;
/// Control events a subscriber can fall behind by before it is cut off.
const CONTROL_LIMIT: usize = 4_096;

#[derive(Default)]
struct QueueState {
    events: VecDeque<MuseVoiceEvent>,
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

    /// Queues `event`; `false` when the subscriber fell so far behind on control events that
    /// it was cut off.
    fn push(&self, event: MuseVoiceEvent) -> bool {
        let mut state = self.state();
        if state.closed {
            return true;
        }
        if event.is_data() {
            state.data += 1;
        }
        state.events.push_back(event);
        if state.data > DATA_LIMIT
            && let Some(oldest) = state.events.iter().position(MuseVoiceEvent::is_data)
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
    pub(crate) fn subscribe(&self) -> MuseVoiceSubscription {
        let queue = Arc::new(Queue::default());
        let mut subscribers = self.subscribers.lock().unwrap_or_else(PoisonError::into_inner);
        if self.closed.load(Ordering::SeqCst) {
            queue.close();
        } else {
            subscribers.push(Arc::downgrade(&queue));
        }
        MuseVoiceSubscription { queue }
    }

    pub(crate) fn has_subscribers(&self) -> bool {
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|queue| queue.strong_count() > 0)
    }

    /// Gives `event` to every subscriber; `false` when one was cut off.
    pub(crate) fn send(&self, event: &MuseVoiceEvent) -> bool {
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

/// The events of one [`MuseVoiceSession`](super::MuseVoiceSession) a reader takes, from the
/// moment of [`subscribe`](super::MuseVoiceSession::subscribe), each in order, output audio
/// excepted.
///
/// Control events — delegations, tool calls, replies, errors, the close — are never dropped.
/// A subscriber more than 1,024 transcript deltas behind loses the oldest, and the next
/// [`recv`](Self::recv) returns [`RecvError::Lagged`] with their number. One more than 4,096
/// control events behind is cut off: it receives `Lagged` and then [`RecvError::Closed`], and
/// the session is closed, since its delegations can no longer be served.
///
/// # Example
///
/// ```no_run
/// use adk_realtime::muse::{MuseVoiceConfig, MuseVoiceEvent, MuseVoiceSessions};
/// use tokio::sync::broadcast::error::RecvError;
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let session = MuseVoiceSessions::new(std::env::var("META_API_KEY")?)
///     .connect(MuseVoiceConfig::new("Be brief."))
///     .await?;
/// let mut events = session.subscribe();
/// tokio::spawn(async move {
///     loop {
///         match events.recv().await {
///             Ok(MuseVoiceEvent::DelegationCreated { delegation_id }) => {
///                 tracing::info!(delegation.id = %delegation_id, "delegated");
///             }
///             Ok(_) => {}
///             Err(RecvError::Lagged(missed)) => tracing::warn!(missed, "transcript deltas dropped"),
///             Err(RecvError::Closed) => break,
///         }
///     }
/// });
/// # Ok(()) }
/// ```
pub struct MuseVoiceSubscription {
    queue: Arc<Queue>,
}

impl std::fmt::Debug for MuseVoiceSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.queue.state();
        f.debug_struct("MuseVoiceSubscription")
            .field("queued", &state.events.len())
            .field("closed", &state.closed)
            .finish()
    }
}

impl MuseVoiceSubscription {
    /// Waits for the next event.
    ///
    /// # Errors
    ///
    /// [`RecvError::Lagged`] with the number of events dropped since the last call, before
    /// the events after them; [`RecvError::Closed`] once the session ended and every event
    /// before the end was taken, or after the subscriber was cut off.
    pub async fn recv(&mut self) -> Result<MuseVoiceEvent, RecvError> {
        loop {
            let notified = self.queue.ready.notified();
            {
                let mut state = self.queue.state();
                if state.lagged > 0 {
                    return Err(RecvError::Lagged(std::mem::take(&mut state.lagged)));
                }
                if let Some(event) = state.events.pop_front() {
                    if event.is_data() {
                        state.data -= 1;
                    }
                    return Ok(event);
                }
                if state.closed {
                    return Err(RecvError::Closed);
                }
            }
            notified.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta() -> MuseVoiceEvent {
        MuseVoiceEvent::OutputTranscriptDelta { response_id: None, delta: "a".into() }
    }

    #[tokio::test]
    async fn a_slow_subscriber_loses_deltas_but_no_control_event() {
        let tap = Tap::default();
        let mut events = tap.subscribe();
        tap.send(&MuseVoiceEvent::DelegationCreated { delegation_id: "d1".into() });
        for _ in 0..DATA_LIMIT + 5 {
            assert!(tap.send(&delta()));
        }
        assert_eq!(events.recv().await, Err(RecvError::Lagged(5)));
        assert_eq!(
            events.recv().await,
            Ok(MuseVoiceEvent::DelegationCreated { delegation_id: "d1".into() })
        );
    }

    #[tokio::test]
    async fn a_subscriber_too_far_behind_on_control_events_is_cut_off() {
        let tap = Tap::default();
        let mut events = tap.subscribe();
        let control = MuseVoiceEvent::ResponseCreated { response_id: None };
        let kept = (0..=CONTROL_LIMIT).all(|_| tap.send(&control));
        assert!(!kept);
        assert!(matches!(events.recv().await, Err(RecvError::Lagged(_))));
        assert_eq!(events.recv().await, Err(RecvError::Closed));
    }
}
