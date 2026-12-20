//! Session-time and delegated-token metering of a Muse Realtime Voice session.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};
use std::time::Duration;

use adk_core::{
    MeteredUsage, ModelCallScope, Receipt, UsageCall, UsageHold, UsageUnit, UsageVector,
};
use tokio::sync::{Mutex, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use super::events::DelegationUsage;
use crate::error::{RealtimeError, Result};
use crate::metering::{DurationPricing, DurationUsage};

/// The provider and spend vendor Muse receipts name, as `adk-model`'s rate card prices them.
const PROVIDER: &str = "muse";
/// Session time each hold reserves, and the least time between commits.
const MINUTE_MS: u64 = 60_000;
/// How often the meter's clock commits and reserves.
const TICK: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(5) };
/// How far reservations reach past the session time: each next minute is reserved this long
/// before it starts.
const LEAD_MS: u64 = 10_000;

/// Prices a receipt of the delegated model's tokens in micro-USD; `None` when unpriced.
type DelegationPricer = dyn Fn(&Receipt) -> Option<u64> + Send + Sync;

/// Meters one Muse Realtime Voice session in the scope's spend ledger and budget: session
/// time at $0.02 a minute per second, silence included, and the Responses backend's tokens.
///
/// Muse reports no session time, so the meter counts wall-clock time from the moment the
/// socket opens, on its own clock. The first minute is reserved before the session connects,
/// so a cap that refuses it costs nothing. Every five seconds the meter commits the time
/// since its last commit once a minute of it has passed, each commit with a [`Receipt`]
/// naming the session as its request, and reserves the next minute ten seconds before it
/// starts.
///
/// | Event | What the meter does |
/// |-------|---------------------|
/// | connect | Reserves the first minute; a refusal fails the connect before the socket opens |
/// | the clock nears the reserved time | Reserves the next minute; a refusal closes the session, and every later read returns [`RealtimeError::SpendRefused`] |
/// | a minute passes | Commits the time since the last commit, keeping a minute held for the time after it |
/// | `delegation.response.done` with usage | Commits the backend's tokens at the backend model's prices ([`with_delegation_pricing`](Self::with_delegation_pricing)) with a receipt; when the ledger refuses, the session's open hold carries the cost and the session closes |
/// | the session ends, or the meter is dropped | Commits the time counted since the last commit, up to the time reserved, and releases the other holds |
///
/// Session time counts as active time in [`UsageUnit::AudioMillis`] and in the receipt's
/// `duration_active_ms`; Muse bills active and standby time alike.
///
/// Under Responses delegation the backend bills its own tokens. A scope with a spend ledger
/// or a budget cannot cap a session whose backend tokens it cannot price, so such a session
/// is refused before it connects unless the meter has delegation pricing.
///
/// # Example
///
/// ```no_run
/// use std::sync::Arc;
/// use adk_core::{InMemorySpendLedger, ModelCallScope, SpendKey, SpendLimits, SpendPeriod};
/// use adk_realtime::muse::{MuseVoiceConfig, MuseVoiceMeter, MuseVoiceSessions};
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), 1_000_000);
/// let scope = ModelCallScope::new().with_spend_ledger(Arc::new(InMemorySpendLedger::new(limits)), "acme");
/// let meter = MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0");
/// let session = MuseVoiceSessions::new(std::env::var("META_API_KEY")?)
///     .connect_with_meter(MuseVoiceConfig::new("You answer questions about opening hours."), meter)
///     .await?;
/// # let _ = session;
/// # Ok(()) }
/// ```
pub struct MuseVoiceMeter {
    scope: ModelCallScope,
    model: String,
    pricing: DurationPricing,
    delegation_pricing: Option<Box<DelegationPricer>>,
    state: Mutex<MeterState>,
    /// The message of the refusal that closes the session, once one happened.
    refusal: watch::Sender<Option<String>>,
    clock: std::sync::Mutex<Option<AbortHandle>>,
}

#[derive(Default)]
struct MeterState {
    /// Reserved minutes not yet committed, oldest first.
    holds: VecDeque<UsageHold>,
    session_id: String,
    /// Session time committed so far.
    committed_ms: u64,
    /// When the session's socket opened.
    started_at: Option<Instant>,
    /// Usage that already happened and the ledger refused, carried by the next commit.
    carried: Vec<MeteredUsage>,
    refused: bool,
    reserved: bool,
    started: bool,
    finished: bool,
}

impl MeterState {
    /// Session time at `now`.
    fn elapsed(&self, now: Instant) -> u64 {
        self.started_at.map_or(0, |at| millis(now.saturating_duration_since(at)))
    }

    /// The session time the commits and the open holds cover.
    fn horizon(&self) -> u64 {
        let held = u64::try_from(self.holds.len()).unwrap_or(u64::MAX).saturating_mul(MINUTE_MS);
        self.committed_ms.saturating_add(held)
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// One commit through a hold, built under the meter's lock and settled after it.
struct Settlement {
    hold: UsageHold,
    usage: MeteredUsage,
    released: Vec<UsageHold>,
    receipts: Vec<Receipt>,
}

impl Settlement {
    async fn settle(self, scope: &ModelCallScope) {
        self.hold.commit(self.usage).await;
        for hold in self.released {
            hold.release().await;
        }
        for receipt in self.receipts {
            scope.record_receipt(receipt).await;
        }
    }
}

impl std::fmt::Debug for MuseVoiceMeter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuseVoiceMeter")
            .field("model", &self.model)
            .field("pricing", &self.pricing)
            .field("delegation_pricing", &self.delegation_pricing.is_some())
            .field("refused", &self.refusal.borrow().is_some())
            .finish_non_exhaustive()
    }
}

impl MuseVoiceMeter {
    /// A meter for a session on `model` under `scope`, at Muse's published price
    /// ([`DurationPricing::muse_realtime_voice`]).
    pub fn new(scope: ModelCallScope, model: impl Into<String>) -> Self {
        Self {
            scope,
            model: model.into(),
            pricing: DurationPricing::muse_realtime_voice(),
            delegation_pricing: None,
            state: Mutex::new(MeterState::default()),
            refusal: watch::channel(None).0,
            clock: std::sync::Mutex::new(None),
        }
    }

    /// Replaces the session-time prices, such as a negotiated rate.
    #[must_use]
    pub fn with_pricing(mut self, pricing: DurationPricing) -> Self {
        self.pricing = pricing;
        self
    }

    /// Prices the Responses backend's tokens: `price` returns a receipt's cost in micro-USD,
    /// for example `adk_model`'s `PricingCatalog::standard().receipt_cost_micro_usd(receipt)`.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::ModelCallScope;
    /// use adk_realtime::muse::MuseVoiceMeter;
    ///
    /// // $1.25 per million input tokens, $4.25 per million output tokens.
    /// let meter = MuseVoiceMeter::new(ModelCallScope::new(), "muse-realtime-voice-1.0")
    ///     .with_delegation_pricing(|receipt| {
    ///         let usage = &receipt.usage;
    ///         let output = usage.output_text + usage.reasoning;
    ///         Some((usage.input_text * 1_250_000 + output * 4_250_000).div_ceil(1_000_000))
    ///     });
    /// # let _ = meter;
    /// ```
    #[must_use]
    pub fn with_delegation_pricing(
        mut self,
        price: impl Fn(&Receipt) -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        self.delegation_pricing = Some(Box::new(price));
        self
    }

    /// The session time committed so far.
    pub async fn committed(&self) -> DurationUsage {
        DurationUsage::new(self.state.lock().await.committed_ms, 0)
    }

    /// Whether a refused reservation is closing the session.
    pub fn is_refused(&self) -> bool {
        self.refusal.borrow().is_some()
    }

    pub(crate) fn refusals(&self) -> watch::Receiver<Option<String>> {
        self.refusal.subscribe()
    }

    pub(crate) fn refused_error(&self) -> Option<RealtimeError> {
        self.refusal.borrow().clone().map(RealtimeError::SpendRefused)
    }

    /// Whether the scope caps spend: it has a spend ledger or a budget.
    fn caps(&self) -> bool {
        self.scope.budget().is_some() || self.scope.vendor_spend_key(PROVIDER).is_some()
    }

    async fn reserve(&self) -> Result<UsageHold> {
        let bound = self
            .pricing
            .cost_micro_usd(&DurationUsage::new(MINUTE_MS, 0))
            .max(self.pricing.cost_micro_usd(&DurationUsage::new(0, MINUTE_MS)));
        let call = UsageCall::new(PROVIDER, self.model.clone())
            .with_max_cost_micro_usd(bound)
            .with_units(UsageVector::new().with(UsageUnit::AudioMillis, MINUTE_MS));
        self.scope.begin_usage(&call).await.map_err(|error| refused(error.code))
    }

    fn refuse(&self, state: &mut MeterState, error: &RealtimeError) {
        if std::mem::replace(&mut state.refused, true) {
            return;
        }
        tracing::warn!(session.id = %state.session_id, error = %error, "muse voice spend refused; closing the session");
        let message = match error {
            RealtimeError::SpendRefused(message) => message.clone(),
            other => other.to_string(),
        };
        self.refusal.send_replace(Some(message));
    }

    /// Reserves the first minute, before the session connects.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SpendRefused`] when the scope refuses it, or when the session
    /// delegates to a Responses backend (`delegated`) under a cap without delegation
    /// pricing; [`RealtimeError::ConfigError`] when the meter already metered a session.
    pub(crate) async fn reserve_first(&self, delegated: bool) -> Result<()> {
        let mut state = self.state.lock().await;
        if state.reserved {
            return Err(RealtimeError::config("the Muse voice meter already meters a session"));
        }
        if delegated && self.delegation_pricing.is_none() && self.caps() {
            let error = RealtimeError::SpendRefused(
                "the run caps spend but cannot price the Muse Responses backend's tokens; set \
                 MuseVoiceMeter::with_delegation_pricing, for example from adk_model's \
                 PricingCatalog"
                    .into(),
            );
            self.refuse(&mut state, &error);
            return Err(error);
        }
        let hold = match self.reserve().await {
            Ok(hold) => hold,
            Err(error) => {
                self.refuse(&mut state, &error);
                return Err(error);
            }
        };
        state.holds.push_back(hold);
        state.reserved = true;
        Ok(())
    }

    /// Releases the first minute of a session that never opened.
    pub(crate) async fn abandon(&self) {
        let holds: Vec<UsageHold> = {
            let mut state = self.state.lock().await;
            if state.started {
                return;
            }
            state.finished = true;
            state.holds.drain(..).collect()
        };
        for hold in holds {
            hold.release().await;
        }
    }

    /// Starts the clock of session `session_id`, whose socket opened at `opened_at`.
    pub(crate) async fn start(self: &Arc<Self>, session_id: &str, opened_at: Instant) {
        {
            let mut state = self.state.lock().await;
            if state.started || !state.reserved {
                return;
            }
            state.session_id = session_id.to_string();
            state.started_at = Some(opened_at);
            state.started = true;
        }
        let meter = Arc::downgrade(self);
        let clock = tokio::spawn(run_clock(meter));
        *self.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(clock.abort_handle());
    }

    /// One step of the clock; `false` once there is nothing left to do.
    async fn tick_at(&self, now: Instant) -> bool {
        let mut state = self.state.lock().await;
        if state.finished || state.refused || !state.started {
            return !state.finished && !state.refused;
        }
        let elapsed = state.elapsed(now);
        let mut settlement = None;
        if elapsed >= state.committed_ms.saturating_add(MINUTE_MS) {
            if state.holds.len() < 2 {
                match self.reserve().await {
                    Ok(hold) => state.holds.push_back(hold),
                    Err(error) => self.refuse(&mut state, &error),
                }
            }
            // The last hold stays open for the time after the commit.
            if state.holds.len() >= 2 {
                settlement = self.settlement(&mut state, elapsed, false);
            }
        }
        while !state.refused && state.horizon() < elapsed.saturating_add(LEAD_MS) {
            match self.reserve().await {
                Ok(hold) => state.holds.push_back(hold),
                Err(error) => self.refuse(&mut state, &error),
            }
        }
        let go_on = !state.refused;
        drop(state);
        if let Some(settlement) = settlement {
            settlement.settle(&self.scope).await;
        }
        go_on
    }

    /// The commit of the session time up to `total` through the oldest hold, with the usage
    /// carried for it; with `last`, every other hold is released.
    fn settlement(&self, state: &mut MeterState, total: u64, last: bool) -> Option<Settlement> {
        let hold = state.holds.pop_front()?;
        let released = if last { state.holds.drain(..).collect() } else { Vec::new() };
        let delta = total.saturating_sub(state.committed_ms);
        let cost = self.pricing.cost_micro_usd(&DurationUsage::new(total, 0)).saturating_sub(
            self.pricing.cost_micro_usd(&DurationUsage::new(state.committed_ms, 0)),
        );
        let mut modality = adk_core::ModalityUsage::default();
        modality.duration_active_ms = delta;
        let receipt = Receipt::new(self.model.clone(), String::new())
            .with_provider(PROVIDER)
            .with_usage(modality)
            .with_cost_micro_usd(cost)
            .with_request_id(state.session_id.clone());
        let mut usage = MeteredUsage::new(UsageVector::new().with(UsageUnit::AudioMillis, delta))
            .with_cost_micro_usd(cost)
            .with_receipt(receipt);
        let mut receipts = Vec::new();
        for carried in state.carried.drain(..) {
            usage.units.merge(&carried.units);
            if let Some(cost) = carried.cost_micro_usd {
                usage.cost_micro_usd = Some(usage.cost_micro_usd.unwrap_or(0).saturating_add(cost));
            }
            receipts.extend(carried.receipt);
        }
        state.committed_ms = total;
        Some(Settlement { hold, usage, released, receipts })
    }

    /// Commits the rest of the session's time, up to the time reserved, and releases the
    /// other holds. Later calls do nothing.
    pub(crate) async fn finish(&self) {
        let settlement = {
            let mut state = self.state.lock().await;
            self.final_settlement(&mut state, Instant::now())
        };
        if let Some(settlement) = settlement {
            settlement.settle(&self.scope).await;
        }
    }

    fn final_settlement(&self, state: &mut MeterState, now: Instant) -> Option<Settlement> {
        if std::mem::replace(&mut state.finished, true) || !state.started {
            return None;
        }
        if let Some(clock) =
            self.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
        {
            clock.abort();
        }
        // Never past what the cap allowed.
        let total = state.elapsed(now).min(state.horizon()).max(state.committed_ms);
        let settlement = self.settlement(state, total, true);
        if settlement.is_none() {
            tracing::warn!(session.id = %state.session_id, "muse voice meter had no hold left; the session's last time is not committed");
        }
        settlement
    }

    /// Commits a delegation step's backend tokens, on `model`, with a receipt naming the
    /// delegation.
    pub(crate) async fn record_delegation(
        &self,
        model: &str,
        delegation_id: Option<&str>,
        usage: &DelegationUsage,
    ) {
        if usage.input_tokens == 0 && usage.output_tokens == 0 {
            return;
        }
        let mut receipt =
            Receipt::new(model, String::new()).with_provider(PROVIDER).with_usage(usage.modality());
        if let Some(id) = delegation_id {
            receipt = receipt.with_request_id(id);
        }
        let cost = self.delegation_pricing.as_ref().and_then(|price| price(&receipt));
        let units = UsageVector::new()
            .with(UsageUnit::InputTokens, usage.input_tokens)
            .with(UsageUnit::OutputTokens, usage.output_tokens);
        let mut call = UsageCall::new(PROVIDER, model).with_units(units.clone());
        let mut metered = MeteredUsage::new(units);
        match cost {
            Some(cost) => {
                call = call.with_max_cost_micro_usd(cost);
                metered = metered.with_cost_micro_usd(cost);
                receipt = receipt.with_cost_micro_usd(cost);
            }
            None => tracing::warn!(
                model,
                "muse delegation model is unpriced; its tokens are recorded without a cost"
            ),
        }
        self.commit_after(call, metered.with_receipt(receipt)).await;
    }

    /// Commits `usage` that already happened: under its own reservation while the ledger
    /// allows it, else carried by the session's open hold into its next commit, or recorded
    /// without a reservation after the session's last commit, since the spend happened either
    /// way; the session closes.
    async fn commit_after(&self, call: UsageCall, usage: MeteredUsage) {
        match self.scope.begin_usage(&call).await {
            Ok(hold) => hold.commit(usage).await,
            Err(error) => {
                let mut state = self.state.lock().await;
                if state.holds.is_empty() {
                    let session_id = state.session_id.clone();
                    drop(state);
                    if let Err(unrecorded) = self.scope.commit_unreserved(&call, usage).await {
                        tracing::warn!(session.id = %session_id, error.code = %unrecorded.code, "muse usage after the session's last commit could not be committed");
                    }
                    return;
                }
                state.carried.push(usage);
                self.refuse(&mut state, &refused(error.code));
            }
        }
    }
}

fn refused(code: &str) -> RealtimeError {
    RealtimeError::SpendRefused(format!(
        "Muse Realtime Voice spend was refused ({code}); the session is closing"
    ))
}

/// The meter's clock, holding it weakly so a meter dropped with its session stops it.
async fn run_clock(meter: Weak<MuseVoiceMeter>) {
    let mut ticks = tokio::time::interval_at(Instant::now() + TICK, TICK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let Some(meter) = meter.upgrade() else { return };
        if !meter.tick_at(Instant::now()).await {
            return;
        }
    }
}

impl Drop for MuseVoiceMeter {
    fn drop(&mut self) {
        // A meter dropped before the session's end still commits the time it was billed.
        let now = Instant::now();
        let mut state = std::mem::take(self.state.get_mut());
        if state.finished || !state.started {
            return;
        }
        let Some(settlement) = self.final_settlement(&mut state, now) else { return };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let scope = self.scope.clone();
                runtime.spawn(async move { settlement.settle(&scope).await });
            }
            Err(_) => tracing::warn!(
                session.id = %state.session_id,
                "muse voice meter dropped outside a tokio runtime; its holds expire by TTL"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adk_core::{
        InMemoryReceiptSink, InMemorySpendLedger, SpendKey, SpendLedger, SpendLimits, SpendPeriod,
    };

    fn scope(
        limit: Option<u64>,
    ) -> (ModelCallScope, Arc<InMemorySpendLedger>, Arc<InMemoryReceiptSink>) {
        let mut limits = SpendLimits::new();
        if let Some(limit) = limit {
            limits = limits.limit(SpendKey::org("acme"), limit);
        }
        let ledger = Arc::new(InMemorySpendLedger::new(limits));
        let sink = Arc::new(InMemoryReceiptSink::new());
        let scope = ModelCallScope::new()
            .with_spend_ledger(ledger.clone(), "acme")
            .with_receipt_sink(sink.clone());
        (scope, ledger, sink)
    }

    async fn spent(ledger: &InMemorySpendLedger) -> u64 {
        ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn session_time_is_committed_each_minute_and_at_the_end() {
        let (scope, ledger, sink) = scope(None);
        let meter = Arc::new(MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0"));
        meter.reserve_first(false).await.unwrap();
        let opened = Instant::now();
        meter.start("voice_1", opened).await;
        meter.tick_at(opened + Duration::from_secs(61)).await;
        assert_eq!(meter.committed().await, DurationUsage::new(61_000, 0));
        // 61 s at $0.02 a minute.
        assert_eq!(spent(&ledger).await, 20_334);
        tokio::time::advance(Duration::from_secs(90)).await;
        meter.finish().await;
        assert_eq!(meter.committed().await, DurationUsage::new(90_000, 0));
        assert_eq!(spent(&ledger).await, 30_000);
        let receipts = sink.receipts().await;
        assert_eq!(receipts.len(), 2);
        assert_eq!(receipts[0].request_id.as_deref(), Some("voice_1"));
        assert_eq!(receipts[1].usage.duration_active_ms, 29_000);
        assert_eq!(receipts[1].provider.as_deref(), Some("muse"));
    }

    #[tokio::test]
    async fn a_refused_first_minute_fails_before_connecting() {
        let (scope, ledger, _) = scope(Some(10_000));
        let meter = MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0");
        let refused = meter.reserve_first(false).await.unwrap_err();
        assert!(matches!(refused, RealtimeError::SpendRefused(_)), "{refused}");
        assert!(meter.is_refused());
        assert_eq!(spent(&ledger).await, 0);
    }

    #[tokio::test]
    async fn a_capped_session_with_an_unpriced_backend_refuses_to_start() {
        let (scope, _, _) = scope(Some(1_000_000));
        let meter = MuseVoiceMeter::new(scope.clone(), "muse-realtime-voice-1.0");
        let refused = meter.reserve_first(true).await.unwrap_err();
        assert!(refused.to_string().contains("with_delegation_pricing"), "{refused}");
        let priced = MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0")
            .with_delegation_pricing(|_| Some(1));
        priced.reserve_first(true).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_next_minute_closes_the_session_without_committing_past_the_cap() {
        let (scope, ledger, _) = scope(Some(30_000));
        let meter = Arc::new(MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0"));
        meter.reserve_first(false).await.unwrap();
        let opened = Instant::now();
        meter.start("voice_3", opened).await;
        let mut refusals = meter.refusals();
        // At 51 s the next minute is reserved ten seconds ahead, and the cap refuses it.
        assert!(!meter.tick_at(opened + Duration::from_secs(51)).await);
        assert!(refusals.borrow_and_update().is_some());
        assert!(matches!(meter.refused_error(), Some(RealtimeError::SpendRefused(_))));
        tokio::time::advance(Duration::from_secs(70)).await;
        meter.finish().await;
        // The session ran 70 s; only the minute the cap allowed is committed.
        assert_eq!(meter.committed().await, DurationUsage::new(60_000, 0));
        assert_eq!(spent(&ledger).await, 20_000);
    }

    #[tokio::test(start_paused = true)]
    async fn refused_backend_tokens_ride_the_session_hold_and_close_it() {
        // Room for the first minute (20,000) and little else.
        let (scope, ledger, sink) = scope(Some(25_000));
        let meter = Arc::new(
            MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0")
                .with_delegation_pricing(|_| Some(10_000)),
        );
        meter.reserve_first(true).await.unwrap();
        meter.start("voice_2", Instant::now()).await;
        let usage = DelegationUsage {
            input_tokens: 1_000,
            output_tokens: 100,
            ..DelegationUsage::default()
        };
        meter.record_delegation("muse-spark-1.3", Some("del_1"), &usage).await;
        assert!(meter.is_refused());
        tokio::time::advance(Duration::from_secs(30)).await;
        meter.finish().await;
        // 30 s of session time and the refused backend step are both recorded.
        assert_eq!(spent(&ledger).await, 10_000 + 10_000);
        let receipts = sink.receipts().await;
        assert!(receipts.iter().any(|receipt| receipt.requested_model == "muse-spark-1.3"
            && receipt.request_id.as_deref() == Some("del_1")
            && receipt.cost_micro_usd == Some(10_000)));
    }

    #[tokio::test(start_paused = true)]
    async fn refused_backend_tokens_after_the_last_commit_are_recorded_past_the_cap() {
        // The 30 s session commits 10,000 of 25,000; a 20,000 backend step reported after
        // the end has no hold to ride, and a second finds the ledger already over the cap.
        let (scope, ledger, sink) = scope(Some(25_000));
        let meter = Arc::new(
            MuseVoiceMeter::new(scope, "muse-realtime-voice-1.0")
                .with_delegation_pricing(|_| Some(20_000)),
        );
        meter.reserve_first(true).await.unwrap();
        meter.start("voice_4", Instant::now()).await;
        tokio::time::advance(Duration::from_secs(30)).await;
        meter.finish().await;
        let usage = DelegationUsage {
            input_tokens: 1_000,
            output_tokens: 100,
            ..DelegationUsage::default()
        };
        meter.record_delegation("muse-spark-1.3", Some("del_2"), &usage).await;
        meter.record_delegation("muse-spark-1.3", Some("del_3"), &usage).await;
        assert_eq!(spent(&ledger).await, 10_000 + 2 * 20_000);
        let costs: Vec<_> = sink.receipts().await.iter().map(|r| r.cost_micro_usd).collect();
        assert_eq!(costs, [Some(10_000), Some(20_000), Some(20_000)]);
    }
}
