//! Conformance cases for [`BudgetLedger`] backends.
//!
//! | Case | Contract |
//! |------|----------|
//! | [`ceilings_apply_at_every_node`] | A reservation is checked against its own node and every node above it; the error names the node; a known charge frees what it did not use |
//! | [`claims_are_create_only`] | A second reserve of a claim returns the first hold and holds nothing more; another path is a conflict; a replayed charge never charges twice |
//! | [`uncertain_charges_hold_past_the_ttl`] | A held reservation stops counting after its time to live; an uncertain one keeps counting until reconciliation |
//! | [`reconciliation_settles_and_reports`] | Statement lines match charges by request ID or claim, settle uncertain holds, and leave the rest unexplained or unsettled; reconciling again changes nothing |
//! | [`windows_roll_over_at_their_boundary`] | A day ceiling in UTC counts only the day's charges, while holds count in every window |
//! | [`concurrent_reservations_never_exceed_a_ceiling`] | Concurrent reservations through two handles never grant more than a ceiling, and one claim is held once |
//! | [`survives_a_restart_at_each_kill_point`] | Holds reserved, marked uncertain and charged before a restart count after it, and their claims return the same holds |
//!
//! Timestamps must round-trip with at least millisecond precision; the suite's clock reads
//! whole seconds.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::{base_time, unique};
use crate::{
    BUDGET_CEILING_EXCEEDED_CODE, BudgetCeilings, BudgetHoldState, BudgetLedger, BudgetPath,
    BudgetWindow, Charge, Clock, DEFAULT_RESERVATION_TTL, ManualClock, NodeUsage, SettledHold,
    Statement, StatementLine,
};

/// How the suite configures a ledger it opens.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BudgetLedgerSetup {
    /// The ceilings every reservation is checked against.
    pub ceilings: BudgetCeilings,
    /// How long a held reservation counts when it is never charged.
    pub reservation_ttl: Duration,
    /// The clock the ledger reads for windows and expiry.
    pub clock: Arc<dyn Clock>,
}

/// Opens a [`BudgetLedger`] backend for the conformance suite.
///
/// # Example
///
/// ```rust
/// use std::sync::Arc;
/// use adk_core::conformance::{BudgetLedgerHarness, BudgetLedgerSetup};
/// use adk_core::{BudgetLedger, InMemoryBudgetLedger, async_trait};
///
/// struct InMemory;
///
/// #[async_trait]
/// impl BudgetLedgerHarness for InMemory {
///     async fn open(&self, setup: BudgetLedgerSetup) -> Arc<dyn BudgetLedger> {
///         Arc::new(
///             InMemoryBudgetLedger::new(setup.ceilings)
///                 .with_reservation_ttl(setup.reservation_ttl)
///                 .with_clock(setup.clock),
///         )
///     }
///
///     fn is_durable(&self) -> bool {
///         false
///     }
/// }
/// ```
#[async_trait]
pub trait BudgetLedgerHarness: Send + Sync {
    /// Opens a ledger configured with `setup`.
    ///
    /// For a durable backend every call returns a new handle over the same stored data, as a
    /// restarted process or a second process would see it. Panics when the backend cannot be
    /// opened.
    async fn open(&self, setup: BudgetLedgerSetup) -> Arc<dyn BudgetLedger>;

    /// Whether data written through one handle is visible through the next.
    ///
    /// `false` skips the restart case and runs the concurrency case on a single handle.
    fn is_durable(&self) -> bool {
        true
    }
}

/// A fresh programme with two batches, each case's own.
struct Tree {
    programme: BudgetPath,
    batch_a: BudgetPath,
    batch_b: BudgetPath,
}

impl Tree {
    fn new() -> Self {
        let programme = BudgetPath::new([unique("programme")]).expect("valid path");
        let batch_a = programme.child("batch-a").expect("valid path");
        let batch_b = programme.child("batch-b").expect("valid path");
        Self { programme, batch_a, batch_b }
    }

    fn slot(&self, batch: &BudgetPath, slot: &str) -> BudgetPath {
        batch.child(slot).expect("valid path")
    }

    fn claim(&self, name: &str) -> String {
        format!("{}/{name}", self.programme)
    }
}

fn setup(ceilings: BudgetCeilings, clock: &ManualClock) -> BudgetLedgerSetup {
    BudgetLedgerSetup {
        ceilings,
        reservation_ttl: DEFAULT_RESERVATION_TTL,
        clock: Arc::new(clock.clone()),
    }
}

async fn usage(ledger: &dyn BudgetLedger, node: &BudgetPath) -> NodeUsage {
    ledger.usage(node, &BudgetWindow::Lifetime).await.expect("usage reads")
}

fn totals(usage: NodeUsage) -> (u64, u64) {
    (usage.charged_micro_usd, usage.held_micro_usd)
}

/// A reservation is checked against its node and every node above it, the refusal names the
/// node, and a known charge frees the rest of its hold.
pub async fn ceilings_apply_at_every_node<H: BudgetLedgerHarness + ?Sized>(harness: &H) {
    let tree = Tree::new();
    let clock = ManualClock::new(base_time());
    let ceilings = BudgetCeilings::new()
        .ceiling(tree.programme.clone(), 1_000)
        .ceiling(tree.batch_a.clone(), 400);
    let ledger = harness.open(setup(ceilings, &clock)).await;

    let first = ledger
        .reserve(&tree.slot(&tree.batch_a, "slot-1"), &tree.claim("a1"), 300)
        .await
        .expect("within both ceilings");
    let error = ledger
        .reserve(&tree.slot(&tree.batch_a, "slot-2"), &tree.claim("a2"), 200)
        .await
        .expect_err("the batch ceiling refuses");
    assert_eq!(error.code, BUDGET_CEILING_EXCEEDED_CODE, "{error}");
    assert_eq!(error.details.metadata["node"], tree.batch_a.to_string());
    assert_eq!(error.details.metadata["used_micro_usd"], 300);
    assert_eq!(
        ledger.hold(&tree.claim("a2")).await.expect("reads"),
        None,
        "a refusal holds nothing"
    );

    ledger
        .reserve(&tree.slot(&tree.batch_b, "slot-1"), &tree.claim("b1"), 600)
        .await
        .expect("batch b has no ceiling of its own");
    let error = ledger
        .reserve(&tree.slot(&tree.batch_b, "slot-2"), &tree.claim("b2"), 200)
        .await
        .expect_err("the programme ceiling refuses");
    assert_eq!(error.details.metadata["node"], tree.programme.to_string());

    assert_eq!(
        first.state,
        BudgetHoldState::Held { expires_at: base_time() + chrono::Duration::minutes(15) }
    );
    ledger.charge(first, Charge::Known(120)).await.expect("charge");
    assert_eq!(totals(usage(&*ledger, &tree.batch_a).await), (120, 0));
    assert_eq!(totals(usage(&*ledger, &tree.programme).await), (120, 600));
    ledger
        .reserve(&tree.slot(&tree.batch_a, "slot-2"), &tree.claim("a2"), 200)
        .await
        .expect("the charge freed what it did not use");
}

/// A second reserve of a claim returns the first hold and holds nothing more; the claim at
/// another path is a conflict; a replayed charge never charges twice.
pub async fn claims_are_create_only<H: BudgetLedgerHarness + ?Sized>(harness: &H) {
    let tree = Tree::new();
    let clock = ManualClock::new(base_time());
    let ceilings = BudgetCeilings::new().ceiling(tree.batch_a.clone(), 1_000);
    let ledger = harness.open(setup(ceilings, &clock)).await;
    let slot = tree.slot(&tree.batch_a, "slot-1");
    let claim = tree.claim("slot-1/artwork");

    let hold = ledger.reserve(&slot, &claim, 700).await.expect("reserve");
    assert_eq!(ledger.reserve(&slot, &claim, 700).await.expect("replay"), hold);
    assert_eq!(ledger.reserve(&slot, &claim, 900).await.expect("replay"), hold, "the first hold");
    assert_eq!(totals(usage(&*ledger, &tree.batch_a).await), (0, 700), "held once");
    let error = ledger
        .reserve(&tree.slot(&tree.batch_a, "slot-2"), &claim, 10)
        .await
        .expect_err("a claim names one path");
    assert_eq!(error.code, "budget.claim_conflict", "{error}");

    let charged = hold.with_request_id("req-1");
    ledger.charge(charged.clone(), Charge::Known(650)).await.expect("charge");
    ledger.charge(charged.clone(), Charge::Known(650)).await.expect("a replayed charge is a no-op");
    assert_eq!(totals(usage(&*ledger, &tree.batch_a).await), (650, 0), "charged once");
    let error = ledger.charge(charged.clone(), Charge::Known(10)).await.expect_err("charged once");
    assert_eq!(error.code, "budget.already_charged", "{error}");
    let error = ledger.charge(charged, Charge::Uncertain).await.expect_err("charged once");
    assert_eq!(error.code, "budget.already_charged", "{error}");

    let replayed = ledger.reserve(&slot, &claim, 700).await.expect("replay after the charge");
    assert!(replayed.is_charged(), "{replayed:?}");
    assert_eq!(replayed.request_ids, vec!["req-1".to_string()]);
    assert_eq!(totals(usage(&*ledger, &tree.batch_a).await), (650, 0), "nothing held again");

    let unknown = crate::BudgetHold::held(slot, tree.claim("never"), 1, base_time(), base_time());
    let error = ledger.charge(unknown, Charge::Known(1)).await.expect_err("never reserved");
    assert!(error.is_not_found(), "{error}");
}

/// A held reservation stops counting after its time to live; one charged uncertain keeps
/// counting, past it, until reconciliation settles it.
pub async fn uncertain_charges_hold_past_the_ttl<H: BudgetLedgerHarness + ?Sized>(harness: &H) {
    let tree = Tree::new();
    let clock = ManualClock::new(base_time());
    let mut setup = setup(BudgetCeilings::new().ceiling(tree.batch_a.clone(), 1_000), &clock);
    setup.reservation_ttl = Duration::from_secs(60);
    let ledger = harness.open(setup).await;

    ledger
        .reserve(&tree.slot(&tree.batch_a, "abandoned"), &tree.claim("abandoned"), 500)
        .await
        .expect("reserve");
    let uncertain = ledger
        .reserve(&tree.slot(&tree.batch_a, "uncertain"), &tree.claim("uncertain"), 500)
        .await
        .expect("reserve");
    ledger.charge(uncertain, Charge::Uncertain).await.expect("mark uncertain");
    assert!(
        ledger.reserve(&tree.slot(&tree.batch_a, "next"), &tree.claim("next"), 1).await.is_err(),
        "both holds count"
    );

    clock.advance(Duration::from_secs(61));
    assert_eq!(totals(usage(&*ledger, &tree.batch_a).await), (0, 500), "the uncertain hold counts");
    let error = ledger
        .reserve(&tree.slot(&tree.batch_a, "next"), &tree.claim("next"), 501)
        .await
        .expect_err("an uncertain hold is never released to make room");
    assert_eq!(error.code, BUDGET_CEILING_EXCEEDED_CODE);
    ledger
        .reserve(&tree.slot(&tree.batch_a, "next"), &tree.claim("next"), 500)
        .await
        .expect("the expired hold freed its room");

    let held = ledger.hold(&tree.claim("uncertain")).await.expect("reads").expect("held");
    assert_eq!(held.state, BudgetHoldState::Uncertain);
}

/// Statement lines match charges by request ID, else by claim; an uncertain hold is settled at
/// what its lines bill; a line no hold accounts for, or a charge that differs, is unexplained;
/// an uncertain hold no line mentions stays unsettled. Reconciling again settles nothing more.
pub async fn reconciliation_settles_and_reports<H: BudgetLedgerHarness + ?Sized>(harness: &H) {
    let tree = Tree::new();
    let clock = ManualClock::new(base_time());
    let ledger = harness.open(setup(BudgetCeilings::new(), &clock)).await;
    let reserve = |name: &'static str| {
        let ledger = ledger.clone();
        let slot = tree.slot(&tree.batch_a, name);
        let claim = tree.claim(name);
        async move { ledger.reserve(&slot, &claim, 1_000).await.expect("reserve") }
    };

    let known = reserve("known").await.with_request_id(unique("req-known"));
    let known_request = known.request_ids[0].clone();
    ledger.charge(known, Charge::Known(400)).await.expect("charge");
    let differs = reserve("differs").await.with_request_id(unique("req-differs"));
    let differs_request = differs.request_ids[0].clone();
    ledger.charge(differs, Charge::Known(300)).await.expect("charge");
    let by_request = reserve("by-request").await.with_request_id(unique("req-uncertain"));
    let uncertain_request = by_request.request_ids[0].clone();
    ledger.charge(by_request, Charge::Uncertain).await.expect("uncertain");
    let by_claim = reserve("by-claim").await;
    ledger.charge(by_claim, Charge::Uncertain).await.expect("uncertain");
    let silent = reserve("silent").await;
    ledger.charge(silent, Charge::Uncertain).await.expect("uncertain");

    let stray = unique("req-stray");
    let statement = Statement::new(vec![
        StatementLine::request(&known_request, 250),
        StatementLine::request(unique("req-known-repair"), 150).with_claim(tree.claim("known")),
        StatementLine::request(&differs_request, 320),
        StatementLine::request(&uncertain_request, 180),
        StatementLine::for_claim(tree.claim("by-claim"), 90),
        StatementLine::request(&stray, 70),
    ]);
    let report = ledger.reconcile(&statement).await.expect("reconcile");
    assert_eq!(report.matched, vec![tree.claim("known")]);
    let mut settled = report.settled.clone();
    settled.sort_by(|a, b| a.claim.cmp(&b.claim));
    assert_eq!(
        settled,
        vec![
            SettledHold { claim: tree.claim("by-claim"), micro_usd: 90 },
            SettledHold { claim: tree.claim("by-request"), micro_usd: 180 },
        ]
    );
    // Other cases sharing the store may leave uncertain holds of their own.
    let programme = tree.programme.to_string();
    let unsettled: Vec<_> =
        report.unsettled.iter().filter(|claim| claim.starts_with(&programme)).collect();
    assert_eq!(unsettled, vec![&tree.claim("silent")]);
    assert_eq!(report.unexplained_micro_usd(), 20 + 70, "{:?}", report.unexplained);
    assert_eq!(totals(usage(&*ledger, &tree.batch_a).await), (400 + 300 + 180 + 90, 1_000));

    let again = ledger.reconcile(&statement).await.expect("reconcile again");
    assert!(again.settled.is_empty(), "{again:?}");
    assert_eq!(again.matched.len(), 3, "{again:?}");
    assert_eq!(totals(usage(&*ledger, &tree.batch_a).await), (400 + 300 + 180 + 90, 1_000));
}

/// A day ceiling in UTC counts the day's charges only, while live holds count in every window.
pub async fn windows_roll_over_at_their_boundary<H: BudgetLedgerHarness + ?Sized>(harness: &H) {
    let tree = Tree::new();
    let late = base_time() + chrono::Duration::hours(11) + chrono::Duration::minutes(30);
    let clock = ManualClock::new(late);
    let ceilings =
        BudgetCeilings::new().ceiling_per(tree.batch_a.clone(), 100, BudgetWindow::day_in("UTC"));
    let ledger = harness.open(setup(ceilings, &clock)).await;

    let hold = ledger
        .reserve(&tree.slot(&tree.batch_a, "day-1"), &tree.claim("day-1"), 100)
        .await
        .expect("reserve");
    ledger.charge(hold, Charge::Known(100)).await.expect("charge");
    assert!(
        ledger
            .reserve(&tree.slot(&tree.batch_a, "day-1b"), &tree.claim("day-1b"), 1)
            .await
            .is_err(),
        "the day is spent"
    );

    clock.advance(Duration::from_secs(60 * 60));
    ledger
        .reserve(&tree.slot(&tree.batch_a, "day-2"), &tree.claim("day-2"), 100)
        .await
        .expect("a new UTC day");
    let today = ledger.usage(&tree.batch_a, &BudgetWindow::day_in("UTC")).await.expect("usage");
    assert_eq!(totals(today), (0, 100));
    assert_eq!(totals(usage(&*ledger, &tree.batch_a).await), (100, 100));
}

/// Concurrent reservations through two handles never grant more than a ceiling, and
/// concurrent reservations of one claim hold it once.
pub async fn concurrent_reservations_never_exceed_a_ceiling<H: BudgetLedgerHarness + ?Sized>(
    harness: &H,
) {
    let tree = Tree::new();
    let clock = ManualClock::new(base_time());
    let ceilings = BudgetCeilings::new().ceiling(tree.batch_a.clone(), 1_000);
    let first = harness.open(setup(ceilings.clone(), &clock)).await;
    let second = if harness.is_durable() {
        harness.open(setup(ceilings, &clock)).await
    } else {
        first.clone()
    };

    let tasks: Vec<_> = (0..32)
        .map(|i| {
            let ledger = if i % 2 == 0 { first.clone() } else { second.clone() };
            let slot = tree.slot(&tree.batch_a, &format!("slot-{i}"));
            let claim = tree.claim(&format!("slot-{i}"));
            tokio::spawn(async move { ledger.reserve(&slot, &claim, 100).await })
        })
        .collect();
    let mut granted = 0;
    for task in tasks {
        match task.await.expect("reserve task completes") {
            Ok(_) => granted += 1,
            Err(error) => assert_eq!(error.code, BUDGET_CEILING_EXCEEDED_CODE, "{error}"),
        }
    }
    assert_eq!(granted, 10, "exactly the ceiling is granted");

    let claim = tree.claim("shared");
    let slot = tree.slot(&tree.batch_b, "shared");
    let tasks: Vec<_> = (0..16)
        .map(|i| {
            let ledger = if i % 2 == 0 { first.clone() } else { second.clone() };
            let (slot, claim) = (slot.clone(), claim.clone());
            tokio::spawn(async move { ledger.reserve(&slot, &claim, 250).await })
        })
        .collect();
    for task in tasks {
        task.await.expect("reserve task completes").expect("one claim, one hold");
    }
    assert_eq!(totals(usage(&*first, &tree.batch_b).await), (0, 250), "held once");
}

/// Spec 3.8 S3's kill points, as a restart sees them: a hold reserved before the restart, one
/// the restarted process marked uncertain, and one charged all count after it, and reserving
/// their claims again returns the same holds.
pub async fn survives_a_restart_at_each_kill_point<H: BudgetLedgerHarness + ?Sized>(harness: &H) {
    if !harness.is_durable() {
        return;
    }
    let tree = Tree::new();
    let clock = ManualClock::new(base_time());
    let ceilings = BudgetCeilings::new().ceiling(tree.batch_a.clone(), 1_000);
    let reserved = tree.slot(&tree.batch_a, "after-reservation");
    let answered = tree.slot(&tree.batch_a, "after-answer");
    let written = tree.slot(&tree.batch_a, "after-artifact");
    let before = {
        let ledger = harness.open(setup(ceilings.clone(), &clock)).await;
        let mut holds = Vec::new();
        for slot in [&reserved, &answered, &written] {
            holds.push(ledger.reserve(slot, &slot.to_string(), 300).await.expect("reserve"));
        }
        let charged = holds.pop().expect("three holds").with_request_id(unique("req"));
        ledger.charge(charged, Charge::Known(280)).await.expect("charge");
        holds
    };

    let ledger = harness.open(setup(ceilings, &clock)).await;
    let answered_hold =
        ledger.reserve(&answered, &answered.to_string(), 300).await.expect("replay");
    assert_eq!(answered_hold, before[1], "the same hold");
    ledger
        .charge(answered_hold, Charge::Uncertain)
        .await
        .expect("mark uncertain after the restart");
    assert_eq!(
        ledger.reserve(&reserved, &reserved.to_string(), 300).await.expect("replay"),
        before[0]
    );
    let charged = ledger.reserve(&written, &written.to_string(), 300).await.expect("replay");
    assert_eq!(charged.state, BudgetHoldState::Charged { micro_usd: 280, charged_at: base_time() });
    assert_eq!(totals(usage(&*ledger, &tree.batch_a).await), (280, 600));
    assert!(
        ledger.reserve(&tree.slot(&tree.batch_a, "next"), &tree.claim("next"), 121).await.is_err(),
        "the restart released nothing"
    );
}
