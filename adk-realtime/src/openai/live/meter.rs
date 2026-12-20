//! Duration metering of a GPT-Live session in the run's spend ledger and budget.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};
use std::time::Duration;

use adk_core::{
    MeteredUsage, ModalityUsage, ModelCallScope, Receipt, RunConfig, UsageCall, UsageHold,
    UsageUnit, UsageVector, vendor_for_model,
};
use tokio::sync::{Mutex, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use super::events::LiveUsage;
use crate::error::{RealtimeError, Result};
use crate::metering::{DurationPricing, DurationUsage, RealtimePricing};

/// The provider GPT-Live receipts name, as `adk-model`'s rate card prices them.
const RECEIPT_PROVIDER: &str = "openai-live";
/// Billed time each hold reserves, and the least reported time between commits.
const MINUTE_MS: u64 = 60_000;
/// How often the meter's own clock checks that the coming time is reserved.
const TICK: Duration = Duration::from_secs(5);
/// How far the reserved time reaches past the client's clock: each next minute is reserved
/// this long before it starts.
const LEAD_MS: u64 = 10_000;

/// Meters one GPT-Live session by the time it bills: active and standby minutes, per second.
///
/// The meter belongs to the session, not to a socket: attached with
/// [`LiveSession::attach_meter`](super::LiveSession::attach_meter) on a WebSocket session, or
/// given to a [`LiveSideband`](super::LiveSideband) with
/// [`with_meter`](super::LiveSideband::with_meter) for a WebRTC or SIP session, it keeps
/// metering while a sideband drops and is attached again.
///
/// It runs on its own clock. Every five seconds it checks that the reserved time reaches ten
/// seconds past the session time it counts, and reserves the next minute in the scope's spend
/// ledger and budget when it does not, so a cap holds however often Live reports usage. It
/// commits the time `session.usage.updated` reports once a minute of it has passed, each
/// commit with a [`Receipt`] naming the session as its request, and the rest when
/// `session.closed` reports the final usage. Live's reports are running totals: each commit is
/// the difference between the reported total and the total already committed, so time is
/// billed once whatever the reports' cadence and however many sockets read them.
///
/// | Event | What the meter does |
/// |-------|---------------------|
/// | start | Reserves the first minute; a refusal fails the attach and asks Live to close |
/// | the clock nears the reserved time | Reserves the next minute; a refusal asks Live to close, stops the transport after ten seconds, and every later read returns [`RealtimeError::SpendRefused`] |
/// | a usage report a minute past the last commit | Commits the time since the last commit, keeping a minute held for the time after it |
/// | a sideband drops | Nothing: the session goes on, and so do the clock and the holds |
/// | `session.closed` | Commits the rest of the reported time and releases the other holds |
/// | an end without a final report, such as a dropped WebSocket or the meter dropped | Commits the reported time, and the time the clock counted since the last report as active time, up to the time reserved |
/// | a decision Live asked of OpenAI Decisions (`decision.event`) | Commits its tokens at the decision prices ([`with_decision_pricing`](Self::with_decision_pricing)) with its receipt; when the ledger refuses, the session's open hold carries the cost and the session closes, or after the session's last commit the cost is recorded without a reservation |
/// | [`LiveSession::video_sharing_changed`](super::LiveSession::video_sharing_changed) | Starts or stops the video clock; while it runs, each reserved minute includes a minute of video |
///
/// Live reports no video time, so the meter measures it on the client, from the moment
/// sharing is reported on to the moment it is reported off, standby included, since OpenAI
/// does not say whether video shared on standby is charged.
///
/// Units are [`UsageUnit::AudioMillis`] for active time and [`UsageUnit::VideoMillis`] for
/// video; standby time has no unit yet, so it counts in the cost and in the receipt's
/// [`ModalityUsage::duration_standby_ms`] only. The receipt carries video time in
/// [`ModalityUsage::duration_video_ms`].
///
/// # Example
///
/// ```no_run
/// use std::sync::Arc;
/// use adk_core::{InMemorySpendLedger, ModelCallScope, SpendKey, SpendLimits, SpendPeriod};
/// use adk_realtime::openai::live::{LiveConfig, LiveMeter, LiveSessions};
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), 5_000_000);
/// let scope = ModelCallScope::new().with_spend_ledger(Arc::new(InMemorySpendLedger::new(limits)), "acme");
/// let live = LiveSessions::new(std::env::var("OPENAI_API_KEY")?)
///     .connect(LiveConfig::new("You answer questions about opening hours."))
///     .await?;
/// live.attach_meter(LiveMeter::new(scope, "gpt-live-1.2")).await?;
/// # Ok(()) }
/// ```
pub struct LiveMeter {
    scope: ModelCallScope,
    model: String,
    pricing: DurationPricing,
    decision_pricing: RealtimePricing,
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
    served_model: Option<String>,
    /// The session totals committed so far.
    committed: DurationUsage,
    /// The latest session totals reported.
    reported: DurationUsage,
    /// Session time on the client's clock at `clock_at`.
    clock_ms: u64,
    clock_at: Option<Instant>,
    /// Video time of sharing spans that ended.
    video_ms: u64,
    /// When the sharing span in progress began.
    video_since: Option<Instant>,
    /// Usage that already happened and the ledger refused, carried by the next commit.
    carried: Vec<MeteredUsage>,
    refused: bool,
    started: bool,
    finished: bool,
}

impl MeterState {
    /// Video shared up to `now`.
    fn video_ms_at(&self, now: Instant) -> u64 {
        let open = self.video_since.map_or(0, |since| millis(now.saturating_duration_since(since)));
        self.video_ms.saturating_add(open)
    }

    /// `usage` reported at `now`, with the video time measured so far.
    fn with_video(&self, usage: DurationUsage, now: Instant) -> DurationUsage {
        usage.max(&DurationUsage::default().with_video_ms(self.video_ms_at(now)))
    }

    /// Session time at `now` on the client's clock, which runs from the last report in real
    /// time, since active and standby time together are the session's wall time.
    fn clock(&self, now: Instant) -> u64 {
        let since = self.clock_at.map_or(0, |at| millis(now.saturating_duration_since(at)));
        self.clock_ms.saturating_add(since).max(self.reported.billed_ms())
    }

    /// The session time the commits and the open holds cover.
    fn horizon(&self) -> u64 {
        let held = u64::try_from(self.holds.len()).unwrap_or(u64::MAX).saturating_mul(MINUTE_MS);
        self.committed.billed_ms().saturating_add(held)
    }

    /// The session time the reservations have to reach at `now`.
    fn target(&self, now: Instant) -> u64 {
        self.clock(now).saturating_add(LEAD_MS)
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// One commit through a hold, built under the meter's lock and settled after it.
struct Settlement {
    hold: UsageHold,
    usage: MeteredUsage,
    /// Holds no longer needed.
    released: Vec<UsageHold>,
    /// Receipts of carried usage, stored apart from the hold's own receipt.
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

impl std::fmt::Debug for LiveMeter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveMeter")
            .field("model", &self.model)
            .field("pricing", &self.pricing)
            .field("refused", &self.refusal.borrow().is_some())
            .finish_non_exhaustive()
    }
}

/// `gpt-6-luna` on OpenAI's Decisions endpoint: $0.10 per million input tokens, $0.01 cached,
/// output free.
fn decisions_pricing() -> RealtimePricing {
    RealtimePricing {
        input_text_micro_usd_per_million: 100_000,
        cached_input_micro_usd_per_million: 10_000,
        ..RealtimePricing::default()
    }
}

impl LiveMeter {
    /// A meter for a session on `model` under `scope`, at GPT-Live's published prices for the
    /// model ([`DurationPricing::gpt_live_for`]).
    pub fn new(scope: ModelCallScope, model: impl Into<String>) -> Self {
        let model = model.into();
        Self {
            scope,
            pricing: DurationPricing::gpt_live_for(&model),
            model,
            decision_pricing: decisions_pricing(),
            state: Mutex::new(MeterState::default()),
            refusal: watch::channel(None).0,
            clock: std::sync::Mutex::new(None),
        }
    }

    /// A meter for a session on `model` made on behalf of the run `config` describes,
    /// attributed to `org` and the agent named `agent_name`
    /// ([`ModelCallScope::for_run`]).
    pub fn for_run(
        config: &RunConfig,
        org: &str,
        agent_name: &str,
        model: impl Into<String>,
    ) -> Self {
        Self::new(ModelCallScope::for_run(config, org, agent_name), model)
    }

    /// Replaces the prices, such as a negotiated rate.
    #[must_use]
    pub fn with_pricing(mut self, pricing: DurationPricing) -> Self {
        self.pricing = pricing;
        self
    }

    /// Replaces the token prices of the decisions Live asks of OpenAI Decisions, which default
    /// to `gpt-6-luna`'s on the Decisions endpoint: $0.10 per million input tokens, $0.01 per
    /// million cached input tokens, output free.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::ModelCallScope;
    /// use adk_realtime::metering::RealtimePricing;
    /// use adk_realtime::openai::live::LiveMeter;
    ///
    /// let meter = LiveMeter::new(ModelCallScope::new(), "gpt-live-1.2").with_decision_pricing(
    ///     RealtimePricing { input_text_micro_usd_per_million: 110_000, ..RealtimePricing::default() },
    /// );
    /// # let _ = meter;
    /// ```
    #[must_use]
    pub fn with_decision_pricing(mut self, pricing: RealtimePricing) -> Self {
        self.decision_pricing = pricing;
        self
    }

    /// The session time committed so far.
    pub async fn committed(&self) -> DurationUsage {
        self.state.lock().await.committed
    }

    /// Whether a refused reservation is closing the session.
    pub fn is_refused(&self) -> bool {
        self.refusal.borrow().is_some()
    }

    /// Follows the meter's refusal: its message, once one happened.
    pub(crate) fn refusals(&self) -> watch::Receiver<Option<String>> {
        self.refusal.subscribe()
    }

    /// The error a read returns once a reservation was refused.
    pub(crate) fn refused_error(&self) -> Option<RealtimeError> {
        self.refusal.borrow().clone().map(RealtimeError::SpendRefused)
    }

    /// The most one minute of session time can cost, with a minute of video when `video`.
    fn minute_bound(&self, video: bool) -> u64 {
        let video_ms = if video { MINUTE_MS } else { 0 };
        let active =
            self.pricing.cost_micro_usd(&DurationUsage::new(MINUTE_MS, 0).with_video_ms(video_ms));
        let standby =
            self.pricing.cost_micro_usd(&DurationUsage::new(0, MINUTE_MS).with_video_ms(video_ms));
        active.max(standby)
    }

    async fn reserve(&self, video: bool) -> Result<UsageHold> {
        let mut units = UsageVector::new().with(UsageUnit::AudioMillis, MINUTE_MS);
        if video {
            units = units.with(UsageUnit::VideoMillis, MINUTE_MS);
        }
        let call = UsageCall::new(vendor_for_model(&self.model), self.model.clone())
            .with_max_cost_micro_usd(self.minute_bound(video))
            .with_units(units);
        self.scope.begin_usage(&call).await.map_err(|error| refused(error.code))
    }

    /// Marks the meter refused and tells the sessions following it to close.
    fn refuse(&self, state: &mut MeterState, error: &RealtimeError) {
        if std::mem::replace(&mut state.refused, true) {
            return;
        }
        tracing::warn!(session.id = %state.session_id, error = %error, "gpt-live spend refused; closing the session");
        let message = match error {
            RealtimeError::SpendRefused(message) => message.clone(),
            other => other.to_string(),
        };
        self.refusal.send_replace(Some(message));
    }

    /// Reserves the first minute of session `session_id` and starts the meter's clock.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SpendRefused`] when the first minute is refused;
    /// [`RealtimeError::ConfigError`] when the meter already meters a session.
    pub(crate) async fn start(
        self: &Arc<Self>,
        session_id: &str,
        served_model: Option<&str>,
    ) -> Result<()> {
        self.start_at(session_id, served_model, Instant::now()).await?;
        let meter = Arc::downgrade(self);
        let clock = tokio::spawn(run_clock(meter));
        *self.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(clock.abort_handle());
        Ok(())
    }

    async fn start_at(
        &self,
        session_id: &str,
        served_model: Option<&str>,
        now: Instant,
    ) -> Result<()> {
        let mut state = self.state.lock().await;
        // Checked under the lock, so two attaches cannot both reserve a first minute.
        if state.started {
            return Err(RealtimeError::config("the GPT-Live meter already meters a session"));
        }
        state.session_id = session_id.to_string();
        let hold = match self.reserve(false).await {
            Ok(hold) => hold,
            Err(error) => {
                self.refuse(&mut state, &error);
                return Err(error);
            }
        };
        state.holds.push_back(hold);
        state.served_model = served_model.map(str::to_string);
        state.clock_at = Some(now);
        state.started = true;
        Ok(())
    }

    /// Reserves minutes until the reserved time reaches past the client's clock.
    async fn reserve_ahead(&self, state: &mut MeterState, now: Instant) -> Result<()> {
        while !state.refused && state.horizon() < state.target(now) {
            match self.reserve(state.video_since.is_some()).await {
                Ok(hold) => state.holds.push_back(hold),
                Err(error) => {
                    self.refuse(state, &error);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// One step of the meter's clock; `false` once there is nothing left to reserve.
    async fn tick_at(&self, now: Instant) -> bool {
        let mut state = self.state.lock().await;
        if state.finished || state.refused {
            return false;
        }
        self.reserve_ahead(&mut state, now).await.is_ok()
    }

    /// Takes a usage report: commits the time since the last commit once a minute of it has
    /// passed, keeping a minute held for the time after it, and reserves ahead of it.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SpendRefused`] when the report made the meter reserve a minute the
    /// scope refused.
    pub(crate) async fn observe(&self, usage: &LiveUsage) -> Result<()> {
        self.observe_at(usage, Instant::now()).await
    }

    async fn observe_at(&self, usage: &LiveUsage, now: Instant) -> Result<()> {
        let mut state = self.state.lock().await;
        if state.finished || !state.started {
            return Ok(());
        }
        state.reported = state.reported.max(&state.with_video(usage.duration(), now));
        state.clock_ms = state.clock(now);
        state.clock_at = Some(now);
        let mut result = Ok(());
        let mut settlement = None;
        if state.reported.billed_ms() >= state.committed.billed_ms().saturating_add(MINUTE_MS) {
            if state.holds.len() < 2 && !state.refused {
                match self.reserve(state.video_since.is_some()).await {
                    Ok(hold) => state.holds.push_back(hold),
                    Err(error) => {
                        self.refuse(&mut state, &error);
                        result = Err(error);
                    }
                }
            }
            // The last hold stays open for the time after the commit.
            if state.holds.len() >= 2 {
                let total = state.reported;
                settlement = self.settlement(&mut state, total, false);
            }
        }
        if result.is_ok() {
            result = self.reserve_ahead(&mut state, now).await;
        }
        // Holds a commit made unnecessary go back.
        let mut surplus = Vec::new();
        while state.holds.len() > 1
            && state.horizon().saturating_sub(MINUTE_MS) >= state.target(now)
        {
            surplus.extend(state.holds.pop_back());
        }
        drop(state);
        if let Some(settlement) = settlement {
            settlement.settle(&self.scope).await;
        }
        for hold in surplus {
            hold.release().await;
        }
        result
    }

    /// The commit of everything up to `total` through the oldest hold, with the usage carried
    /// for it; with `last`, every other hold is released.
    fn settlement(
        &self,
        state: &mut MeterState,
        total: DurationUsage,
        last: bool,
    ) -> Option<Settlement> {
        let hold = state.holds.pop_front()?;
        let released = if last { state.holds.drain(..).collect() } else { Vec::new() };
        let cost = self.cost_between(&state.committed, &total);
        let mut usage = self.usage(state, &total, cost);
        let mut receipts = Vec::new();
        for carried in state.carried.drain(..) {
            usage.units.merge(&carried.units);
            if let Some(cost) = carried.cost_micro_usd {
                usage.cost_micro_usd = Some(usage.cost_micro_usd.unwrap_or(0).saturating_add(cost));
            }
            receipts.extend(carried.receipt);
        }
        state.committed = total;
        Some(Settlement { hold, usage, released, receipts })
    }

    /// Commits the rest of the session's time: `final_usage` when Live reported it, else the
    /// time last reported and the time the clock counted since, as active time, up to the time
    /// reserved. Later calls do nothing.
    pub(crate) async fn finish(&self, final_usage: Option<LiveUsage>) {
        self.finish_at(final_usage, Instant::now()).await;
    }

    async fn finish_at(&self, final_usage: Option<LiveUsage>, now: Instant) {
        let settlement = {
            let mut state = self.state.lock().await;
            self.final_settlement(&mut state, final_usage, now)
        };
        if let Some(settlement) = settlement {
            settlement.settle(&self.scope).await;
        }
    }

    fn final_settlement(
        &self,
        state: &mut MeterState,
        final_usage: Option<LiveUsage>,
        now: Instant,
    ) -> Option<Settlement> {
        if std::mem::replace(&mut state.finished, true) || !state.started {
            return None;
        }
        if let Some(clock) =
            self.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
        {
            clock.abort();
        }
        let total = match final_usage {
            Some(usage) => state.reported.max(&state.with_video(usage.duration(), now)),
            None => {
                // Unreported time is billed at the dearer active rate, and never past what
                // the cap allowed.
                let reported = state.reported.billed_ms();
                let reached = state.clock(now).min(state.horizon().max(reported));
                let mut total = state.reported;
                total.active_ms = total.active_ms.saturating_add(reached.saturating_sub(reported));
                state.with_video(total, now)
            }
        };
        state.reported = total;
        let settlement = self.settlement(state, total, true);
        if settlement.is_none() {
            tracing::warn!(session.id = %state.session_id, "gpt-live meter had no hold left; the session's last time is not committed");
        }
        settlement
    }

    /// Starts or stops the video clock.
    pub(crate) async fn video_sharing(&self, on: bool) {
        self.video_sharing_at(on, Instant::now()).await;
    }

    async fn video_sharing_at(&self, on: bool, now: Instant) {
        let mut state = self.state.lock().await;
        match (on, state.video_since) {
            (true, None) => state.video_since = Some(now),
            (false, Some(_)) => {
                state.video_ms = state.video_ms_at(now);
                state.video_since = None;
            }
            (true, Some(_)) | (false, None) => {}
        }
    }

    /// Commits the tokens of a decision Live asked of OpenAI Decisions, priced at the
    /// decision prices, with `receipt`.
    pub(crate) async fn record_decision(&self, receipt: &Receipt) {
        let usage = &receipt.usage;
        let pricing = &self.decision_pricing;
        let priced = |tokens: u64, price: u64| tokens.saturating_mul(price).div_ceil(1_000_000);
        let cached = usage.cache_read.min(usage.input_text);
        let output = usage.output_text.saturating_add(usage.reasoning);
        let cost = priced(usage.input_text - cached, pricing.input_text_micro_usd_per_million)
            .saturating_add(priced(cached, pricing.cached_input_micro_usd_per_million))
            .saturating_add(priced(output, pricing.output_text_micro_usd_per_million));
        if usage.input_text == 0 && output == 0 {
            return;
        }
        let units = UsageVector::new()
            .with(UsageUnit::InputTokens, usage.input_text)
            .with(UsageUnit::OutputTokens, output);
        let call = UsageCall::new(
            vendor_for_model(&receipt.requested_model),
            receipt.requested_model.clone(),
        )
        .with_max_cost_micro_usd(cost)
        .with_units(units.clone());
        let usage = MeteredUsage::new(units)
            .with_cost_micro_usd(cost)
            .with_receipt(receipt.clone().with_cost_micro_usd(cost));
        self.commit_after(call, usage).await;
    }

    /// Commits `usage` that already happened: under its own reservation while the ledger
    /// allows it, else carried by the session's open hold into its next commit, since the
    /// spend happened either way, and the session closes. Usage after the session's last
    /// commit, with no hold to carry it, is recorded without a reservation.
    pub(crate) async fn commit_after(&self, call: UsageCall, usage: MeteredUsage) {
        match self.scope.begin_usage(&call).await {
            Ok(hold) => hold.commit(usage).await,
            Err(error) => {
                let mut state = self.state.lock().await;
                if state.holds.is_empty() {
                    let session_id = state.session_id.clone();
                    drop(state);
                    if let Err(unrecorded) = self.scope.commit_unreserved(&call, usage).await {
                        tracing::warn!(session.id = %session_id, error.code = %unrecorded.code, "gpt-live usage after the session's last commit could not be committed");
                    }
                    return;
                }
                state.carried.push(usage);
                self.refuse(&mut state, &refused(error.code));
            }
        }
    }

    fn cost_between(&self, committed: &DurationUsage, total: &DurationUsage) -> u64 {
        self.pricing.cost_micro_usd(total).saturating_sub(self.pricing.cost_micro_usd(committed))
    }

    fn usage(&self, state: &MeterState, total: &DurationUsage, cost: u64) -> MeteredUsage {
        let delta = total.saturating_sub(&state.committed);
        let mut units = UsageVector::new().with(UsageUnit::AudioMillis, delta.active_ms);
        if delta.video_ms > 0 {
            units = units.with(UsageUnit::VideoMillis, delta.video_ms);
        }
        let mut modality = ModalityUsage::default();
        modality.duration_active_ms = delta.active_ms;
        modality.duration_standby_ms = delta.standby_ms;
        modality.duration_video_ms = delta.video_ms;
        let mut receipt = Receipt::new(self.model.clone(), String::new())
            .with_provider(RECEIPT_PROVIDER)
            .with_usage(modality)
            .with_cost_micro_usd(cost)
            .with_request_id(state.session_id.clone());
        if let Some(served) = &state.served_model {
            receipt = receipt.with_served_model(served.clone());
        }
        MeteredUsage::new(units).with_cost_micro_usd(cost).with_receipt(receipt)
    }
}

fn refused(code: &str) -> RealtimeError {
    RealtimeError::SpendRefused(format!(
        "GPT-Live spend was refused ({code}); the session is closing"
    ))
}

/// The meter's clock: reserves ahead every [`TICK`] until the session ends or a reservation is
/// refused. It holds the meter weakly, so a meter dropped with its session stops it.
async fn run_clock(meter: Weak<LiveMeter>) {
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

impl Drop for LiveMeter {
    fn drop(&mut self) {
        // A meter dropped before the session's end still commits the time it was billed.
        let now = Instant::now();
        let mut state = std::mem::take(self.state.get_mut());
        if state.finished || !state.started {
            return;
        }
        let Some(settlement) = self.final_settlement(&mut state, None, now) else { return };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let scope = self.scope.clone();
                runtime.spawn(async move { settlement.settle(&scope).await });
            }
            Err(_) => tracing::warn!(
                session.id = %state.session_id,
                "gpt-live meter dropped outside a tokio runtime; its holds expire by TTL"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use adk_core::{
        InMemoryReceiptSink, InMemorySpendLedger, SpendKey, SpendLedger, SpendLimits, SpendPeriod,
    };

    use super::*;

    fn scope(limit: u64) -> (ModelCallScope, Arc<InMemorySpendLedger>, Arc<InMemoryReceiptSink>) {
        let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), limit);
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

    /// A meter started at a fixed instant, without its clock task, for tests that move time
    /// themselves.
    async fn started(scope: ModelCallScope, id: &str) -> (LiveMeter, impl Fn(u64) -> Instant) {
        let meter = LiveMeter::new(scope, "gpt-live-1.2");
        let start = Instant::now();
        meter.start_at(id, Some("gpt-live-1.2-2026-12-18"), start).await.unwrap();
        (meter, move |s: u64| start + Duration::from_secs(s))
    }

    #[tokio::test]
    async fn minutes_commit_as_they_pass_and_the_close_settles_exactly() {
        let (scope, ledger, sink) = scope(10_000_000);
        let (meter, at) = started(scope, "live_1").await;
        meter.observe_at(&LiveUsage::new(30), at(30)).await.unwrap();
        assert_eq!(spent(&ledger).await, 0);
        meter.observe_at(&LiveUsage::new(61), at(61)).await.unwrap();
        assert_eq!(spent(&ledger).await, 50_834);
        meter.observe_at(&LiveUsage::new(150).with_split(120, 30), at(150)).await.unwrap();
        meter.finish_at(Some(LiveUsage::new(190).with_split(130, 60)), at(190)).await;
        meter.finish_at(None, at(200)).await;
        let total =
            DurationPricing::gpt_live().cost_micro_usd(&DurationUsage::new(130_000, 60_000));
        assert_eq!((spent(&ledger).await, total), (128_334, 128_334));
        assert_eq!(meter.committed().await, DurationUsage::new(130_000, 60_000));

        let receipts = sink.receipts().await;
        let summary: Vec<_> = receipts
            .iter()
            .map(|r| (r.usage.duration_active_ms, r.usage.duration_standby_ms, r.cost_micro_usd))
            .collect();
        assert_eq!(
            summary,
            [
                (61_000, 0, Some(50_834)),
                (59_000, 30_000, Some(59_166)),
                (10_000, 30_000, Some(18_334))
            ]
        );
        let first = &receipts[0];
        assert_eq!(
            (first.provider.as_deref(), first.served_model.as_deref(), first.request_id.as_deref()),
            (Some("openai-live"), Some("gpt-live-1.2-2026-12-18"), Some("live_1"))
        );
    }

    #[tokio::test]
    async fn a_refused_minute_stops_the_session_and_the_rest_is_still_committed() {
        // The first minute's 50,000 fits; the second would hold 100,000 in all.
        let (scope, ledger, _) = scope(90_000);
        let (meter, at) = started(scope, "live_2").await;
        let mut refusals = meter.refusals();
        let refused = meter.observe_at(&LiveUsage::new(61), at(61)).await;
        assert!(
            matches!(refused, Err(RealtimeError::SpendRefused(message)) if message.contains("spend"))
        );
        assert!(refusals.has_changed().unwrap() && meter.is_refused());
        assert!(matches!(meter.refused_error(), Some(RealtimeError::SpendRefused(_))));
        assert_eq!(spent(&ledger).await, 0);
        meter.finish_at(Some(LiveUsage::new(66)), at(66)).await;
        assert_eq!(spent(&ledger).await, 55_000);
        assert!(refusals.borrow_and_update().is_some());
    }

    #[tokio::test]
    async fn the_first_minute_is_refused_before_any_time_is_used() {
        let (scope, _, _) = scope(10_000);
        let meter = Arc::new(LiveMeter::new(scope, "gpt-live-1.2"));
        let refused = meter.start("live_3", None).await;
        assert!(matches!(refused, Err(RealtimeError::SpendRefused(_))));
        assert!(meter.is_refused());
    }

    #[tokio::test]
    async fn a_second_start_is_refused_without_reserving() {
        let (scope, ledger, _) = scope(10_000_000);
        let meter = Arc::new(LiveMeter::new(scope, "gpt-live-1.2"));
        let (first, second) =
            tokio::join!(meter.start("live_9", None), meter.start("live_9", None));
        assert_eq!(
            [first.is_ok(), second.is_ok()].iter().filter(|ok| **ok).count(),
            1,
            "{first:?} {second:?}"
        );
        meter.finish(Some(LiveUsage::new(0))).await;
        assert_eq!(spent(&ledger).await, 0);
        assert_eq!(meter.state.lock().await.holds.len(), 0);
    }

    #[tokio::test]
    async fn the_meter_reserves_on_its_own_clock_without_usage_reports() {
        // Room for two minutes: the clock reserves the second before it starts and is refused
        // the third, although Live never reported usage.
        let (scope, _, _) = scope(100_000);
        let (meter, at) = started(scope, "live_6").await;
        let refusals = meter.refusals();
        assert!(meter.tick_at(at(45)).await);
        assert_eq!(meter.state.lock().await.holds.len(), 1);
        assert!(meter.tick_at(at(55)).await);
        assert_eq!(meter.state.lock().await.holds.len(), 2);
        assert!(meter.tick_at(at(105)).await);
        assert!(!refusals.has_changed().unwrap());
        assert!(!meter.tick_at(at(115)).await, "the third minute does not fit");
        assert!(refusals.has_changed().unwrap());
        assert!(meter.is_refused());
    }

    #[tokio::test(start_paused = true)]
    async fn the_clock_task_runs_without_anyone_reading() {
        let (scope, ledger, _) = scope(100_000);
        let meter = Arc::new(LiveMeter::new(scope, "gpt-live-1.2"));
        meter.start("live_7", None).await.unwrap();
        let mut refusals = meter.refusals();
        tokio::time::timeout(Duration::from_secs(600), refusals.wait_for(Option::is_some))
            .await
            .expect("the clock refuses the third minute")
            .unwrap();
        // Refused 5 s before the third minute, at the 115 s tick.
        assert_eq!(meter.state.lock().await.holds.len(), 2);
        meter.finish(Some(LiveUsage::new(115))).await;
        assert_eq!(spent(&ledger).await, 95_834);
    }

    #[tokio::test]
    async fn rare_reports_still_commit_each_interval_once() {
        let (scope, ledger, sink) = scope(10_000_000);
        let (meter, at) = started(scope, "live_8").await;
        for second in (5..=300).step_by(5) {
            meter.tick_at(at(second)).await;
        }
        assert_eq!(meter.state.lock().await.holds.len(), 6);
        // One report after five minutes commits all five and releases the holds it covered.
        meter.observe_at(&LiveUsage::new(300), at(300)).await.unwrap();
        assert_eq!(spent(&ledger).await, 250_000);
        assert_eq!(meter.state.lock().await.holds.len(), 1);
        meter.finish_at(Some(LiveUsage::new(320)), at(320)).await;
        assert_eq!(spent(&ledger).await, 266_667);
        assert_eq!(sink.receipts().await.len(), 2);
    }

    #[tokio::test]
    async fn a_session_meters_its_usage_reports_and_close() {
        use crate::openai::live::session::tests::{client, mock, receive, reply, started};
        use crate::openai::live::{LiveConfig, LiveEvent};
        use serde_json::json;

        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            let usage = json!({"seconds": 61, "active_seconds": 61, "paused_seconds": 0});
            reply(&mut peer, json!({"type": "session.usage.updated", "usage": usage})).await;
            assert_eq!(receive(&mut peer).await["type"], "session.close");
            let usage = json!({"seconds": 64, "active_seconds": 64, "paused_seconds": 0});
            reply(
                &mut peer,
                json!({"type": "session.closed", "reason": "close_requested", "usage": usage}),
            )
            .await;
        })
        .await;
        let (scope, ledger, sink) = scope(10_000_000);
        let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
        live.attach_meter(LiveMeter::new(scope, "gpt-live-1.2")).await.unwrap();
        assert!(live.attach_meter(LiveMeter::new(ModelCallScope::new(), "x")).await.is_err());
        assert!(matches!(live.next_event().await.unwrap(), LiveEvent::UsageUpdated { .. }));
        assert_eq!(spent(&ledger).await, 50_834);
        live.request_close().await.unwrap();
        assert!(matches!(live.next_event().await.unwrap(), LiveEvent::Closed { .. }));
        assert_eq!(spent(&ledger).await, 53_334);
        assert_eq!(sink.receipts().await.len(), 2);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_refused_first_minute_closes_the_session() {
        use crate::openai::live::LiveConfig;
        use crate::openai::live::session::tests::{client, mock, receive, started};

        let (url, server) = mock(|mut peer, _| async move {
            started(&mut peer).await;
            assert_eq!(receive(&mut peer).await["type"], "session.close");
        })
        .await;
        let (scope, _, _) = scope(1_000);
        let live = client(&url).connect(LiveConfig::new("hi")).await.unwrap();
        let refused = live.attach_meter(LiveMeter::new(scope, "gpt-live-1.2")).await;
        assert!(matches!(refused, Err(RealtimeError::SpendRefused(_))));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn shared_video_is_measured_on_the_client_and_billed_on_top() {
        let (scope, ledger, sink) = scope(10_000_000);
        let (meter, at) = started(scope, "live_5").await;
        meter.video_sharing_at(true, at(30)).await;
        meter.video_sharing_at(true, at(40)).await;
        meter.video_sharing_at(false, at(60)).await;
        meter.video_sharing_at(true, at(90)).await;
        meter.finish_at(Some(LiveUsage::new(120)), at(120)).await;
        // The guide's worked example: 120 s active with 60 s of video is $0.12.
        assert_eq!(spent(&ledger).await, 120_000);
        let receipt = &sink.receipts().await[0];
        assert_eq!(
            (receipt.usage.duration_active_ms, receipt.usage.duration_video_ms),
            (120_000, 60_000)
        );
        assert_eq!(receipt.usage.input_video, 0);
        assert_eq!(meter.committed().await, DurationUsage::new(120_000, 0).with_video_ms(60_000));
    }

    #[tokio::test]
    async fn video_is_free_on_models_that_take_none() {
        let (scope, ledger, _) = scope(10_000_000);
        let meter = LiveMeter::new(scope, "gpt-live-1.1");
        let start = Instant::now();
        meter.start_at("live_11", None, start).await.unwrap();
        meter.video_sharing_at(true, start).await;
        meter.finish_at(Some(LiveUsage::new(60)), start + Duration::from_secs(60)).await;
        assert_eq!(spent(&ledger).await, 50_000);
    }

    #[tokio::test]
    async fn an_end_without_usage_commits_the_time_the_clock_counted() {
        let (scope, ledger, _) = scope(10_000_000);
        let (meter, at) = started(scope, "live_4").await;
        meter.observe_at(&LiveUsage::new(10).with_split(0, 10), at(10)).await.unwrap();
        // 10 s of standby reported, then 8 s unreported, billed as active.
        meter.finish_at(None, at(18)).await;
        assert_eq!(spent(&ledger).await, 10_000);
    }

    #[tokio::test]
    async fn an_end_without_usage_bills_no_more_than_was_reserved() {
        let (scope, ledger, _) = scope(10_000_000);
        let (meter, at) = started(scope, "live_10").await;
        // Nothing reserved the second minute, so an end long after bills the first only.
        meter.finish_at(None, at(3_600)).await;
        assert_eq!(spent(&ledger).await, 50_000);
    }

    #[tokio::test]
    async fn a_dropped_meter_commits_what_it_was_billed() {
        let (scope, ledger, _) = scope(10_000_000);
        let (meter, at) = started(scope, "live_12").await;
        meter.observe_at(&LiveUsage::new(30), at(30)).await.unwrap();
        drop(meter);
        for _ in 0..100 {
            if spent(&ledger).await == 25_000 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(spent(&ledger).await, 25_000);
    }

    #[tokio::test]
    async fn decision_tokens_are_committed_with_their_receipts() {
        let (scope, ledger, sink) = scope(10_000_000);
        let (meter, _) = started(scope, "live_13").await;
        let mut usage = ModalityUsage::default();
        usage.input_text = 1_000_000;
        usage.cache_read = 400_000;
        let receipt = Receipt::new("gpt-6-luna", "sha256:00")
            .with_provider("openai-decisions")
            .with_usage(usage);
        meter.record_decision(&receipt).await;
        // 600,000 uncached at $0.10 per million and 400,000 cached at $0.01.
        assert_eq!(spent(&ledger).await, 60_000 + 4_000);
        let stored = &sink.receipts().await[0];
        assert_eq!(
            (stored.provider.as_deref(), stored.cost_micro_usd),
            (Some("openai-decisions"), Some(64_000))
        );
    }

    #[tokio::test]
    async fn refused_decision_tokens_after_the_last_commit_are_recorded_past_the_cap() {
        // The session's 30 s commit 25,000 of 60,000, and a 64,000 decision read after the
        // end has no hold to ride; a second finds the ledger already over the cap.
        let (scope, ledger, sink) = scope(60_000);
        let (meter, at) = started(scope, "live_15").await;
        meter.finish_at(Some(LiveUsage::new(30)), at(30)).await;
        let mut usage = ModalityUsage::default();
        usage.input_text = 640_000;
        let receipt = Receipt::new("gpt-6-luna", "sha256:00").with_usage(usage);
        meter.record_decision(&receipt).await;
        meter.record_decision(&receipt).await;
        assert_eq!(spent(&ledger).await, 25_000 + 2 * 64_000);
        let costs: Vec<_> = sink.receipts().await.iter().map(|r| r.cost_micro_usd).collect();
        assert_eq!(costs, [Some(25_000), Some(64_000), Some(64_000)]);
    }

    #[tokio::test]
    async fn refused_decision_tokens_ride_the_session_hold_and_close_it() {
        // The first minute holds 50,000 of 60,000: a 64,000 decision cannot be reserved.
        let (scope, ledger, sink) = scope(60_000);
        let (meter, at) = started(scope, "live_14").await;
        let mut usage = ModalityUsage::default();
        usage.input_text = 640_000;
        let receipt = Receipt::new("gpt-6-luna", "sha256:00").with_usage(usage);
        meter.record_decision(&receipt).await;
        assert!(meter.is_refused());
        meter.finish_at(Some(LiveUsage::new(30)), at(30)).await;
        assert_eq!(spent(&ledger).await, 25_000 + 64_000);
        let costs: Vec<_> = sink.receipts().await.iter().map(|r| r.cost_micro_usd).collect();
        assert_eq!(costs, [Some(25_000), Some(64_000)]);
    }
}
