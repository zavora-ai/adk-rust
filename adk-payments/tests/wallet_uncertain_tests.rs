//! Payments whose outcome nobody knows (spec 3.5 §7.14): the rail or the provider did not
//! answer, or the process stopped while paying. The money may have moved, so the wallet keeps
//! the budget and the debit and pays nothing twice until the payment is settled.

#![cfg(feature = "wallet")]

#[path = "support/wallet.rs"]
mod wallet_support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::audit_log::AuditRecordOutcome;
use adk_core::{AdkError, ApprovalDecision, ErrorCategory, ErrorComponent, Result, SubjectRef};
use adk_payments::wallet::{
    CategoryStatus, Discrepancy, Mandate, Payee, PayeeRule, PaymentQuery, PaymentRail,
    PaymentRequest, PaymentState, RailFunding, RailPayment, RailRef, RailSettlement, SpendCategory,
    StatementEntry, StatementKind, UncertainOutcome, WALLET_NOT_UNCERTAIN_CODE,
    WALLET_OUTCOME_UNKNOWN_CODE, WALLET_OWNER_DECISION_REQUIRED_CODE, WALLET_PAYMENT_FAILED_CODE,
    WALLET_PAYMENT_IN_PROGRESS_CODE, WALLET_PAYMENT_UNCERTAIN_CODE, WalletAlarmKind, WalletPolicy,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use wallet_support::{Fixture, SITE, at, finance, owner_approves};

/// What the bank does with the next payment.
#[derive(Clone, Copy)]
enum Answer {
    Settle,
    /// Takes the money and never answers.
    TimeOut,
    /// Takes the money and returns once told to settle.
    Hang,
    Fail(ErrorCategory, &'static str),
}

/// A rail that pays and answers as told, with a statement of what it paid when it keeps one.
#[derive(Clone)]
struct Bank {
    answer: Arc<Mutex<Answer>>,
    paid: Arc<Mutex<Vec<StatementEntry>>>,
    calls: Arc<AtomicUsize>,
    funding: RailFunding,
    keeps_statement: bool,
    clock: adk_core::ManualClock,
}

impl Bank {
    fn answer(&self, answer: Answer) {
        *self.answer.lock().unwrap() = answer;
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PaymentRail for Bank {
    fn rail(&self) -> RailRef {
        RailRef::new("bank")
    }

    fn funding(&self) -> RailFunding {
        self.funding
    }

    async fn execute(&self, payment: &RailPayment) -> Result<RailSettlement> {
        use adk_core::Clock as _;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = *self.answer.lock().unwrap();
        let reference = format!("bank-{}", self.calls());
        let settled = |reference| RailSettlement {
            reference,
            amount: payment.amount,
            settled_at: self.clock.now(),
            proof: None,
        };
        if matches!(answer, Answer::Settle | Answer::TimeOut | Answer::Hang) {
            self.paid.lock().unwrap().push(StatementEntry {
                id: reference.clone(),
                reference: Some(payment.payment_id.clone()),
                kind: StatementKind::Debit,
                amount: payment.amount,
                currency: payment.currency.clone(),
                payee: Some(payment.payee.id.clone()),
                at: self.clock.now(),
            });
        }
        match answer {
            Answer::Settle => Ok(settled(reference)),
            Answer::TimeOut => Err(failure(ErrorCategory::Timeout, "bank.timeout")),
            Answer::Hang => {
                while matches!(*self.answer.lock().unwrap(), Answer::Hang) {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Ok(settled(reference))
            }
            Answer::Fail(category, code) => Err(failure(category, code)),
        }
    }

    async fn statement(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Option<Vec<StatementEntry>>> {
        let lines = self.paid.lock().unwrap();
        Ok(self.keeps_statement.then(|| {
            lines.iter().filter(|line| line.at >= from && line.at < to).cloned().collect()
        }))
    }
}

fn failure(category: ErrorCategory, code: &'static str) -> AdkError {
    AdkError::new(ErrorComponent::Tool, category, code, "the bank did not answer")
}

/// A wallet that may spend 1,000 a month through `Bank`.
fn wallet(funding: RailFunding, keeps_statement: bool) -> (Fixture, Bank) {
    let mandate = || Mandate::new(1_000, 1_000, RailRef::new("bank")).with_payee(PayeeRule::Any);
    let policy = WalletPolicy::new("USD")
        .with_mandate(SpendCategory::Other, mandate())
        .with_mandate(SpendCategory::Advertising, mandate());
    let bank = Bank {
        answer: Arc::new(Mutex::new(Answer::Settle)),
        paid: Arc::default(),
        calls: Arc::default(),
        funding,
        keeps_statement,
        clock: adk_core::ManualClock::new(at(2026, 9, 10, 9)),
    };
    let (rail, clock) = (bank.clone(), bank.clock.clone());
    let mut f = Fixture::with(policy, at(2026, 9, 10, 9), |builder| {
        builder.rail(Arc::new(rail)).clock(Arc::new(clock))
    });
    f.clock = bank.clock.clone();
    (f, bank)
}

fn rent(key: &str) -> PaymentRequest {
    PaymentRequest::new(key, SpendCategory::Other, Payee::new("landlord"), 600, "USD")
        .with_description(format!("rent, asked with {key}"))
}

/// The state of the category rent is paid from.
async fn status(f: &Fixture) -> CategoryStatus {
    let mut categories = f.wallet.status().await.unwrap().into_iter();
    categories.find(|status| status.category == SpendCategory::Other).unwrap()
}

async fn remaining(f: &Fixture) -> u64 {
    status(f).await.remaining
}

#[tokio::test]
async fn a_payment_that_times_out_is_uncertain_and_is_not_paid_twice() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    bank.answer(Answer::TimeOut);
    let error = f.wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
    assert_eq!(error.code, "bank.timeout");

    let open = f.wallet.uncertain().await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].state, PaymentState::Uncertain);
    assert!(open[0].debit.is_some());
    assert_eq!(f.provider.available(), 1_000_000 - 600, "the debit is kept");
    assert_eq!(remaining(&f).await, 400, "the budget is kept");
    assert!(matches!(
        f.alarms.alarms()[0].kind,
        WalletAlarmKind::UncertainPayment { amount: 600, .. }
    ));
    let recorded = f.audit.records();
    assert_eq!(recorded.last().unwrap().outcome, Some(AuditRecordOutcome::OutcomeUnknown));

    // The same key, and the same rent under another key and other words, pay nothing.
    bank.answer(Answer::Settle);
    for key in ["r-1", "r-2"] {
        let error = f.wallet.pay(rent(key), &finance()).await.unwrap_err();
        assert_eq!(error.code, WALLET_PAYMENT_UNCERTAIN_CODE, "{key}");
        assert!(error.message.contains(&open[0].id), "{}", error.message);
    }
    // Nor does the same rent filed under another category.
    let moved =
        PaymentRequest::new("r-3", SpendCategory::Advertising, Payee::new("landlord"), 600, "USD");
    let error = f.wallet.pay(moved, &finance()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_UNCERTAIN_CODE);
    assert_eq!(bank.calls(), 1);

    // Another payment is another matter, within what is left of the cap.
    let other = |key: &str, amount| {
        PaymentRequest::new(key, SpendCategory::Other, Payee::new("plumber"), amount, "USD")
    };
    assert!(f.wallet.pay(other("p-1", 401), &finance()).await.unwrap().is_held());
    assert!(f.wallet.pay(other("p-2", 400), &finance()).await.unwrap().is_settled());
}

#[tokio::test]
async fn an_owner_settles_an_uncertain_payment_as_not_paid() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    bank.answer(Answer::TimeOut);
    f.wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
    let id = f.wallet.uncertain().await.unwrap()[0].id.clone();

    let agent = ApprovalDecision::approve(SubjectRef::service("site-bot"));
    let error =
        f.wallet.resolve_uncertain(&id, UncertainOutcome::NotPaid, &agent).await.unwrap_err();
    assert_eq!(error.code, WALLET_OWNER_DECISION_REQUIRED_CODE);

    let settled = f
        .wallet
        .resolve_uncertain(&id, UncertainOutcome::NotPaid, &owner_approves())
        .await
        .unwrap();
    assert_eq!(settled.state, PaymentState::Failed);
    assert_eq!(f.provider.available(), 1_000_000, "the debit was returned");
    assert_eq!(remaining(&f).await, 1_000, "the budget is free");
    let again = f.wallet.resolve_uncertain(&id, UncertainOutcome::NotPaid, &owner_approves()).await;
    assert_eq!(again.unwrap_err().code, WALLET_NOT_UNCERTAIN_CODE);

    bank.answer(Answer::Settle);
    let error = f.wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_FAILED_CODE);
    assert!(f.wallet.pay(rent("r-2"), &finance()).await.unwrap().is_settled());
}

#[tokio::test]
async fn an_owner_settles_an_uncertain_payment_as_paid() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    bank.answer(Answer::TimeOut);
    f.wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
    let id = f.wallet.uncertain().await.unwrap()[0].id.clone();
    let paid = UncertainOutcome::Paid { reference: "receipt-77".to_string() };
    let settled = f.wallet.resolve_uncertain(&id, paid, &owner_approves()).await.unwrap();

    assert_eq!(settled.state, PaymentState::Settled);
    assert_eq!(settled.settlement.unwrap().reference, "receipt-77");
    let status = status(&f).await;
    assert_eq!((status.spent, status.remaining), (600, 400), "spent once, held no more");
    assert!(f.wallet.pay(rent("r-1"), &finance()).await.unwrap().is_settled());
    assert_eq!(bank.calls(), 1, "the settled payment is answered, not paid again");
}

#[tokio::test]
async fn a_rails_statement_settles_an_uncertain_payment() {
    let (f, bank) = wallet(RailFunding::ProviderBilling, true);
    bank.answer(Answer::TimeOut);
    f.wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
    f.advance_hours(24);
    let report = f.wallet.reconcile(at(2026, 9, 1, 0), at(2026, 10, 1, 0)).await.unwrap();
    assert!(report.is_clean(), "{:?}", report.discrepancies);
    assert_eq!((report.matched, report.wallet_total), (1, 600));
    assert!(f.wallet.uncertain().await.unwrap().is_empty());
    assert_eq!(status(&f).await.spent, 600);
}

#[tokio::test]
async fn a_debit_alone_does_not_prove_that_the_payee_was_paid() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    bank.answer(Answer::TimeOut);
    f.wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
    f.advance_hours(24);
    let report = f.wallet.reconcile(at(2026, 9, 1, 0), at(2026, 10, 1, 0)).await.unwrap();
    let open = f.wallet.uncertain().await.unwrap();
    assert_eq!(
        report.discrepancies,
        [Discrepancy::UncertainPayment { payment_id: open[0].id.clone(), amount: 600 }]
    );
}

#[tokio::test]
async fn an_error_says_whether_the_money_may_have_moved() {
    for (category, code, state) in [
        (ErrorCategory::Timeout, "bank.error", PaymentState::Uncertain),
        (ErrorCategory::Cancelled, "bank.error", PaymentState::Uncertain),
        (ErrorCategory::Internal, "bank.unreadable", PaymentState::Uncertain),
        (ErrorCategory::Unavailable, WALLET_OUTCOME_UNKNOWN_CODE, PaymentState::Uncertain),
        (ErrorCategory::Unavailable, "bank.down", PaymentState::Failed),
        (ErrorCategory::InvalidInput, "bank.no_such_account", PaymentState::Failed),
        (ErrorCategory::Forbidden, "bank.declined", PaymentState::Failed),
    ] {
        let (f, bank) = wallet(RailFunding::Wallet, false);
        bank.answer(Answer::Fail(category, code));
        f.wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
        let stored = f.wallet.payments(PaymentQuery::new(SITE)).await.unwrap();
        assert_eq!(stored[0].state, state, "{category:?} {code}");
    }
}

/// The process, or the request it served, stopped between the bank being asked and the journal
/// being told.
#[tokio::test]
async fn a_payment_interrupted_while_executing_becomes_uncertain() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    bank.answer(Answer::Hang);
    let caller = finance();
    let pay = f.wallet.pay(rent("r-1"), &caller);
    assert!(tokio::time::timeout(Duration::from_millis(50), pay).await.is_err(), "it hangs");

    bank.answer(Answer::Settle);
    let error = f.wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_IN_PROGRESS_CODE, "it may still be paid");

    f.advance_hours(1);
    let error = f.wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_UNCERTAIN_CODE);
    let error = f.wallet.pay(rent("r-2"), &finance()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_UNCERTAIN_CODE);
    assert_eq!(bank.calls(), 1);
    assert_eq!(remaining(&f).await, 400, "held once, not twice");

    // The interrupted process never recorded its debit; it is found and returned.
    let open = f.wallet.uncertain().await.unwrap();
    assert!(open[0].debit.is_none());
    f.wallet
        .resolve_uncertain(&open[0].id, UncertainOutcome::NotPaid, &owner_approves())
        .await
        .unwrap();
    assert_eq!(f.provider.available(), 1_000_000);
    assert_eq!(remaining(&f).await, 1_000);
    assert!(f.wallet.pay(rent("r-3"), &finance()).await.unwrap().is_settled());
}

/// A restarted process reads the journal the stopped one left, with no reservation of its own.
#[tokio::test]
async fn a_restarted_wallet_recovers_what_the_stopped_one_was_paying() {
    let (stopped, bank) = wallet(RailFunding::Wallet, false);
    bank.answer(Answer::Hang);
    let caller = finance();
    let pay = stopped.wallet.pay(rent("r-1"), &caller);
    assert!(tokio::time::timeout(Duration::from_millis(50), pay).await.is_err());

    let (policy, clock) = (stopped.wallet.policy().clone(), stopped.clock.clone());
    let rail = bank.clone();
    let restarted = Fixture::with(policy, at(2026, 9, 10, 9), |builder| {
        builder
            .rail(Arc::new(rail))
            .store(Arc::new(stopped.store.clone()))
            .clock(Arc::new(clock.clone()))
            .interrupted_after(Duration::from_secs(60))
    });
    assert!(restarted.wallet.uncertain().await.unwrap().is_empty(), "not for a minute");
    clock.advance(Duration::from_secs(61));
    let open = restarted.wallet.uncertain().await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(remaining(&restarted).await, 400);

    let paid = UncertainOutcome::Paid { reference: "receipt-1".to_string() };
    restarted.wallet.resolve_uncertain(&open[0].id, paid, &owner_approves()).await.unwrap();
    assert_eq!(status(&restarted).await.spent, 600);
}

/// A rail that takes longer than `interrupted_after` and then answers has paid, whatever was
/// assumed or decided meanwhile, and the payment is spent once.
#[tokio::test]
async fn a_rail_that_answers_late_records_its_own_outcome() {
    for decided_not_paid in [false, true] {
        let (f, bank) = wallet(RailFunding::Wallet, false);
        bank.answer(Answer::Hang);
        let pay = tokio::spawn({
            let wallet = f.wallet.clone();
            async move { wallet.pay(rent("r-1"), &finance()).await }
        });
        while bank.calls() == 0 {
            tokio::task::yield_now().await;
        }
        f.advance_hours(1);
        let open = f.wallet.uncertain().await.unwrap();
        assert_eq!((open.len(), remaining(&f).await), (1, 400));
        if decided_not_paid {
            let not_paid = UncertainOutcome::NotPaid;
            f.wallet.resolve_uncertain(&open[0].id, not_paid, &owner_approves()).await.unwrap();
        }

        bank.answer(Answer::Settle);
        assert!(pay.await.unwrap().unwrap().is_settled());
        let stored = f.wallet.payment(&open[0].id).await.unwrap().unwrap();
        assert_eq!(stored.state, PaymentState::Settled);
        let status = status(&f).await;
        assert_eq!((status.spent, status.remaining), (600, 400), "{decided_not_paid}");
    }
}
