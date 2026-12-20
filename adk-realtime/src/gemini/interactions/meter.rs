//! Token metering of a live interaction in the run's spend ledger and budget.

use adk_core::{
    MeteredUsage, ModalityUsage, ModelCallScope, Receipt, UsageCall, UsageHold, UsageUnit,
    UsageVector, vendor_for_model,
};
use tokio::sync::Mutex;

use super::usage::{InteractionUsage, InteractionsPricing};
use crate::error::{RealtimeError, Result};

/// Tokens each hold reserves at the highest rate of the model's card, about $0.05 on
/// `gemini-live-1`; a report past it still commits its whole cost.
pub(crate) const HOLD_TOKENS: u64 = 4_096;

/// Meters one live interaction by the tokens it reports.
///
/// A hold is reserved before the interaction is created, so a cap that cannot cover a turn
/// refuses the session before anything is sent. A model with no prices reserves an unbounded
/// hold, which any cost cap refuses. Each running total the service reports commits the
/// difference from the last commit, with a [`Receipt`] naming the interaction, and reserves
/// the next hold first: when that reservation is refused, the current hold stays open for the
/// tokens still to be reported and the session ends.
pub(crate) struct InteractionMeter {
    scope: ModelCallScope,
    model: String,
    pricing: Option<InteractionsPricing>,
    state: Mutex<MeterState>,
}

#[derive(Default)]
struct MeterState {
    hold: Option<UsageHold>,
    interaction_id: String,
    committed: InteractionUsage,
    committed_cost: u64,
    reported: InteractionUsage,
    refused: Option<String>,
    finished: bool,
}

impl std::fmt::Debug for InteractionMeter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InteractionMeter")
            .field("model", &self.model)
            .field("pricing", &self.pricing)
            .finish_non_exhaustive()
    }
}

fn refused(code: &str) -> RealtimeError {
    RealtimeError::SpendRefused(format!(
        "Gemini Live Interactions spend was refused ({code}); the session is closing"
    ))
}

impl InteractionMeter {
    /// Reserves the first hold for a session on `model` under `scope`.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SpendRefused`] when the scope refuses it, as an unpriced model under a
    /// cost cap is refused.
    pub(crate) async fn start(
        scope: ModelCallScope,
        model: &str,
        pricing: Option<InteractionsPricing>,
    ) -> Result<Self> {
        let meter = Self {
            scope,
            model: model.strip_prefix("models/").unwrap_or(model).to_string(),
            pricing,
            state: Mutex::new(MeterState::default()),
        };
        let hold = meter.reserve().await?;
        meter.state.lock().await.hold = Some(hold);
        Ok(meter)
    }

    async fn reserve(&self) -> Result<UsageHold> {
        let mut call = UsageCall::new(vendor_for_model(&self.model), self.model.clone());
        if let Some(pricing) = &self.pricing {
            call = call.with_max_cost_micro_usd(
                HOLD_TOKENS.saturating_mul(pricing.max_rate()).div_ceil(1_000_000),
            );
        }
        self.scope.begin_usage(&call).await.map_err(|error| refused(error.code))
    }

    pub(crate) async fn set_interaction(&self, interaction_id: &str) {
        self.state.lock().await.interaction_id = interaction_id.to_string();
    }

    /// The refusal that is ending the session, once one happened.
    pub(crate) async fn refusal(&self) -> Option<RealtimeError> {
        self.state.lock().await.refused.clone().map(RealtimeError::SpendRefused)
    }

    /// Takes a running total: commits what it adds and reserves the next hold.
    ///
    /// # Errors
    ///
    /// [`RealtimeError::SpendRefused`] when the next hold was refused; the session must end.
    pub(crate) async fn observe(&self, total: InteractionUsage) -> Result<()> {
        let mut state = self.state.lock().await;
        if state.finished {
            return Ok(());
        }
        state.reported = state.reported.max(&total);
        if state.refused.is_some() || state.reported == state.committed {
            return Ok(());
        }
        let next = match self.reserve().await {
            Ok(hold) => hold,
            Err(error) => {
                tracing::warn!(error = %error, "gemini interactions spend refused; closing the session");
                if let RealtimeError::SpendRefused(message) = &error {
                    state.refused = Some(message.clone());
                }
                return Err(error);
            }
        };
        let Some(hold) = state.hold.replace(next) else {
            return Ok(());
        };
        let reported = state.reported;
        let usage = self.settle(&mut state, reported, 0);
        drop(state);
        hold.commit(usage).await;
        Ok(())
    }

    /// Commits the rest: `final_total` when the service reported one, and, when the session
    /// ended with output not yet reported, the open hold's bound for it. Releases the hold
    /// when there is nothing to commit. Later calls do nothing.
    pub(crate) async fn finish(&self, final_total: Option<InteractionUsage>, unreported: bool) {
        let settlement = {
            let mut state = self.state.lock().await;
            self.final_settlement(&mut state, final_total, unreported)
        };
        if let Some(settlement) = settlement {
            settlement.settle().await;
        }
    }

    fn final_settlement(
        &self,
        state: &mut MeterState,
        final_total: Option<InteractionUsage>,
        unreported: bool,
    ) -> Option<Settlement> {
        if std::mem::replace(&mut state.finished, true) {
            return None;
        }
        if let Some(total) = final_total {
            state.reported = state.reported.max(&total);
        }
        let hold = state.hold.take()?;
        let unreported = unreported && final_total.is_none();
        if state.reported == state.committed && !unreported {
            return Some(Settlement::Release(hold));
        }
        let bound = match (&self.pricing, unreported) {
            (Some(pricing), true) => {
                HOLD_TOKENS.saturating_mul(pricing.max_rate()).div_ceil(1_000_000)
            }
            (Some(_) | None, _) => 0,
        };
        if unreported {
            tracing::warn!(
                interaction.id = %state.interaction_id,
                "gemini interactions ended mid-turn without a usage report; committing the hold's bound for it"
            );
        }
        let reported = state.reported;
        Some(Settlement::Commit(hold, Box::new(self.settle(state, reported, bound))))
    }

    /// The usage from the last commit up to `total`, plus `extra_cost` for tokens the service
    /// did not report, and its receipt.
    fn settle(
        &self,
        state: &mut MeterState,
        total: InteractionUsage,
        extra_cost: u64,
    ) -> MeteredUsage {
        let delta = total.saturating_sub(&state.committed);
        let cost = self.pricing.map(|pricing| {
            let total_cost = pricing.cost_micro_usd(&total);
            let cost = total_cost.saturating_sub(state.committed_cost).saturating_add(extra_cost);
            state.committed_cost = total_cost;
            cost
        });
        state.committed = total;
        let units = UsageVector::new()
            .with(UsageUnit::InputTokens, delta.input_total)
            .with(UsageUnit::OutputTokens, delta.output_total.saturating_add(delta.thought));
        let mut modality = ModalityUsage::default();
        modality.input_text = delta.input_text;
        modality.input_audio = delta.input_audio;
        modality.input_image = delta.input_media;
        modality.cache_read = delta.cached_total;
        modality.output_text = delta.output_text;
        modality.output_audio = delta.output_audio;
        modality.reasoning = delta.thought;
        let mut receipt = Receipt::new(self.model.clone(), String::new())
            .with_provider(vendor_for_model(&self.model))
            .with_usage(modality)
            .with_request_id(state.interaction_id.clone());
        let mut usage = MeteredUsage::new(units);
        if let Some(cost) = cost {
            receipt = receipt.with_cost_micro_usd(cost);
            usage = usage.with_cost_micro_usd(cost);
        }
        usage.with_receipt(receipt)
    }
}

/// How the meter's last hold is settled.
enum Settlement {
    Commit(UsageHold, Box<MeteredUsage>),
    Release(UsageHold),
}

impl Settlement {
    async fn settle(self) {
        match self {
            Self::Commit(hold, usage) => hold.commit(*usage).await,
            Self::Release(hold) => hold.release().await,
        }
    }
}

impl Drop for InteractionMeter {
    fn drop(&mut self) {
        // A session dropped before its end still commits what was reported. The settlement is
        // built here, so a spawned task dropped unpolled only drops the hold.
        let mut state = std::mem::take(self.state.get_mut());
        let Some(settlement) = self.final_settlement(&mut state, None, false) else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(settlement.settle());
            }
            Err(_) => tracing::warn!(
                "gemini interactions meter dropped outside a tokio runtime; its hold expires by TTL"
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

    fn total(input_text: u64, output_audio: u64) -> InteractionUsage {
        InteractionUsage {
            input_text,
            input_total: input_text,
            output_audio,
            output_total: output_audio,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn reports_commit_their_differences_with_receipts() {
        let (scope, ledger, sink) = scope(10_000_000);
        let meter = InteractionMeter::start(
            scope,
            "gemini-live-1",
            InteractionsPricing::for_model("gemini-live-1"),
        )
        .await
        .unwrap();
        meter.set_interaction("v1_x").await;
        meter.observe(total(1_000, 100)).await.unwrap();
        meter.observe(total(1_000, 100)).await.unwrap();
        meter.observe(total(3_000, 300)).await.unwrap();
        meter.finish(Some(total(3_000, 300)), false).await;
        // 3,000 × 0.75 + 300 × 12.00 = 5,850 micro-USD.
        assert_eq!(spent(&ledger).await, 5_850);
        let receipts = sink.receipts().await;
        let summary: Vec<_> = receipts
            .iter()
            .map(|r| {
                (
                    r.usage.input_text,
                    r.usage.output_audio,
                    r.cost_micro_usd,
                    r.request_id.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [(1_000, 100, Some(1_950), Some("v1_x")), (2_000, 200, Some(3_900), Some("v1_x"))]
        );
        assert_eq!(receipts[0].provider.as_deref(), Some("gemini"));
    }

    #[tokio::test]
    async fn an_unpriced_model_under_a_cost_cap_refuses_to_start() {
        let (scope, ledger, _) = scope(10_000_000);
        let refused = InteractionMeter::start(scope, "gemini-live-duplex-1", None).await;
        assert!(matches!(refused, Err(RealtimeError::SpendRefused(_))), "{refused:?}");
        assert_eq!(spent(&ledger).await, 0);
    }

    #[tokio::test]
    async fn a_cap_too_small_for_one_hold_refuses_to_start() {
        let (scope, _, _) = scope(10_000);
        let refused = InteractionMeter::start(
            scope,
            "gemini-live-1",
            Some(InteractionsPricing::gemini_live_1()),
        )
        .await;
        assert!(matches!(refused, Err(RealtimeError::SpendRefused(_))));
    }

    #[tokio::test]
    async fn a_refused_hold_keeps_the_current_one_for_the_rest() {
        // Room for the first hold (49,152) and one commit, not a second hold.
        let (scope, ledger, sink) = scope(60_000);
        let meter = InteractionMeter::start(
            scope,
            "gemini-live-1",
            Some(InteractionsPricing::gemini_live_1()),
        )
        .await
        .unwrap();
        let refused = meter.observe(total(10_000, 1_000)).await;
        assert!(matches!(refused, Err(RealtimeError::SpendRefused(_))));
        assert!(meter.refusal().await.is_some());
        meter.finish(Some(total(10_000, 1_000)), false).await;
        assert_eq!(spent(&ledger).await, 19_500);
        assert_eq!(sink.receipts().await.len(), 1);
    }

    #[tokio::test]
    async fn an_end_mid_turn_without_a_report_commits_the_hold_bound() {
        let (scope, ledger, sink) = scope(10_000_000);
        let meter = InteractionMeter::start(
            scope,
            "gemini-live-1",
            Some(InteractionsPricing::gemini_live_1()),
        )
        .await
        .unwrap();
        meter.observe(total(1_000, 0)).await.unwrap();
        meter.finish(None, true).await;
        assert_eq!(spent(&ledger).await, 750 + 49_152);
        assert_eq!(sink.receipts().await.last().and_then(|r| r.cost_micro_usd), Some(49_152));
    }

    #[tokio::test]
    async fn an_idle_end_releases_the_hold() {
        // Room for one hold at a time.
        let (scope, ledger, sink) = scope(50_000);
        let pricing = Some(InteractionsPricing::gemini_live_1());
        let meter = InteractionMeter::start(scope.clone(), "gemini-live-1", pricing).await.unwrap();
        meter.finish(None, false).await;
        meter.finish(None, true).await;
        assert_eq!(spent(&ledger).await, 0);
        assert!(sink.receipts().await.is_empty());
        let again = InteractionMeter::start(scope.clone(), "gemini-live-1", pricing).await.unwrap();
        drop(again);
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        InteractionMeter::start(scope, "gemini-live-1", pricing).await.unwrap();
    }
}
