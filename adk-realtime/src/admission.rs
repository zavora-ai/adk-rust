//! Decides when a tool call that was dispatched may run.
//!
//! Calls stand in line in the order the model made them, under three rules:
//!
//! | Rule | Reason |
//! |------|--------|
//! | A call that may not overlap runs alone, after every call before it | Its tool did not declare that it is safe beside others ([`adk_core::tool_may_overlap`]) |
//! | Only so many calls run at once | The configured bound |
//! | The deliveries of one call run one after another | A provider may deliver a call again while its tool runs. Beside each other, the second run would find no outcome in the action ledger and answer the call as unknown; in turn, it is answered from the first one's record |
//!
//! Waiting happens on the call's own future, never on the event loop.

use std::sync::Arc;

use tokio::sync::Notify;

/// The line of a session's tool calls.
#[derive(Debug, Clone)]
pub(crate) struct Admission(Arc<Line>);

#[derive(Debug)]
struct Line {
    max_concurrent: usize,
    calls: parking_lot::Mutex<Vec<Call>>,
    /// Signalled when a call leaves the line or is turned away.
    changed: Notify,
}

/// A call that runs or waits.
#[derive(Debug)]
struct Call {
    call_id: String,
    overlaps: bool,
    state: State,
    /// Tells apart two deliveries of one call.
    place: Arc<()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Waiting,
    Running,
    TurnedAway,
}

/// A call's place in the line, given up when dropped.
#[derive(Debug)]
pub(crate) struct Place {
    line: Arc<Line>,
    place: Arc<()>,
}

impl Admission {
    /// A line that lets up to `max_concurrent` calls run at once.
    pub(crate) fn new(max_concurrent: usize) -> Self {
        Self(Arc::new(Line {
            max_concurrent: max_concurrent.max(1),
            calls: Default::default(),
            changed: Notify::new(),
        }))
    }

    /// Takes the next place in line, without waiting. `overlaps` says whether the call may run
    /// beside others.
    pub(crate) fn enter(&self, call_id: &str, overlaps: bool) -> Place {
        let place = Arc::new(());
        self.0.calls.lock().push(Call {
            call_id: call_id.to_string(),
            overlaps,
            state: State::Waiting,
            place: Arc::clone(&place),
        });
        Place { line: Arc::clone(&self.0), place }
    }

    /// Turns away every call that has not started. A call that enters later is not affected.
    pub(crate) fn turn_away_waiting(&self) {
        for call in self.0.calls.lock().iter_mut().filter(|call| call.state == State::Waiting) {
            call.state = State::TurnedAway;
        }
        self.0.changed.notify_waiters();
    }
}

impl Place {
    /// Waits until the call may run. `false` when it was turned away instead.
    pub(crate) async fn admitted(&self) -> bool {
        loop {
            let mut changed = std::pin::pin!(self.line.changed.notified());
            // Registered before the check, so a change in between is not missed.
            changed.as_mut().enable();
            if let Some(admitted) = self.check() {
                return admitted;
            }
            changed.await;
        }
    }

    /// Starts the call if it may run now. `None` while it has to wait.
    fn check(&self) -> Option<bool> {
        let mut calls = self.line.calls.lock();
        let index = calls.iter().position(|call| Arc::ptr_eq(&call.place, &self.place))?;
        let (before, rest) = calls.split_at(index);
        let call = &rest[0];
        if call.state == State::TurnedAway {
            return Some(false);
        }
        let clear = if call.overlaps {
            before.iter().all(|other| other.overlaps && other.call_id != call.call_id)
        } else {
            before.is_empty()
        };
        let running = calls.iter().filter(|call| call.state == State::Running).count();
        (clear && running < self.line.max_concurrent).then(|| {
            calls[index].state = State::Running;
            true
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.line.calls.lock().retain(|call| !Arc::ptr_eq(&call.place, &self.place));
        self.line.changed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;

    fn runs(place: &Place) -> bool {
        place.admitted().now_or_never() == Some(true)
    }

    #[test]
    fn a_repeated_call_waits_for_the_first_and_takes_no_place() {
        let line = Admission::new(2);
        let first = line.enter("a", true);
        let repeat = line.enter("a", true);
        let other = line.enter("b", true);
        assert!(runs(&first));
        assert!(!runs(&repeat));
        assert!(runs(&other), "the second place is free");
        drop(first);
        assert!(runs(&repeat));
    }

    #[test]
    fn calls_beyond_the_bound_wait() {
        let line = Admission::new(1);
        let (first, second) = (line.enter("a", true), line.enter("b", true));
        assert!(runs(&first));
        assert!(!runs(&second));
        drop(first);
        assert!(runs(&second));
    }

    /// The order is the model's, whichever call asks first.
    #[test]
    fn a_call_that_may_not_overlap_runs_alone_in_its_turn() {
        let line = Admission::new(4);
        let places = [("a", true), ("b", true), ("alone", false), ("c", true)]
            .map(|(call_id, overlaps)| line.enter(call_id, overlaps));
        let [a, b, alone, c] = places;
        assert!(!runs(&c), "it was listed after a call that runs alone");
        assert!(!runs(&alone));
        assert!(runs(&b) && runs(&a));
        drop(a);
        assert!(!runs(&alone), "b still runs");
        drop(b);
        assert!(runs(&alone));
        assert!(!runs(&c));
        drop(alone);
        assert!(runs(&c));
    }

    #[test]
    fn calls_that_wait_are_turned_away_and_later_ones_are_not() {
        let line = Admission::new(4);
        let (running, waiting) = (line.enter("a", false), line.enter("b", false));
        assert!(runs(&running));
        line.turn_away_waiting();
        assert_eq!(waiting.admitted().now_or_never(), Some(false));
        drop((running, waiting));
        assert!(runs(&line.enter("c", false)));
    }

    #[tokio::test]
    async fn a_waiting_call_is_woken_when_its_turn_comes() {
        let line = Admission::new(1);
        let (first, second) = (line.enter("a", false), line.enter("b", false));
        assert!(first.admitted().await);
        let waiting = tokio::spawn(async move { second.admitted().await });
        tokio::task::yield_now().await;
        drop(first);
        assert!(waiting.await.unwrap());
        assert!(line.0.calls.lock().is_empty());
    }
}
