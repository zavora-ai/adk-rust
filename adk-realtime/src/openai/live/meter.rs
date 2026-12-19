//! Duration metering of a GPT-Live session in the run's spend ledger and budget.

use adk_core::{
    MeteredUsage, ModalityUsage, ModelCallScope, Receipt, RunConfig, UsageCall, UsageHold,
    UsageUnit, UsageVector, vendor_for_model,
};
use tokio::sync::Mutex;

use super::events::LiveUsage;
use crate::error::{RealtimeError, Result};
use crate::metering::{DurationPricing, DurationUsage};

/// The provider GPT-Live receipts name, as `adk-model`'s rate card prices them.
const RECEIPT_PROVIDER: &str = "openai-live";
/// Billed time between commits, and the time each hold reserves ahead.
const MINUTE_MS: u64 = 60_000;

/// Meters one GPT-Live session by the time it bills: active and standby minutes, per second.
///
/// Attached with [`LiveSession::attach_meter`](super::LiveSession::attach_meter), it reserves
/// the next billed minute in the scope's spend ledger and budget before that minute is
/// used, and commits the time `session.usage.updated` reports about once a minute, each
/// commit with a [`Receipt`] naming the session as its request. The final commit uses the
/// usage `session.closed` reports.
///
/// | Event | What the meter does |
/// |-------|---------------------|
/// | attach | Reserves the first minute; a refusal fails the attach and asks Live to close |
/// | a usage report a minute past the last commit | Reserves the next minute, then commits the time since the last commit; a refused reservation returns [`RealtimeError::SpendRefused`] and asks Live to close |
/// | `session.closed` | Commits the rest of the reported time |
/// | an end without a usage report, such as a dropped socket | Commits the time last reported, and at least the minute held, since the unreported time was billed |
///
/// Units are [`UsageUnit::AudioMillis`] for active time and [`UsageUnit::VideoMillis`] for
/// video; standby time has no unit yet, so it counts in the cost and in the receipt's
/// [`ModalityUsage::duration_standby_ms`] only.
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
    state: Mutex<MeterState>,
}

#[derive(Default)]
struct MeterState {
    hold: Option<UsageHold>,
    session_id: String,
    served_model: Option<String>,
    /// The session totals committed so far.
    committed: DurationUsage,
    /// The latest session totals reported.
    reported: DurationUsage,
    refused: bool,
    finished: bool,
}

impl std::fmt::Debug for LiveMeter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveMeter")
            .field("model", &self.model)
            .field("pricing", &self.pricing)
            .finish_non_exhaustive()
    }
}

impl LiveMeter {
    /// A meter for a session on `model` under `scope`, at GPT-Live's published prices.
    pub fn new(scope: ModelCallScope, model: impl Into<String>) -> Self {
        Self {
            scope,
            model: model.into(),
            pricing: DurationPricing::gpt_live(),
            state: Mutex::new(MeterState::default()),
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

    /// The session time committed so far.
    pub async fn committed(&self) -> DurationUsage {
        self.state.lock().await.committed
    }

    /// The most one minute of session time can cost.
    fn minute_bound(&self) -> u64 {
        let active = self.pricing.cost_micro_usd(&DurationUsage::new(MINUTE_MS, 0));
        let standby = self.pricing.cost_micro_usd(&DurationUsage::new(0, MINUTE_MS));
        active.max(standby)
    }

    async fn reserve(&self) -> Result<UsageHold> {
        let call = UsageCall::new(vendor_for_model(&self.model), self.model.clone())
            .with_max_cost_micro_usd(self.minute_bound())
            .with_units(UsageVector::new().with(UsageUnit::AudioMillis, MINUTE_MS));
        self.scope.begin_usage(&call).await.map_err(|error| {
            RealtimeError::SpendRefused(format!(
                "the next GPT-Live minute was refused ({}); the session is closing",
                error.code
            ))
        })
    }

    /// Reserves the first minute of session `session_id`.
    pub(crate) async fn start(&self, session_id: &str, served_model: Option<&str>) -> Result<()> {
        let hold = self.reserve().await?;
        let mut state = self.state.lock().await;
        state.hold = Some(hold);
        state.session_id = session_id.to_string();
        state.served_model = served_model.map(str::to_string);
        Ok(())
    }

    /// Takes a usage report, committing the time since the last commit once a minute of it
    /// has passed and the next minute is reserved.
    pub(crate) async fn observe(&self, usage: &LiveUsage) -> Result<()> {
        let mut state = self.state.lock().await;
        state.reported = state.reported.max(&usage.duration());
        if state.finished
            || state.refused
            || state.reported.billed_ms() < state.committed.billed_ms().saturating_add(MINUTE_MS)
        {
            return Ok(());
        }
        match self.reserve().await {
            Ok(next) => {
                let total = state.reported;
                if let Some(hold) = state.hold.replace(next) {
                    let cost = self.cost_between(&state.committed, &total);
                    hold.commit(self.usage(&state, &total, cost)).await;
                }
                state.committed = total;
                Ok(())
            }
            Err(error) => {
                // The open hold stays to absorb the rest of the session's time.
                state.refused = true;
                Err(error)
            }
        }
    }

    /// Commits the rest of the session's time: `final_usage` when Live reported it, else
    /// the time last reported and at least the minute held. Later calls do nothing.
    pub(crate) async fn finish(&self, final_usage: Option<LiveUsage>) {
        let mut state = self.state.lock().await;
        if std::mem::replace(&mut state.finished, true) {
            return;
        }
        let Some(hold) = state.hold.take() else {
            return;
        };
        let total = match final_usage {
            Some(usage) => state.reported.max(&usage.duration()),
            None => state.reported,
        };
        let mut cost = self.cost_between(&state.committed, &total);
        if final_usage.is_none() {
            cost = cost.max(self.minute_bound());
        }
        hold.commit(self.usage(&state, &total, cost)).await;
        state.reported = total;
        state.committed = total;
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
        modality.input_video = delta.video_ms;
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

    #[tokio::test]
    async fn minutes_commit_as_they_pass_and_the_close_settles_exactly() {
        let (scope, ledger, sink) = scope(10_000_000);
        let meter = LiveMeter::new(scope, "gpt-live-1.2");
        meter.start("live_1", Some("gpt-live-1.2-2026-12-18")).await.unwrap();
        meter.observe(&LiveUsage::new(30)).await.unwrap();
        assert_eq!(spent(&ledger).await, 0);
        meter.observe(&LiveUsage::new(61)).await.unwrap();
        assert_eq!(spent(&ledger).await, 50_834);
        meter.observe(&LiveUsage::new(150).with_split(120, 30)).await.unwrap();
        meter.finish(Some(LiveUsage::new(190).with_split(130, 60))).await;
        meter.finish(None).await;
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
        let meter = LiveMeter::new(scope, "gpt-live-1.2");
        meter.start("live_2", None).await.unwrap();
        let refused = meter.observe(&LiveUsage::new(61)).await;
        assert!(
            matches!(refused, Err(RealtimeError::SpendRefused(message)) if message.contains("spend"))
        );
        assert_eq!(spent(&ledger).await, 0);
        meter.finish(Some(LiveUsage::new(66))).await;
        assert_eq!(spent(&ledger).await, 55_000);
    }

    #[tokio::test]
    async fn the_first_minute_is_refused_before_any_time_is_used() {
        let (scope, _, _) = scope(10_000);
        let refused = LiveMeter::new(scope, "gpt-live-1.2").start("live_3", None).await;
        assert!(matches!(refused, Err(RealtimeError::SpendRefused(_))));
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
    async fn an_end_without_usage_commits_at_least_the_minute_held() {
        let (scope, ledger, _) = scope(10_000_000);
        let meter = LiveMeter::new(scope, "gpt-live-1.2");
        meter.start("live_4", None).await.unwrap();
        meter.observe(&LiveUsage::new(10)).await.unwrap();
        meter.finish(None).await;
        assert_eq!(spent(&ledger).await, 50_000);
    }
}
