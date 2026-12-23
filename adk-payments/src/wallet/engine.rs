//! The wallet: payments under the owner's mandates, caps checked before execution
//! (spec 3.5 §7.14, D-10, A-I16).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex as SyncMutex, MutexGuard, PoisonError};

use adk_core::audit_log::{
    AuditActor, AuditDecision, AuditRecordDraft, AuditRecordKind, AuditRecordOutcome, AuditTrail,
};
use adk_core::principal::{AgentId, SubjectKind, SubjectRef};
use adk_core::{
    AdkError, ApprovalAction, ApprovalDecision, Clock, ErrorCategory, ErrorComponent,
    InMemorySpendLedger, ReadonlyContext, ReservationId, Result, SPEND_LIMIT_EXCEEDED_CODE,
    SpendKey, SpendLedger, SystemClock,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::anomaly::{WalletAlarm, WalletAlarmHook, WalletAlarmKind, judge};
use super::error::{
    WALLET_CATEGORY_PAUSED_CODE, WALLET_CURRENCY_MISMATCH_CODE, WALLET_INSUFFICIENT_FUNDS_CODE,
    WALLET_INVALID_AMOUNT_CODE, WALLET_INVALID_POLICY_CODE, WALLET_KEY_REUSED_CODE,
    WALLET_NO_MANDATE_CODE, WALLET_NOT_HELD_CODE, WALLET_NOT_UNCERTAIN_CODE,
    WALLET_PAYEE_OUTSIDE_MANDATE_CODE, WALLET_PAYMENT_FAILED_CODE, WALLET_PAYMENT_IN_PROGRESS_CODE,
    WALLET_PAYMENT_NOT_FOUND_CODE, WALLET_PAYMENT_REJECTED_CODE, WALLET_PAYMENT_UNCERTAIN_CODE,
    WALLET_RAIL_UNAVAILABLE_CODE, WALLET_UNSUPPORTED_DECISION_CODE, conflict, invalid, not_found,
    outcome_unknown, owner_required, refused,
};
use super::policy::{
    Mandate, Payee, PayeeRule, RailRef, SpendCategory, WalletPolicy, category_name, category_scope,
    owner_approved_scope, previous_window,
};
use super::provider::{DebitRequest, StatementEntry, StatementKind, WalletProvider};
use super::rail::{PaymentRail, RailFunding, RailPayment, RailSettlement};
use super::reconcile::{ReconciliationReport, Statements, compare};
use super::store::{
    CategoryPause, HoldReason, InMemoryWalletStore, OwnerDecisionRecord, PaymentQuery,
    PaymentRecord, PaymentState, WalletStore,
};
use super::use_based::PaymentChallenge;

/// How long a payment may stay [`PaymentState::Executing`] before the owner is asked what became
/// of it, unless [`WalletBuilder::interrupted_after`] says otherwise.
const INTERRUPTED_AFTER: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// How far the clocks of processes that share a journal may be apart, in seconds.
const CLOCK_MARGIN: i64 = 3;

/// How many days after a payment is confirmed as paid a restarted process still knows that its
/// caller never heard of it.
const CONFIRMED_DAYS: i64 = 31;

/// How many minutes after a payment settled its caller may give up on it, for a process that
/// already saw it as settled to look again.
const GIVES_UP_WITHIN: i64 = 15;

/// A payment the site asks the wallet to make (spec 3.5 §7.14).
///
/// `key` makes it exactly once: a repeated key returns the first payment's outcome, and a
/// repeated key with another payment is refused. Amounts are minor units.
///
/// # Example
///
/// ```
/// use adk_payments::wallet::{Payee, PaymentRequest, SpendCategory};
///
/// let renewal = PaymentRequest::new("renew-2026", SpendCategory::Domains, Payee::new("Registrar"), 1_500, "USD")
///     .with_description("example.com renewal");
/// assert_eq!(renewal.amount, 1_500);
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentRequest {
    /// The idempotency key.
    pub key: String,
    /// The category it is spent in.
    pub category: SpendCategory,
    /// Who receives it.
    pub payee: Payee,
    /// Amount in minor units of `currency`.
    pub amount: u64,
    /// ISO 4217 currency code; the wallet's.
    pub currency: String,
    /// What it is for.
    pub description: String,
    /// The rail's data: the AP2 cart mandate, the use-based challenge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rail_data: Option<Value>,
}

impl PaymentRequest {
    /// A payment of `amount` minor units of `currency` to `payee` in `category`.
    pub fn new(
        key: impl Into<String>,
        category: SpendCategory,
        payee: Payee,
        amount: u64,
        currency: &str,
    ) -> Self {
        Self {
            key: key.into(),
            category,
            payee,
            amount,
            currency: currency.to_ascii_uppercase(),
            description: String::new(),
            rail_data: None,
        }
    }

    /// Sets what it is for.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Sets the rail's data.
    #[must_use]
    pub fn with_rail_data(mut self, data: Value) -> Self {
        self.rail_data = Some(data);
        self
    }

    /// Digest of everything but the key.
    fn digest(&self) -> String {
        adk_core::json_digest(&json!({
            "category": self.category,
            "payee": self.payee,
            "amount": self.amount,
            "currency": self.currency.to_ascii_uppercase(),
            "description": self.description,
            "railData": self.rail_data,
        }))
    }
}

/// What the wallet did with a payment it accepted.
#[derive(Debug, Clone, PartialEq)]
pub enum PaymentOutcome {
    /// Paid within the mandate.
    Settled(PaymentRecord),
    /// Held for the owner: over the per-payment limit or the category cap.
    Held(PaymentRecord),
}

impl PaymentOutcome {
    /// The payment.
    pub fn record(&self) -> &PaymentRecord {
        match self {
            Self::Settled(record) | Self::Held(record) => record,
        }
    }

    /// Whether it settled.
    pub fn is_settled(&self) -> bool {
        matches!(self, Self::Settled(_))
    }

    /// Whether it is held for the owner.
    pub fn is_held(&self) -> bool {
        matches!(self, Self::Held(_))
    }
}

/// What became of an [uncertain](PaymentState::Uncertain) payment, as the person who checked
/// with the payee found it ([`Wallet::resolve_uncertain`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UncertainOutcome {
    /// The payee was paid, under the payee's or rail's `reference`.
    Paid {
        /// The reference the payment is known by.
        reference: String,
    },
    /// The payee was not paid, and will not be.
    NotPaid,
}

/// Who asks the wallet to pay: the agent, the run, the subject, the charter version
/// (spec 3.5 §9.3).
///
/// # Example
///
/// ```
/// use adk_payments::wallet::WalletCaller;
///
/// let finance = WalletCaller::agent("urn:adk:agent:site/finance").with_charter_version(3);
/// assert_eq!(finance.agent.as_deref(), Some("urn:adk:agent:site/finance"));
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WalletCaller {
    /// The paying agent, attributed in the spend ledger.
    pub agent: Option<String>,
    /// The actor audit records name.
    pub actor: AuditActor,
    /// The charter version the payment runs under.
    pub charter_version: Option<u32>,
}

impl WalletCaller {
    /// A caller that is the agent `id`.
    pub fn agent(id: impl Into<String>) -> Self {
        let id = id.into();
        let actor = AuditActor { agent: AgentId::new(id.clone()).ok(), ..AuditActor::default() };
        Self { agent: Some(id), actor, charter_version: None }
    }

    /// The agent running in `ctx`, its run and the subject it acts for.
    pub fn from_context(ctx: &dyn ReadonlyContext) -> Self {
        Self {
            agent: Some(ctx.acting_context().agent.id.to_string()),
            actor: AuditActor::for_context(ctx),
            charter_version: None,
        }
    }

    /// Records the charter version the payment runs under.
    #[must_use]
    pub fn with_charter_version(mut self, version: u32) -> Self {
        self.charter_version = Some(version);
        self
    }
}

/// Where a category stands this period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryStatus {
    /// The category.
    pub category: SpendCategory,
    /// The mandate's cap per period.
    pub cap_per_period: u64,
    /// The mandate's limit per payment.
    pub max_per_payment: u64,
    /// What the category spent this period, owner-approved payments included.
    pub spent: u64,
    /// What the site may still spend this period without the owner: the cap less what was
    /// spent and what [uncertain](PaymentState::Uncertain) payments hold.
    pub remaining: u64,
    /// The rail payments go through.
    pub rail: RailRef,
    /// The payees the site may pay.
    pub payees: Vec<PayeeRule>,
    /// Why the category is paused, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<String>,
}

/// Where a decision on a held payment came from.
enum DecisionSource {
    /// An owner through [`Wallet::decide`].
    Owner,
    /// The run's approval sources, through the governed path.
    GovernedPath,
}

impl DecisionSource {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::GovernedPath => "governed_path",
        }
    }
}

struct Inner {
    id: String,
    policy: WalletPolicy,
    provider: Arc<dyn WalletProvider>,
    rails: BTreeMap<RailRef, Arc<dyn PaymentRail>>,
    ledger: Arc<dyn SpendLedger>,
    store: Arc<dyn WalletStore>,
    alarms: Option<Arc<dyn WalletAlarmHook>>,
    audit: Option<AuditTrail>,
    owners: Vec<SubjectRef>,
    clock: Arc<dyn Clock>,
    interrupted_after: Duration,
    /// Serialises the cap check with the reservation; holds the reservation of each payment
    /// this process has open, by payment id.
    gate: Mutex<Open>,
    /// Apart from the gate, since a dropped future cannot wait for it.
    attempts: SyncMutex<Attempts>,
    /// Taken after the gate when both are held.
    confirmed: Mutex<Confirmed>,
}

impl Inner {
    fn attempts(&self) -> MutexGuard<'_, Attempts> {
        self.attempts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The payments this process is making, and those it stopped making before the journal had
/// their outcome.
#[derive(Default)]
struct Attempts {
    live: HashSet<String>,
    unrecorded: Vec<Unrecorded>,
    /// Those whose outcome it recorded in the last minute, by its own clock.
    made: HashMap<String, DateTime<Utc>>,
    /// Those the rail made and whose caller gave up before it heard so, until the journal says it.
    unheard: HashSet<String>,
}

/// The payments made without their caller hearing of it, because they had been uncertain or it
/// gave up, which nobody has been asked about since. The caller may ask again.
#[derive(Default)]
struct Confirmed {
    /// When the journal was last read and which payments were open then. Only those and later
    /// ones can have been confirmed since, so the settled payments are read once in full.
    read: Option<(DateTime<Utc>, HashSet<String>)>,
    payments: Vec<PaymentRecord>,
}

/// A payment whose outcome the journal does not have.
struct Unrecorded {
    id: String,
    /// The outcome, when this process knows it and the store did not take it.
    outcome: Option<(PaymentRecord, Landing)>,
}

/// A payment this process is making. When it is dropped before the journal has the outcome,
/// because the caller gave up or the store failed, the payment is left to
/// [`Wallet::record_unrecorded`].
struct Attempt {
    wallet: Wallet,
    /// `None` once the outcome is recorded.
    payment: Option<Unrecorded>,
    /// Whether to recover it at once rather than on the wallet's next call.
    recover: bool,
}

impl Attempt {
    fn start(wallet: &Wallet, id: &str) -> Self {
        wallet.inner.attempts().live.insert(id.to_string());
        let payment = Unrecorded { id: id.to_string(), outcome: None };
        Self { wallet: wallet.clone(), payment: Some(payment), recover: true }
    }

    fn recorded(&mut self) {
        if let Some(payment) = self.payment.take() {
            let now = self.wallet.inner.clock.now();
            let mut attempts = self.wallet.inner.attempts();
            attempts.live.remove(&payment.id);
            attempts.made.retain(|_, at| now - *at < Duration::minutes(1));
            attempts.made.insert(payment.id, now);
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let Some(payment) = self.payment.take() else { return };
        {
            let mut attempts = self.wallet.inner.attempts();
            attempts.live.remove(&payment.id);
            attempts.unrecorded.push(payment);
        }
        if self.recover {
            record_soon(&self.wallet);
        }
    }
}

/// A payment the rail has made, until its caller hears of it. When it is dropped before, because
/// the caller gave up, the payment is left to [`Wallet::record_unrecorded`] as well.
struct Unheard<'a> {
    wallet: &'a Wallet,
    /// `None` once the caller hears of it.
    payment: Option<String>,
}

impl Drop for Unheard<'_> {
    fn drop(&mut self) {
        let Some(id) = self.payment.take() else { return };
        self.wallet.inner.attempts().unheard.insert(id);
        record_soon(self.wallet);
    }
}

/// Runs [`Wallet::record_unrecorded`] without waiting for it. Outside a runtime, the wallet's next
/// call does.
fn record_soon(wallet: &Wallet) {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let wallet = wallet.clone();
        runtime.spawn(async move { wallet.record_unrecorded().await });
    }
}

/// The payments a process has open, by payment id.
#[derive(Default)]
struct Open(HashMap<String, Reserved>);

impl Open {
    /// What `category`'s autonomous payments hold while they are paid, in ledger units. An
    /// uncertain payment is counted from the journal instead, which every process reads.
    fn in_flight(&self, category: SpendCategory) -> u64 {
        self.0
            .values()
            .filter(|held| held.category == category && held.autonomous && !held.uncertain)
            .fold(0, |total, held| total.saturating_add(held.units))
    }
}

/// An owner-funded wallet the site pays from under mandates (spec 3.5 §7.14, D-10).
///
/// Every payment goes through [`pay`](Self::pay), which checks before any money moves:
///
/// | Check | Fails as |
/// |-------|----------|
/// | the category has a mandate | refused, `wallet.no_mandate` |
/// | the wallet's currency, an amount above zero | refused |
/// | a payee rule allows the payee | refused, `wallet.payee_outside_mandate` |
/// | the mandate's rail is held and its data describes the payment | refused |
/// | the same payment is not being made under another key | refused, `wallet.payment_in_progress` |
/// | nor [uncertain](PaymentState::Uncertain) | refused, `wallet.payment_uncertain`; [held](PaymentOutcome::Held) when only the rail data differs |
/// | nor made without its caller hearing of it, unless an owner has approved another since | [held](PaymentOutcome::Held) |
/// | the category is not paused | refused, `wallet.category_paused` |
/// | the amount is within `max_per_payment` | [held](PaymentOutcome::Held) |
/// | the category stays within `cap_per_period`, by the spend ledger | [held](PaymentOutcome::Held) |
/// | the anomaly rule | the category is paused, a P1 alarm raised, the payment refused |
///
/// Then it reserves in the spend ledger, debits the provider for a wallet-funded rail,
/// pays through the rail and commits the reservation; a failed rail voids the debit and
/// releases the reservation. A rail or provider that does not say whether the money moved, a
/// caller that gives up, or a process that stops while paying leaves the payment
/// [`PaymentState::Uncertain`]: it keeps its budget and its debit, the same payment is refused
/// under another key, and [`reconcile`](Self::reconcile) or
/// [`resolve_uncertain`](Self::resolve_uncertain) settles it.
/// Refusals carry `payment_policy_rejected` for the AWP edge.
///
/// The site cannot open accounts, add payment methods, change payees outside the mandate
/// or raise a cap (A-I16): the policy is read-only once built, neither
/// [`WalletProvider`] nor [`PaymentRail`] has such a method, and the only acts beyond the
/// mandate — approving a held payment, resuming a paused category — take a person's
/// [`ApprovalDecision`].
///
/// ```compile_fail
/// # fn raise(wallet: &adk_payments::wallet::Wallet) {
/// // The policy is shared read-only; there is no way to raise a cap through the wallet.
/// wallet.policy().categories.clear();
/// # }
/// ```
///
/// # Example
///
/// ```
/// use std::sync::Arc;
/// use adk_payments::wallet::{
///     InMemoryUseBasedScheme, InMemoryWalletProvider, Mandate, PayeeRule, PaymentChallenge,
///     RailRef, SpendCategory, UseBasedRail, Wallet, WalletCaller, WalletPolicy,
/// };
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> adk_core::Result<()> {
/// let policy = WalletPolicy::new("USD").with_mandate(
///     SpendCategory::Models,
///     Mandate::new(30_000, 500, RailRef::use_based())
///         .with_payee(PayeeRule::Domain("models.example".into())),
/// );
/// let wallet = Wallet::builder("site-1", policy, Arc::new(InMemoryWalletProvider::stored_value("treasury", "USD", 50_000)))
///     .rail(Arc::new(UseBasedRail::new(Arc::new(InMemoryUseBasedScheme::new()))))
///     .build()?;
///
/// let challenge = PaymentChallenge::new("https://api.models.example/v1/generate", "acct-models", 12, "USD");
/// let outcome = wallet
///     .pay_challenge("call-1", SpendCategory::Models, &challenge, &WalletCaller::agent("urn:adk:agent:site/growth"))
///     .await?;
/// assert!(outcome.is_settled());
/// assert!(outcome.record().use_based_proof().is_some());
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Wallet {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Wallet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wallet")
            .field("id", &self.inner.id)
            .field("provider", &self.inner.provider.name())
            .field("rails", &self.inner.rails.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Builds a [`Wallet`]: the owner's act, with the owner's policy, provider and rails.
pub struct WalletBuilder {
    id: String,
    policy: WalletPolicy,
    provider: Arc<dyn WalletProvider>,
    rails: Vec<Arc<dyn PaymentRail>>,
    ledger: Option<Arc<dyn SpendLedger>>,
    store: Option<Arc<dyn WalletStore>>,
    alarms: Option<Arc<dyn WalletAlarmHook>>,
    audit: Option<AuditTrail>,
    owners: Vec<SubjectRef>,
    clock: Arc<dyn Clock>,
    interrupted_after: std::time::Duration,
}

impl WalletBuilder {
    /// Adds a rail adapter.
    #[must_use]
    pub fn rail(mut self, rail: Arc<dyn PaymentRail>) -> Self {
        self.rails.push(rail);
        self
    }

    /// Reserves and records spend in `ledger`. Give it the policy's
    /// [`spend_limits`](WalletPolicy::spend_limits) so it refuses an over-cap reservation
    /// atomically across processes. Without one, the wallet uses an
    /// [`InMemorySpendLedger`] with those limits.
    #[must_use]
    pub fn spend_ledger(mut self, ledger: Arc<dyn SpendLedger>) -> Self {
        self.ledger = Some(ledger);
        self
    }

    /// Keeps the journal in `store`; an [`InMemoryWalletStore`] by default.
    #[must_use]
    pub fn store(mut self, store: Arc<dyn WalletStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// Raises alarms through `hook`.
    #[must_use]
    pub fn alarm_hook(mut self, hook: Arc<dyn WalletAlarmHook>) -> Self {
        self.alarms = Some(hook);
        self
    }

    /// Records `wallet.payment`, `wallet.held`, `wallet.anomaly` and `wallet.reconciled`
    /// in `trail` (spec 3.5 §9.3). In [`AuditFailureMode::Block`](adk_core::audit_log::AuditFailureMode::Block)
    /// a payment whose record cannot be written does not run.
    #[must_use]
    pub fn audit(mut self, trail: AuditTrail) -> Self {
        self.audit = Some(trail);
        self
    }

    /// Names a person who may decide held payments and resume categories. Without any,
    /// every person's decision is accepted; an agent's or a service's never is.
    #[must_use]
    pub fn owner(mut self, owner: SubjectRef) -> Self {
        self.owners.push(owner);
        self
    }

    /// Sets the clock for periods, days and timestamps.
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Sets how long a payment may be executing before the wallet takes the process paying it
    /// for stopped, makes the payment [uncertain](PaymentState::Uncertain) and raises the alarm:
    /// 15 minutes by default. Keep it above the longest a rail and the provider take to answer,
    /// or the owner is asked about payments that are still being made.
    ///
    /// It only sets how long the alarm waits: the same payment is refused under another key from
    /// the moment one starts. A payment whose caller gives up is uncertain at once, and one that
    /// finishes later still records its outcome.
    #[must_use]
    pub fn interrupted_after(mut self, after: std::time::Duration) -> Self {
        self.interrupted_after = after;
        self
    }

    /// Builds the wallet.
    ///
    /// # Errors
    ///
    /// Returns `wallet.invalid_policy` when the policy does not validate, the provider
    /// holds another currency, two rails share a name, or a mandate names a rail the wallet
    /// does not hold.
    pub fn build(self) -> Result<Wallet> {
        self.policy.validate()?;
        if !self.provider.currency().eq_ignore_ascii_case(&self.policy.currency) {
            return Err(invalid(
                WALLET_INVALID_POLICY_CODE,
                format!(
                    "the policy is in {} but {} holds {}",
                    self.policy.currency,
                    self.provider.name(),
                    self.provider.currency()
                ),
            ));
        }
        let mut rails = BTreeMap::new();
        for rail in self.rails {
            let name = rail.rail();
            if rails.insert(name.clone(), rail).is_some() {
                return Err(invalid(
                    WALLET_INVALID_POLICY_CODE,
                    format!("two rails are named {name}"),
                ));
            }
        }
        for (category, mandate) in &self.policy.categories {
            if !rails.contains_key(&mandate.rail) {
                return Err(invalid(
                    WALLET_INVALID_POLICY_CODE,
                    format!(
                        "the {} mandate pays through {}, which the wallet does not hold; add the rail",
                        category_name(*category),
                        mandate.rail
                    ),
                ));
            }
        }
        let ledger = match self.ledger {
            Some(ledger) => ledger,
            None => Arc::new(
                InMemorySpendLedger::new(self.policy.spend_limits(&self.id)?)
                    .with_clock(self.clock.clone()),
            ),
        };
        Ok(Wallet {
            inner: Arc::new(Inner {
                id: self.id,
                policy: self.policy,
                provider: self.provider,
                rails,
                ledger,
                store: self.store.unwrap_or_else(|| Arc::new(InMemoryWalletStore::new())),
                alarms: self.alarms,
                audit: self.audit,
                owners: self.owners,
                clock: self.clock,
                interrupted_after: Duration::from_std(self.interrupted_after)
                    .unwrap_or(Duration::MAX),
                gate: Mutex::default(),
                attempts: SyncMutex::default(),
                confirmed: Mutex::default(),
            }),
        })
    }
}

/// How a payment stops executing.
#[derive(Debug, Clone, Copy)]
enum Landing {
    /// Paid: the settled units are committed.
    Settled(u64),
    /// Not paid: the reservation is released.
    Released,
    /// Unknown: the reservation is kept.
    Uncertain,
}

/// The journal's payments that one asked for now may repeat.
struct Unsettled {
    executing: Vec<PaymentRecord>,
    uncertain: Vec<PaymentRecord>,
    /// Those that settled after the new one was asked for, as far as the clocks can tell.
    settled: Vec<PaymentRecord>,
    /// Those of [`Confirmed`].
    confirmed: Vec<PaymentRecord>,
}

/// Why a payment may repeat another.
enum Clash {
    /// It is the same payment, or cannot be told from one another process is making.
    Refused(AdkError),
    /// Only the owner can tell it from these payments.
    MayRepeat(Vec<PaymentRecord>),
}

/// A reservation the wallet took for a payment.
struct Reserved {
    category: SpendCategory,
    reservation: ReservationId,
    units: u64,
    /// Within the mandate, so counted in the category's in-flight total.
    autonomous: bool,
    /// The payment's outcome is unknown.
    uncertain: bool,
}

impl Wallet {
    /// Starts a wallet `id` (the site's id) under `policy`, funded through `provider`.
    pub fn builder(
        id: impl Into<String>,
        policy: WalletPolicy,
        provider: Arc<dyn WalletProvider>,
    ) -> WalletBuilder {
        WalletBuilder {
            id: id.into(),
            policy,
            provider,
            rails: Vec::new(),
            ledger: None,
            store: None,
            alarms: None,
            audit: None,
            owners: Vec::new(),
            clock: Arc::new(SystemClock),
            interrupted_after: INTERRUPTED_AFTER,
        }
    }

    /// The wallet's id.
    pub fn id(&self) -> &str {
        &self.inner.id
    }

    /// The owner's policy, read-only.
    pub fn policy(&self) -> &WalletPolicy {
        &self.inner.policy
    }

    /// The funds the provider reports available, in minor units.
    ///
    /// # Errors
    ///
    /// Returns the provider's error.
    pub async fn balance(&self) -> Result<u64> {
        self.inner.provider.balance().await
    }

    /// Pays `request` for `caller` if the mandate allows it, holds it for the owner when it
    /// is over a limit or cap, and refuses it otherwise. See [`Wallet`] for the checks.
    ///
    /// # Errors
    ///
    /// Returns a refusal (`wallet.*`, category `Forbidden`, with `awpError` set to
    /// `payment_policy_rejected`), `wallet.key_reused` for a reused key,
    /// `wallet.payment_in_progress` when this payment is being made, with this key or another,
    /// `wallet.payment_uncertain` when it may already have been made, the provider's or rail's
    /// error when the payment failed or its outcome is unknown, or `audit.record_failed` when a
    /// blocking audit trail cannot record it.
    pub async fn pay(
        &self,
        request: PaymentRequest,
        caller: &WalletCaller,
    ) -> Result<PaymentOutcome> {
        let inner = &self.inner;
        let asked_at = inner.clock.now();
        if request.key.trim().is_empty() {
            return Err(invalid(WALLET_INVALID_AMOUNT_CODE, "a payment needs an idempotency key"));
        }
        let digest = request.digest();
        if let Some(existing) = inner.store.by_key(&inner.id, &request.key).await?
            && existing.state != PaymentState::Executing
        {
            return replay(existing, &digest);
        }
        let mandate = inner.policy.mandate(request.category).cloned();
        let rail_ref = mandate.as_ref().map_or_else(|| RailRef::new("none"), |m| m.rail.clone());
        let mut record = self.proposed(&request, &digest, rail_ref, caller);
        let Some(mandate) = mandate else {
            let error = refused(
                WALLET_NO_MANDATE_CODE,
                format!(
                    "the owner gave no mandate for {} spending, so the site cannot pay in it",
                    category_name(request.category)
                ),
            );
            return Err(self.refuse(&record, caller, error).await);
        };
        let (rail, units) = match self.validate(&request, &mandate, &record) {
            Ok(checked) => checked,
            Err(error) => return Err(self.refuse(&record, caller, error).await),
        };

        self.recover_interrupted().await?;
        let mut gate = inner.gate.lock().await;
        if let Some(existing) = inner.store.by_key(&inner.id, &request.key).await? {
            return replay(existing, &digest);
        }
        let unsettled = self.unsettled(asked_at).await?;
        let may_repeat = match self.clash(&unsettled, &record) {
            Some(Clash::Refused(error)) => {
                drop(gate);
                return Err(self.refuse(&record, caller, error).await);
            }
            Some(Clash::MayRepeat(open)) => Some(may_repeat(&open, inner.clock.now())),
            None => None,
        };
        let mut uncertain = unsettled.uncertain;
        uncertain.retain(|open| open.category == request.category);
        if let Some(pause) = self.pause_of(request.category).await? {
            drop(gate);
            let error = refused(
                WALLET_CATEGORY_PAUSED_CODE,
                format!(
                    "{} spending is paused until the owner resumes it: {}",
                    category_name(request.category),
                    pause.reason
                ),
            );
            return Err(self.refuse(&record, caller, error).await);
        }
        if let Some(reason) = may_repeat {
            drop(gate);
            return self.hold(record, reason, caller).await;
        }
        if request.amount > mandate.max_per_payment {
            drop(gate);
            let reason = HoldReason::OverPaymentLimit {
                max_per_payment: mandate.max_per_payment,
                requested: request.amount,
            };
            return self.hold(record, reason, caller).await;
        }
        let in_flight = gate.in_flight(request.category);
        let spent_units = self
            .period_spend_units(request.category)
            .await?
            .saturating_add(in_flight)
            .saturating_add(self.held_units(&uncertain));
        let cap_units = inner.policy.to_ledger_units(mandate.cap_per_period).unwrap_or(u64::MAX);
        if spent_units.saturating_add(units) > cap_units {
            drop(gate);
            let reason = HoldReason::OverCategoryCap {
                cap: mandate.cap_per_period,
                spent: inner.policy.minor_from_ledger(spent_units),
                requested: request.amount,
            };
            return self.hold(record, reason, caller).await;
        }
        let today = inner.clock.now().date_naive();
        uncertain.retain(|open| !open.owner_approved() && open.created_at.date_naive() == today);
        let open = in_flight.saturating_add(self.held_units(&uncertain));
        if let Some(anomaly) = self.anomaly(request.category, request.amount, open).await? {
            drop(gate);
            let error =
                self.pause_for_anomaly(request.category, request.amount, anomaly, caller).await;
            return Err(self.refuse(&record, caller, error).await);
        }
        let reservation = match inner.ledger.reserve(&self.spend_key(&record), units).await {
            Ok(reservation) => reservation,
            Err(error) if error.code == SPEND_LIMIT_EXCEEDED_CODE => {
                drop(gate);
                let reason = HoldReason::OverCategoryCap {
                    cap: mandate.cap_per_period,
                    spent: inner.policy.minor_from_ledger(spent_units),
                    requested: request.amount,
                };
                return self.hold(record, reason, caller).await;
            }
            Err(error) => return Err(error),
        };
        record.state = PaymentState::Executing;
        let mut attempt = Attempt::start(self, &record.id);
        gate.0.insert(
            record.id.clone(),
            Reserved {
                category: request.category,
                reservation,
                units,
                autonomous: true,
                uncertain: false,
            },
        );
        match inner.store.insert(record.clone()).await {
            Ok((_, true)) => {}
            Ok((stored, false)) => {
                attempt.recorded();
                if let Some(held) = gate.0.remove(&record.id) {
                    let _ = inner.ledger.release(held.reservation).await;
                }
                return replay(stored, &digest);
            }
            Err(error) => {
                drop(gate);
                self.abandon(attempt, record, &error).await;
                return Err(error);
            }
        }
        let overtaken = self.overtaken(&record, asked_at).await;
        drop(gate);
        if let Some(error) = overtaken {
            self.abandon(attempt, record.clone(), &error).await;
            return Err(self.refuse(&record, caller, error).await);
        }

        if let Err(error) = self
            .audit("wallet.payment", &record, caller, Some(AuditDecision::Allowed), None, &[])
            .await
        {
            self.abandon(attempt, record, &error).await;
            return Err(error);
        }
        self.execute(attempt, record, rail, units, caller).await.map(PaymentOutcome::Settled)
    }

    /// Pays a use-based `challenge` from a metered resource in `category`
    /// (spec 3.5 §7.14): the challenge's payee and price go through [`pay`](Self::pay), and a
    /// settled payment carries the proof to retry the request with
    /// ([`PaymentRecord::use_based_proof`]).
    ///
    /// # Errors
    ///
    /// As [`pay`](Self::pay).
    pub async fn pay_challenge(
        &self,
        key: impl Into<String>,
        category: SpendCategory,
        challenge: &PaymentChallenge,
        caller: &WalletCaller,
    ) -> Result<PaymentOutcome> {
        let description = challenge
            .description
            .clone()
            .unwrap_or_else(|| format!("metered use of {}", challenge.resource));
        let request = PaymentRequest::new(
            key,
            category,
            challenge.payee(),
            challenge.amount,
            &challenge.currency,
        )
        .with_description(description)
        .with_rail_data(serde_json::to_value(challenge).unwrap_or(Value::Null));
        self.pay(request, caller).await
    }

    /// Decides a held payment by a person's `decision` (spec 3.5 §7.14, A-I16): an
    /// approval pays it beyond the mandate, as the owner's act; a rejection closes it.
    ///
    /// An approved payment is recorded in the category's owner-approved scope
    /// ([`owner_approved_scope`]) and counts toward the category's spend, so the site's own
    /// remaining budget for the period shrinks by it; the cap is unchanged.
    ///
    /// # Errors
    ///
    /// Returns `wallet.owner_decision_required` when the decision is not a person's or the
    /// person is not an owner, `wallet.payment_not_found`, `wallet.not_held`, an
    /// `InvalidInput` error for an edit or response, or the rail's error when the approved
    /// payment fails. An approval of a payment that is being made under another key returns
    /// `wallet.payment_in_progress`, and one of a payment that may already have been made
    /// `wallet.payment_uncertain`; the payment stays held.
    pub async fn decide(
        &self,
        payment_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<PaymentRecord> {
        self.check_owner(&decision.approver, decision.via_delegation.as_ref())?;
        let approved = match decision.kind {
            ApprovalAction::Approve => true,
            ApprovalAction::Reject => false,
            ApprovalAction::Edit | ApprovalAction::Respond => {
                return Err(invalid(
                    WALLET_UNSUPPORTED_DECISION_CODE,
                    "a held payment is approved or rejected; to pay a different amount, reject it and ask for a new payment",
                ));
            }
        };
        let record = OwnerDecisionRecord {
            decided_by: decision.approver.clone(),
            approved,
            source: DecisionSource::Owner.as_str().to_string(),
            message: decision.reason.clone(),
            decided_at: decision.decided_at,
        };
        let caller = WalletCaller {
            agent: None,
            actor: AuditActor::subject(decision.approver.clone()),
            charter_version: None,
        };
        self.settle_held(payment_id, record, &caller).await
    }

    /// Decides a held payment from a confirmation the run's approval sources gave on the
    /// governed path: the approval store, a fingerprint approval or the confirmation
    /// handler, which only people feed.
    pub(crate) async fn decide_governed(
        &self,
        payment_id: &str,
        approved: bool,
        subject: SubjectRef,
        message: Option<String>,
        caller: &WalletCaller,
    ) -> Result<PaymentRecord> {
        let record = OwnerDecisionRecord {
            decided_by: subject,
            approved,
            source: DecisionSource::GovernedPath.as_str().to_string(),
            message,
            decided_at: self.inner.clock.now(),
        };
        self.settle_held(payment_id, record, caller).await
    }

    async fn settle_held(
        &self,
        payment_id: &str,
        decision: OwnerDecisionRecord,
        caller: &WalletCaller,
    ) -> Result<PaymentRecord> {
        let inner = &self.inner;
        let asked_at = inner.clock.now();
        self.recover_interrupted().await?;
        let mut gate = inner.gate.lock().await;
        let mut record = inner.store.get(&inner.id, payment_id).await?.ok_or_else(|| {
            not_found(
                WALLET_PAYMENT_NOT_FOUND_CODE,
                format!("wallet {} has no payment {payment_id}", inner.id),
            )
        })?;
        if record.state != PaymentState::Held {
            return Err(conflict(
                WALLET_NOT_HELD_CODE,
                format!("payment {payment_id} is not held; it is {:?}", record.state),
            ));
        }
        let not_held = || {
            conflict(
                WALLET_NOT_HELD_CODE,
                format!("payment {payment_id} is not held; another decision settled it"),
            )
        };
        let (approved, decided_at) = (decision.approved, decision.decided_at);
        record.decision = Some(decision);
        if !approved {
            record.state = PaymentState::Rejected;
            // Another wallet instance over the store may decide the payment at the same
            // time: only the decision that moves it out of `Held` stands.
            if !inner.store.update_if(&record, PaymentState::Held).await? {
                return Err(not_held());
            }
            drop(gate);
            self.audit(
                "wallet.held",
                &record,
                caller,
                Some(AuditDecision::Rejected),
                Some(AuditRecordOutcome::NotRun),
                &[],
            )
            .await?;
            return Ok(record);
        }
        match self.clash(&self.unsettled(asked_at).await?, &record) {
            Some(Clash::Refused(error)) => return Err(error),
            Some(Clash::MayRepeat(open)) => {
                // The person deciding did not know, so they are asked again with this reason.
                record.decision = None;
                // A reason that names them all keeps its time, so an approval given since counts.
                if !record.hold.as_ref().is_some_and(|hold| hold.names(&open)) {
                    record.hold = Some(may_repeat(&open, inner.clock.now()));
                }
                let reason = record.hold.as_ref().map(ToString::to_string).unwrap_or_default();
                let error = conflict(
                    WALLET_PAYMENT_UNCERTAIN_CODE,
                    format!(
                        "payment {payment_id} waits for a decision that takes into account that \
                         {reason}"
                    ),
                );
                if !inner.store.update_if(&record, PaymentState::Held).await? {
                    return Err(not_held());
                }
                drop(gate);
                self.audit_hold(&record, caller).await?;
                return Err(error);
            }
            None => {}
        }
        // The payment starts now, however long ago it was approved, and `recover_interrupted`
        // counts from here. The audit record keeps when it was approved.
        if let Some(decision) = &mut record.decision {
            decision.decided_at = inner.clock.now();
        }
        let rail = self.rail_for(&record.rail)?;
        let units = inner.policy.to_ledger_units(record.amount).ok_or_else(|| {
            invalid(WALLET_INVALID_AMOUNT_CODE, "the amount does not fit the spend ledger")
        })?;
        let reservation = inner.ledger.reserve(&self.spend_key(&record), units).await?;
        record.state = PaymentState::Executing;
        let mut attempt = Attempt::start(self, &record.id);
        gate.0.insert(
            record.id.clone(),
            Reserved {
                category: record.category,
                reservation,
                units,
                autonomous: false,
                uncertain: false,
            },
        );
        let moved = inner.store.update_if(&record, PaymentState::Held).await;
        if !matches!(moved, Ok(true)) {
            // Another instance's decision moved it first, or the store failed; this one pays
            // nothing.
            attempt.recorded();
            if let Some(held) = gate.0.remove(&record.id) {
                let _ = inner.ledger.release(held.reservation).await;
            }
            return Err(moved.err().unwrap_or_else(not_held));
        }
        let overtaken = self.overtaken(&record, asked_at).await;
        drop(gate);
        if let Some(error) = overtaken {
            // Nothing was paid, so it waits for the owner again.
            record.state = PaymentState::Held;
            record.decision = None;
            self.finish(&mut attempt, &record, Landing::Released).await;
            return Err(error);
        }
        let approved = [("decidedAt", Value::String(decided_at.to_rfc3339()))];
        if let Err(error) = self
            .audit("wallet.held", &record, caller, Some(AuditDecision::Approved), None, &approved)
            .await
        {
            self.abandon(attempt, record, &error).await;
            return Err(error);
        }
        self.execute(attempt, record, rail, units, caller).await
    }

    /// The payments whose outcome is unknown, oldest first, once every payment a stopped
    /// process left executing for [`interrupted_after`](WalletBuilder::interrupted_after) is
    /// among them.
    ///
    /// # Errors
    ///
    /// Returns the store's error.
    pub async fn uncertain(&self) -> Result<Vec<PaymentRecord>> {
        self.recover_interrupted().await?;
        self.in_state(PaymentState::Uncertain).await
    }

    /// Settles an [uncertain](PaymentState::Uncertain) payment by what the person deciding
    /// found out from the payee or the rail.
    ///
    /// Paid, it is recorded as settled and spent, and the next payment of the same amount to the
    /// same payee with the same rail data is held for the owner, since the caller that never got
    /// an answer may ask again. Not paid, its debit is voided, its budget is freed and it is
    /// recorded as failed, after which the same payment can be asked for with a new key.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::ApprovalDecision;
    /// use adk_payments::wallet::{UncertainOutcome, Wallet};
    ///
    /// # async fn settle(wallet: &Wallet, owner: ApprovalDecision) -> adk_core::Result<()> {
    /// for payment in wallet.uncertain().await? {
    ///     // The payee's records show no payment under this id.
    ///     wallet.resolve_uncertain(&payment.id, UncertainOutcome::NotPaid, &owner).await?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns `wallet.owner_decision_required` when the decision is not an owner's,
    /// `wallet.payment_not_found`, `wallet.not_uncertain` when the payment has an outcome,
    /// `wallet.payment_in_progress` for one settled as not paid while this process still waits
    /// for the rail's answer, or the store's error.
    pub async fn resolve_uncertain(
        &self,
        payment_id: &str,
        outcome: UncertainOutcome,
        decision: &ApprovalDecision,
    ) -> Result<PaymentRecord> {
        self.check_owner(&decision.approver, decision.via_delegation.as_ref())?;
        let record = self.inner.store.get(&self.inner.id, payment_id).await?.ok_or_else(|| {
            not_found(
                WALLET_PAYMENT_NOT_FOUND_CODE,
                format!("wallet {} has no payment {payment_id}", self.inner.id),
            )
        })?;
        let caller = WalletCaller {
            agent: None,
            actor: AuditActor::subject(decision.approver.clone()),
            charter_version: None,
        };
        let settlement = match outcome {
            UncertainOutcome::Paid { reference } => Some(RailSettlement {
                reference,
                amount: record.amount,
                settled_at: self.inner.clock.now(),
                proof: None,
            }),
            UncertainOutcome::NotPaid if self.inner.attempts().live.contains(payment_id) => {
                return Err(conflict(
                    WALLET_PAYMENT_IN_PROGRESS_CODE,
                    format!(
                        "payment {payment_id} is still being made: the rail has not answered yet \
                         and may still pay it. Settle it once the call that makes it has ended"
                    ),
                ));
            }
            UncertainOutcome::NotPaid => None,
        };
        self.settle_uncertain(record, settlement, "owner", &caller).await
    }

    /// Lifts an anomaly pause by a person's `decision` (spec 3.5 §7.14). Returns whether the
    /// category was paused.
    ///
    /// # Errors
    ///
    /// Returns `wallet.owner_decision_required` when the decision is not an owner's, or the
    /// store's error.
    pub async fn resume_category(
        &self,
        category: SpendCategory,
        decision: &ApprovalDecision,
    ) -> Result<bool> {
        self.check_owner(&decision.approver, decision.via_delegation.as_ref())?;
        let Some(pause) = self.inner.store.resume(&self.inner.id, category).await? else {
            return Ok(false);
        };
        if let Some(trail) = &self.inner.audit {
            let draft = AuditRecordDraft::new(AuditRecordKind::Payment, "wallet.anomaly")
                .actor(AuditActor::subject(decision.approver.clone()))
                .decision(AuditDecision::Approved)
                .policy_ref("wallet_policy")
                .ext("wallet", Value::String(self.inner.id.clone()))
                .ext("category", Value::String(category_name(category)))
                .ext("resolution", Value::String("resumed".to_string()))
                .ext("pausedAt", Value::String(pause.paused_at.to_rfc3339()));
            trail.record(draft).await?;
        }
        Ok(true)
    }

    /// The payments held for the owner, oldest first.
    ///
    /// # Errors
    ///
    /// Returns the store's error.
    pub async fn held(&self) -> Result<Vec<PaymentRecord>> {
        self.in_state(PaymentState::Held).await
    }

    /// The payment `id`.
    ///
    /// # Errors
    ///
    /// Returns the store's error.
    pub async fn payment(&self, id: &str) -> Result<Option<PaymentRecord>> {
        self.inner.store.get(&self.inner.id, id).await
    }

    /// The payment asked for with `key`.
    pub(crate) async fn payment_by_key(&self, key: &str) -> Result<Option<PaymentRecord>> {
        self.inner.store.by_key(&self.inner.id, key).await
    }

    /// The payments `query` matches; its wallet is always this wallet's.
    ///
    /// # Errors
    ///
    /// Returns the store's error.
    pub async fn payments(&self, query: PaymentQuery) -> Result<Vec<PaymentRecord>> {
        let query = PaymentQuery { wallet: self.inner.id.clone(), ..query };
        self.inner.store.list(&query).await
    }

    /// Where each category with a mandate stands this period.
    ///
    /// # Errors
    ///
    /// Returns the ledger's or store's error.
    pub async fn status(&self) -> Result<Vec<CategoryStatus>> {
        let inner = &self.inner;
        let pauses = inner.store.pauses(&inner.id).await?;
        let uncertain = self.uncertain().await?;
        let mut statuses = Vec::new();
        for (category, mandate) in &inner.policy.categories {
            let spent = inner.policy.minor_from_ledger(self.period_spend_units(*category).await?);
            let held = uncertain
                .iter()
                .filter(|record| record.category == *category)
                .fold(0u64, |total, record| total.saturating_add(record.amount));
            statuses.push(CategoryStatus {
                category: *category,
                cap_per_period: mandate.cap_per_period,
                max_per_payment: mandate.max_per_payment,
                spent,
                remaining: mandate.cap_per_period.saturating_sub(spent).saturating_sub(held),
                rail: mandate.rail.clone(),
                payees: mandate.payees.clone(),
                paused: pauses
                    .iter()
                    .find(|pause| pause.category == *category)
                    .map(|pause| pause.reason.clone()),
            });
        }
        Ok(statuses)
    }

    /// What settled in `[from, to)`, in minor units: in `category`, or in every category.
    ///
    /// # Errors
    ///
    /// Returns the store's error.
    pub async fn spent_between(
        &self,
        category: Option<SpendCategory>,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<u64> {
        let mut query =
            PaymentQuery::new(&self.inner.id).state(PaymentState::Settled).between(from, to);
        query.category = category;
        let payments = self.inner.store.list(&query).await?;
        Ok(payments.iter().fold(0u64, |total, record| total.saturating_add(settled_amount(record))))
    }

    /// Reconciles `[from, to)` against the provider's statement and every rail that keeps
    /// its own (spec 3.5 §7.14), records `wallet.reconciled`, and raises a P2 alarm when
    /// they disagree.
    ///
    /// An [uncertain](PaymentState::Uncertain) payment its rail's own statement shows is settled
    /// first, at the amount shown. The provider's statement does not settle one: it shows the
    /// debit taken before the rail was asked to pay. One that stays uncertain is a discrepancy.
    /// The provider is asked again to return the debits of failed payments it still holds,
    /// whenever those were made, and the report lists the ones it does not return.
    ///
    /// # Errors
    ///
    /// Returns a provider's, rail's or store's error.
    pub async fn reconcile(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<ReconciliationReport> {
        let inner = &self.inner;
        // Of any window: a payment can be settled as not paid long after it was asked for.
        let mut outstanding = self.in_state(PaymentState::Failed).await?;
        outstanding.retain(|record| record.debit_outstanding);
        for record in &mut outstanding {
            if self.return_debit(record).await {
                inner.store.update_if(record, PaymentState::Failed).await?;
            }
        }
        let provider_source = format!("provider:{}", inner.provider.name());
        let mut by_source = BTreeMap::new();
        by_source.insert(provider_source.clone(), inner.provider.statement(from, to).await?);
        let mut billing = BTreeSet::new();
        for (name, rail) in &inner.rails {
            if let Some(entries) = rail.statement(from, to).await? {
                by_source.insert(name.to_string(), entries);
            }
            if rail.funding() == RailFunding::ProviderBilling {
                billing.insert(name.clone());
            }
        }
        for record in self.uncertain().await? {
            let Some(entries) = by_source.get(&record.rail.to_string()) else { continue };
            if let Some(settlement) = shown_paid(&record, entries) {
                let payment = record.id.clone();
                let settled = self
                    .settle_uncertain(
                        record,
                        Some(settlement),
                        "statement",
                        &WalletCaller::default(),
                    )
                    .await;
                match settled {
                    // Someone else settled it meanwhile.
                    Err(error) if error.code == WALLET_NOT_UNCERTAIN_CODE => {
                        tracing::debug!(payment.id = %payment, "the payment is already settled");
                    }
                    settled => {
                        settled?;
                    }
                }
            }
        }
        let window = PaymentQuery::new(&inner.id).between(from, to);
        let mut payments = inner.store.list(&window).await?;
        payments.extend(
            outstanding
                .into_iter()
                .filter(|record| record.debit_outstanding && !window.matches(record)),
        );
        let in_window: BTreeSet<&str> = payments.iter().map(|record| record.id.as_str()).collect();
        let mut known_elsewhere = BTreeSet::new();
        for entries in by_source.values() {
            for reference in entries.iter().filter_map(|entry| entry.reference.as_deref()) {
                if !in_window.contains(reference)
                    && let Some(record) = inner.store.get(&inner.id, reference).await?
                    && record.state == PaymentState::Settled
                {
                    known_elsewhere.insert(reference.to_string());
                }
            }
        }
        let statements = Statements { by_source };
        let report = compare(
            &inner.id,
            from,
            to,
            &payments,
            &statements,
            |record| {
                if billing.contains(&record.rail) {
                    record.rail.to_string()
                } else {
                    provider_source.clone()
                }
            },
            &known_elsewhere,
        );
        if let Some(trail) = &inner.audit {
            let draft = AuditRecordDraft::new(AuditRecordKind::Payment, "wallet.reconciled")
                .decision(AuditDecision::Allowed)
                .outcome(if report.is_clean() {
                    AuditRecordOutcome::Succeeded
                } else {
                    AuditRecordOutcome::Failed
                })
                .policy_ref("wallet_policy")
                .ext("wallet", Value::String(inner.id.clone()))
                .ext("from", Value::String(from.to_rfc3339()))
                .ext("to", Value::String(to.to_rfc3339()))
                .ext("payments", Value::from(report.payments))
                .ext("matched", Value::from(report.matched))
                .ext("discrepancies", Value::from(report.discrepancies.len()));
            trail.record(draft).await?;
        }
        if !report.is_clean() {
            self.raise(WalletAlarm {
                wallet: inner.id.clone(),
                kind: WalletAlarmKind::ReconciliationMismatch {
                    from,
                    to,
                    discrepancies: report.discrepancies.len(),
                },
                raised_at: inner.clock.now(),
            })
            .await;
        }
        Ok(report)
    }

    /// Reconciles the last full window of the policy's cadence: last month by default.
    ///
    /// # Errors
    ///
    /// As [`reconcile`](Self::reconcile).
    pub async fn reconcile_due(&self) -> Result<ReconciliationReport> {
        let (from, to) = previous_window(self.inner.policy.reconciliation, self.inner.clock.now());
        self.reconcile(from, to).await
    }

    // ----- internals -----

    fn proposed(
        &self,
        request: &PaymentRequest,
        digest: &str,
        rail: RailRef,
        caller: &WalletCaller,
    ) -> PaymentRecord {
        PaymentRecord {
            id: format!("wpay_{}", uuid::Uuid::new_v4().simple()),
            wallet: self.inner.id.clone(),
            key: request.key.clone(),
            request_digest: digest.to_string(),
            category: request.category,
            payee: request.payee.clone(),
            amount: request.amount,
            currency: request.currency.to_ascii_uppercase(),
            rail,
            description: request.description.clone(),
            rail_data: request.rail_data.clone(),
            state: PaymentState::Executing,
            hold: None,
            agent: caller.agent.clone(),
            decision: None,
            debit: None,
            debit_outstanding: false,
            settlement: None,
            error: None,
            created_at: self.inner.clock.now(),
            settled_at: None,
        }
    }

    /// The mandate's checks that need no state: currency, amount, payee, rail and its data.
    fn validate(
        &self,
        request: &PaymentRequest,
        mandate: &Mandate,
        record: &PaymentRecord,
    ) -> Result<(Arc<dyn PaymentRail>, u64)> {
        let policy = &self.inner.policy;
        if !request.currency.eq_ignore_ascii_case(&policy.currency) {
            return Err(refused(
                WALLET_CURRENCY_MISMATCH_CODE,
                format!("the wallet pays in {}, not {}", policy.currency, request.currency),
            ));
        }
        let units = match policy.to_ledger_units(request.amount) {
            Some(units) if request.amount > 0 => units,
            _ => {
                return Err(invalid(
                    WALLET_INVALID_AMOUNT_CODE,
                    format!("{} is not an amount the wallet can pay", request.amount),
                ));
            }
        };
        if !mandate.allows_payee(&request.payee) {
            return Err(refused(
                WALLET_PAYEE_OUTSIDE_MANDATE_CODE,
                format!(
                    "payee {} is outside the {} mandate; only the owner adds payees",
                    request.payee.id,
                    category_name(request.category)
                ),
            ));
        }
        let rail = self.rail_for(&mandate.rail)?;
        rail.check(&rail_payment(record))?;
        Ok((rail, units))
    }

    fn rail_for(&self, name: &RailRef) -> Result<Arc<dyn PaymentRail>> {
        self.inner.rails.get(name).cloned().ok_or_else(|| {
            refused(WALLET_RAIL_UNAVAILABLE_CODE, format!("the wallet holds no {name} rail"))
        })
    }

    /// Who `record`'s spend is attributed to in the ledger.
    fn spend_key(&self, record: &PaymentRecord) -> SpendKey {
        let scope = if record.owner_approved() { owner_approved_scope } else { category_scope };
        let key = SpendKey::org(scope(&self.inner.id, record.category))
            .with_vendor(record.payee.id.clone());
        match &record.agent {
            Some(agent) => key.with_agent(agent.clone()),
            None => key,
        }
    }

    /// The payments the journal has in `state`, oldest first.
    async fn in_state(&self, state: PaymentState) -> Result<Vec<PaymentRecord>> {
        self.inner.store.list(&PaymentQuery::new(&self.inner.id).state(state)).await
    }

    /// The payments that were open at any moment since `asked_at`, and the confirmed ones. They
    /// are read in the order a payment moves through the states, so one that moves meanwhile is
    /// not missed.
    async fn unsettled(&self, asked_at: DateTime<Utc>) -> Result<Unsettled> {
        let inner = &self.inner;
        let mut confirmed = inner.confirmed.lock().await;
        let now = inner.clock.now();
        let margin = Duration::seconds(CLOCK_MARGIN);
        // Taken first: one that leaves the set meanwhile is marked in the journal.
        let unheard = inner.attempts().unheard.clone();
        let executing = self.in_state(PaymentState::Executing).await?;
        let uncertain = self.in_state(PaymentState::Uncertain).await?;
        let open: HashSet<String> =
            executing.iter().chain(&uncertain).map(|payment| payment.id.clone()).collect();
        // `reconcile_due` confirms payments as old as the last full window.
        let (read_at, was_open) = confirmed.read.take().unwrap_or_else(|| {
            let days = Duration::days(CONFIRMED_DAYS);
            (previous_window(inner.policy.reconciliation, now - days).0, HashSet::new())
        });
        let since = PaymentQuery {
            from: Some(read_at.min(asked_at) - Duration::minutes(GIVES_UP_WITHIN)),
            ..PaymentQuery::new(&inner.id).state(PaymentState::Settled)
        };
        let mut settled = inner.store.list(&since).await?;
        // A payment that was open may have settled at any earlier time, by its rail's statement.
        for id in was_open.difference(&open) {
            if !settled.iter().any(|paid| paid.id == *id)
                && let Some(record) = inner.store.get(&inner.id, id).await?
                && record.state == PaymentState::Settled
            {
                settled.push(record);
            }
        }
        for paid in settled.iter_mut().filter(|paid| unheard.contains(&paid.id)) {
            *paid = confirmed_late(paid);
        }
        for paid in settled.iter().filter(|paid| paid.error.is_some()) {
            if !confirmed.payments.iter().any(|known| known.id == paid.id) {
                confirmed.payments.push(paid.clone());
            }
        }
        // The owner was asked about it, and the same payment was made as a second one.
        confirmed.payments.retain(|paid| {
            !settled.iter().any(|later| {
                later.owner_approved()
                    && later.rail_data == paid.rail_data
                    && later
                        .hold
                        .as_ref()
                        .is_some_and(|hold| hold.names(std::slice::from_ref(paid)))
            })
        });
        confirmed.read = Some((now, open));
        let attempts = inner.attempts();
        settled.retain(|paid| {
            // This process compares its own payments by one clock.
            let margin =
                if attempts.made.contains_key(&paid.id) { Duration::zero() } else { margin };
            paid.error.is_none() && paid.settled_at.is_some_and(|at| at > asked_at - margin)
        });
        drop(attempts);
        Ok(Unsettled { executing, uncertain, settled, confirmed: confirmed.payments.clone() })
    }

    /// The payments made without their caller hearing of it, of which the same payment is held for
    /// the owner.
    pub(crate) async fn confirmed(&self) -> Result<Vec<PaymentRecord>> {
        Ok(self.unsettled(self.inner.clock.now()).await?.confirmed)
    }

    /// The payment `asked` may repeat, if any (spec 3.5 §7.14): the same money to the same payee,
    /// and the same rail data unless only the owner can tell. The description and the category
    /// are left out, since an agent asking again may word or file it anew.
    fn clash(&self, unsettled: &Unsettled, asked: &PaymentRecord) -> Option<Clash> {
        // A model may write the payee's id itself.
        let payee = |payment: &PaymentRecord| payment.payee.id.trim().to_lowercase();
        let asked_payee = payee(asked);
        // A payment with the same key is replayed by `WalletStore::insert`.
        let same_money = |open: &&PaymentRecord| {
            open.id != asked.id
                && open.key != asked.key
                && payee(open) == asked_payee
                && open.amount == asked.amount
                && open.currency.eq_ignore_ascii_case(&asked.currency)
        };
        let same = |open: &&PaymentRecord| open.rail_data == asked.rail_data;
        let uncertain = || unsettled.uncertain.iter().filter(same_money);
        if let Some(open) = uncertain().find(same) {
            return Some(Clash::Refused(may_be_paid(open)));
        }
        {
            // Other rail data makes it another purchase while this process makes the first one,
            // whose outcome it will know. Another process may have stopped.
            let attempts = self.inner.attempts();
            let mut executing = unsettled.executing.iter().filter(same_money);
            if let Some(open) =
                executing.find(|open| same(open) || !attempts.live.contains(&open.id))
            {
                return Some(Clash::Refused(being_paid(open)));
            }
        }
        if let Some(paid) = unsettled.settled.iter().filter(same_money).find(same) {
            let mut error = conflict(
                WALLET_PAYMENT_IN_PROGRESS_CODE,
                format!(
                    "payment {} of {} to {} was being made when this one was asked for, or a \
                     moment before, and has settled; if a second one is meant, ask again in \
                     {CLOCK_MARGIN} seconds",
                    paid.id, paid.amount, paid.payee.id
                ),
            );
            // Not retryable: only the caller knows whether it means a second one.
            error.retry =
                error.retry.with_retry_after(std::time::Duration::from_secs(CLOCK_MARGIN as u64));
            return Some(Clash::Refused(error));
        }
        let confirmed = unsettled.confirmed.iter().filter(same_money).filter(same);
        let open: Vec<PaymentRecord> = uncertain().chain(confirmed).cloned().collect();
        // The owner who approved it knew which payments it may repeat.
        let approved = matches!(
            (&asked.hold, &asked.decision),
            (Some(hold @ HoldReason::MayRepeat { since, .. }), Some(decision))
                if hold.names(&open) && decision.decided_at >= *since
        );
        (!open.is_empty() && !approved).then_some(Clash::MayRepeat(open))
    }

    /// Why `record`, now executing in the journal, is not paid after all. Another process may have
    /// been asked for the same payment at the same moment: each looks again once its own is in the
    /// journal, so at least one sees the other and pays nothing.
    async fn overtaken(&self, record: &PaymentRecord, asked_at: DateTime<Utc>) -> Option<AdkError> {
        match self.unsettled(asked_at).await {
            Ok(unsettled) => self.clash(&unsettled, record).map(|clash| match clash {
                Clash::Refused(error) => error,
                Clash::MayRepeat(open) => conflict(
                    WALLET_PAYMENT_UNCERTAIN_CODE,
                    format!(
                        "it was not paid: {}. It needs the owner's approval",
                        may_repeat(&open, record.created_at)
                    ),
                ),
            }),
            Err(error) => Some(error),
        }
    }

    /// What `payments` hold of the budget, in ledger units.
    fn held_units(&self, payments: &[PaymentRecord]) -> u64 {
        payments.iter().fold(0, |total, record| {
            let units = self.inner.policy.to_ledger_units(record.amount).unwrap_or(u64::MAX);
            total.saturating_add(units)
        })
    }

    /// Finishes what earlier payments left open: records the outcomes the store did not take, and
    /// makes uncertain every payment that has been executing for longer than a rail takes, since
    /// the process paying it stopped and nobody knows how far it came.
    async fn recover_interrupted(&self) -> Result<()> {
        self.record_unrecorded().await;
        let now = self.inner.clock.now();
        for record in self.in_state(PaymentState::Executing).await? {
            if now - started_at(&record) >= self.inner.interrupted_after {
                self.give_up(&record.id).await?;
            }
        }
        Ok(())
    }

    /// Records the payments this process stopped making before the journal had their outcome, and
    /// marks those whose caller never heard that they were made. One the store still does not take
    /// is tried again on the wallet's next call.
    async fn record_unrecorded(&self) {
        let unrecorded = std::mem::take(&mut self.inner.attempts().unrecorded);
        // Together, so that none is lost when this future is dropped too.
        let attempts: Vec<Attempt> = unrecorded
            .into_iter()
            .map(|payment| Attempt { wallet: self.clone(), payment: Some(payment), recover: false })
            .collect();
        for mut attempt in attempts {
            let Some(Unrecorded { id, outcome }) = &attempt.payment else { continue };
            let recorded = match outcome {
                Some((record, landing)) => self.land(record, *landing).await.map(|_| ()),
                None => self.give_up(id).await,
            };
            match recorded {
                Ok(()) => attempt.recorded(),
                Err(error) => {
                    tracing::warn!(error = %error, payment.id = %id, "the outcome of a payment is still not recorded");
                }
            }
        }
        // Only now, since the outcome is stored as the rail gave it.
        let inner = &self.inner;
        let unheard = inner.attempts().unheard.clone();
        for id in unheard {
            let marked = match inner.store.get(&inner.id, &id).await {
                Ok(Some(paid)) if paid.state == PaymentState::Settled && paid.error.is_none() => {
                    inner.store.update_if(&confirmed_late(&paid), PaymentState::Settled).await
                }
                Ok(stored) => {
                    Ok(!stored.is_some_and(|payment| payment.state == PaymentState::Executing))
                }
                Err(error) => Err(error),
            };
            match marked {
                Ok(true) => {
                    inner.attempts().unheard.remove(&id);
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(error = %error, payment.id = %id, "a payment whose caller gave up is still not marked");
                }
            }
        }
    }

    /// Makes payment `id` uncertain when it is executing: it was interrupted, and the money may
    /// have moved. A payment the journal has in another state, or does not have, holds nothing.
    async fn give_up(&self, id: &str) -> Result<()> {
        let inner = &self.inner;
        let mut interrupted = None;
        let mut gate = inner.gate.lock().await;
        let mut stored = inner.store.get(&inner.id, id).await?;
        if let Some(record) = &mut stored
            && record.state == PaymentState::Executing
        {
            record.state = PaymentState::Uncertain;
            record.error = Some("the payment was interrupted while it was being made".to_string());
            if inner.store.update_if(record, PaymentState::Executing).await? {
                interrupted = Some(record.clone());
            } else {
                stored = inner.store.get(&inner.id, id).await?;
            }
        }
        if stored.is_some_and(|record| record.state == PaymentState::Uncertain) {
            if let Some(held) = gate.0.get_mut(id) {
                held.uncertain = true;
            }
        } else if let Some(held) = gate.0.remove(id) {
            let _ = inner.ledger.release(held.reservation).await;
        }
        drop(gate);
        // Outside the gate, since an alarm hook may read the wallet.
        if let Some(record) = interrupted {
            self.report_uncertain(&record, "interrupted", &WalletCaller::default()).await;
        }
        Ok(())
    }

    /// Records and raises that `record`'s outcome is unknown.
    async fn report_uncertain(&self, record: &PaymentRecord, why: &str, caller: &WalletCaller) {
        tracing::error!(wallet.id = %self.inner.id, payment.id = %record.id, reason = why, "a payment may or may not have been made");
        if let Err(error) = self
            .audit(
                "wallet.payment",
                record,
                caller,
                None,
                Some(AuditRecordOutcome::OutcomeUnknown),
                &[("error", Value::String(why.to_string()))],
            )
            .await
        {
            tracing::warn!(error = %error, "an uncertain payment could not be audited");
        }
        self.raise(WalletAlarm {
            wallet: self.inner.id.clone(),
            kind: WalletAlarmKind::UncertainPayment {
                payment_id: record.id.clone(),
                category: record.category,
                amount: record.amount,
            },
            raised_at: self.inner.clock.now(),
        })
        .await;
    }

    /// Gives an uncertain payment its outcome: paid as `settlement` says, or not paid.
    /// `source` is who said so, for the audit record.
    async fn settle_uncertain(
        &self,
        mut record: PaymentRecord,
        settlement: Option<RailSettlement>,
        source: &str,
        caller: &WalletCaller,
    ) -> Result<PaymentRecord> {
        let inner = &self.inner;
        let not_uncertain = |state: &str| {
            conflict(
                WALLET_NOT_UNCERTAIN_CODE,
                format!("payment {} is not uncertain; {state}", record.id),
            )
        };
        if record.state != PaymentState::Uncertain {
            return Err(not_uncertain(&format!("it is {:?}", record.state)));
        }
        let gone = not_uncertain("it was settled meanwhile");
        let mut gate = inner.gate.lock().await;
        let paid = settlement.is_some();
        match settlement {
            Some(settlement) => {
                // A statement may show the day only. `unsettled` relies on this order.
                record.settled_at = Some(settlement.settled_at.max(started_at(&record)));
                record.settlement = Some(settlement);
                record.state = PaymentState::Settled;
                record = confirmed_late(&record);
            }
            None => {
                record.state = PaymentState::Failed;
                // On record before the money is asked for, and until it is back.
                record.debit_outstanding = record.debit.is_some()
                    || self
                        .rail_for(&record.rail)
                        .is_ok_and(|rail| rail.funding() == RailFunding::Wallet);
            }
        }
        if !inner.store.update_if(&record, PaymentState::Uncertain).await? {
            return Err(gone);
        }
        let reservation = gate.0.remove(&record.id).map(|held| held.reservation);
        if paid {
            let units = inner.policy.to_ledger_units(settled_amount(&record)).unwrap_or(u64::MAX);
            self.commit(&record, reservation, units).await;
        } else if let Some(reservation) = reservation {
            let _ = inner.ledger.release(reservation).await;
        }
        drop(gate);
        if record.debit_outstanding {
            self.return_debit(&mut record).await;
            // The rail may have answered after all, and its answer stands.
            if !inner.store.update_if(&record, PaymentState::Failed).await? {
                return Err(gone);
            }
        }
        let outcome = if paid { AuditRecordOutcome::Succeeded } else { AuditRecordOutcome::Failed };
        self.audit(
            "wallet.payment",
            &record,
            caller,
            None,
            Some(outcome),
            &[("resolvedBy", Value::String(source.to_string()))],
        )
        .await?;
        Ok(record)
    }

    async fn pause_of(&self, category: SpendCategory) -> Result<Option<CategoryPause>> {
        let pauses = self.inner.store.pauses(&self.inner.id).await?;
        Ok(pauses.into_iter().find(|pause| pause.category == category))
    }

    /// Committed spend this period, autonomous and owner-approved, in ledger units.
    async fn period_spend_units(&self, category: SpendCategory) -> Result<u64> {
        let inner = &self.inner;
        let period = inner.policy.period;
        let own =
            inner.ledger.spent(&SpendKey::org(category_scope(&inner.id, category)), period).await?;
        let approved = inner
            .ledger
            .spent(&SpendKey::org(owner_approved_scope(&inner.id, category)), period)
            .await?;
        Ok(own.saturating_add(approved))
    }

    async fn anomaly(
        &self,
        category: SpendCategory,
        amount: u64,
        in_flight_units: u64,
    ) -> Result<Option<super::anomaly::Anomaly>> {
        let inner = &self.inner;
        let rule = &inner.policy.anomaly;
        let now = inner.clock.now();
        let today = now.date_naive();
        let window = i64::from(rule.trailing_days.max(rule.min_history_days));
        let since = super::policy::midnight(today - Duration::days(window));
        let query = PaymentQuery::new(&inner.id)
            .category(category)
            .state(PaymentState::Settled)
            .between(since, now + Duration::seconds(1));
        let mut daily: BTreeMap<NaiveDate, u64> = BTreeMap::new();
        for record in inner.store.list(&query).await? {
            if record.owner_approved() {
                continue;
            }
            let day = record.settled_at.unwrap_or(record.created_at).date_naive();
            *daily.entry(day).or_insert(0) += settled_amount(&record);
        }
        if in_flight_units > 0 {
            *daily.entry(today).or_insert(0) += inner.policy.minor_from_ledger(in_flight_units);
        }
        Ok(judge(rule, &daily, today, amount))
    }

    async fn pause_for_anomaly(
        &self,
        category: SpendCategory,
        requested: u64,
        anomaly: super::anomaly::Anomaly,
        caller: &WalletCaller,
    ) -> AdkError {
        let inner = &self.inner;
        let multiple = inner.policy.anomaly.multiple;
        let alarm = WalletAlarm {
            wallet: inner.id.clone(),
            kind: WalletAlarmKind::Anomaly {
                category,
                today: anomaly.today,
                requested,
                trailing_average: anomaly.trailing_average,
                multiple,
            },
            raised_at: inner.clock.now(),
        };
        let reason = alarm.summary();
        let paused = inner
            .store
            .pause(CategoryPause {
                wallet: inner.id.clone(),
                category,
                reason: reason.clone(),
                paused_at: alarm.raised_at,
            })
            .await;
        if let Err(error) = &paused {
            tracing::error!(error = %error, wallet.id = %inner.id, "the anomaly pause could not be stored");
        }
        tracing::warn!(wallet.id = %inner.id, category = %category_name(category), "spending anomaly; category paused");
        if let Some(trail) = &inner.audit {
            let draft = AuditRecordDraft::new(AuditRecordKind::Payment, "wallet.anomaly")
                .actor(caller.actor.clone())
                .decision(AuditDecision::Denied)
                .outcome(AuditRecordOutcome::NotRun)
                .policy_ref("wallet_policy")
                .ext("wallet", Value::String(inner.id.clone()))
                .ext("category", Value::String(category_name(category)))
                .ext("todayMinor", Value::from(anomaly.today))
                .ext("requestedMinor", Value::from(requested))
                .ext("trailingAverageMinor", json!(anomaly.trailing_average))
                .ext("multiple", json!(multiple));
            if let Err(error) = trail.record(draft).await {
                tracing::error!(error = %error, "the anomaly could not be audited");
            }
        }
        self.raise(alarm).await;
        refused(WALLET_CATEGORY_PAUSED_CODE, format!("{reason}; this payment was not made"))
    }

    async fn raise(&self, alarm: WalletAlarm) {
        let Some(hook) = &self.inner.alarms else {
            tracing::warn!(wallet.id = %self.inner.id, alarm = %alarm.summary(), "wallet alarm with no alarm hook");
            return;
        };
        if let Err(error) = hook.raise(&alarm).await {
            tracing::error!(error = %error, alarm = %alarm.summary(), "wallet alarm could not be raised");
        }
    }

    async fn hold(
        &self,
        mut record: PaymentRecord,
        reason: HoldReason,
        caller: &WalletCaller,
    ) -> Result<PaymentOutcome> {
        record.state = PaymentState::Held;
        record.hold = Some(reason);
        let (stored, inserted) = self.inner.store.insert(record.clone()).await?;
        if !inserted {
            return replay(stored, &record.request_digest);
        }
        tracing::info!(wallet.id = %self.inner.id, payment.id = %stored.id, "payment held for the owner");
        self.audit_hold(&stored, caller).await?;
        Ok(PaymentOutcome::Held(stored))
    }

    async fn audit_hold(&self, record: &PaymentRecord, caller: &WalletCaller) -> Result<()> {
        let reason = record.hold.as_ref().map(ToString::to_string).unwrap_or_default();
        self.audit(
            "wallet.held",
            record,
            caller,
            Some(AuditDecision::ApprovalRequired),
            Some(AuditRecordOutcome::NotRun),
            &[("holdReason", Value::String(reason))],
        )
        .await
    }

    async fn refuse(
        &self,
        record: &PaymentRecord,
        caller: &WalletCaller,
        error: AdkError,
    ) -> AdkError {
        tracing::info!(wallet.id = %self.inner.id, code = %error.code, "payment refused");
        let reason = Value::String(error.code.to_string());
        if let Err(audit_error) = self
            .audit(
                "wallet.payment",
                record,
                caller,
                Some(AuditDecision::Denied),
                Some(AuditRecordOutcome::NotRun),
                &[("refusal", reason)],
            )
            .await
        {
            tracing::warn!(error = %audit_error, "a refused payment could not be audited");
        }
        error
    }

    /// Gives up a reserved payment before any money moved.
    async fn abandon(&self, mut attempt: Attempt, mut record: PaymentRecord, error: &AdkError) {
        record.state = PaymentState::Failed;
        record.error = Some(error.message.clone());
        self.finish(&mut attempt, &record, Landing::Released).await;
    }

    /// Records the outcome of `attempt`, now or, when the store fails, once it answers. Returns
    /// `false` when the journal already has another one.
    async fn finish(
        &self,
        attempt: &mut Attempt,
        record: &PaymentRecord,
        landing: Landing,
    ) -> bool {
        if let Some(payment) = &mut attempt.payment {
            payment.outcome = Some((record.clone(), landing));
        }
        match self.land(record, landing).await {
            Ok(taken) => {
                attempt.recorded();
                taken
            }
            Err(error) => {
                tracing::error!(error = %error, payment.id = %record.id, state = ?record.state, "the outcome of a payment could not be recorded");
                true
            }
        }
    }

    /// Records how a payment stopped executing, taking it out of the category's in-flight total
    /// in one step under the gate with its outcome in the spend ledger and in the journal (spec
    /// 3.5 §7.14): a payment checking the cap or the anomaly rule meanwhile sees it either in
    /// flight or recorded, never in both and never in neither, so in-cap payments are not held
    /// for spend counted twice. While the store fails, the payment stays in flight. Returns
    /// whether the journal took `record`: a payment that ran for so long that it was marked
    /// uncertain may have been settled by then.
    async fn land(&self, record: &PaymentRecord, landing: Landing) -> Result<bool> {
        let inner = &self.inner;
        let mut gate = inner.gate.lock().await;
        let mut taken = match self.close(record).await {
            // It was given up before the journal had it.
            Err(error)
                if matches!(landing, Landing::Released)
                    && error.code == WALLET_PAYMENT_NOT_FOUND_CODE =>
            {
                false
            }
            closed => closed?,
        };
        if matches!(landing, Landing::Uncertain) && taken {
            if let Some(held) = gate.0.get_mut(&record.id) {
                held.uncertain = true;
            }
            return Ok(true);
        }
        if let Landing::Settled(units) = landing {
            if !taken && let Some(stored) = inner.store.get(&inner.id, &record.id).await? {
                if stored.state != PaymentState::Settled {
                    // It was settled as not paid; the rail knows better.
                    tracing::error!(payment.id = %record.id, "a payment settled as not paid was paid");
                    inner.store.update(&confirmed_late(record)).await?;
                    taken = true;
                } else {
                    // An earlier try was stored though the store reported a failure.
                    let ours = stored == *record || stored == confirmed_late(record);
                    taken = ours && gate.0.contains_key(&record.id);
                }
            }
            if taken {
                // Taken out of the gate last: a caller that gives up here leaves it for the
                // next try.
                let reservation = gate.0.get(&record.id).map(|held| held.reservation.clone());
                self.commit(record, reservation, units).await;
                gate.0.remove(&record.id);
                return Ok(true);
            }
        }
        if let Some(held) = gate.0.remove(&record.id) {
            let _ = inner.ledger.release(held.reservation).await;
        }
        Ok(taken)
    }

    /// Stores `record`'s outcome while its payment has none; `false` when it already has one.
    async fn close(&self, record: &PaymentRecord) -> Result<bool> {
        let store = &self.inner.store;
        Ok(store.update_if(record, PaymentState::Executing).await?
            || store.update_if(&confirmed_late(record), PaymentState::Uncertain).await?)
    }

    /// Records `units` as spent on `record`, against its reservation while this process still
    /// has it.
    async fn commit(&self, record: &PaymentRecord, reservation: Option<ReservationId>, units: u64) {
        let ledger = &self.inner.ledger;
        let committed = match reservation {
            Some(reservation) => ledger.commit(reservation, units).await,
            None => ledger.commit_unreserved(&self.spend_key(record), units).await,
        };
        if let Err(error) = committed {
            tracing::error!(error = %error, payment.id = %record.id, "settled spend could not be committed");
        }
    }

    async fn execute(
        &self,
        mut attempt: Attempt,
        mut record: PaymentRecord,
        rail: Arc<dyn PaymentRail>,
        units: u64,
        caller: &WalletCaller,
    ) -> Result<PaymentRecord> {
        let inner = &self.inner;
        if rail.funding() == RailFunding::Wallet {
            match inner.provider.debit(&debit_request(&record)).await {
                Ok(debit) => record.debit = Some(debit),
                Err(error) => {
                    self.not_settled(&mut attempt, record, &error, caller).await;
                    return Err(error);
                }
            }
        }
        match rail.execute(&rail_payment(&record)).await {
            Ok(settlement) => {
                let mut unheard = Unheard { wallet: self, payment: Some(record.id.clone()) };
                let units = inner.policy.to_ledger_units(settlement.amount).unwrap_or(units);
                if settlement.amount != record.amount {
                    tracing::warn!(payment.id = %record.id, requested = record.amount, settled = settlement.amount, "rail settled another amount");
                }
                record.state = PaymentState::Settled;
                record.settlement = Some(settlement);
                record.settled_at = Some(inner.clock.now());
                self.finish(&mut attempt, &record, Landing::Settled(units)).await;
                tracing::info!(wallet.id = %inner.id, payment.id = %record.id, "payment settled");
                if let Err(error) = self
                    .audit(
                        "wallet.payment",
                        &record,
                        caller,
                        None,
                        Some(AuditRecordOutcome::Succeeded),
                        &[],
                    )
                    .await
                {
                    tracing::error!(error = %error, "a settled payment could not be audited");
                }
                unheard.payment = None;
                Ok(record)
            }
            Err(error) => {
                self.not_settled(&mut attempt, record, &error, caller).await;
                Err(error)
            }
        }
    }

    /// Records a payment whose rail or provider returned `error`. When it says nothing was
    /// paid, the debit is voided and the reservation released; when the money may have moved,
    /// both are kept and the payment is uncertain.
    async fn not_settled(
        &self,
        attempt: &mut Attempt,
        mut record: PaymentRecord,
        error: &AdkError,
        caller: &WalletCaller,
    ) {
        record.error = Some(error.message.clone());
        if outcome_unknown(error) {
            record.state = PaymentState::Uncertain;
            if self.finish(attempt, &record, Landing::Uncertain).await {
                self.report_uncertain(&record, error.code, caller).await;
            }
            return;
        }
        if record.debit.is_some() {
            self.return_debit(&mut record).await;
        }
        record.state = PaymentState::Failed;
        self.finish(attempt, &record, Landing::Released).await;
        if let Err(audit_error) = self
            .audit(
                "wallet.payment",
                &record,
                caller,
                None,
                Some(AuditRecordOutcome::Failed),
                &[("error", Value::String(error.code.to_string()))],
            )
            .await
        {
            tracing::warn!(error = %audit_error, "a failed payment could not be audited");
        }
    }

    /// Asks the provider for the debit of a payment that was not made, and records whether it is
    /// still outstanding. Returns whether the money is back.
    async fn return_debit(&self, record: &mut PaymentRecord) -> bool {
        let provider = &self.inner.provider;
        let debit = match &record.debit {
            Some(debit) => Ok(debit.clone()),
            // It was never recorded. Asking again under the same reference returns the one there
            // is, or makes it, and the void returns the money either way.
            None => provider.debit(&debit_request(record)).await,
        };
        let returned = match debit {
            Ok(debit) => {
                let returned = provider.void(&debit).await;
                record.debit = Some(debit);
                returned
            }
            // The one there is would have been returned, so there is none.
            Err(error) if error.code == WALLET_INSUFFICIENT_FUNDS_CODE => Ok(()),
            Err(error) => Err(error),
        };
        record.debit_outstanding = returned.is_err();
        if let Err(error) = returned {
            tracing::error!(error = %error, payment.id = %record.id, "a failed payment's debit is not returned");
            return false;
        }
        true
    }

    fn check_owner(&self, approver: &SubjectRef, via: Option<&SubjectRef>) -> Result<()> {
        let is_person = |subject: &SubjectRef| {
            subject.kind == SubjectKind::Human
                && !subject.id.trim().is_empty()
                && !subject.id.starts_with("urn:adk:agent:")
        };
        if !is_person(approver) {
            return Err(owner_required(format!(
                "{} is not a person: only an owner decides held payments and resumes spending (A-I16)",
                approver.id
            )));
        }
        let owners = &self.inner.owners;
        if !owners.is_empty()
            && !owners.contains(approver)
            && !via.is_some_and(|delegator| owners.contains(delegator))
        {
            return Err(owner_required(format!(
                "{} is not an owner of wallet {}",
                approver.id, self.inner.id
            )));
        }
        Ok(())
    }

    async fn audit(
        &self,
        action: &'static str,
        record: &PaymentRecord,
        caller: &WalletCaller,
        decision: Option<AuditDecision>,
        outcome: Option<AuditRecordOutcome>,
        extra: &[(&str, Value)],
    ) -> Result<()> {
        let Some(trail) = &self.inner.audit else {
            return Ok(());
        };
        let mut draft = AuditRecordDraft::new(AuditRecordKind::Payment, action)
            .actor(caller.actor.clone())
            .args_digest(record.request_digest.clone())
            .policy_ref("wallet_policy")
            .ext("wallet", Value::String(self.inner.id.clone()))
            .ext("paymentId", Value::String(record.id.clone()))
            .ext("category", Value::String(category_name(record.category)))
            .ext("payee", Value::String(record.payee.id.clone()))
            .ext("amountMinor", Value::from(record.amount))
            .ext("currency", Value::String(record.currency.clone()))
            .ext("rail", Value::String(record.rail.to_string()));
        if let Some(version) = caller.charter_version {
            draft = draft.ext("charterVersion", Value::from(version));
        }
        if record.owner_approved() {
            draft = draft.ext("ownerApproved", Value::Bool(true));
        }
        for (key, value) in extra {
            draft = draft.ext(*key, value.clone());
        }
        if let Some(decision) = decision {
            draft = draft.decision(decision);
        }
        if let Some(outcome) = outcome {
            draft = draft.outcome(outcome);
        }
        trail.record(draft).await
    }
}

/// When `record` started executing: a held payment does when it is approved.
fn started_at(record: &PaymentRecord) -> DateTime<Utc> {
    record
        .decision
        .as_ref()
        .map_or(record.created_at, |decision| decision.decided_at.max(record.created_at))
}

/// `record` as the journal keeps it once it leaves [`PaymentState::Uncertain`], or once its caller
/// gave up: a paid one says why its caller may ask again, which marks it for [`Confirmed`].
fn confirmed_late(record: &PaymentRecord) -> PaymentRecord {
    let mut record = record.clone();
    if record.state == PaymentState::Settled {
        let late = || "its caller may not have heard that it was made".to_string();
        record.error.get_or_insert_with(late);
    }
    record
}

/// Holds a payment for the owner because of `open`.
fn may_repeat(open: &[PaymentRecord], since: DateTime<Utc>) -> HoldReason {
    let payment_ids = open.iter().map(|payment| payment.id.clone()).collect();
    HoldReason::MayRepeat { payment_ids, since }
}

fn settled_amount(record: &PaymentRecord) -> u64 {
    record.settlement.as_ref().map_or(record.amount, |settlement| settlement.amount)
}

fn debit_request(record: &PaymentRecord) -> DebitRequest {
    DebitRequest {
        reference: record.id.clone(),
        payee: record.payee.clone(),
        amount: record.amount,
        currency: record.currency.clone(),
        description: record.description.clone(),
    }
}

fn rail_payment(record: &PaymentRecord) -> RailPayment {
    RailPayment {
        payment_id: record.id.clone(),
        category: record.category,
        payee: record.payee.clone(),
        amount: record.amount,
        currency: record.currency.clone(),
        description: record.description.clone(),
        rail_data: record.rail_data.clone(),
        debit: record.debit.clone(),
    }
}

/// Refuses to pay what is being paid as `open`.
fn being_paid(open: &PaymentRecord) -> AdkError {
    conflict(
        WALLET_PAYMENT_IN_PROGRESS_CODE,
        format!(
            "payment {} of {} to {} is still being made. Do not pay it again; if a second one is \
             meant, ask for it once this one settles",
            open.id, open.amount, open.payee.id
        ),
    )
}

/// Refuses to pay again what `open` may already have paid.
fn may_be_paid(open: &PaymentRecord) -> AdkError {
    conflict(
        WALLET_PAYMENT_UNCERTAIN_CODE,
        format!(
            "payment {} of {} to {} may already have been made: {}. Do not pay it again under \
             another key until the owner or the rail's statement settles it. If it was not made, \
             ask for it again then; if it was, a second one waits for the owner",
            open.id,
            open.amount,
            open.payee.id,
            open.error.as_deref().unwrap_or("no answer came")
        ),
    )
}

/// The settlement `entries`, the statement of `record`'s rail, shows for it.
fn shown_paid(record: &PaymentRecord, entries: &[StatementEntry]) -> Option<RailSettlement> {
    let ours = || entries.iter().filter(|line| line.reference.as_deref() == Some(&record.id));
    let net = ours().fold(0i128, |net, line| match line.kind {
        StatementKind::Debit => net + i128::from(line.amount),
        StatementKind::Reversal => net - i128::from(line.amount),
        StatementKind::Funding => net,
    });
    let charge = ours().find(|line| line.kind == StatementKind::Debit)?;
    Some(RailSettlement {
        reference: charge.id.clone(),
        amount: u64::try_from(net).ok().filter(|net| *net > 0)?,
        settled_at: charge.at,
        proof: None,
    })
}

/// The outcome of a payment asked for again with its key.
fn replay(existing: PaymentRecord, digest: &str) -> Result<PaymentOutcome> {
    if existing.request_digest != digest {
        return Err(conflict(
            WALLET_KEY_REUSED_CODE,
            format!(
                "key {} already paid payment {}; a different payment needs a new key",
                existing.key, existing.id
            ),
        ));
    }
    match existing.state {
        PaymentState::Settled => Ok(PaymentOutcome::Settled(existing)),
        PaymentState::Held => Ok(PaymentOutcome::Held(existing)),
        PaymentState::Executing => Err(being_paid(&existing)),
        PaymentState::Uncertain => Err(may_be_paid(&existing)),
        PaymentState::Rejected => Err(refused(
            WALLET_PAYMENT_REJECTED_CODE,
            format!("the owner refused payment {}", existing.id),
        )),
        PaymentState::Failed => Err(AdkError::new(
            ErrorComponent::Guardrail,
            ErrorCategory::Unavailable,
            WALLET_PAYMENT_FAILED_CODE,
            format!(
                "payment {} failed: {}; a new attempt needs a new key",
                existing.id,
                existing.error.as_deref().unwrap_or("no reason recorded")
            ),
        )),
    }
}
