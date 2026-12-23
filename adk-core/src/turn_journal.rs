//! The model-turn journal: a paid model turn happens once, across retries, crashes and
//! restarts.
//!
//! A [`TurnJournal`] records a turn under a [`TurnKey`] — the caller's scope and turn name,
//! and the digest of the turn's input — before the provider is called, and its outcome after.
//! [`DecisionTurn::with_journal`](crate::DecisionTurn::with_journal) consults it before every
//! run:
//!
//! | Journal answer for the key ([`TurnClaim`]) | `DecisionTurn` behaviour |
//! |--------------------------------------------|--------------------------|
//! | `Fresh` — this caller now holds the claim | Calls the model, then records the outcome |
//! | `Completed` with the same input digest | Returns the recorded value or error with `replayed: true`; no provider call |
//! | `DigestMismatch` — the turn was claimed for other input | Fails with `decision_turn.digest_mismatch`; no provider call |
//! | `InFlight` — claimed and not finished | Fails with `decision_turn.in_flight`: retryable within [`DEFAULT_TURN_LEASE`], a conflict the caller resolves past it |
//! | `Uncertain` — the provider was called and its outcome is unknown | Fails with `decision_turn.uncertain`, a conflict the caller resolves |
//!
//! A turn is never re-sent silently: only [`TurnJournal::release`] turns an unfinished claim
//! back into `Fresh`, and the caller calls it once it has established, from the provider's
//! records, that the turn did not happen or that paying for it again is acceptable. The
//! journal records model turns only; it never replays an approval, a tool call or an
//! action-ledger entry (spec 3.8 V-I4).
//!
//! [`InMemoryTurnJournal`] serves one process; `adk_session::SqliteTurnJournal` and
//! `adk_session::PostgresTurnJournal` survive restarts.

use std::collections::HashMap;
use std::fmt::Debug;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AdkError, Clock, ErrorCategory, ErrorComponent, Receipt, Result, SystemClock};

/// How long a claimed turn may stay unfinished before
/// [`DecisionTurn`](crate::DecisionTurn) reports it as abandoned rather than busy: a claim
/// younger than this is another run's turn in progress, and an older one is a turn whose
/// process probably stopped.
pub const DEFAULT_TURN_LEASE: Duration = Duration::from_secs(15 * 60);

/// Identifies one journaled model turn: the caller's `scope` and `turn` name it, and
/// `input_digest` pins the input it was claimed for.
///
/// Two claims for the same scope and turn with different digests are a
/// [`TurnClaim::DigestMismatch`]: the turn's input changed, so the record cannot answer it.
///
/// # Example
///
/// ```rust
/// use adk_core::TurnKey;
///
/// let key = TurnKey::new("suave/series-1", "slot-03/artwork", "sha256:9f2c");
/// assert_eq!(key.turn, "slot-03/artwork");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct TurnKey {
    /// The namespace of the turn, such as a programme, a series or a session.
    pub scope: String,
    /// The turn's name within its scope.
    pub turn: String,
    /// The digest of the turn's input ([`DecisionTurn::input_digest`](crate::DecisionTurn::input_digest)),
    /// in the versioned [format](crate::receipt#input-digest) that keeps stored entries valid.
    pub input_digest: String,
}

impl TurnKey {
    /// The key of turn `turn` in `scope`, for input that digests to `input_digest`.
    pub fn new(
        scope: impl Into<String>,
        turn: impl Into<String>,
        input_digest: impl Into<String>,
    ) -> Self {
        Self { scope: scope.into(), turn: turn.into(), input_digest: input_digest.into() }
    }
}

/// How a journaled turn ended.
///
/// # Example
///
/// ```rust
/// use adk_core::TurnOutcome;
///
/// let outcome = TurnOutcome::Answered { value: serde_json::json!({ "finished": true }) };
/// assert_eq!(serde_json::to_value(&outcome).unwrap()["status"], "answered");
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
#[non_exhaustive]
pub enum TurnOutcome {
    /// The model answered and the value was accepted.
    Answered {
        /// The accepted value, serialized.
        value: Value,
    },
    /// The turn ended without a value in a way repeating it would not change: a refusal, a
    /// reply cut at the output limit, a reply still rejected when the repair budget was spent,
    /// or a provider's policy stop.
    #[serde(rename_all = "camelCase")]
    Failed {
        /// The error's code, such as `model.refusal`.
        code: String,
        /// The error's category.
        category: ErrorCategory,
        /// The error's message.
        message: String,
    },
}

/// The record of a finished turn, written once by [`TurnJournal::complete`].
///
/// # Example
///
/// ```rust
/// use adk_core::{Receipt, TurnOutcome, TurnRecord};
///
/// let record = TurnRecord::answered(serde_json::json!(true), vec![Receipt::new("gpt-6.2-sol", "sha256:00")])
///     .with_repaired(1);
/// assert!(matches!(record.outcome, TurnOutcome::Answered { .. }));
/// assert_eq!((record.repaired, record.receipts.len()), (1, 1));
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct TurnRecord {
    /// How the turn ended.
    pub outcome: TurnOutcome,
    /// One receipt per model call the turn made, in call order.
    #[serde(default)]
    pub receipts: Vec<Receipt>,
    /// How many repairs the turn made.
    #[serde(default)]
    pub repaired: u32,
    /// When the turn ended.
    pub completed_at: DateTime<Utc>,
}

impl TurnRecord {
    /// A turn that ended with `value`, after the calls `receipts` record.
    pub fn answered(value: Value, receipts: Vec<Receipt>) -> Self {
        Self {
            outcome: TurnOutcome::Answered { value },
            receipts,
            repaired: 0,
            completed_at: Utc::now(),
        }
    }

    /// A turn that ended with `error`, after the calls `receipts` record.
    pub fn failed(error: &AdkError, receipts: Vec<Receipt>) -> Self {
        Self {
            outcome: TurnOutcome::Failed {
                code: error.code.to_string(),
                category: error.category,
                message: error.message.clone(),
            },
            receipts,
            repaired: 0,
            completed_at: Utc::now(),
        }
    }

    /// Sets how many repairs the turn made.
    #[must_use]
    pub fn with_repaired(mut self, repaired: u32) -> Self {
        self.repaired = repaired;
        self
    }

    /// Sets when the turn ended.
    #[must_use]
    pub fn with_completed_at(mut self, completed_at: DateTime<Utc>) -> Self {
        self.completed_at = completed_at;
        self
    }
}

/// A journal's answer to [`TurnJournal::claim`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
#[non_exhaustive]
pub enum TurnClaim {
    /// No record existed; the caller now holds the claim and makes the turn.
    Fresh,
    /// The turn finished; the record answers it.
    Completed(TurnRecord),
    /// Another caller claimed the turn at `since` and has not finished it.
    InFlight {
        /// When the turn was claimed.
        since: DateTime<Utc>,
    },
    /// The provider was called and its outcome is unknown, since `since`.
    Uncertain {
        /// When the outcome was marked unknown.
        since: DateTime<Utc>,
    },
    /// The turn was claimed for a different input digest.
    DigestMismatch,
}

/// Durable record of model turns, so a paid turn is made once.
///
/// [`claim`](Self::claim) must be create-only: of any number of concurrent claims for one
/// scope and turn, across processes, exactly one gets [`TurnClaim::Fresh`]. Implementations
/// key a turn by `scope` and `turn` and store `input_digest` with the claim.
///
/// | Method | Before | After |
/// |--------|--------|-------|
/// | `claim` | no record | in flight (returns `Fresh`) |
/// | `mark_uncertain` | in flight | uncertain |
/// | `complete` | in flight or uncertain | completed, write-once |
/// | `release` | in flight or uncertain | no record |
///
/// # Example
///
/// ```rust
/// use adk_core::{InMemoryTurnJournal, TurnClaim, TurnJournal, TurnKey, TurnRecord};
///
/// # async fn demo() -> adk_core::Result<()> {
/// let journal = InMemoryTurnJournal::new();
/// let key = TurnKey::new("series-1", "slot-03", "sha256:9f2c");
/// assert_eq!(journal.claim(&key).await?, TurnClaim::Fresh);
/// assert!(matches!(journal.claim(&key).await?, TurnClaim::InFlight { .. }));
///
/// let record = TurnRecord::answered(serde_json::json!({ "title": "Harbour" }), Vec::new());
/// journal.complete(&key, record.clone()).await?;
/// assert_eq!(journal.claim(&key).await?, TurnClaim::Completed(record));
///
/// let other_input = TurnKey::new("series-1", "slot-03", "sha256:0000");
/// assert_eq!(journal.claim(&other_input).await?, TurnClaim::DigestMismatch);
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait TurnJournal: Debug + Send + Sync {
    /// Claims the turn, or reports its state. Create-only: exactly one caller gets `Fresh`
    /// for a scope and turn.
    ///
    /// # Errors
    ///
    /// Returns an error when the journal cannot be read or written; the turn must not be made.
    async fn claim(&self, key: &TurnKey) -> Result<TurnClaim>;

    /// Records how a claimed or uncertain turn ended. Write-once.
    ///
    /// # Errors
    ///
    /// Returns [`not_claimed_error`] when the turn was never claimed,
    /// [`already_completed_error`] when it already has a record, [`digest_mismatch_error`]
    /// when it was claimed for another input, or a storage error.
    async fn complete(&self, key: &TurnKey, record: TurnRecord) -> Result<()>;

    /// Records that the provider was called and its outcome is unknown.
    ///
    /// # Errors
    ///
    /// As [`complete`](Self::complete).
    async fn mark_uncertain(&self, key: &TurnKey) -> Result<()>;

    /// Removes an in-flight or uncertain claim, so the next claim is `Fresh`. The caller calls
    /// it once it has established that the turn did not happen, or accepts paying for it
    /// again. Releasing a turn with no claim does nothing.
    ///
    /// # Errors
    ///
    /// Returns [`already_completed_error`] for a completed turn, whose record is never
    /// removed, [`digest_mismatch_error`] when it was claimed for another input, or a storage
    /// error.
    async fn release(&self, key: &TurnKey) -> Result<()>;
}

fn journal_error(category: ErrorCategory, code: &'static str, message: String) -> AdkError {
    AdkError::new(ErrorComponent::Session, category, code, message)
}

/// The error a journal returns when a turn it is asked to complete or mark was never claimed.
///
/// # Example
///
/// ```rust
/// use adk_core::{TurnKey, turn_journal::not_claimed_error};
///
/// assert!(not_claimed_error(&TurnKey::new("s", "t", "d")).is_not_found());
/// ```
pub fn not_claimed_error(key: &TurnKey) -> AdkError {
    journal_error(
        ErrorCategory::NotFound,
        "turn_journal.not_claimed",
        format!(
            "turn '{}' in scope '{}' was never claimed; call claim before complete or mark_uncertain",
            key.turn, key.scope
        ),
    )
}

/// The error a journal returns when a turn already has its record, which is write-once.
///
/// # Example
///
/// ```rust
/// use adk_core::{TurnKey, turn_journal::already_completed_error};
///
/// let error = already_completed_error(&TurnKey::new("s", "t", "d"));
/// assert_eq!(error.code, "turn_journal.already_completed");
/// ```
pub fn already_completed_error(key: &TurnKey) -> AdkError {
    journal_error(
        ErrorCategory::Conflict,
        "turn_journal.already_completed",
        format!(
            "turn '{}' in scope '{}' already has a record; a turn's record is write-once and never \
             released",
            key.turn, key.scope
        ),
    )
}

/// The error a journal returns when a turn was claimed for a different input digest.
///
/// # Example
///
/// ```rust
/// use adk_core::{TurnKey, turn_journal::digest_mismatch_error};
///
/// let error = digest_mismatch_error(&TurnKey::new("s", "t", "d"));
/// assert_eq!(error.code, "turn_journal.digest_mismatch");
/// ```
pub fn digest_mismatch_error(key: &TurnKey) -> AdkError {
    journal_error(
        ErrorCategory::Conflict,
        "turn_journal.digest_mismatch",
        format!(
            "turn '{}' in scope '{}' was claimed for another input than {}; name new input with a \
             new turn",
            key.turn, key.scope, key.input_digest
        ),
    )
}

#[derive(Debug, Clone)]
enum Entry {
    InFlight(DateTime<Utc>),
    Uncertain(DateTime<Utc>),
    Completed(TurnRecord),
}

/// Process-local [`TurnJournal`].
///
/// Claims survive a retried or cancelled run within one process but not a restart; use
/// `adk_session::SqliteTurnJournal` or `adk_session::PostgresTurnJournal` when a turn must
/// not repeat across restarts.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
///
/// use adk_core::{InMemoryTurnJournal, TurnJournal};
///
/// let journal: Arc<dyn TurnJournal> = Arc::new(InMemoryTurnJournal::new());
/// # let _ = journal;
/// ```
#[derive(Debug)]
pub struct InMemoryTurnJournal {
    entries: tokio::sync::Mutex<HashMap<(String, String), (String, Entry)>>,
    clock: Arc<dyn Clock>,
}

impl InMemoryTurnJournal {
    /// An empty journal on the system clock.
    pub fn new() -> Self {
        Self { entries: tokio::sync::Mutex::default(), clock: Arc::new(SystemClock) }
    }

    /// Sets the clock that stamps claims and uncertain marks.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }
}

impl Default for InMemoryTurnJournal {
    fn default() -> Self {
        Self::new()
    }
}

fn slot(key: &TurnKey) -> (String, String) {
    (key.scope.clone(), key.turn.clone())
}

#[async_trait]
impl TurnJournal for InMemoryTurnJournal {
    async fn claim(&self, key: &TurnKey) -> Result<TurnClaim> {
        let mut entries = self.entries.lock().await;
        let Some((digest, entry)) = entries.get(&slot(key)) else {
            entries
                .insert(slot(key), (key.input_digest.clone(), Entry::InFlight(self.clock.now())));
            return Ok(TurnClaim::Fresh);
        };
        if *digest != key.input_digest {
            return Ok(TurnClaim::DigestMismatch);
        }
        Ok(match entry {
            Entry::InFlight(since) => TurnClaim::InFlight { since: *since },
            Entry::Uncertain(since) => TurnClaim::Uncertain { since: *since },
            Entry::Completed(record) => TurnClaim::Completed(record.clone()),
        })
    }

    async fn complete(&self, key: &TurnKey, record: TurnRecord) -> Result<()> {
        let mut entries = self.entries.lock().await;
        let (digest, entry) = entries.get_mut(&slot(key)).ok_or_else(|| not_claimed_error(key))?;
        if *digest != key.input_digest {
            return Err(digest_mismatch_error(key));
        }
        if matches!(entry, Entry::Completed(_)) {
            return Err(already_completed_error(key));
        }
        *entry = Entry::Completed(record);
        Ok(())
    }

    async fn mark_uncertain(&self, key: &TurnKey) -> Result<()> {
        let mut entries = self.entries.lock().await;
        let (digest, entry) = entries.get_mut(&slot(key)).ok_or_else(|| not_claimed_error(key))?;
        if *digest != key.input_digest {
            return Err(digest_mismatch_error(key));
        }
        match entry {
            Entry::Completed(_) => Err(already_completed_error(key)),
            Entry::Uncertain(_) => Ok(()),
            Entry::InFlight(_) => {
                *entry = Entry::Uncertain(self.clock.now());
                Ok(())
            }
        }
    }

    async fn release(&self, key: &TurnKey) -> Result<()> {
        let mut entries = self.entries.lock().await;
        match entries.get(&slot(key)) {
            None => Ok(()),
            Some((digest, _)) if *digest != key.input_digest => Err(digest_mismatch_error(key)),
            Some((_, Entry::Completed(_))) => Err(already_completed_error(key)),
            Some(_) => {
                entries.remove(&slot(key));
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct InMemory(Arc<InMemoryTurnJournal>);

    #[async_trait]
    impl crate::conformance::TurnJournalHarness for InMemory {
        async fn open(&self) -> Arc<dyn TurnJournal> {
            self.0.clone()
        }

        fn is_durable(&self) -> bool {
            false
        }
    }

    crate::turn_journal_conformance_tests! {
        harness = InMemory(Arc::new(InMemoryTurnJournal::new())),
    }

    #[test]
    fn records_and_claims_round_trip_in_camel_case() {
        let record = TurnRecord::failed(
            &AdkError::new(
                ErrorComponent::Model,
                ErrorCategory::Forbidden,
                "model.refusal",
                "declined",
            ),
            vec![Receipt::new("gpt-6.2-sol", "sha256:00")],
        )
        .with_repaired(2);
        let value = serde_json::to_value(TurnClaim::Completed(record.clone())).unwrap();
        assert_eq!(value["state"], "completed");
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(json["outcome"]["status"], "failed");
        assert_eq!(json["outcome"]["category"], "forbidden");
        assert!(json.get("completedAt").is_some());
        assert_eq!(serde_json::from_value::<TurnRecord>(json).unwrap(), record);
    }
}
