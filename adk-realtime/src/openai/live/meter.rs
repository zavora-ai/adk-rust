//! Duration metering of a GPT-Live session in the run's spend ledger and budget.

use adk_core::{
    MeteredUsage, ModalityUsage, ModelCallScope, Receipt, RunConfig, UsageCall, UsageHold,
    UsageUnit, UsageVector, vendor_for_model,
};
use tokio::sync::Mutex;
use tokio::time::Instant;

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
    /// Video time of sharing spans that ended.
    video_ms: u64,
    /// When the sharing span in progress began.
    video_since: Option<Instant>,
    refused: bool,
    finished: bool,
}

impl MeterState {
    /// Video shared up to `now`.
    fn video_ms_at(&self, now: Instant) -> u64 {
        let open = self.video_since.map_or(0, |since| {
            u64::try_from(now.saturating_duration_since(since).as_millis()).unwrap_or(u64::MAX)
        });
        self.video_ms.saturating_add(open)
    }

    /// `usage` reported at `now`, with the video time measured so far.
    fn with_video(&self, usage: DurationUsage, now: Instant) -> DurationUsage {
        usage.max(&DurationUsage::default().with_video_ms(self.video_ms_at(now)))
    }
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
        self.scope.begin_usage(&call).await.map_err(|error| {
            RealtimeError::SpendRefused(format!(
                "the next GPT-Live minute was refused ({}); the session is closing",
                error.code
            ))
        })
    }

    /// Reserves the first minute of session `session_id`.
    pub(crate) async fn start(&self, session_id: &str, served_model: Option<&str>) -> Result<()> {
        let hold = self.reserve(false).await?;
        let mut state = self.state.lock().await;
        state.hold = Some(hold);
        state.session_id = session_id.to_string();
        state.served_model = served_model.map(str::to_string);
        Ok(())
    }

    /// Takes a usage report, committing the time since the last commit once a minute of it
    /// has passed and the next minute is reserved.
    pub(crate) async fn observe(&self, usage: &LiveUsage) -> Result<()> {
        self.observe_at(usage, Instant::now()).await
    }

    async fn observe_at(&self, usage: &LiveUsage, now: Instant) -> Result<()> {
        let mut state = self.state.lock().await;
        state.reported = state.reported.max(&state.with_video(usage.duration(), now));
        if state.finished
            || state.refused
            || state.reported.billed_ms() < state.committed.billed_ms().saturating_add(MINUTE_MS)
        {
            return Ok(());
        }
        match self.reserve(state.video_since.is_some()).await {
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
        self.finish_at(final_usage, Instant::now()).await;
    }

    async fn finish_at(&self, final_usage: Option<LiveUsage>, now: Instant) {
        let mut state = self.state.lock().await;
        if std::mem::replace(&mut state.finished, true) {
            return;
        }
        let Some(hold) = state.hold.take() else {
            return;
        };
        let reported = final_usage.map_or_else(DurationUsage::default, |usage| usage.duration());
        let total = state.reported.max(&state.with_video(reported, now));
        let mut cost = self.cost_between(&state.committed, &total);
        if final_usage.is_none() {
            cost = cost.max(self.minute_bound(state.video_since.is_some()));
        }
        hold.commit(self.usage(&state, &total, cost)).await;
        state.reported = total;
        state.committed = total;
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
    async fn shared_video_is_measured_on_the_client_and_billed_on_top() {
        let (scope, ledger, sink) = scope(10_000_000);
        let meter = LiveMeter::new(scope, "gpt-live-1.2");
        let start = Instant::now();
        let at = |s: u64| start + std::time::Duration::from_secs(s);
        meter.start("live_5", None).await.unwrap();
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
    async fn an_end_without_usage_commits_at_least_the_minute_held() {
        let (scope, ledger, _) = scope(10_000_000);
        let meter = LiveMeter::new(scope, "gpt-live-1.2");
        meter.start("live_4", None).await.unwrap();
        meter.observe(&LiveUsage::new(10)).await.unwrap();
        meter.finish(None).await;
        assert_eq!(spent(&ledger).await, 50_000);
    }
}
