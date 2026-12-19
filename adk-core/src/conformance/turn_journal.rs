//! Conformance cases for [`TurnJournal`] backends.
//!
//! | Case | Contract |
//! |------|----------|
//! | [`claim_states_round_trip`] | A first claim is `Fresh`; later claims see in flight, uncertain, then the completed record; another digest is a mismatch in every state |
//! | [`concurrent_claims_have_one_winner`] | Concurrent claims for one turn, across two handles, admit exactly one `Fresh` |
//! | [`records_are_write_once`] | `complete` and `mark_uncertain` fail for an unclaimed turn, a completed one, or another digest; concurrent completes admit one |
//! | [`release_frees_only_unfinished_claims`] | `release` turns an in-flight or uncertain claim back into `Fresh`, ignores an unclaimed turn, and never removes a record |
//! | [`survives_a_crash_at_each_kill_point`] | After a restart, a turn killed after its claim is in flight, one killed after the provider answered is uncertain, and one killed after its record is completed |
//!
//! Records are compared whole, so a backend must round-trip [`TurnRecord`] exactly; a backend
//! that stores it as JSON does. Claim times must round-trip unchanged between handles.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;

use super::{base_time, unique};
use crate::{
    AdkError, ErrorCategory, ErrorComponent, Receipt, TurnClaim, TurnJournal, TurnKey, TurnRecord,
};

/// Opens a [`TurnJournal`] backend for the conformance suite.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
/// use adk_core::conformance::TurnJournalHarness;
/// use adk_core::{InMemoryTurnJournal, TurnJournal, async_trait};
///
/// struct InMemory(Arc<InMemoryTurnJournal>);
///
/// #[async_trait]
/// impl TurnJournalHarness for InMemory {
///     async fn open(&self) -> Arc<dyn TurnJournal> {
///         self.0.clone()
///     }
///
///     fn is_durable(&self) -> bool {
///         false
///     }
/// }
/// ```
#[async_trait]
pub trait TurnJournalHarness: Send + Sync {
    /// Opens the journal.
    ///
    /// For a durable backend every call returns a new handle over the same stored data, as a
    /// restarted process or a second process would see it. A process-local backend returns the
    /// same journal every time. Panics when the backend cannot be opened.
    async fn open(&self) -> Arc<dyn TurnJournal>;

    /// Whether data written through one handle is visible through the next.
    ///
    /// `false` skips the restart case.
    fn is_durable(&self) -> bool {
        true
    }
}

fn new_key(turn: &str, digest: &str) -> TurnKey {
    TurnKey::new(unique("scope"), turn, digest)
}

fn answered(title: &str) -> TurnRecord {
    let mut receipt = Receipt::new("gpt-6.2-sol", "sha256:input");
    receipt.at = base_time();
    receipt.cost_micro_usd = Some(1_250);
    receipt.request_id = Some(format!("req-{title}"));
    TurnRecord::answered(json!({ "title": title }), vec![receipt])
        .with_repaired(1)
        .with_completed_at(base_time())
}

fn refused() -> TurnRecord {
    let error = AdkError::new(
        ErrorComponent::Model,
        ErrorCategory::Forbidden,
        "model.refusal",
        "the model declined the decision turn",
    );
    TurnRecord::failed(&error, Vec::new()).with_completed_at(base_time())
}

async fn claim(journal: &dyn TurnJournal, key: &TurnKey) -> TurnClaim {
    journal.claim(key).await.expect("the journal can be claimed")
}

/// A first claim is `Fresh`; a second sees the turn in flight, then uncertain once marked, then
/// the record once completed. A claim with another digest is a mismatch in every state.
pub async fn claim_states_round_trip<H: TurnJournalHarness + ?Sized>(harness: &H) {
    let journal = harness.open().await;
    let key = new_key("slot-01", "sha256:a");
    let other = TurnKey::new(&key.scope, &key.turn, "sha256:b");

    assert_eq!(claim(&*journal, &key).await, TurnClaim::Fresh);
    let TurnClaim::InFlight { since } = claim(&*journal, &key).await else {
        panic!("a claimed turn is in flight");
    };
    assert_eq!(claim(&*journal, &other).await, TurnClaim::DigestMismatch);

    journal.mark_uncertain(&key).await.expect("mark a claimed turn uncertain");
    let TurnClaim::Uncertain { since: uncertain } = claim(&*journal, &key).await else {
        panic!("a marked turn is uncertain");
    };
    assert!(uncertain >= since, "uncertain at {uncertain}, claimed at {since}");
    journal.mark_uncertain(&key).await.expect("marking twice is idempotent");
    assert_eq!(claim(&*journal, &other).await, TurnClaim::DigestMismatch);

    let record = answered("harbour");
    journal.complete(&key, record.clone()).await.expect("complete an uncertain turn");
    assert_eq!(claim(&*journal, &key).await, TurnClaim::Completed(record));
    assert_eq!(claim(&*journal, &other).await, TurnClaim::DigestMismatch);

    let failed = new_key("slot-02", "sha256:a");
    assert_eq!(claim(&*journal, &failed).await, TurnClaim::Fresh);
    journal.complete(&failed, refused()).await.expect("complete a claimed turn");
    assert_eq!(claim(&*journal, &failed).await, TurnClaim::Completed(refused()));
}

/// Concurrent claims for one turn, split across two handles when the backend is durable,
/// admit exactly one `Fresh`; every other claim sees the turn in flight.
pub async fn concurrent_claims_have_one_winner<H: TurnJournalHarness + ?Sized>(harness: &H) {
    let first = harness.open().await;
    let second = harness.open().await;
    let key = new_key("slot-01", "sha256:a");

    let tasks: Vec<_> = (0..32)
        .map(|i| {
            let journal = if i % 2 == 0 { first.clone() } else { second.clone() };
            let key = key.clone();
            tokio::spawn(async move { journal.claim(&key).await })
        })
        .collect();
    let mut fresh = 0;
    for task in tasks {
        match task.await.expect("claim task completes").expect("claim succeeds") {
            TurnClaim::Fresh => fresh += 1,
            TurnClaim::InFlight { .. } => {}
            other => panic!("a concurrent claim is fresh or in flight, got {other:?}"),
        }
    }
    assert_eq!(fresh, 1, "exactly one claim wins");
}

/// `complete` and `mark_uncertain` fail for an unclaimed turn, a completed turn, and another
/// digest; concurrent completes of one turn admit exactly one.
pub async fn records_are_write_once<H: TurnJournalHarness + ?Sized>(harness: &H) {
    let journal = harness.open().await;
    let unclaimed = new_key("slot-01", "sha256:a");
    let error = journal.complete(&unclaimed, answered("x")).await.expect_err("never claimed");
    assert!(error.is_not_found(), "{error}");
    let error = journal.mark_uncertain(&unclaimed).await.expect_err("never claimed");
    assert!(error.is_not_found(), "{error}");

    let key = new_key("slot-02", "sha256:a");
    let other = TurnKey::new(&key.scope, &key.turn, "sha256:b");
    assert_eq!(claim(&*journal, &key).await, TurnClaim::Fresh);
    let error = journal.complete(&other, answered("x")).await.expect_err("another digest");
    assert_eq!(error.code, "turn_journal.digest_mismatch", "{error}");
    let error = journal.mark_uncertain(&other).await.expect_err("another digest");
    assert_eq!(error.code, "turn_journal.digest_mismatch", "{error}");

    let first = answered("first");
    journal.complete(&key, first.clone()).await.expect("first complete");
    let error = journal.complete(&key, answered("second")).await.expect_err("write-once");
    assert_eq!(error.code, "turn_journal.already_completed", "{error}");
    let error = journal.mark_uncertain(&key).await.expect_err("a record is final");
    assert_eq!(error.code, "turn_journal.already_completed", "{error}");
    assert_eq!(claim(&*journal, &key).await, TurnClaim::Completed(first));

    let raced = TurnKey::new(&key.scope, "slot-03", "sha256:a");
    assert_eq!(claim(&*journal, &raced).await, TurnClaim::Fresh);
    let second = harness.open().await;
    let tasks: Vec<_> = (0..16)
        .map(|i| {
            let journal = if i % 2 == 0 { journal.clone() } else { second.clone() };
            let raced = raced.clone();
            let record = answered(&format!("writer-{i}"));
            tokio::spawn(
                async move { journal.complete(&raced, record.clone()).await.map(|()| record) },
            )
        })
        .collect();
    let mut winners = Vec::new();
    for task in tasks {
        match task.await.expect("complete task completes") {
            Ok(record) => winners.push(record),
            Err(error) => assert_eq!(error.code, "turn_journal.already_completed", "{error}"),
        }
    }
    assert_eq!(winners.len(), 1, "exactly one complete wins");
    let winner = winners.pop().expect("one winner");
    assert_eq!(claim(&*journal, &raced).await, TurnClaim::Completed(winner));
}

/// `release` turns an in-flight or uncertain claim back into `Fresh`, does nothing for an
/// unclaimed turn, and never removes a completed record.
pub async fn release_frees_only_unfinished_claims<H: TurnJournalHarness + ?Sized>(harness: &H) {
    let journal = harness.open().await;
    let key = new_key("slot-01", "sha256:a");
    journal.release(&key).await.expect("releasing an unclaimed turn does nothing");

    assert_eq!(claim(&*journal, &key).await, TurnClaim::Fresh);
    let other = TurnKey::new(&key.scope, &key.turn, "sha256:b");
    let error = journal.release(&other).await.expect_err("another digest");
    assert_eq!(error.code, "turn_journal.digest_mismatch", "{error}");
    journal.release(&key).await.expect("release an in-flight claim");
    assert_eq!(claim(&*journal, &key).await, TurnClaim::Fresh, "released, so fresh again");

    journal.mark_uncertain(&key).await.expect("mark uncertain");
    journal.release(&key).await.expect("release an uncertain claim");
    assert_eq!(claim(&*journal, &other).await, TurnClaim::Fresh, "new input after a release");

    let record = answered("kept");
    journal.complete(&other, record.clone()).await.expect("complete");
    let error = journal.release(&other).await.expect_err("a record is never released");
    assert_eq!(error.code, "turn_journal.already_completed", "{error}");
    assert_eq!(claim(&*journal, &other).await, TurnClaim::Completed(record));
}

/// Spec 3.8 S3's kill points, as a restart sees them: a turn killed after its claim is in
/// flight with its claim time, one killed after the provider answered — whose run marked it
/// uncertain — is uncertain, and one killed after its record is completed with that record.
/// None of them is `Fresh`, so none is sent again.
pub async fn survives_a_crash_at_each_kill_point<H: TurnJournalHarness + ?Sized>(harness: &H) {
    if !harness.is_durable() {
        return;
    }
    let claimed = new_key("after-claim", "sha256:a");
    let answered_key = new_key("after-answer", "sha256:a");
    let recorded = new_key("after-record", "sha256:a");
    let record = answered("recorded");
    let before = {
        let journal = harness.open().await;
        for key in [&claimed, &answered_key, &recorded] {
            assert_eq!(claim(&*journal, key).await, TurnClaim::Fresh);
        }
        journal.mark_uncertain(&answered_key).await.expect("mark uncertain");
        journal.complete(&recorded, record.clone()).await.expect("complete");
        (claim(&*journal, &claimed).await, claim(&*journal, &answered_key).await)
    };

    let journal = harness.open().await;
    let after = (claim(&*journal, &claimed).await, claim(&*journal, &answered_key).await);
    assert_eq!(after, before, "claim and uncertain times survive the restart");
    assert!(matches!(after.0, TurnClaim::InFlight { .. }), "{after:?}");
    assert!(matches!(after.1, TurnClaim::Uncertain { .. }), "{after:?}");
    assert_eq!(claim(&*journal, &recorded).await, TurnClaim::Completed(record));
}
