//! The bounds a supervisor recovers within.

use std::time::Duration;

/// Recovery attempts after one transport loss before the supervisor gives up.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;

/// Recoveries over the life of one supervised session before the supervisor gives up.
pub const DEFAULT_MAX_RECOVERIES: u32 = 16;

/// The wait before the first attempt; each later attempt doubles it, up to the ceiling.
pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(250);

/// The longest wait between two attempts.
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(5);

/// How long one attempt may take to open its replacement session.
pub const DEFAULT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);

/// How long detaching or closing one session may take before the supervisor lets go of it.
pub const DEFAULT_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long one write forwarded to a provider may take before it counts as a transport failure.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Writes held while the session reconnects: tool outputs, text and response requests.
pub const DEFAULT_MAX_QUEUED_WRITES: usize = 64;

/// The bounds a [`RecoverySupervisor`](super::RecoverySupervisor) recovers within.
///
/// Every wait, retry and queue is bounded. With no policy configured nothing is recovered:
/// [`RealtimeRunner`](crate::RealtimeRunner) keeps its manual-reconnect contract.
///
/// | Bound | Default | Meaning |
/// |-------|---------|---------|
/// | `max_attempts` | 3 | Attempts after one transport loss; `0` recovers nothing |
/// | `max_recoveries` | 16 | Recoveries over the session's life; planned rotations do not count |
/// | `initial_backoff`, `max_backoff` | 250 ms, 5 s | The wait doubles per attempt up to the ceiling; each wait is between half and all of it |
/// | `attempt_timeout` | 15 s | One attempt to open the replacement |
/// | `close_timeout` | 2 s | Detaching or closing one session |
/// | `write_timeout` | 10 s | One write forwarded to the provider |
/// | `max_queued_writes` | 64 | Tool outputs, text and response requests held while reconnecting |
///
/// # Example
///
/// ```rust
/// use std::time::Duration;
///
/// use adk_realtime::recovery::RecoveryPolicy;
///
/// let policy = RecoveryPolicy::new()
///     .with_max_attempts(5)
///     .with_backoff(Duration::from_millis(100), Duration::from_secs(2));
/// assert_eq!(policy.max_attempts(), 5);
/// assert_eq!(policy.backoff(1), Duration::from_millis(100));
/// assert_eq!(policy.backoff(10), Duration::from_secs(2));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryPolicy {
    max_attempts: u32,
    max_recoveries: u32,
    initial_backoff: Duration,
    max_backoff: Duration,
    attempt_timeout: Duration,
    close_timeout: Duration,
    write_timeout: Duration,
    max_queued_writes: usize,
}

impl Default for RecoveryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            max_recoveries: DEFAULT_MAX_RECOVERIES,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            attempt_timeout: DEFAULT_ATTEMPT_TIMEOUT,
            close_timeout: DEFAULT_CLOSE_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            max_queued_writes: DEFAULT_MAX_QUEUED_WRITES,
        }
    }
}

impl RecoveryPolicy {
    /// The default policy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets how many attempts follow one transport loss; `0` recovers nothing.
    #[must_use]
    pub fn with_max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = attempts;
        self
    }

    /// Sets how many recoveries the session may have over its life.
    #[must_use]
    pub fn with_max_recoveries(mut self, recoveries: u32) -> Self {
        self.max_recoveries = recoveries;
        self
    }

    /// Sets the first wait and the ceiling no wait exceeds. A ceiling below the first wait is
    /// raised to it.
    #[must_use]
    pub fn with_backoff(mut self, initial: Duration, ceiling: Duration) -> Self {
        self.initial_backoff = initial;
        self.max_backoff = ceiling.max(initial);
        self
    }

    /// Sets how long one attempt may take to open its replacement.
    #[must_use]
    pub fn with_attempt_timeout(mut self, timeout: Duration) -> Self {
        self.attempt_timeout = timeout;
        self
    }

    /// Sets how long detaching or closing one session may take.
    #[must_use]
    pub fn with_close_timeout(mut self, timeout: Duration) -> Self {
        self.close_timeout = timeout;
        self
    }

    /// Sets how long one forwarded write may take before it counts as a transport failure.
    #[must_use]
    pub fn with_write_timeout(mut self, timeout: Duration) -> Self {
        self.write_timeout = timeout;
        self
    }

    /// Sets how many writes are held while the session reconnects; at least one.
    #[must_use]
    pub fn with_max_queued_writes(mut self, writes: usize) -> Self {
        self.max_queued_writes = writes.max(1);
        self
    }

    /// Attempts after one transport loss.
    pub fn max_attempts(&self) -> u32 {
        self.max_attempts
    }

    /// Recoveries over the session's life.
    pub fn max_recoveries(&self) -> u32 {
        self.max_recoveries
    }

    /// The ceiling no wait between attempts exceeds.
    pub fn max_backoff(&self) -> Duration {
        self.max_backoff
    }

    /// How long one attempt may take.
    pub fn attempt_timeout(&self) -> Duration {
        self.attempt_timeout
    }

    /// How long detaching or closing one session may take.
    pub fn close_timeout(&self) -> Duration {
        self.close_timeout
    }

    /// How long one forwarded write may take.
    pub fn write_timeout(&self) -> Duration {
        self.write_timeout
    }

    /// Writes held while the session reconnects.
    pub fn max_queued_writes(&self) -> usize {
        self.max_queued_writes
    }

    /// The longest wait before attempt `attempt` (1-based): the first wait doubled per
    /// earlier attempt, never above the ceiling. The supervisor waits between half and all of
    /// it, so sessions that dropped together do not reconnect together.
    pub fn backoff(&self, attempt: u32) -> Duration {
        let doublings = attempt.saturating_sub(1).min(31);
        self.initial_backoff.saturating_mul(1u32 << doublings).min(self.max_backoff)
    }
}

/// `delay` shortened by up to half, from `random`.
pub(crate) fn jittered(delay: Duration, random: u64) -> Duration {
    let half = delay / 2;
    let spread = u64::try_from(half.as_nanos()).unwrap_or(u64::MAX);
    if spread == 0 {
        return delay;
    }
    half + Duration::from_nanos(random % (spread + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn the_backoff_doubles_up_to_its_ceiling() {
        let policy = RecoveryPolicy::new()
            .with_backoff(Duration::from_millis(100), Duration::from_millis(500));
        let waits: Vec<Duration> = (1..=5).map(|attempt| policy.backoff(attempt)).collect();
        assert_eq!(
            waits,
            [100, 200, 400, 500, 500].map(Duration::from_millis).to_vec(),
            "doubling stops at the ceiling"
        );
        assert_eq!(policy.backoff(u32::MAX), Duration::from_millis(500));
    }

    #[test]
    fn a_ceiling_below_the_first_wait_is_raised() {
        let policy =
            RecoveryPolicy::new().with_backoff(Duration::from_secs(2), Duration::from_secs(1));
        assert_eq!(policy.max_backoff(), Duration::from_secs(2));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// No wait exceeds the ceiling, waits never shrink, and jitter keeps each wait between
        /// half and all of it.
        #[test]
        fn waits_are_bounded_and_monotonic(
            initial_ms in 0u64..10_000,
            ceiling_ms in 0u64..60_000,
            attempt in 1u32..64,
            random in any::<u64>(),
        ) {
            let policy = RecoveryPolicy::new().with_backoff(
                Duration::from_millis(initial_ms),
                Duration::from_millis(ceiling_ms),
            );
            let wait = policy.backoff(attempt);
            prop_assert!(wait <= policy.max_backoff());
            prop_assert!(policy.backoff(attempt + 1) >= wait);
            let jittered = jittered(wait, random);
            prop_assert!(jittered <= wait && jittered >= wait / 2);
        }
    }
}
