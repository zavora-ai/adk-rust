//! Payments whose outcome nobody knows (spec 3.5 §7.14): the rail or the provider did not
//! answer, or the process stopped while paying. The money may have moved, so the wallet keeps
//! the budget and the debit and pays nothing twice until the payment is settled.

#![cfg(feature = "wallet")]

#[path = "support/wallet.rs"]
mod wallet_support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_agent::LlmAgentBuilder;
use adk_core::audit_log::{AuditRecordDraft, AuditRecordOutcome, AuditRecorder, AuditTrail};
use adk_core::identity::{SessionId, UserId};
use adk_core::{
    AdkError, Agent, ApprovalDecision, ApprovalScope, ApprovalStore as _, Artifacts,
    CallbackContext, Clock as _, Content, ErrorCategory, ErrorComponent, EventActions,
    InMemoryApprovalStore, ManualClock, MemoryEntry, ReadonlyContext, Result, RunConfig,
    SpendLedger, SubjectRef, Tool as _, ToolApproval, ToolConfirmationDecision,
    ToolConfirmationRequest, ToolContext,
};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_payments::wallet::{
    CategoryPause, CategoryStatus, Debit, DebitRequest, Discrepancy, Funding,
    InMemoryWalletProvider, InMemoryWalletStore, Mandate, Payee, PayeeRule, PaymentOutcome,
    PaymentQuery, PaymentRail, PaymentRecord, PaymentRequest, PaymentState, RailFunding,
    RailPayment, RailRef, RailSettlement, SpendCategory, StatementEntry, StatementKind,
    UncertainOutcome, WALLET_NOT_UNCERTAIN_CODE, WALLET_OUTCOME_UNKNOWN_CODE,
    WALLET_OWNER_DECISION_REQUIRED_CODE, WALLET_PAY_TOOL, WALLET_PAYMENT_FAILED_CODE,
    WALLET_PAYMENT_IN_PROGRESS_CODE, WALLET_PAYMENT_UNCERTAIN_CODE, Wallet, WalletAlarmKind,
    WalletPolicy, WalletProvider, WalletStore, wallet_pay_tool, wallet_status_tool,
};
use adk_runner::Runner;
use adk_session::{CreateRequest, InMemorySessionService, SessionService as _};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use serde_json::{Value, json};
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

/// Another wallet over the journal, the ledger and the bank of `f`, as a second or restarted
/// process builds one.
fn beside(f: &Fixture, bank: &Bank) -> Wallet {
    on_clock(f, bank, f.clock.clone())
}

/// The same, on a machine with its own clock.
fn on_clock(f: &Fixture, bank: &Bank, clock: ManualClock) -> Wallet {
    Wallet::builder(SITE, f.wallet.policy().clone(), Arc::new(f.provider.clone()))
        .rail(Arc::new(bank.clone()))
        .spend_ledger(f.ledger.clone() as Arc<dyn SpendLedger>)
        .store(Arc::new(f.store.clone()))
        .owner(SubjectRef::human(wallet_support::OWNER))
        .clock(Arc::new(clock))
        .build()
        .unwrap()
}

/// Pays `request` until the bank hangs, then stops as a killed process does: nothing runs after
/// it, not even a destructor.
async fn killed_while_paying(f: &Fixture, bank: &Bank, request: PaymentRequest) {
    bank.answer(Answer::Hang);
    let (wallet, before) = (f.wallet.clone(), bank.calls());
    let mut pay = Box::pin(async move { wallet.pay(request, &finance()).await });
    while bank.calls() == before {
        assert!(tokio::time::timeout(Duration::from_millis(5), &mut pay).await.is_err());
    }
    std::mem::forget(pay);
    bank.answer(Answer::Settle);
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
        (ErrorCategory::Unavailable, "bank.connection_lost", PaymentState::Uncertain),
        (ErrorCategory::Conflict, "bank.duplicate", PaymentState::Uncertain),
        (ErrorCategory::Unavailable, "wallet.not_sent", PaymentState::Failed),
        (ErrorCategory::Timeout, "wallet.not_sent", PaymentState::Failed),
        (ErrorCategory::RateLimited, "bank.busy", PaymentState::Failed),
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

/// The caller gave up between the bank being asked and the journal being told, as an agent does
/// when its tool call takes too long, and asks again under a new key.
#[tokio::test]
async fn a_payment_whose_caller_gave_up_is_uncertain_at_once() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    bank.answer(Answer::Hang);
    let small = |key: &str, category| {
        PaymentRequest::new(key, category, Payee::new("landlord"), 300, "USD")
    };
    let caller = finance();
    let pay = f.wallet.pay(small("call-1", SpendCategory::Other), &caller);
    assert!(tokio::time::timeout(Duration::from_millis(50), pay).await.is_err(), "it hangs");
    f.clock.advance(Duration::from_secs(300)); // The default tool timeout of `LlmAgent`.

    bank.answer(Answer::Settle);
    for (key, category) in [
        ("call-2", SpendCategory::Other),
        ("call-3", SpendCategory::Advertising),
        ("call-1", SpendCategory::Other),
    ] {
        let again = f.wallet.pay(small(key, category), &caller).await;
        assert_eq!(bank.calls(), 1, "the same payment was made twice, asked with {key}");
        assert_eq!(again.unwrap_err().code, WALLET_PAYMENT_UNCERTAIN_CODE, "{key}");
    }
    assert_eq!(remaining(&f).await, 700, "held once, not twice");
    let alarms = f.alarms.alarms();
    assert_eq!(alarms.len(), 1);
    assert!(matches!(alarms[0].kind, WalletAlarmKind::UncertainPayment { amount: 300, .. }));

    // The interrupted payment never recorded its debit; it is found and returned.
    let open = f.wallet.uncertain().await.unwrap();
    assert!(open[0].debit.is_none());
    f.wallet
        .resolve_uncertain(&open[0].id, UncertainOutcome::NotPaid, &owner_approves())
        .await
        .unwrap();
    assert_eq!(f.provider.available(), 1_000_000);
    assert_eq!(remaining(&f).await, 1_000);
    let again = f.wallet.pay(small("call-4", SpendCategory::Other), &caller).await;
    assert!(again.unwrap().is_settled());
}

/// While a payment is being made the same one waits, from this process or another one, and a
/// second purchase goes through once the first has settled.
#[tokio::test]
async fn the_same_payment_waits_while_one_is_being_made() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let coffee = |key: &str| {
        PaymentRequest::new(key, SpendCategory::Other, Payee::new("roaster"), 200, "USD")
    };
    bank.answer(Answer::Hang);
    let first = tokio::spawn({
        let wallet = f.wallet.clone();
        async move { wallet.pay(coffee("c-1"), &finance()).await }
    });
    while bank.calls() == 0 {
        tokio::task::yield_now().await;
    }
    let caller = finance();
    for wallet in [f.wallet.clone(), beside(&f, &bank)] {
        let again =
            tokio::time::timeout(Duration::from_millis(50), wallet.pay(coffee("c-2"), &caller));
        let error = again.await.expect("it is answered without asking the bank").unwrap_err();
        assert_eq!(error.code, WALLET_PAYMENT_IN_PROGRESS_CODE);
    }
    bank.answer(Answer::Settle);
    assert!(first.await.unwrap().unwrap().is_settled());
    assert_eq!(bank.calls(), 1);
    assert!(f.wallet.pay(coffee("c-2"), &finance()).await.unwrap().is_settled());
    assert_eq!((bank.calls(), status(&f).await.spent), (2, 400));
}

/// The same for a payment the owner approves.
#[tokio::test]
async fn an_approved_payment_waits_while_the_same_one_is_being_made() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    assert!(f.wallet.pay(rent("r-1"), &finance()).await.unwrap().is_settled());
    // Over what is left of the cap, so it is held.
    let held = f.wallet.pay(rent("r-2"), &finance()).await.unwrap().record().clone();
    let moved = |key: &str| {
        PaymentRequest::new(key, SpendCategory::Advertising, Payee::new("landlord"), 600, "USD")
    };
    killed_while_paying(&f, &bank, moved("r-3")).await;
    let error = f.wallet.decide(&held.id, &owner_approves()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_IN_PROGRESS_CODE);
    f.advance_hours(1);
    let error = f.wallet.decide(&held.id, &owner_approves()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_UNCERTAIN_CODE);
    assert_eq!(bank.calls(), 2);

    let open = f.wallet.uncertain().await.unwrap();
    let paid = UncertainOutcome::Paid { reference: "receipt-3".to_string() };
    f.wallet.resolve_uncertain(&open[0].id, paid, &owner_approves()).await.unwrap();
    // The owner approved it before knowing that the other one was paid.
    let error = f.wallet.decide(&held.id, &owner_approves()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_UNCERTAIN_CODE);
    assert!(error.message.contains(&open[0].id), "{}", error.message);
    let decided = f.wallet.decide(&held.id, &owner_approves()).await.unwrap();
    assert_eq!(decided.state, PaymentState::Settled, "the owner still wants a second one");
}

/// Two processes asked for one payment at the same moment, under different keys, make it at most
/// once however their steps interleave.
#[tokio::test]
async fn two_wallets_asked_at_once_make_one_payment() {
    for head_start in 0..40 {
        let (f, bank) = wallet(RailFunding::Wallet, false);
        let process = || {
            Wallet::builder(SITE, f.wallet.policy().clone(), Arc::new(f.provider.clone()))
                .rail(Arc::new(bank.clone()))
                .spend_ledger(f.ledger.clone() as Arc<dyn SpendLedger>)
                .store(Arc::new(Slow(f.store.clone(), Duration::ZERO)))
                .clock(Arc::new(f.clock.clone()))
                .build()
                .unwrap()
        };
        let small = |key: &str| {
            PaymentRequest::new(key, SpendCategory::Other, Payee::new("landlord"), 300, "USD")
        };
        bank.answer(Answer::Hang);
        let tasks =
            [("a", process(), 0), ("b", process(), head_start)].map(|(key, wallet, head_start)| {
                tokio::spawn(async move {
                    for _ in 0..head_start {
                        tokio::task::yield_now().await;
                    }
                    wallet.pay(small(key), &finance()).await
                })
            });
        // Until each was refused or has asked the bank.
        while tasks.iter().filter(|task| task.is_finished()).count() + bank.calls() < 2 {
            tokio::task::yield_now().await;
        }
        bank.answer(Answer::Settle);
        for task in tasks {
            if let Err(error) = task.await.unwrap() {
                assert_eq!(error.code, WALLET_PAYMENT_IN_PROGRESS_CODE, "{error}");
            }
        }
        assert!(bank.calls() <= 1, "paid twice with a head start of {head_start}");
        f.clock.advance(Duration::from_secs(60));
        assert!(f.wallet.pay(small("c"), &finance()).await.unwrap().is_settled());
    }
}

/// A restarted process reads the journal the stopped one left, with no reservation of its own.
#[tokio::test]
async fn a_restarted_wallet_recovers_what_the_stopped_one_was_paying() {
    let (stopped, bank) = wallet(RailFunding::Wallet, false);
    killed_while_paying(&stopped, &bank, rent("r-1")).await;
    let (policy, clock) = (stopped.wallet.policy().clone(), stopped.clock.clone());
    let rail = bank.clone();
    let restarted = Fixture::with(policy, at(2026, 9, 10, 9), |builder| {
        builder
            .rail(Arc::new(rail))
            .store(Arc::new(stopped.store.clone()))
            .clock(Arc::new(clock.clone()))
            .interrupted_after(Duration::from_secs(120))
    });
    clock.advance(Duration::from_secs(60));
    assert!(restarted.wallet.uncertain().await.unwrap().is_empty(), "not for two minutes");
    let again = restarted.wallet.pay(rent("r-2"), &finance()).await;
    assert_eq!(bank.calls(), 1, "the same payment was made twice");
    assert_eq!(again.unwrap_err().code, WALLET_PAYMENT_IN_PROGRESS_CODE);
    clock.advance(Duration::from_secs(60));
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
    for decided_not_paid in [true, false] {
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
            // The process that waits for the bank knows better; another one does not know.
            let (id, not_paid) = (&open[0].id, UncertainOutcome::NotPaid);
            let owner = owner_approves();
            let error = f.wallet.resolve_uncertain(id, not_paid.clone(), &owner).await.unwrap_err();
            assert_eq!(error.code, WALLET_PAYMENT_IN_PROGRESS_CODE);
            assert_eq!(f.provider.available(), 1_000_000 - 600, "the debit is kept");
            beside(&f, &bank).resolve_uncertain(id, not_paid, &owner).await.unwrap();
        }

        bank.answer(Answer::Settle);
        assert!(pay.await.unwrap().unwrap().is_settled());
        let stored = f.wallet.payment(&open[0].id).await.unwrap().unwrap();
        assert_eq!(stored.state, PaymentState::Settled);
        let status = status(&f).await;
        assert_eq!((status.spent, status.remaining), (600, 400), "{decided_not_paid}");
        // Others were told meanwhile that nobody knew.
        let again = f.wallet.pay(rent("r-2"), &finance()).await.unwrap();
        let reason = again.record().hold.as_ref().unwrap().to_string();
        assert!(reason.contains(&stored.id), "{reason}");
    }
}

/// A process that is slow to look finds the same payment settled, and still does not make it
/// again: it was asked while the other one was being made.
#[tokio::test]
async fn a_payment_that_settled_since_it_was_asked_for_is_not_repeated() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let process = |step: Duration| {
        Wallet::builder(SITE, f.wallet.policy().clone(), Arc::new(f.provider.clone()))
            .rail(Arc::new(bank.clone()))
            .store(Arc::new(Slow(f.store.clone(), step)))
            .build()
            .unwrap()
    };
    let small = |key: &str| {
        PaymentRequest::new(key, SpendCategory::Other, Payee::new("landlord"), 300, "USD")
    };
    let slow = tokio::spawn({
        let (wallet, request) = (process(Duration::from_millis(20)), small("a"));
        async move { wallet.pay(request, &finance()).await }
    });
    tokio::task::yield_now().await;
    assert!(process(Duration::ZERO).pay(small("b"), &finance()).await.unwrap().is_settled());
    assert_eq!(slow.await.unwrap().unwrap_err().code, WALLET_PAYMENT_IN_PROGRESS_CODE);
    assert_eq!(bank.calls(), 1, "the same payment was made twice");
}

/// A store that lets other tasks run before each step, for this long.
struct Slow(InMemoryWalletStore, Duration);

impl Slow {
    async fn step(&self) -> &InMemoryWalletStore {
        if self.1.is_zero() {
            tokio::task::yield_now().await;
        } else {
            tokio::time::sleep(self.1).await;
        }
        &self.0
    }
}

#[async_trait]
impl WalletStore for Slow {
    async fn insert(&self, record: PaymentRecord) -> Result<(PaymentRecord, bool)> {
        self.step().await.insert(record).await
    }
    async fn update(&self, record: &PaymentRecord) -> Result<()> {
        self.step().await.update(record).await
    }
    async fn update_if(&self, record: &PaymentRecord, expected: PaymentState) -> Result<bool> {
        self.step().await.update_if(record, expected).await
    }
    async fn get(&self, wallet: &str, id: &str) -> Result<Option<PaymentRecord>> {
        self.step().await.get(wallet, id).await
    }
    async fn by_key(&self, wallet: &str, key: &str) -> Result<Option<PaymentRecord>> {
        self.step().await.by_key(wallet, key).await
    }
    async fn list(&self, query: &PaymentQuery) -> Result<Vec<PaymentRecord>> {
        self.step().await.list(query).await
    }
    async fn pause(&self, pause: CategoryPause) -> Result<()> {
        self.step().await.pause(pause).await
    }
    async fn resume(&self, wallet: &str, category: SpendCategory) -> Result<Option<CategoryPause>> {
        self.step().await.resume(wallet, category).await
    }
    async fn pauses(&self, wallet: &str) -> Result<Vec<CategoryPause>> {
        self.step().await.pauses(wallet).await
    }
}

/// A decision that waited in a queue is older than the payment it starts.
#[tokio::test]
async fn an_old_approval_does_not_make_a_payment_look_interrupted() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    f.wallet.pay(rent("r-1"), &finance()).await.unwrap();
    let held = f.wallet.pay(rent("r-2"), &finance()).await.unwrap().record().clone();
    f.advance_hours(2);
    let mut decision = owner_approves();
    decision.decided_at = f.clock.now() - chrono::Duration::hours(1);

    bank.answer(Answer::Hang);
    let pay = tokio::spawn({
        let (wallet, id) = (f.wallet.clone(), held.id.clone());
        async move { wallet.decide(&id, &decision).await }
    });
    while bank.calls() == 1 {
        tokio::task::yield_now().await;
    }
    for wallet in [f.wallet.clone(), beside(&f, &bank)] {
        assert_eq!(wallet.uncertain().await.unwrap(), [], "it has just started");
    }
    assert!(f.alarms.alarms().is_empty());
    bank.answer(Answer::Settle);
    assert_eq!(pay.await.unwrap().unwrap().state, PaymentState::Settled);
}

/// What the treasury does when it is asked to return a debit.
#[derive(Clone, Copy, PartialEq)]
enum Refund {
    Return,
    Refuse,
    Hang,
}

/// A provider that returns debits as told.
#[derive(Clone)]
struct Treasury {
    funds: InMemoryWalletProvider,
    refund: Arc<Mutex<Refund>>,
}

#[async_trait]
impl WalletProvider for Treasury {
    fn name(&self) -> &str {
        self.funds.name()
    }
    fn funding(&self) -> Funding {
        self.funds.funding()
    }
    fn currency(&self) -> &str {
        self.funds.currency()
    }
    async fn balance(&self) -> Result<u64> {
        self.funds.balance().await
    }
    async fn debit(&self, request: &DebitRequest) -> Result<Debit> {
        self.funds.debit(request).await
    }
    async fn void(&self, debit: &Debit) -> Result<()> {
        let refund = *self.refund.lock().unwrap();
        match refund {
            Refund::Return => self.funds.void(debit).await,
            Refund::Refuse => Err(failure(ErrorCategory::Unavailable, "treasury.closed")),
            Refund::Hang => std::future::pending().await,
        }
    }
    async fn statement(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<StatementEntry>> {
        self.funds.statement(from, to).await
    }
}

/// The debit of a payment that was not made is on record until the money is back, whether the
/// provider refuses the void or the process stops before it.
#[tokio::test]
async fn a_debit_that_is_not_returned_stays_on_record() {
    for refund in [Refund::Hang, Refund::Refuse] {
        let (f, bank) = wallet(RailFunding::Wallet, false);
        let treasury =
            Treasury { funds: f.provider.clone(), refund: Arc::new(Mutex::new(Refund::Return)) };
        let wallet = Wallet::builder(SITE, f.wallet.policy().clone(), Arc::new(treasury.clone()))
            .rail(Arc::new(bank.clone()))
            .store(Arc::new(f.store.clone()))
            .clock(Arc::new(f.clock.clone()))
            .build()
            .unwrap();
        bank.answer(Answer::TimeOut);
        wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
        let id = wallet.uncertain().await.unwrap()[0].id.clone();

        *treasury.refund.lock().unwrap() = refund;
        let owner = owner_approves();
        let resolve = wallet.resolve_uncertain(&id, UncertainOutcome::NotPaid, &owner);
        let _ = tokio::time::timeout(Duration::from_millis(50), resolve).await;
        let stored = wallet.payment(&id).await.unwrap().unwrap();
        assert_eq!((stored.state, stored.debit_outstanding), (PaymentState::Failed, true));

        // Reconciliation asks for the money again.
        f.advance_hours(24);
        let reconcile = || wallet.reconcile(at(2026, 9, 1, 0), at(2026, 10, 1, 0));
        *treasury.refund.lock().unwrap() = Refund::Refuse;
        assert_eq!(
            reconcile().await.unwrap().discrepancies,
            [Discrepancy::OutstandingDebit { payment_id: id.clone(), amount: 600 }]
        );
        *treasury.refund.lock().unwrap() = Refund::Return;
        assert_eq!(reconcile().await.unwrap().discrepancies, []);
        assert_eq!(f.provider.available(), 1_000_000, "the money is back");
        assert!(!wallet.payment(&id).await.unwrap().unwrap().debit_outstanding);
    }
}

/// How a store fails to record a settled payment.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    /// It stores nothing.
    Lost,
    /// It stores the payment and the answer is lost.
    Unanswered,
    /// It never answers.
    Stalled,
}

/// A store that fails to record a settled payment, once or every time.
struct Failing {
    store: InMemoryWalletStore,
    fault: Mutex<Option<Fault>>,
    once: bool,
}

#[async_trait]
impl WalletStore for Failing {
    async fn insert(&self, record: PaymentRecord) -> Result<(PaymentRecord, bool)> {
        self.store.insert(record).await
    }
    async fn update(&self, record: &PaymentRecord) -> Result<()> {
        self.store.update(record).await
    }
    async fn update_if(&self, record: &PaymentRecord, expected: PaymentState) -> Result<bool> {
        let fault = match record.state {
            PaymentState::Settled if self.once => self.fault.lock().unwrap().take(),
            PaymentState::Settled => *self.fault.lock().unwrap(),
            _ => None,
        };
        if fault == Some(Fault::Stalled) {
            std::future::pending::<()>().await;
        }
        if fault != Some(Fault::Lost) {
            let stored = self.store.update_if(record, expected).await?;
            if fault.is_none() {
                return Ok(stored);
            }
        }
        Err(failure(ErrorCategory::Unavailable, "store.down"))
    }
    async fn get(&self, wallet: &str, id: &str) -> Result<Option<PaymentRecord>> {
        self.store.get(wallet, id).await
    }
    async fn by_key(&self, wallet: &str, key: &str) -> Result<Option<PaymentRecord>> {
        self.store.by_key(wallet, key).await
    }
    async fn list(&self, query: &PaymentQuery) -> Result<Vec<PaymentRecord>> {
        self.store.list(query).await
    }
    async fn pause(&self, pause: CategoryPause) -> Result<()> {
        self.store.pause(pause).await
    }
    async fn resume(&self, wallet: &str, category: SpendCategory) -> Result<Option<CategoryPause>> {
        self.store.resume(wallet, category).await
    }
    async fn pauses(&self, wallet: &str) -> Result<Vec<CategoryPause>> {
        self.store.pauses(wallet).await
    }
}

/// A settled payment the store failed to record is recorded once the store answers, or settled by
/// the owner when the process stopped before that, and is spent once either way.
#[tokio::test]
async fn a_settled_payment_the_store_did_not_record_is_spent_once() {
    for (fault, restarts) in [(Fault::Lost, false), (Fault::Unanswered, false), (Fault::Lost, true)]
    {
        let (f, bank) = wallet(RailFunding::Wallet, false);
        let failing =
            Failing { store: f.store.clone(), fault: Mutex::new(Some(fault)), once: !restarts };
        let wallet = Wallet::builder(SITE, f.wallet.policy().clone(), Arc::new(f.provider.clone()))
            .rail(Arc::new(bank.clone()))
            .spend_ledger(f.ledger.clone() as Arc<dyn SpendLedger>)
            .store(Arc::new(failing))
            .clock(Arc::new(f.clock.clone()))
            .build()
            .unwrap();
        let paid = wallet.pay(rent("r-1"), &finance()).await;
        if restarts {
            // Another process finds the payment executing and asks the owner.
            f.advance_hours(1);
            let open = f.wallet.uncertain().await.unwrap();
            let outcome = UncertainOutcome::Paid { reference: "bank-1".to_string() };
            f.wallet.resolve_uncertain(&open[0].id, outcome, &owner_approves()).await.unwrap();
        } else {
            let paid = paid.expect("the bank said that it paid").record().clone();
            assert_eq!(paid.settlement.unwrap().reference, "bank-1");
            assert_eq!(wallet.uncertain().await.unwrap(), []);
        }
        let stored = f.wallet.payments(PaymentQuery::new(SITE)).await.unwrap();
        assert_eq!((stored.len(), stored[0].state), (1, PaymentState::Settled));
        let status = status(&f).await;
        assert_eq!((status.spent, status.remaining), (600, 400), "{fault:?} {restarts}");
    }
}

/// A merchant that issues the cart anew gives it another id, so only the owner can tell whether
/// it is the same purchase.
#[tokio::test]
async fn a_reissued_cart_waits_for_the_owner() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let cart = |key: &str, cart: &str| {
        PaymentRequest::new(key, SpendCategory::Other, Payee::new("shop"), 300, "USD")
            .with_rail_data(json!({ "cart": cart }))
    };
    bank.answer(Answer::TimeOut);
    f.wallet.pay(cart("r-1", "cart-1"), &finance()).await.unwrap_err();
    let first = f.wallet.uncertain().await.unwrap()[0].id.clone();

    bank.answer(Answer::Settle);
    let error = f.wallet.pay(cart("r-2", "cart-1"), &finance()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_UNCERTAIN_CODE, "the same cart is refused");
    let PaymentOutcome::Held(held) = f.wallet.pay(cart("r-3", "cart-2"), &finance()).await.unwrap()
    else {
        panic!("it may be the same purchase")
    };
    assert_eq!(bank.calls(), 1);
    let reason = held.hold.unwrap().to_string();
    assert!(reason.contains(&first), "the owner is told which payment it may repeat: {reason}");
    let decided = f.wallet.decide(&held.id, &owner_approves()).await.unwrap();
    assert_eq!((decided.state, bank.calls()), (PaymentState::Settled, 2));
}

/// An owner who approved a payment before another one became uncertain did not know of it.
#[tokio::test]
async fn an_approval_that_may_repeat_a_payment_is_asked_for_again() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let cart = |key: &str, cart: &str| rent(key).with_rail_data(json!({ "cart": cart }));
    f.wallet.pay(cart("r-1", "cart-1"), &finance()).await.unwrap();
    let held = f.wallet.pay(cart("r-2", "cart-2"), &finance()).await.unwrap().record().clone();
    assert!(held.hold.unwrap().to_string().contains("cap"));
    bank.answer(Answer::TimeOut);
    let mut moved = cart("r-3", "cart-3");
    moved.category = SpendCategory::Advertising;
    f.wallet.pay(moved, &finance()).await.unwrap_err();

    bank.answer(Answer::Settle);
    let approved_at = |at| ApprovalDecision { decided_at: at, ..owner_approves() };
    let early = approved_at(f.clock.now());
    f.advance_hours(1);
    // Sent twice, as from a page the owner clicks again.
    for _ in 0..2 {
        let error = f.wallet.decide(&held.id, &early).await.unwrap_err();
        assert_eq!((error.code, bank.calls()), (WALLET_PAYMENT_UNCERTAIN_CODE, 2));
    }
    let open = f.wallet.uncertain().await.unwrap();
    let waiting = f.wallet.held().await.unwrap();
    assert_eq!((waiting.len(), &waiting[0].decision), (1, &None));
    assert!(waiting[0].hold.as_ref().unwrap().to_string().contains(&open[0].id));
    let informed = approved_at(f.clock.now());
    let decided = f.wallet.decide(&held.id, &informed).await.unwrap();
    assert_eq!(decided.state, PaymentState::Settled);
}

/// The context of a `wallet_pay` or `wallet_status` call.
struct Call {
    id: &'static str,
    run_config: RunConfig,
    actions: Mutex<EventActions>,
    content: Content,
}

impl Call {
    fn new(id: &'static str) -> Arc<Self> {
        Self::with(id, RunConfig::default())
    }

    /// A call in a run that was given the approval `request` asked for.
    fn approved(id: &'static str, request: &ToolConfirmationRequest) -> Arc<Self> {
        let approval = ToolApproval::approve();
        Self::with(id, RunConfig::builder().tool_approval(request.fingerprint(), approval).build())
    }

    fn with(id: &'static str, run_config: RunConfig) -> Arc<Self> {
        Arc::new(Self { id, run_config, actions: Mutex::default(), content: Content::new("user") })
    }

    /// What the call asked the owner.
    fn request(&self) -> ToolConfirmationRequest {
        self.actions.lock().unwrap().tool_confirmation.clone().expect("it waits for the owner")
    }
}

#[async_trait]
impl ReadonlyContext for Call {
    fn invocation_id(&self) -> &str {
        "inv-1"
    }
    fn agent_name(&self) -> &str {
        "finance"
    }
    fn user_id(&self) -> &str {
        wallet_support::OWNER
    }
    fn app_name(&self) -> &str {
        SITE
    }
    fn session_id(&self) -> &str {
        "session-1"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &Content {
        &self.content
    }
}

#[async_trait]
impl CallbackContext for Call {
    fn artifacts(&self) -> Option<Arc<dyn Artifacts>> {
        None
    }
}

#[async_trait]
impl ToolContext for Call {
    fn function_call_id(&self) -> &str {
        self.id
    }
    fn actions(&self) -> EventActions {
        self.actions.lock().unwrap().clone()
    }
    fn set_actions(&self, actions: EventActions) {
        *self.actions.lock().unwrap() = actions;
    }
    async fn search_memory(&self, _query: &str) -> Result<Vec<MemoryEntry>> {
        Ok(Vec::new())
    }
    fn run_config(&self) -> Option<&RunConfig> {
        Some(&self.run_config)
    }
}

/// The arguments of a `wallet_pay` call for `cart`.
fn cart_args(category: &str, amount: u64, cart: &str) -> Value {
    json!({
        "category": category, "payee": { "id": "landlord" }, "amount": amount,
        "currency": "USD", "description": "rent", "railData": { "cart": cart }
    })
}

/// The agent reads which payments are uncertain, and an approver whose own amount turns out to
/// repeat one is not taken to have agreed to that.
#[tokio::test]
async fn the_wallet_tools_say_what_is_uncertain() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let pay = wallet_pay_tool(f.wallet.clone());
    let rent = |amount: u64, cart: &str| cart_args("other", amount, cart);
    bank.answer(Answer::TimeOut);
    pay.execute(Call::new("call-1"), rent(600, "cart-1")).await.unwrap_err();
    let open = f.wallet.uncertain().await.unwrap()[0].id.clone();

    let status = wallet_status_tool(f.wallet.clone()).execute(Call::new("call-2"), json!({})).await;
    assert_eq!(
        status.unwrap()["uncertain"],
        json!([{
            "paymentId": open, "category": "other", "payee": "landlord", "amount": 600,
            "reason": "the bank did not answer"
        }])
    );

    bank.answer(Answer::Settle);
    let over = Call::new("call-3");
    pay.execute(over.clone(), rent(2_000, "cart-2")).await.unwrap();
    let lowered = ToolApproval::approve().with_edited_args(rent(600, "cart-2"));
    let config = RunConfig::builder().tool_approval(over.request().fingerprint(), lowered).build();
    let answer = pay.execute(Call::with("call-3", config), rent(2_000, "cart-2")).await;
    let answer = answer.unwrap();
    assert_eq!(answer["status"], "held", "{answer}");
    assert!(answer["reason"].as_str().unwrap().contains(&open), "{answer}");
    assert_eq!(bank.calls(), 1);
}

fn bill(key: &str) -> PaymentRequest {
    // Four times 200 fits under the cap of 1,000, so the cap holds none of them.
    PaymentRequest::new(key, SpendCategory::Other, Payee::new("landlord"), 200, "USD")
}

/// Pays `bill("k-1")`, whose answer is lost, and settles it by the bank's statement.
async fn confirmed_by_statement(f: &Fixture, bank: &Bank) -> String {
    bank.answer(Answer::TimeOut);
    f.wallet.pay(bill("k-1"), &finance()).await.unwrap_err();
    bank.answer(Answer::Settle);
    let error = f.wallet.pay(bill("k-2"), &finance()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_UNCERTAIN_CODE);
    f.wallet.reconcile(at(2026, 9, 1, 0), at(2026, 10, 1, 0)).await.unwrap();
    assert_eq!(f.wallet.uncertain().await.unwrap(), []);
    f.wallet.payments(PaymentQuery::new(SITE)).await.unwrap()[0].id.clone()
}

/// The caller that was refused never learnt that the first payment was made, so it may ask again
/// for the same one.
#[tokio::test]
async fn a_payment_refused_as_uncertain_is_not_made_once_the_first_is_confirmed() {
    let (f, bank) = wallet(RailFunding::ProviderBilling, true);
    let first = confirmed_by_statement(&f, &bank).await;
    let again = f.wallet.pay(bill("k-2"), &finance()).await.unwrap();
    assert!(!again.is_settled(), "the owner is asked before it is paid again");
    assert!(again.record().hold.as_ref().unwrap().to_string().contains(&first));
    assert_eq!(bank.calls(), 1);

    // The agent can read that it was paid.
    let tool = wallet_status_tool(f.wallet.clone());
    let status = tool.execute(Call::new("call-1"), json!({})).await.unwrap();
    assert_eq!(
        status["confirmed"],
        json!([{
            "paymentId": first, "category": "other", "payee": "landlord", "amount": 200,
            "reason": "the bank did not answer"
        }])
    );
}

/// Every process over the journal knows it: one that saw the payment uncertain, one that did not
/// look meanwhile and one that starts later.
#[tokio::test]
async fn every_process_knows_that_a_payment_was_confirmed() {
    let (f, bank) = wallet(RailFunding::ProviderBilling, true);
    let (watching, idle) = (beside(&f, &bank), beside(&f, &bank));
    let water = PaymentRequest::new("w-1", SpendCategory::Other, Payee::new("water"), 10, "USD");
    assert!(idle.pay(water, &finance()).await.unwrap().is_settled());
    bank.answer(Answer::TimeOut);
    f.wallet.pay(bill("k-1"), &finance()).await.unwrap_err();
    bank.answer(Answer::Settle);
    // The statement gives the day of the payment, long before it is read.
    f.advance_hours(48);
    let error = watching.pay(bill("k-2"), &finance()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_UNCERTAIN_CODE);
    f.advance_hours(24 * 30);
    f.wallet.reconcile_due().await.unwrap();
    for (key, process) in [("w", &watching), ("i", &idle), ("s", &beside(&f, &bank))] {
        let again = process.pay(bill(key), &finance()).await.unwrap();
        assert!(again.is_held(), "{key} paid the bill again");
    }
    assert_eq!(bank.calls(), 2);
}

/// Whoever means a second payment gets it: after the owner's approval where only the owner can
/// tell, and without one from then on.
#[tokio::test]
async fn a_second_payment_goes_through_once_the_owner_approves_it() {
    let (f, bank) = wallet(RailFunding::ProviderBilling, true);
    let first = confirmed_by_statement(&f, &bank).await;
    // Another amount, payee or cart is another purchase.
    let mut others = [bill("o-1"), bill("o-2"), bill("o-3")];
    others[0].amount = 20;
    (others[1].amount, others[1].payee) = (30, Payee::new("plumber"));
    (others[2].amount, others[2].rail_data) = (20, Some(json!({ "cart": "cart-1" })));
    for other in others {
        assert!(f.wallet.pay(other, &finance()).await.unwrap().is_settled());
    }

    let held = f.wallet.pay(bill("k-2"), &finance()).await.unwrap().record().clone();
    let also_held = f.wallet.pay(bill("k-3"), &finance()).await.unwrap().record().clone();
    assert_eq!((also_held.state, bank.calls()), (PaymentState::Held, 4));
    // The owner refuses one and approves the other.
    let refuses = ApprovalDecision::reject(SubjectRef::human(wallet_support::OWNER), "twice");
    f.wallet.decide(&held.id, &refuses).await.unwrap();
    let paid = f.wallet.decide(&also_held.id, &owner_approves()).await.unwrap();
    assert_eq!((paid.state, bank.calls()), (PaymentState::Settled, 5));

    // That settles the question about the first one, for a restarted process too.
    f.advance_hours(24 * 21);
    for (key, process) in [("k-4", f.wallet.clone()), ("k-5", beside(&f, &bank))] {
        f.clock.advance(Duration::from_secs(60));
        let outcome = process.pay(bill(key), &finance()).await.unwrap();
        assert_eq!((outcome.is_settled(), &outcome.record().hold), (true, &None), "{key}");
    }
    let status = wallet_status_tool(f.wallet.clone());
    let status = status.execute(Call::new("call-1"), json!({})).await.unwrap();
    assert_eq!(status["confirmed"], json!([]), "{first} is answered");
}

/// The process that is asked second may have a clock that says it was asked after the first one
/// settled.
#[tokio::test]
async fn a_process_whose_clock_is_ahead_does_not_repeat_a_payment() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let ahead = ManualClock::new(f.clock.now() + chrono::Duration::seconds(2));
    let other = on_clock(&f, &bank, ahead.clone());
    assert!(f.wallet.pay(bill("a"), &finance()).await.unwrap().is_settled());
    let again = other.pay(bill("b"), &finance()).await;
    assert_eq!(bank.calls(), 1, "the same payment was made twice");
    assert_eq!(again.unwrap_err().code, WALLET_PAYMENT_IN_PROGRESS_CODE);
    // The refusal does not use up the key, and this process trusts its own clock.
    ahead.advance(Duration::from_secs(5));
    assert!(other.pay(bill("b"), &finance()).await.unwrap().is_settled());
    assert!(other.pay(bill("c"), &finance()).await.unwrap().is_settled());
}

/// Two purchases that met one outage do not stand in each other's way when the owner approves the
/// next one.
#[tokio::test]
async fn one_approval_covers_every_payment_it_may_repeat() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let cart = |key: &str, cart: &str| bill(key).with_rail_data(json!({ "cart": cart }));
    let caller = finance();
    bank.answer(Answer::Hang);
    let both = async {
        tokio::join!(
            f.wallet.pay(cart("r-1", "cart-1"), &caller),
            f.wallet.pay(cart("r-2", "cart-2"), &caller)
        )
    };
    assert!(tokio::time::timeout(Duration::from_millis(50), both).await.is_err());
    let open = f.wallet.uncertain().await.unwrap();
    assert_eq!((open.len(), bank.calls()), (2, 2));

    bank.answer(Answer::Settle);
    let [third, fourth] = [cart("r-3", "cart-3"), cart("r-4", "cart-4")];
    let third = f.wallet.pay(third, &caller).await.unwrap().record().clone();
    let fourth = f.wallet.pay(fourth, &caller).await.unwrap().record().clone();
    let reason = third.hold.unwrap().to_string();
    assert!(open.iter().all(|payment| reason.contains(&payment.id)), "{reason}");
    bank.answer(Answer::TimeOut);
    f.wallet.decide(&third.id, &owner_approves()).await.unwrap_err();
    assert_eq!(bank.calls(), 3, "one approval is enough");

    // A third one since: the owner is told of it, once.
    bank.answer(Answer::Settle);
    let error = f.wallet.decide(&fourth.id, &owner_approves()).await.unwrap_err();
    assert_eq!(error.code, WALLET_PAYMENT_UNCERTAIN_CODE);
    assert!(error.message.contains(&third.id), "{}", error.message);
    let decided = f.wallet.decide(&fourth.id, &owner_approves()).await.unwrap();
    assert_eq!((decided.state, bank.calls()), (PaymentState::Settled, 4));
}

/// An approval of the same arguments, given for the whole run before anything was uncertain, does
/// not say that the owner agrees to a repeat.
#[tokio::test]
async fn an_approval_given_before_does_not_answer_a_possible_repeat() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let pay = wallet_pay_tool(f.wallet.clone());
    let args = || cart_args("other", 600, "cart-2");
    assert!(f.wallet.pay(rent("r-1"), &finance()).await.unwrap().is_settled());
    // Over what is left of the cap.
    let first = Call::new("call-1");
    assert_eq!(pay.execute(first.clone(), args()).await.unwrap()["status"], "held");
    let early = first.request();
    assert_eq!(early.args, args());
    bank.answer(Answer::TimeOut);
    let moved = cart_args("advertising", 600, "cart-3");
    pay.execute(Call::new("call-2"), moved).await.unwrap_err();
    let open = f.wallet.uncertain().await.unwrap()[0].id.clone();
    bank.answer(Answer::Settle);

    // A new call, and the held one.
    for id in ["call-3", "call-1"] {
        let (call, before) = (Call::approved(id, &early), bank.calls());
        let answer = pay.execute(call.clone(), args()).await;
        assert_eq!(
            bank.calls(),
            before,
            "{id} was paid on an approval that knew nothing of {open}"
        );
        assert_eq!(answer.unwrap()["status"], "held");
        let mut asked = args();
        asked["mayRepeat"] = json!([open]);
        assert_eq!(call.request().args, asked, "the owner is told what it may repeat");

        let informed = Call::approved(id, &call.request());
        let answer = pay.execute(informed, args()).await.unwrap();
        assert_eq!((&answer["status"], bank.calls()), (&json!("settled"), before + 1));
    }
}

/// An agent that pays from a wallet, in one session.
struct FinanceAgent(Runner);

impl FinanceAgent {
    /// It makes `payments` one after the other. With `confirms`, the owner is asked about each
    /// before the wallet is.
    async fn new(
        wallet: &Wallet,
        confirms: bool,
        payments: impl IntoIterator<Item = Value>,
    ) -> Self {
        let mut script: Vec<ScriptedResponse> = payments
            .into_iter()
            .map(|args| ScriptedResponse::function_call(WALLET_PAY_TOOL, args))
            .collect();
        script.push(ScriptedResponse::text("Done."));
        let mut agent = LlmAgentBuilder::new("finance")
            .model(Arc::new(ScriptedLlm::new("scripted", script)))
            .tool(Arc::new(wallet_pay_tool(wallet.clone())))
            .tool_timeout(Duration::from_millis(100));
        if confirms {
            agent = agent.require_tool_confirmation(WALLET_PAY_TOOL);
        }
        let sessions = Arc::new(InMemorySessionService::new());
        let session = CreateRequest {
            app_name: SITE.to_string(),
            user_id: wallet_support::OWNER.to_string(),
            session_id: Some("session-1".to_string()),
            state: HashMap::new(),
        };
        sessions.create(session).await.unwrap();
        let runner = Runner::builder()
            .app_name(SITE)
            .agent(Arc::new(agent.build().unwrap()) as Arc<dyn Agent>)
            .session_service(sessions)
            .build()
            .unwrap();
        Self(runner)
    }

    /// Runs it with the decisions in `config`, and returns what it asks the owner.
    async fn run(&self, config: RunConfig) -> Vec<ToolConfirmationRequest> {
        let user = UserId::try_from(wallet_support::OWNER).unwrap();
        let session = SessionId::try_from("session-1").unwrap();
        let message = Content::new("user").with_text("Pay the rent.");
        let events = self.0.run_with_config(user, session, message, Some(config)).await.unwrap();
        events
            .filter_map(|event| async move { event.unwrap().actions.tool_confirmation })
            .collect()
            .await
    }

    /// Runs it until the owner has nothing to approve, and returns what they approved.
    async fn run_with_an_inbox(&self) -> Vec<Value> {
        let approvals = Arc::new(InMemoryApprovalStore::new());
        let scope = ApprovalScope::new(SITE, wallet_support::OWNER, "session-1");
        let mut approved = Vec::new();
        loop {
            self.run(RunConfig::builder().approval_store(approvals.clone()).build()).await;
            let pending = approvals.pending(&scope).await.unwrap();
            if pending.is_empty() {
                return approved;
            }
            for asked in pending {
                let approval = ToolApproval::approve();
                approvals.decide(&scope, &asked.fingerprint, approval).await.unwrap();
                approved.push(asked.request.args);
            }
            assert!(approved.len() < 5, "approvals do not bring the payment nearer: {approved:?}");
        }
    }
}

/// A decision that answers `request` by its call id: `bound` to what was asked, as over ACP, or for
/// the call as such, as over A2A.
fn approves(request: &ToolConfirmationRequest, bound: bool) -> RunConfig {
    let id = request.function_call_id.clone().unwrap();
    let decisions = HashMap::from([(id.clone(), ToolConfirmationDecision::Approve)]);
    let mut config = RunConfig::builder().tool_confirmation_decisions(decisions);
    if bound {
        let bindings = HashMap::from([(id, request.fingerprint())]);
        config = config.tool_confirmation_fingerprints(bindings);
    }
    config.build()
}

/// Leaves a payment of 600 to the landlord uncertain and returns its id.
async fn uncertain_rent(f: &Fixture, bank: &Bank) -> String {
    bank.answer(Answer::TimeOut);
    let first = rent("r-1").with_rail_data(json!({ "cart": "cart-1" }));
    f.wallet.pay(first, &finance()).await.unwrap_err();
    bank.answer(Answer::Settle);
    f.wallet.uncertain().await.unwrap()[0].id.clone()
}

/// The owner is asked about each payment before the call, and once more by the wallet when it may
/// repeat another one: each approval brings that one nearer, and the third makes it. One that is
/// over a limit is made on the first.
#[tokio::test]
async fn an_agents_held_payment_is_made_once_the_owner_has_approved_it() {
    for (amount, approvals) in [(600, 3), (2_000, 1)] {
        let (f, bank) = wallet(RailFunding::Wallet, false);
        let first = uncertain_rent(&f, &bank).await;
        let args = cart_args("other", amount, "cart-2");
        let agent = FinanceAgent::new(&f.wallet, true, [args.clone()]).await;
        let approved = agent.run_with_an_inbox().await;
        assert_eq!((approved.len(), bank.calls()), (approvals, 2), "{approved:?}");
        assert_eq!(approved[0], args);
        if approvals > 1 {
            assert_eq!(approved[1]["mayRepeat"], json!([first]), "the owner is told: {approved:?}");
        }
    }
}

/// An approval of the call itself, given by its id before the wallet knew that the payment may
/// repeat another, does not answer that. The next one does.
#[tokio::test]
async fn an_approval_by_call_id_does_not_answer_a_later_repeat() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let first = uncertain_rent(&f, &bank).await;
    let args = cart_args("other", 600, "cart-2");
    let agent = FinanceAgent::new(&f.wallet, true, [args.clone()]).await;
    let asked = agent.run(RunConfig::default()).await;
    assert_eq!(asked[0].args, args);

    let asked = agent.run(approves(&asked[0], false)).await;
    assert_eq!(bank.calls(), 1, "it was paid on an approval that knew nothing of {first}");
    assert_eq!(asked[0].args["mayRepeat"], json!([first]));
    assert!(agent.run(approves(&asked[0], false)).await.is_empty());
    assert_eq!(bank.calls(), 2);
}

/// The owner approved this amount to this payee, so a limit does not ask for it again.
#[tokio::test]
async fn an_approval_by_call_id_answers_a_limit() {
    for bound in [false, true] {
        let (f, bank) = wallet(RailFunding::Wallet, false);
        let args = cart_args("other", 2_000, "cart-1");
        let agent = FinanceAgent::new(&f.wallet, true, [args]).await;
        let asked = agent.run(RunConfig::default()).await;
        assert!(agent.run(approves(&asked[0], bound)).await.is_empty());
        assert_eq!(bank.calls(), 1, "bound: {bound}");
    }
}

/// An approver lowers a payment, and the lowered one may repeat another: the owner is asked about
/// that one, and it is made once they approve it.
#[tokio::test]
async fn an_edited_payment_that_may_repeat_another_reaches_the_owner() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let first = uncertain_rent(&f, &bank).await;
    let over = cart_args("other", 2_000, "cart-2");
    let agent = FinanceAgent::new(&f.wallet, false, [over]).await;
    let asked = agent.run(RunConfig::default()).await;
    let lowered = cart_args("other", 600, "cart-2");
    let approval = ToolApproval::approve().with_edited_args(lowered.clone());
    let config = RunConfig::builder().tool_approval(asked[0].fingerprint(), approval).build();
    let asked = agent.run(config).await;
    assert_eq!(asked.len(), 1, "nobody is asked about the payment that waits");
    assert_eq!((&asked[0].args["mayRepeat"], bank.calls()), (&json!([first]), 1));
    assert_eq!(asked[0].args["amount"], lowered["amount"]);

    let informed = ToolApproval::approve();
    let config = RunConfig::builder().tool_approval(asked[0].fingerprint(), informed).build();
    assert!(agent.run(config).await.is_empty());
    let paid = f.wallet.payments(PaymentQuery::new(SITE).state(PaymentState::Settled)).await;
    let paid: Vec<u64> = paid.unwrap().iter().map(|payment| payment.amount).collect();
    assert_eq!((paid, bank.calls()), (vec![600], 2));
    assert_eq!(f.wallet.held().await.unwrap(), []);
}

/// An audit trail that never answers when the first payment is recorded as made.
#[derive(Default)]
struct Stalling(AtomicUsize);

#[async_trait]
impl AuditRecorder for Stalling {
    fn digest(&self, value: &Value) -> String {
        adk_core::json_digest(value)
    }
    async fn record(&self, draft: AuditRecordDraft) -> Result<()> {
        if draft.outcome == Some(AuditRecordOutcome::Succeeded)
            && self.0.fetch_add(1, Ordering::SeqCst) == 0
        {
            std::future::pending::<()>().await;
        }
        Ok(())
    }
}

/// The rail has answered, and the call times out while the wallet stores or audits the outcome.
#[tokio::test]
async fn a_payment_whose_caller_gave_up_after_the_rail_answered_is_not_repeated() {
    for slow in ["store", "audit"] {
        let (f, bank) = wallet(RailFunding::Wallet, false);
        let fault = Mutex::new((slow == "store").then_some(Fault::Stalled));
        let mut builder =
            Wallet::builder(SITE, f.wallet.policy().clone(), Arc::new(f.provider.clone()))
                .rail(Arc::new(bank.clone()))
                .spend_ledger(f.ledger.clone() as Arc<dyn SpendLedger>)
                .store(Arc::new(Failing { store: f.store.clone(), fault, once: true }))
                .clock(Arc::new(f.clock.clone()));
        if slow == "audit" {
            builder = builder.audit(AuditTrail::new(Arc::new(Stalling::default())));
        }
        // The agent hears of a timeout and asks again in other words.
        let mut again = cart_args("other", 200, "cart-1");
        again["description"] = json!("the rent, once more");
        let payments = [cart_args("other", 200, "cart-1"), again];
        let agent = FinanceAgent::new(&builder.build().unwrap(), false, payments).await;
        let asked = agent.run(RunConfig::default()).await;
        assert_eq!(bank.calls(), 1, "the same payment was made twice with a slow {slow}");
        let stored = f.wallet.payments(PaymentQuery::new(SITE)).await.unwrap();
        assert_eq!(stored[0].state, PaymentState::Settled, "{slow}");
        assert_eq!(asked[0].args["mayRepeat"], json!([stored[0].id]), "{slow}");
        assert_eq!(status(&f).await.spent, 200, "{slow}");

        assert!(agent.run(approves(&asked[0], false)).await.is_empty());
        assert_eq!((bank.calls(), status(&f).await.spent), (2, 400), "{slow}");
    }
}

/// Another process looked at the journal after the payment had settled and before its caller gave
/// up.
#[tokio::test]
async fn every_process_knows_of_a_payment_whose_caller_gave_up() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let paying = Wallet::builder(SITE, f.wallet.policy().clone(), Arc::new(f.provider.clone()))
        .rail(Arc::new(bank.clone()))
        .spend_ledger(f.ledger.clone() as Arc<dyn SpendLedger>)
        .store(Arc::new(f.store.clone()))
        .audit(AuditTrail::new(Arc::new(Stalling::default())))
        .clock(Arc::new(f.clock.clone()))
        .build()
        .unwrap();
    let (watching, caller) = (beside(&f, &bank), finance());
    let mut pay = Box::pin(paying.pay(bill("k-1"), &caller));
    while bank.calls() == 0 {
        assert!(tokio::time::timeout(Duration::from_millis(5), &mut pay).await.is_err());
    }
    f.clock.advance(Duration::from_secs(60));
    let water = PaymentRequest::new("w-1", SpendCategory::Other, Payee::new("water"), 10, "USD");
    assert!(watching.pay(water, &caller).await.unwrap().is_settled());
    f.clock.advance(Duration::from_secs(60));
    drop(pay);
    // It is marked without another call on the wallet.
    tokio::time::sleep(Duration::from_millis(20)).await;
    for (key, process) in [("w", &watching), ("p", &paying), ("s", &beside(&f, &bank))] {
        let again = process.pay(bill(key), &caller).await.unwrap();
        assert!(again.is_held(), "{key} paid the bill again");
    }
    assert_eq!(bank.calls(), 2);
}

/// A caller that heard that it paid may pay again, though the journal took the outcome later.
#[tokio::test]
async fn a_caller_that_got_its_answer_is_not_held() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let fault = Mutex::new(Some(Fault::Lost));
    let wallet = Wallet::builder(SITE, f.wallet.policy().clone(), Arc::new(f.provider.clone()))
        .rail(Arc::new(bank.clone()))
        .spend_ledger(f.ledger.clone() as Arc<dyn SpendLedger>)
        .store(Arc::new(Failing { store: f.store.clone(), fault, once: true }))
        .clock(Arc::new(f.clock.clone()))
        .build()
        .unwrap();
    for key in ["k-1", "k-2", "k-3"] {
        assert!(wallet.pay(bill(key), &finance()).await.unwrap().is_settled(), "{key}");
        f.clock.advance(Duration::from_secs(1));
    }
    assert_eq!((bank.calls(), status(&f).await.spent), (3, 600));
}

/// Two instances buy the same metered call at one price. The refused one is told how long to wait.
/// That is enough once the other has paused for as long, and rail data of its own spares it the
/// wait.
#[tokio::test]
async fn a_refused_instance_is_told_how_long_to_wait() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let other = beside(&f, &bank);
    let metered =
        |key: &str| PaymentRequest::new(key, SpendCategory::Other, Payee::new("model"), 5, "USD");
    let mut next = 1;
    for second in 0..=20 {
        if second % 2 == 0 {
            let paid = f.wallet.pay(metered(&format!("a-{second}")), &finance()).await;
            assert!(paid.unwrap().is_settled());
        }
        if second == next {
            let error = other.pay(metered(&format!("b-{second}")), &finance()).await.unwrap_err();
            assert_eq!(error.code, WALLET_PAYMENT_IN_PROGRESS_CODE);
            assert!(!error.is_retryable(), "whether a second one is meant is the caller's to say");
            next += error.retry.retry_after().expect("it says how long to wait").as_secs();
        }
        f.clock.advance(Duration::from_secs(1));
    }
    assert_eq!((next, bank.calls()), (22, 11), "it waited as told and never had a turn");

    let own = metered("b-own").with_rail_data(json!({ "extra": { "nonce": "b-own" } }));
    assert!(other.pay(own, &finance()).await.unwrap().is_settled());
    f.clock.advance(Duration::from_secs(2));
    assert!(other.pay(metered("b-22"), &finance()).await.unwrap().is_settled());
}

/// The payee's id is text a model may write another way.
#[tokio::test]
async fn a_payees_id_in_other_letters_is_the_same_payee() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    bank.answer(Answer::TimeOut);
    f.wallet.pay(bill("k-1"), &finance()).await.unwrap_err();
    bank.answer(Answer::Settle);
    let mut again = bill("k-2");
    again.payee = Payee::new(" Landlord");
    let again = f.wallet.pay(again, &finance()).await;
    assert_eq!(bank.calls(), 1, "the same payment was made twice");
    assert_eq!(again.unwrap_err().code, WALLET_PAYMENT_UNCERTAIN_CODE);
}

/// A payment is settled as not paid long after the month it was asked for in, and the provider
/// does not return its debit.
#[tokio::test]
async fn an_old_debit_is_asked_for_and_reported_in_a_later_window() {
    let (f, bank) = wallet(RailFunding::Wallet, false);
    let treasury =
        Treasury { funds: f.provider.clone(), refund: Arc::new(Mutex::new(Refund::Refuse)) };
    let wallet = Wallet::builder(SITE, f.wallet.policy().clone(), Arc::new(treasury.clone()))
        .rail(Arc::new(bank.clone()))
        .store(Arc::new(f.store.clone()))
        .clock(Arc::new(f.clock.clone()))
        .build()
        .unwrap();
    bank.answer(Answer::TimeOut);
    wallet.pay(rent("r-1"), &finance()).await.unwrap_err();
    let id = wallet.uncertain().await.unwrap()[0].id.clone();
    f.advance_hours(24 * 60);
    wallet.resolve_uncertain(&id, UncertainOutcome::NotPaid, &owner_approves()).await.unwrap();

    let outstanding = Discrepancy::OutstandingDebit { payment_id: id, amount: 600 };
    assert_eq!(wallet.reconcile_due().await.unwrap().discrepancies, [outstanding]);
    *treasury.refund.lock().unwrap() = Refund::Return;
    assert_eq!(wallet.reconcile_due().await.unwrap().discrepancies, []);
    assert_eq!(f.provider.available(), 1_000_000, "the money is back");
}
