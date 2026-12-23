//! Metering for every model call made on behalf of a run.
//!
//! `LlmAgent` and `CodeActAgent` turns, context compaction summaries, MCP sampling
//! and LLM routing all go through a [`ModelCallScope`], which applies the run's
//! [`BudgetTracker`] and spend ledger as two gates:
//!
//! | Step | Budget ([`RunConfig::budget_tracker`]) | Spend ledger ([`RunConfig::spend_ledger`]) |
//! |------|----------------------------------------|--------------------------------------------|
//! | Before the call | [`BudgetTracker::begin_model_call`] refuses a call over the limit | [`SpendLedger::reserve`] holds the call's upper-bound cost ([`Llm::max_cost_micro_usd`]) or refuses the call |
//! | After the call | the call's usage and cost are counted once | the reported cost is committed under `LlmResponse::provider` |
//! | Call failed after the provider billed it ([`AdkError::usage_metadata`]) | the usage and cost the error reports are counted once | the cost the error reports is committed under `ErrorDetails::provider` |
//! | Call failed | — | the hold is released |
//!
//! A refused call is never sent to the provider.
//!
//! # Hard caps
//!
//! The hold is an upper bound on the call's cost, so the committed cost never exceeds it
//! and a spend cap is never overshot. A call the model cannot bound (an unpriced model)
//! reserves [`UNBOUNDED_HOLD_MICRO_USD`]: any cap that covers the call refuses it, so it
//! runs only where no cap applies, and commits its reported cost or the
//! [`LlmSpendEstimate`] when it reports none.
//!
//! # Reaching the scope
//!
//! - [`ModelCallScope::generate`] meters one call explicitly.
//! - [`ModelCallScope::within`] makes the scope current for a future; inside it,
//!   [`generate_metered`] and [`MeteredLlm`] meter against it. The runner wraps
//!   its compaction calls this way, the MCP client wraps sampling requests, and
//!   `LlmAgent`, `CodeActAgent` and the realtime runtimes wrap every tool call in the
//!   run's scope ([`ModelCallScope::within_tool`]).
//!
//! # Calls billed in units
//!
//! Image generation, transcription and speech synthesis are billed per image, per second
//! of audio or per character, not per token. [`ModelCallScope::meter`] (or
//! [`meter_usage`], against the current scope) applies the same two gates to them:
//!
//! | Step | Budget | Spend ledger |
//! |------|--------|--------------|
//! | Before the call | refuses when a limit is reached, when the call has no known price under a cost cap, or when [`UsageCall::units`] would take a unit past its cap ([`RunBudget::max_units`](crate::RunBudget::max_units)); otherwise holds those units | reserves [`UsageCall::max_cost_micro_usd`], or [`UNBOUNDED_HOLD_MICRO_USD`] without a price |
//! | After the call | counts its cost, tokens and [`UsageVector`] in place of the units it held | commits [`MeteredUsage::cost_micro_usd`] |
//! | Call failed | returns the units it held | the hold is released |
//!
//! Units are counted in the budget ([`BudgetTracker::units`]) and never in the ledger,
//! whose amounts are micro-USD only. A unit call is not a model call.
//!
//! # Receipts
//!
//! Every call a scope meters produces one [`Receipt`]: the model requested and served, the
//! tier served, usage by modality with cache reads and writes, the cost, the provider's
//! request id, a digest of the input and the acting agent ([`crate::receipt`] lists where each
//! comes from). A scope meters when it has a budget, a spend ledger or a [`ReceiptSink`]. The
//! input is digested only for a sink, or a [`DecisionTurn`](crate::DecisionTurn): the digest
//! reads the whole request, and counting a budget needs none.
//!
//! | Call | Receipt built from | Delivered |
//! |------|--------------------|-----------|
//! | Model call ([`generate_one_call`](ModelCallScope::generate_one_call)) | the request, before it is sent, and the call's responses | attached to the turn-complete response at `provider_metadata["adk"]["receipt"]`, then stored in each of the scope's sinks; a stream that ends without one, or is dropped, stores it only |
//! | Call billed in units ([`meter`](ModelCallScope::meter)) | [`MeteredUsage::receipt`], or the [`UsageCall`] and its [`MeteredUsage`] | stored in each of the scope's sinks |
//! | Model call the provider billed and the client rejected ([`AdkError::usage_metadata`]) | the request, and the usage and provider the error reports | stored in each of the scope's sinks before the caller sees the error |
//! | A call that never reached the provider | — | nothing |
//!
//! A sink that fails is logged at `warn`; the call's response is delivered unchanged.
//!
//! # Example
//!
//! ```
//! use std::sync::Arc;
//! use adk_core::{BudgetTracker, InMemorySpendLedger, ModelCallScope, RunBudget, RunConfig};
//!
//! let config = RunConfig::builder()
//!     .spend_ledger(Arc::new(InMemorySpendLedger::default()))
//!     .build();
//! let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_model_calls(10)));
//! let scope = ModelCallScope::for_run(&config, "my-app", "assistant").with_budget(tracker);
//! assert!(!scope.is_unmetered());
//! assert_eq!(scope.spend_key("gemini-3.8-flash").unwrap().vendor.as_deref(), Some("gemini"));
//! ```

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;

use crate::{
    AdkError, AgentId, BudgetTracker, GovernanceControl, Llm, LlmRequest, LlmResponse,
    LlmResponseStream, Receipt, ReceiptSink, ReservationId, Result, RunConfig, SpendKey,
    SpendLedger, ToolContext, UsageVector,
    budget::meter_stream,
    receipt::{ReceiptDraft, record_receipt},
    schema_adapter::SchemaAdapter,
    usd_to_micro_usd,
};

/// Hold reserved for a model call whose cost cannot be bounded.
///
/// It exceeds every cap, so a ledger refuses it wherever a limit covers the call, and it
/// fits the signed 64-bit storage of the SQL ledgers.
pub const UNBOUNDED_HOLD_MICRO_USD: u64 = i64::MAX as u64;

/// What an unbounded model call commits when its response reports no cost.
///
/// Calls with a cost bound ([`Llm::max_cost_micro_usd`]) reserve and, when no cost is
/// reported, commit that bound. A call without one reserves [`UNBOUNDED_HOLD_MICRO_USD`],
/// which only an uncapped key accepts, and commits this estimate when its response
/// reports no cost: `max_output_tokens × price` when the request caps output tokens and an
/// output price is set, otherwise `per_call_micro_usd`.
///
/// # Example
///
/// ```rust
/// use adk_core::{LlmRequest, LlmSpendEstimate};
///
/// let estimate = LlmSpendEstimate::per_call(20_000).with_output_price(10_000_000);
/// let mut request = LlmRequest::new("gemini-3.8-flash", vec![]);
/// assert_eq!(estimate.estimate(&request), 20_000);
///
/// request.config = Some(adk_core::GenerateContentConfig {
///     max_output_tokens: Some(4_096),
///     ..Default::default()
/// });
/// assert_eq!(estimate.estimate(&request), 40_960);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LlmSpendEstimate {
    /// Reserved when the request has no output cap or no output price is set.
    pub per_call_micro_usd: u64,
    /// Output price in micro-USD per million tokens, applied to `max_output_tokens`.
    pub output_micro_usd_per_million_tokens: Option<u64>,
}

impl LlmSpendEstimate {
    /// Default per-call hold: 0.05 USD.
    pub const DEFAULT_PER_CALL_MICRO_USD: u64 = 50_000;

    /// Reserves a fixed amount before every call.
    pub fn per_call(micro_usd: u64) -> Self {
        Self { per_call_micro_usd: micro_usd, output_micro_usd_per_million_tokens: None }
    }

    /// Sizes the hold from the request's `max_output_tokens` at this output price.
    pub fn with_output_price(mut self, micro_usd_per_million_tokens: u64) -> Self {
        self.output_micro_usd_per_million_tokens = Some(micro_usd_per_million_tokens);
        self
    }

    /// Returns the amount to reserve for `request`.
    pub fn estimate(&self, request: &LlmRequest) -> u64 {
        let max_output_tokens = request
            .config
            .as_ref()
            .and_then(|config| config.max_output_tokens)
            .and_then(|tokens| u64::try_from(tokens).ok());
        match (max_output_tokens, self.output_micro_usd_per_million_tokens) {
            (Some(tokens), Some(price)) => tokens.saturating_mul(price).div_ceil(1_000_000),
            _ => self.per_call_micro_usd,
        }
    }
}

impl Default for LlmSpendEstimate {
    fn default() -> Self {
        Self::per_call(Self::DEFAULT_PER_CALL_MICRO_USD)
    }
}

/// Vendor a model call is reserved under, read from the model id's family prefix.
///
/// The vendor must be known before the call so a vendor cap can refuse it. Ids routed
/// through an aggregator name the model's maker, not the aggregator; the committed cost
/// moves to the provider the response reports.
///
/// # Example
///
/// ```
/// use adk_core::vendor_for_model;
///
/// assert_eq!(vendor_for_model("models/gemini-3.8-flash"), "gemini");
/// assert_eq!(vendor_for_model("grok-4.6"), "xai");
/// assert_eq!(vendor_for_model("muse-spark-1.3"), "muse");
/// assert_eq!(vendor_for_model("my-fine-tune"), "unknown");
/// ```
pub fn vendor_for_model(model: &str) -> &'static str {
    let name = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| name.starts_with(prefix));
    if starts(&["gemini"]) {
        "gemini"
    } else if starts(&["claude"]) {
        "anthropic"
    } else if starts(&["gpt-", "chatgpt", "o1", "o3", "o4", "codex"]) {
        "openai"
    } else if starts(&["deepseek"]) {
        "deepseek"
    } else if starts(&["grok"]) {
        "xai"
    } else if starts(&["mistral", "magistral", "codestral", "devstral", "ministral", "pixtral"]) {
        "mistral"
    } else if starts(&["muse-"]) {
        "muse"
    } else {
        "unknown"
    }
}

/// A spend-ledger hold for one model call, settled from the responses it observes.
///
/// | What the hold observed | Ledger action on [`settle`](Self::settle) |
/// |------------------------|--------------------------------------------|
/// | A response reporting `usage_metadata.cost` | Commit that cost |
/// | An error reporting usage ([`observe_error`](Self::observe_error)) | Commit the cost it reports, or the estimate when it reports none |
/// | Responses, but no cost | Commit the estimate and log a warning |
/// | No response (the call failed) | Release |
///
/// When a response names a provider other than the reserved vendor (for example `bedrock`
/// serving a Claude model), the cost is committed under that provider. If a limit refuses
/// even a zero-amount reservation under the reported provider, the cost is committed under
/// the reserved vendor instead and a warning is logged.
///
/// A hold dropped unsettled settles on the current Tokio runtime; outside a runtime it
/// expires by the ledger's reservation TTL.
///
/// # Example
///
/// ```
/// use std::sync::Arc;
/// use adk_core::{InMemorySpendLedger, LlmResponse, ModelSpendHold, SpendKey, SpendLedger, SpendPeriod, UsageMetadata};
///
/// # async fn demo() -> adk_core::Result<()> {
/// let ledger = Arc::new(InMemorySpendLedger::default());
/// let key = SpendKey::org("acme").with_vendor("gemini");
/// let mut hold = ModelSpendHold::reserve(ledger.clone(), key, 50_000).await?;
///
/// let mut response = LlmResponse::default();
/// response.usage_metadata = Some(UsageMetadata { cost: Some(0.002), ..Default::default() });
/// hold.observe(&response);
/// hold.settle().await;
/// assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await?, 2_000);
/// # Ok(())
/// # }
/// ```
pub struct ModelSpendHold {
    inner: Option<HoldState>,
}

struct HoldState {
    ledger: Arc<dyn SpendLedger>,
    reservation: ReservationId,
    key: SpendKey,
    estimate: u64,
    saw_response: bool,
    cost_micro_usd: Option<u64>,
    provider: Option<String>,
}

impl fmt::Debug for ModelSpendHold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("ModelSpendHold");
        if let Some(state) = &self.inner {
            debug
                .field("reservation", &state.reservation)
                .field("key", &state.key)
                .field("estimate", &state.estimate)
                .field("cost_micro_usd", &state.cost_micro_usd);
        }
        debug.finish_non_exhaustive()
    }
}

impl ModelSpendHold {
    /// Reserves `estimate_micro_usd` under `key`.
    ///
    /// # Errors
    ///
    /// Returns the ledger's error, such as [`SPEND_LIMIT_EXCEEDED_CODE`](crate::SPEND_LIMIT_EXCEEDED_CODE),
    /// when the reservation is refused.
    pub async fn reserve(
        ledger: Arc<dyn SpendLedger>,
        key: SpendKey,
        estimate_micro_usd: u64,
    ) -> Result<Self> {
        let reservation = ledger.reserve(&key, estimate_micro_usd).await.inspect_err(|error| {
            tracing::warn!(error = %error, spend.key = %key, "model call refused by spend ledger");
        })?;
        Ok(Self {
            inner: Some(HoldState {
                ledger,
                reservation,
                key,
                estimate: estimate_micro_usd,
                saw_response: false,
                cost_micro_usd: None,
                provider: None,
            }),
        })
    }

    /// Commits `micro_usd`, instead of the reserved amount, when no response reports a cost.
    pub fn with_unpriced_commit(mut self, micro_usd: u64) -> Self {
        if let Some(state) = self.inner.as_mut() {
            state.estimate = micro_usd;
        }
        self
    }

    /// The key the hold was reserved under.
    pub fn key(&self) -> Option<&SpendKey> {
        self.inner.as_ref().map(|state| &state.key)
    }

    /// Records the cost and provider a response reports.
    pub fn observe(&mut self, response: &LlmResponse) {
        let Some(state) = self.inner.as_mut() else {
            return;
        };
        state.saw_response = true;
        if let Some(cost) = response.usage_metadata.as_ref().and_then(|usage| usage.cost) {
            state.cost_micro_usd = usd_to_micro_usd(cost);
        }
        if let Some(provider) = &response.provider {
            state.provider = Some(provider.clone());
        }
    }

    /// Records the cost and provider an error of the call reports.
    ///
    /// An error that carries usage ([`AdkError::usage_metadata`]) stands for a response the
    /// provider billed before the client rejected it, so the hold commits its cost under
    /// the error's provider (`details.provider`). An error without usage changes nothing.
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    /// use adk_core::{AdkError, InMemorySpendLedger, ModelSpendHold, SpendKey, SpendLedger, SpendPeriod, UsageMetadata};
    ///
    /// # async fn demo() -> adk_core::Result<()> {
    /// let ledger = Arc::new(InMemorySpendLedger::default());
    /// let mut hold = ModelSpendHold::reserve(ledger.clone(), SpendKey::org("acme"), 50_000).await?;
    ///
    /// let usage = UsageMetadata { total_token_count: 10, cost: Some(0.001), ..Default::default() };
    /// hold.observe_error(&AdkError::model("unfinished tool call").with_usage_metadata(usage));
    /// hold.settle().await;
    /// assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await?, 1_000);
    /// # Ok(())
    /// # }
    /// ```
    pub fn observe_error(&mut self, error: &AdkError) {
        let Some(state) = self.inner.as_mut() else {
            return;
        };
        let Some(usage) = error.usage_metadata() else {
            return;
        };
        state.saw_response = true;
        if let Some(cost) = usage.cost {
            state.cost_micro_usd = usd_to_micro_usd(cost);
        }
        if let Some(provider) = &error.details.provider {
            state.provider = Some(provider.clone());
        }
    }

    /// Records that the call completed at `cost_micro_usd`, or at an unknown cost.
    ///
    /// For calls that report no [`LlmResponse`], such as the unit-billed calls of
    /// [`ModelCallScope::meter`].
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    /// use adk_core::{InMemorySpendLedger, ModelSpendHold, SpendKey, SpendLedger, SpendPeriod};
    ///
    /// # async fn demo() -> adk_core::Result<()> {
    /// let ledger = Arc::new(InMemorySpendLedger::default());
    /// let mut hold = ModelSpendHold::reserve(ledger.clone(), SpendKey::org("acme"), 20_000).await?;
    /// hold.observe_cost(Some(10_000));
    /// hold.settle().await;
    /// assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await?, 10_000);
    /// # Ok(())
    /// # }
    /// ```
    pub fn observe_cost(&mut self, cost_micro_usd: Option<u64>) {
        let Some(state) = self.inner.as_mut() else {
            return;
        };
        state.saw_response = true;
        if cost_micro_usd.is_some() {
            state.cost_micro_usd = cost_micro_usd;
        }
    }

    /// Commits the observed cost, or releases the hold when no response arrived.
    ///
    /// Returns the provider the cost was reported under when it differs from the reserved
    /// vendor, so a caller can reserve later calls of the same model under it.
    pub async fn settle(mut self) -> Option<String> {
        let state = self.inner.take()?;
        // One task: a caller dropped between the ledger calls would lose the cost.
        crate::run_on_own_task(state.settle()).await
    }
}

impl HoldState {
    async fn settle(self) -> Option<String> {
        let Self { ledger, reservation, key, estimate, saw_response, cost_micro_usd, provider } =
            self;
        if !saw_response {
            if let Err(error) = ledger.release(reservation).await {
                tracing::warn!(error = %error, spend.key = %key, "failed to release model spend reservation");
            }
            return None;
        }
        let amount = match cost_micro_usd {
            Some(amount) => amount,
            // A model that bounds its cost at zero, such as local inference, reports none.
            None if estimate == 0 => {
                tracing::debug!(
                    spend.key = %key,
                    "model response reported no cost; committing its zero bound"
                );
                0
            }
            None => {
                tracing::warn!(
                    spend.key = %key,
                    spend.estimate_micro_usd = estimate,
                    "model response reported no cost; committing the reserved bound or estimate"
                );
                estimate
            }
        };
        let reported = provider.filter(|provider| key.vendor.as_deref() != Some(provider));
        if let Some(provider) = &reported {
            let corrected = key.clone().with_vendor(provider.clone());
            // A zero hold places the committed cost under the reported provider; the
            // estimate's hold is released only once the cost is recorded there.
            match ledger.reserve(&corrected, 0).await {
                Ok(corrected_reservation) => {
                    match ledger.commit(corrected_reservation, amount).await {
                        Ok(()) => {
                            if let Err(error) = ledger.release(reservation).await {
                                tracing::warn!(error = %error, spend.key = %key, "failed to release model spend reservation");
                            }
                            return reported;
                        }
                        Err(error) => tracing::warn!(
                            error = %error,
                            spend.key = %corrected,
                            "failed to commit model spend under the reported provider; committing under the reserved vendor"
                        ),
                    }
                }
                Err(error) => tracing::warn!(
                    error = %error,
                    spend.key = %corrected,
                    "spend ledger refused the reported provider; committing under the reserved vendor"
                ),
            }
        }
        if let Err(error) = ledger.commit(reservation, amount).await {
            tracing::error!(
                error = %error,
                spend.key = %key,
                spend.amount_micro_usd = amount,
                "failed to commit model spend"
            );
        }
        reported
    }
}

impl Drop for ModelSpendHold {
    fn drop(&mut self) {
        let Some(state) = self.inner.take() else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    state.settle().await;
                });
            }
            Err(_) => tracing::warn!(
                spend.key = %state.key,
                "model spend hold dropped outside a tokio runtime; it expires by TTL"
            ),
        }
    }
}

/// Spend attribution for the model calls of a [`ModelCallScope`].
#[derive(Clone)]
struct SpendScope {
    ledger: Arc<dyn SpendLedger>,
    org: String,
    agent: Option<String>,
    estimate: LlmSpendEstimate,
}

/// The budget and spend ledger that model calls made on behalf of a run count against.
///
/// Built from a run's [`RunConfig`] with [`for_run`](Self::for_run), or assembled
/// explicitly for calls made outside any run. An empty scope meters nothing.
///
/// # Example
///
/// ```
/// use std::sync::Arc;
/// use adk_core::{BudgetTracker, InMemorySpendLedger, ModelCallScope, RunBudget};
///
/// let scope = ModelCallScope::new()
///     .with_budget(Arc::new(BudgetTracker::new(RunBudget::new().max_cost_usd(1.0))))
///     .with_spend_ledger(Arc::new(InMemorySpendLedger::default()), "acme")
///     .with_agent("mcp-sampling");
/// assert_eq!(scope.spend_key("claude-haiku-4-5").unwrap().agent.as_deref(), Some("mcp-sampling"));
/// ```
#[derive(Clone, Default)]
pub struct ModelCallScope {
    budget: Option<Arc<BudgetTracker>>,
    spend: Option<SpendScope>,
    governance: Vec<GovernanceControl>,
    receipt_sinks: Vec<Arc<dyn ReceiptSink>>,
    acting_agent: Option<AgentId>,
    /// Whether the caller reads the receipts off the responses, so they carry an input digest
    /// even without a sink.
    reads_receipts: bool,
}

impl fmt::Debug for ModelCallScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelCallScope")
            .field("budget", &self.budget.as_ref().map(|tracker| tracker.budget()))
            .field("spend_org", &self.spend.as_ref().map(|spend| spend.org.as_str()))
            .field("spend_agent", &self.spend.as_ref().and_then(|spend| spend.agent.as_deref()))
            .field("governance", &self.governance.len())
            .field("receipt_sinks", &self.receipt_sinks.len())
            .field("acting_agent", &self.acting_agent)
            .finish()
    }
}

tokio::task_local! {
    static CURRENT_SCOPE: ModelCallScope;
}

impl ModelCallScope {
    /// Creates a scope that meters nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates the scope for calls made on behalf of a run.
    ///
    /// Uses the run's [`budget_tracker`](RunConfig::budget_tracker), its
    /// [`spend_ledger`](RunConfig::spend_ledger),
    /// [`llm_spend_estimate`](RunConfig::llm_spend_estimate), kill switches
    /// ([`governance`](RunConfig::governance)) and receipt sinks
    /// ([`receipt_sinks`](RunConfig::receipt_sinks)). Spend is attributed to
    /// `org` (the runner passes its app name) and the [`AgentId`] the
    /// agent named `agent_name` acts as
    /// ([`ActingConfig::principal_for`](crate::ActingConfig::principal_for): the
    /// configured principal, or `urn:adk:agent:{org}/{agent_name}`), which each call's
    /// [`Receipt`] names as its acting agent.
    pub fn for_run(config: &RunConfig, org: &str, agent_name: &str) -> Self {
        let acting_agent = config.acting.principal_for(org, agent_name).id;
        Self {
            budget: config.budget_tracker.clone(),
            spend: config.spend_ledger.clone().map(|ledger| SpendScope {
                ledger,
                org: org.to_string(),
                agent: Some(acting_agent.clone().into()),
                estimate: config.llm_spend_estimate.unwrap_or_default(),
            }),
            governance: config.governance.clone(),
            receipt_sinks: config.receipt_sinks(),
            acting_agent: Some(acting_agent),
            reads_receipts: false,
        }
    }

    /// Refuses every call while `control` is frozen.
    ///
    /// The scope checks its kill switches before each call it meters, so a call that
    /// makes several provider calls, such as a [fallback chain](Llm::generate_content_metered),
    /// stops at the next one once a switch is frozen.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{GOVERNANCE_FROZEN_CODE, GovernanceControl, ModelCallScope};
    ///
    /// let control = GovernanceControl::new();
    /// let scope = ModelCallScope::new().with_governance(control.clone());
    /// assert!(scope.check_governance().is_ok());
    /// control.freeze("incident");
    /// assert_eq!(scope.check_governance().unwrap_err().code, GOVERNANCE_FROZEN_CODE);
    /// ```
    pub fn with_governance(mut self, control: GovernanceControl) -> Self {
        if !self.governance.iter().any(|existing| existing.same_as(&control)) {
            self.governance.push(control);
        }
        self
    }

    /// Returns the error of the first frozen kill switch, if any.
    ///
    /// # Errors
    ///
    /// Returns the frozen control's `governance.frozen` error
    /// ([`GovernanceControl::check`]).
    pub fn check_governance(&self) -> Result<()> {
        self.governance.iter().try_for_each(GovernanceControl::check)
    }

    /// Counts calls against `tracker`.
    pub fn with_budget(mut self, tracker: Arc<BudgetTracker>) -> Self {
        self.budget = Some(tracker);
        self
    }

    /// Reserves and commits call spend in `ledger`, attributed to `org`.
    pub fn with_spend_ledger(
        mut self,
        ledger: Arc<dyn SpendLedger>,
        org: impl Into<String>,
    ) -> Self {
        self.spend = Some(SpendScope {
            ledger,
            org: org.into(),
            agent: self.spend.as_ref().and_then(|spend| spend.agent.clone()),
            estimate: self.spend.as_ref().map(|spend| spend.estimate).unwrap_or_default(),
        });
        self
    }

    /// Attributes spend to `agent`. Has no effect without a spend ledger.
    pub fn with_agent(mut self, agent: impl Into<String>) -> Self {
        if let Some(spend) = self.spend.as_mut() {
            spend.agent = Some(agent.into());
        }
        self
    }

    /// Sets the hold reserved before each call. Has no effect without a spend ledger.
    pub fn with_spend_estimate(mut self, estimate: LlmSpendEstimate) -> Self {
        if let Some(spend) = self.spend.as_mut() {
            spend.estimate = estimate;
        }
        self
    }

    /// Stores the [`Receipt`] of every call the scope meters in `sink` as well.
    ///
    /// A scope with a sink meters its calls even without a budget or spend ledger.
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    /// use adk_core::{InMemoryReceiptSink, ModelCallScope};
    ///
    /// let scope = ModelCallScope::new().with_receipt_sink(Arc::new(InMemoryReceiptSink::new()));
    /// assert!(!scope.is_unmetered());
    /// assert_eq!(scope.receipt_sinks().len(), 1);
    /// ```
    pub fn with_receipt_sink(mut self, sink: Arc<dyn ReceiptSink>) -> Self {
        if !self.receipt_sinks.iter().any(|existing| Arc::ptr_eq(existing, &sink)) {
            self.receipt_sinks.push(sink);
        }
        self
    }

    /// Names `agent` as the acting agent of every [`Receipt`] the scope makes.
    ///
    /// [`for_run`](Self::for_run) sets the agent the run's agent acts as.
    pub fn with_acting_agent(mut self, agent: AgentId) -> Self {
        self.acting_agent = Some(agent);
        self
    }

    /// Digests the input of every call the scope meters, sink or not, for a caller that reads
    /// the receipts its responses carry.
    pub(crate) fn reading_receipts(mut self) -> Self {
        self.reads_receipts = true;
        self
    }

    /// The budget tracker calls count against.
    pub fn budget(&self) -> Option<&Arc<BudgetTracker>> {
        self.budget.as_ref()
    }

    /// The sinks the scope stores receipts in.
    pub fn receipt_sinks(&self) -> &[Arc<dyn ReceiptSink>] {
        &self.receipt_sinks
    }

    /// The agent the scope's receipts name as acting agent.
    pub fn acting_agent(&self) -> Option<&AgentId> {
        self.acting_agent.as_ref()
    }

    /// Stores `receipt` in each of the scope's sinks and returns it.
    ///
    /// Names the scope's [acting agent](Self::acting_agent) on a receipt that names none.
    /// Calls the scope meters store their receipts themselves; use this for a call the scope
    /// does not see, such as a decision model's.
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    /// use adk_core::{AgentId, InMemoryReceiptSink, ModelCallScope, Receipt};
    ///
    /// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
    /// let sink = Arc::new(InMemoryReceiptSink::new());
    /// let scope = ModelCallScope::new()
    ///     .with_receipt_sink(sink.clone())
    ///     .with_acting_agent(AgentId::new("urn:adk:agent:desk/router")?);
    /// let receipt = scope.record_receipt(Receipt::new("gpt-6-luna", "sha256:5e")).await;
    /// assert_eq!(receipt.acting_agent.as_ref().map(AgentId::as_str), Some("urn:adk:agent:desk/router"));
    /// assert_eq!(sink.receipts().await, vec![receipt]);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn record_receipt(&self, mut receipt: Receipt) -> Receipt {
        if receipt.acting_agent.is_none() {
            receipt.acting_agent = self.acting_agent.clone();
        }
        record_receipt(&self.receipt_sinks, &receipt).await;
        receipt
    }

    /// Returns `true` when the scope has no budget, no spend ledger and no receipt sink.
    pub fn is_unmetered(&self) -> bool {
        self.budget.is_none() && self.spend.is_none() && self.receipt_sinks.is_empty()
    }

    /// The key a call to `model` reserves under, when the scope has a spend ledger.
    pub fn spend_key(&self, model: &str) -> Option<SpendKey> {
        self.vendor_spend_key(vendor_for_model(model))
    }

    /// The key a call billed by `vendor` reserves under, when the scope has a spend ledger.
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    /// use adk_core::{InMemorySpendLedger, ModelCallScope};
    ///
    /// let scope = ModelCallScope::new().with_spend_ledger(Arc::new(InMemorySpendLedger::default()), "acme");
    /// assert_eq!(scope.vendor_spend_key("muse").unwrap().vendor.as_deref(), Some("muse"));
    /// assert!(ModelCallScope::new().vendor_spend_key("muse").is_none());
    /// ```
    pub fn vendor_spend_key(&self, vendor: &str) -> Option<SpendKey> {
        let spend = self.spend.as_ref()?;
        let key = SpendKey::org(&spend.org).with_vendor(vendor);
        Some(match &spend.agent {
            Some(agent) => key.with_agent(agent.clone()),
            None => key,
        })
    }

    /// The scope of the run a tool call belongs to, when the tool's runtime exposes the
    /// run's [`RunConfig`] ([`ToolContext::run_config`]).
    ///
    /// Spend is attributed to the context's app and the agent making the call, as
    /// [`for_run`](Self::for_run) attributes it.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let scope = adk_core::ModelCallScope::for_tool(ctx.as_ref());
    /// ```
    pub fn for_tool(ctx: &dyn ToolContext) -> Option<Self> {
        ctx.run_config().map(|config| Self::for_run(config, ctx.app_name(), ctx.agent_name()))
    }

    /// Runs a tool call with the scope of the run it belongs to current
    /// ([`for_tool`](Self::for_tool)), so the media and model calls the tool makes through
    /// [`meter_usage`] and [`generate_metered`] count against the run. Without a run
    /// configuration on `ctx`, `future` runs as is.
    ///
    /// Agents call this around every tool execution.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let result = ModelCallScope::within_tool(ctx.as_ref(), tool.execute(ctx.clone(), args)).await;
    /// ```
    pub fn within_tool<F: Future>(
        ctx: &dyn ToolContext,
        future: F,
    ) -> impl Future<Output = F::Output> + use<F> {
        let scope = Self::for_tool(ctx);
        async move {
            match scope {
                Some(scope) => scope.within(future).await,
                None => future.await,
            }
        }
    }

    /// Returns `true` when both scopes count against the same budget and ledger.
    pub fn same_as(&self, other: &Self) -> bool {
        let budget = match (&self.budget, &other.budget) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let spend = match (&self.spend, &other.spend) {
            (Some(a), Some(b)) => {
                Arc::ptr_eq(&a.ledger, &b.ledger) && a.org == b.org && a.agent == b.agent
            }
            (None, None) => true,
            _ => false,
        };
        budget && spend
    }

    /// The scope made current by an enclosing [`within`](Self::within), if any.
    pub fn current() -> Option<Self> {
        CURRENT_SCOPE.try_with(Clone::clone).ok()
    }

    /// Runs `future` with this scope current, so [`generate_metered`] and [`MeteredLlm`]
    /// inside it meter against this scope.
    ///
    /// The scope does not follow work spawned onto other tasks.
    pub async fn within<F: Future>(self, future: F) -> F::Output {
        CURRENT_SCOPE.scope(self, future).await
    }

    /// Calls `model` under this scope.
    ///
    /// Refuses the call while one of the scope's kill switches is frozen
    /// ([`with_governance`](Self::with_governance)), then hands it to
    /// [`Llm::generate_content_metered`], which meters it as one model call
    /// ([`generate_one_call`](Self::generate_one_call)) unless the model sends the request
    /// to several providers and meters each of their calls itself.
    ///
    /// # Errors
    ///
    /// Returns the frozen control's `governance.frozen` error, the ledger's error when the
    /// reservation is refused, a [`ResourceExhausted`](crate::ErrorCategory::ResourceExhausted)
    /// error when the budget does not allow another call, or the model's own error.
    pub async fn generate(
        &self,
        model: &dyn Llm,
        request: LlmRequest,
        stream: bool,
    ) -> Result<LlmResponseStream> {
        self.check_governance()?;
        if self.is_unmetered() && self.governance.is_empty() {
            return model.generate_content(request, stream).await;
        }
        model.generate_content_metered(self, request, stream).await
    }

    /// Meters one call to `model` as one model call.
    ///
    /// Reserves the call's upper-bound cost ([`Llm::max_cost_micro_usd`], or
    /// [`UNBOUNDED_HOLD_MICRO_USD`] when there is none), then the budget's model call,
    /// before the request is sent; a refusal from either stops the call. The returned
    /// stream counts the call's usage once and commits its cost at the turn-complete
    /// response, at an error that reports usage ([`AdkError::usage_metadata`]), or when the
    /// stream ends or is dropped; a call that fails with such an error before any stream
    /// counts and commits it the same way. The spend is reserved under the
    /// vendor of `request.model` ([`vendor_for_model`]) and committed under the provider
    /// the response reports.
    ///
    /// The call's [`Receipt`] is attached to the turn-complete response at
    /// `provider_metadata["adk"]["receipt"]` and stored in the scope's sinks before the
    /// response is yielded; see [`crate::receipt`]. It carries an input digest when the scope
    /// has a sink; a budget or spend ledger alone needs none, so none is computed.
    ///
    /// This is what [`Llm::generate_content_metered`] does unless a model overrides it.
    ///
    /// # Errors
    ///
    /// Returns the ledger's error when the reservation is refused, a
    /// [`ResourceExhausted`](crate::ErrorCategory::ResourceExhausted) error when the
    /// budget does not allow another call, or the model's own error.
    pub async fn generate_one_call<M: Llm + ?Sized>(
        &self,
        model: &M,
        request: LlmRequest,
        stream: bool,
    ) -> Result<LlmResponseStream> {
        if self.is_unmetered() {
            return model.generate_content(request, stream).await;
        }
        let requested_model =
            if request.model.is_empty() { model.name().to_string() } else { request.model.clone() };
        // Digested before the request moves into the call, and only for a reader: the digest
        // covers the whole history, so a long run that only counts a budget must not pay for it
        // at every call.
        let input_digest = if self.reads_receipts || !self.receipt_sinks.is_empty() {
            Receipt::digest_request(&request)
        } else {
            String::new()
        };
        let mut receipt = ReceiptDraft::new(
            requested_model,
            input_digest,
            self.acting_agent.clone(),
            self.receipt_sinks.clone(),
        );
        let hold = match (&self.spend, self.spend_key(&request.model)) {
            (Some(spend), Some(key)) => Some(match model.max_cost_micro_usd(&request) {
                Some(bound) => ModelSpendHold::reserve(spend.ledger.clone(), key, bound).await?,
                None => {
                    ModelSpendHold::reserve(spend.ledger.clone(), key, UNBOUNDED_HOLD_MICRO_USD)
                        .await?
                        .with_unpriced_commit(spend.estimate.estimate(&request))
                }
            }),
            _ => None,
        };
        let meter = match self.budget.as_ref().map(|tracker| tracker.begin_model_call(model.name()))
        {
            Some(Ok(meter)) => Some(meter),
            Some(Err(exceeded)) => {
                // A hold that saw no response is released.
                if let Some(hold) = hold {
                    hold.settle().await;
                }
                return Err(exceeded.into());
            }
            None => None,
        };
        let responses = match model.generate_content(request, stream).await {
            Ok(responses) => responses,
            Err(error) => {
                if let Some(mut meter) = meter {
                    meter.observe_error(&error);
                }
                if let Some(mut hold) = hold {
                    hold.observe_error(&error);
                    hold.settle().await;
                }
                if receipt.observe_error(&error)
                    && let Some(billed) = receipt.finish()
                {
                    receipt.record(&billed).await;
                }
                return Err(error);
            }
        };
        let responses = match meter {
            Some(meter) => meter_stream(responses, meter),
            None => responses,
        };
        let responses = match hold {
            Some(hold) => commit_on_completion(responses, hold),
            None => responses,
        };
        Ok(receipt_on_completion(responses, receipt))
    }
}

impl ModelCallScope {
    /// Checks the budget and reserves the spend for one call billed in units.
    ///
    /// Reserves [`UsageCall::max_cost_micro_usd`] in the spend ledger — or
    /// [`UNBOUNDED_HOLD_MICRO_USD`] when the call has no known price, which every covering
    /// cap refuses — then checks the run budget, which refuses a call with no known price
    /// under a cost cap, and holds [`UsageCall::units`] against its per-unit caps. Settle
    /// the returned hold with [`UsageHold::commit`] once the call completes; a hold released
    /// or dropped unsettled records nothing and returns the units it held.
    ///
    /// # Errors
    ///
    /// Returns the frozen control's `governance.frozen` error while a kill switch is frozen,
    /// the ledger's error when the reservation is refused, or a
    /// [`ResourceExhausted`](crate::ErrorCategory::ResourceExhausted) error when the
    /// budget refuses the call — `budget.units`, naming the unit and its cap, when a
    /// declared unit does not fit. Nothing has been sent when any of them refuses.
    pub async fn begin_usage(&self, call: &UsageCall) -> Result<UsageHold> {
        self.check_governance()?;
        let spend = match (&self.spend, self.vendor_spend_key(&call.vendor)) {
            (Some(spend), Some(key)) => Some(match call.max_cost_micro_usd {
                Some(bound) => ModelSpendHold::reserve(spend.ledger.clone(), key, bound).await?,
                None => {
                    ModelSpendHold::reserve(spend.ledger.clone(), key, UNBOUNDED_HOLD_MICRO_USD)
                        .await?
                        .with_unpriced_commit(spend.estimate.per_call_micro_usd)
                }
            }),
            _ => None,
        };
        if let Some(tracker) = &self.budget
            && let Err(exceeded) =
                tracker.begin_usage(&call.model, call.max_cost_micro_usd.is_some(), &call.units)
        {
            if let Some(hold) = spend {
                hold.settle().await;
            }
            return Err(exceeded.into());
        }
        Ok(UsageHold {
            spend,
            budget: self.budget.clone(),
            model: call.model.clone(),
            vendor: call.vendor.clone(),
            held: call.units.clone(),
            receipt_sinks: self.receipt_sinks.clone(),
            acting_agent: self.acting_agent.clone(),
        })
    }

    /// Runs one call billed in units under this scope.
    ///
    /// `future` is the call: it returns its value with the [`MeteredUsage`] it incurred.
    /// The budget is checked and the spend reserved before `future` is polled
    /// ([`begin_usage`](Self::begin_usage)), the usage is committed and its receipt stored
    /// when it succeeds ([`UsageHold::commit`]), and the hold is released when it fails. An
    /// unmetered scope runs `future` as is.
    ///
    /// # Errors
    ///
    /// A refusal from [`begin_usage`](Self::begin_usage), in which case `future` never
    /// runs, or the error `future` returns.
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    /// use adk_core::{
    ///     InMemorySpendLedger, MeteredUsage, ModelCallScope, SpendKey, SpendLedger, SpendLimits,
    ///     SpendPeriod, UsageCall, UsageUnit, UsageVector,
    /// };
    ///
    /// # async fn demo() -> adk_core::Result<()> {
    /// let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), 1_000_000);
    /// let ledger = Arc::new(InMemorySpendLedger::new(limits));
    /// let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "acme");
    ///
    /// let call = UsageCall::new("muse", "muse-image-1.0").with_max_cost_micro_usd(10_000);
    /// let image = scope
    ///     .meter(call, async {
    ///         let usage = MeteredUsage::new(UsageVector::new().with(UsageUnit::Images, 1))
    ///             .with_cost_micro_usd(10_000);
    ///         Ok(("image bytes", usage))
    ///     })
    ///     .await?;
    /// assert_eq!(image, "image bytes");
    /// assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await?, 10_000);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn meter<T, F>(&self, call: UsageCall, future: F) -> Result<T>
    where
        F: Future<Output = Result<(T, MeteredUsage)>>,
    {
        if self.is_unmetered() {
            self.check_governance()?;
            return future.await.map(|(value, _)| value);
        }
        let hold = self.begin_usage(&call).await?;
        match future.await {
            Ok((value, usage)) => {
                hold.commit(usage).await;
                Ok(value)
            }
            Err(error) => {
                hold.release().await;
                Err(error)
            }
        }
    }

    /// Records usage a call incurred without a reservation, as [`UsageHold::commit`]
    /// records it: the cost in the spend ledger ([`SpendLedger::commit_unreserved`]), the
    /// cost and units in the run budget, and the receipt in the scope's sinks.
    ///
    /// For a call the vendor ran although [`begin_usage`](Self::begin_usage) refused it,
    /// such as a response a full-duplex session made before the refusal reached it. Nothing
    /// is checked, a frozen kill switch and an exceeded cap included: the spend already
    /// happened, and later reservations must see it. An unpriced call, which reserved no
    /// bound to commit in its place, records nothing in the ledger, logs a warning, and
    /// counts as unpriced in the run budget.
    ///
    /// # Errors
    ///
    /// Returns the ledger's error when it does not record the cost. The budget and the
    /// receipt are recorded either way.
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    /// use adk_core::{
    ///     InMemorySpendLedger, MeteredUsage, ModelCallScope, SpendKey, SpendLedger, SpendLimits,
    ///     SpendPeriod, UsageCall, UsageUnit, UsageVector,
    /// };
    ///
    /// # async fn demo() -> adk_core::Result<()> {
    /// let limits = SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), 5_000);
    /// let ledger = Arc::new(InMemorySpendLedger::new(limits));
    /// let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "acme");
    ///
    /// let call = UsageCall::new("openai", "gpt-6-luna").with_max_cost_micro_usd(7_000);
    /// assert!(scope.begin_usage(&call).await.is_err());
    /// let usage = MeteredUsage::new(UsageVector::new().with(UsageUnit::InputTokens, 3_500))
    ///     .with_cost_micro_usd(7_000);
    /// scope.commit_unreserved(&call, usage).await?;
    /// assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await?, 7_000);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn commit_unreserved(&self, call: &UsageCall, mut usage: MeteredUsage) -> Result<()> {
        if let Some(tracker) = &self.budget {
            tracker.record_units(
                &call.model,
                &UsageVector::new(),
                &usage.units,
                usage.cost_micro_usd,
            );
        }
        let recorded = match (&self.spend, self.vendor_spend_key(&call.vendor)) {
            (Some(spend), Some(key)) => match usage.cost_micro_usd {
                Some(amount) => spend.ledger.commit_unreserved(&key, amount).await,
                None => {
                    tracing::warn!(
                        spend.key = %key,
                        "unreserved usage reported no cost; nothing is recorded in the spend ledger"
                    );
                    Ok(())
                }
            },
            _ => Ok(()),
        };
        if !self.receipt_sinks.is_empty() {
            let mut receipt = usage.receipt.take().unwrap_or_else(|| {
                Receipt::new(call.model.clone(), String::new()).with_provider(call.vendor.clone())
            });
            if receipt.acting_agent.is_none() {
                receipt.acting_agent = self.acting_agent.clone();
            }
            if receipt.cost_micro_usd.is_none() {
                receipt.cost_micro_usd = usage.cost_micro_usd;
            }
            record_receipt(&self.receipt_sinks, &receipt).await;
        }
        recorded
    }
}

/// One call billed in units: the vendor and model it is billed under, the most it can
/// cost, and the most it can use of each unit.
///
/// # Example
///
/// ```
/// use adk_core::{UsageCall, UsageUnit, UsageVector};
///
/// let call = UsageCall::new("muse", "muse-image-1.0")
///     .with_max_cost_micro_usd(40_000)
///     .with_units(UsageVector::new().with(UsageUnit::Images, 4));
/// assert_eq!(call.max_cost_micro_usd, Some(40_000));
/// assert_eq!(call.units.get(UsageUnit::Images), 4);
/// assert_eq!(UsageCall::new("deepgram", "nova-3").max_cost_micro_usd, None);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct UsageCall {
    /// The spend key vendor the call is reserved and committed under, such as `muse`.
    pub vendor: String,
    /// The model or service called, named in budget errors and logs.
    pub model: String,
    /// Upper bound on the call's cost, or `None` when no price is known.
    pub max_cost_micro_usd: Option<u64>,
    /// The most the call can use of each unit, held against the run budget's per-unit caps
    /// ([`RunBudget::max_units`](crate::RunBudget::max_units)) before the call starts. Empty
    /// when the call declares none, in which case no cap holds it back.
    pub units: UsageVector,
}

impl UsageCall {
    /// A call to `model`, billed by `vendor`, with no known price and no declared units.
    pub fn new(vendor: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            vendor: vendor.into(),
            model: model.into(),
            max_cost_micro_usd: None,
            units: UsageVector::new(),
        }
    }

    /// Sets the most the call can cost.
    pub fn with_max_cost_micro_usd(mut self, max_cost_micro_usd: u64) -> Self {
        self.max_cost_micro_usd = Some(max_cost_micro_usd);
        self
    }

    /// Declares the most the call can use of each unit. The run budget holds these before
    /// the call starts and refuses the call when a unit would pass its cap.
    pub fn with_units(mut self, units: UsageVector) -> Self {
        self.units = units;
        self
    }
}

/// What one call billed in units used, and what it cost when the price is known.
///
/// # Example
///
/// ```
/// use adk_core::{MeteredUsage, UsageUnit, UsageVector};
///
/// let usage = MeteredUsage::new(UsageVector::new().with(UsageUnit::AudioMillis, 90_000))
///     .with_cost_micro_usd(4_500);
/// assert_eq!(usage.units.get(UsageUnit::AudioMillis), 90_000);
/// assert_eq!(usage.cost_micro_usd, Some(4_500));
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct MeteredUsage {
    /// Usage per unit.
    pub units: UsageVector,
    /// Cost in micro-USD, or `None` when no price is known.
    pub cost_micro_usd: Option<u64>,
    /// The call's receipt, when its client makes one: it sees the request, so it can give
    /// the input digest, the served model and the request id. `None` has the scope build one
    /// from the [`UsageCall`] ([`UsageHold::commit`]).
    pub receipt: Option<Receipt>,
}

impl MeteredUsage {
    /// Usage of `units` at an unknown cost.
    pub fn new(units: UsageVector) -> Self {
        Self { units, cost_micro_usd: None, receipt: None }
    }

    /// Sets the cost.
    pub fn with_cost_micro_usd(mut self, cost_micro_usd: u64) -> Self {
        self.cost_micro_usd = Some(cost_micro_usd);
        self
    }

    /// Sets the call's receipt.
    ///
    /// # Example
    ///
    /// ```
    /// use adk_core::{MeteredUsage, Receipt, UsageUnit, UsageVector};
    ///
    /// let usage = MeteredUsage::new(UsageVector::new().with(UsageUnit::Images, 1))
    ///     .with_cost_micro_usd(40_000)
    ///     .with_receipt(Receipt::new("muse-image-1.0", "sha256:9a").with_request_id("req_4"));
    /// assert_eq!(usage.receipt.unwrap().request_id.as_deref(), Some("req_4"));
    /// ```
    pub fn with_receipt(mut self, receipt: Receipt) -> Self {
        self.receipt = Some(receipt);
        self
    }
}

/// The open budget check and spend hold of one call billed in units, from
/// [`ModelCallScope::begin_usage`].
///
/// | Settled with | Spend ledger | Budget | Receipt sinks |
/// |--------------|--------------|--------|---------------|
/// | [`commit`](Self::commit) | the reported cost, or the reserved bound (the scope's per-call estimate for an unpriced call) when none is reported | cost, tokens and units counted in place of the units held; an unknown cost under a cost cap stops the run | the call's receipt |
/// | [`release`](Self::release), or dropped | hold released | nothing counted; the units held are returned | nothing |
#[must_use = "an unsettled usage hold records nothing"]
pub struct UsageHold {
    spend: Option<ModelSpendHold>,
    budget: Option<Arc<BudgetTracker>>,
    model: String,
    vendor: String,
    held: UsageVector,
    receipt_sinks: Vec<Arc<dyn ReceiptSink>>,
    acting_agent: Option<AgentId>,
}

impl fmt::Debug for UsageHold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UsageHold")
            .field("spend", &self.spend)
            .field("model", &self.model)
            .field("held", &self.held)
            .finish_non_exhaustive()
    }
}

impl UsageHold {
    /// Records what the call used, in place of the units it held, and stores its receipt in
    /// the scope's sinks.
    ///
    /// The receipt is [`MeteredUsage::receipt`], or one built from the call: its model as the
    /// requested model, its vendor as the provider, the usage's cost and no input digest.
    /// Either way it names the scope's acting agent and the usage's cost when it names none.
    pub async fn commit(mut self, mut usage: MeteredUsage) {
        if let Some(tracker) = self.budget.take() {
            tracker.record_units(&self.model, &self.held, &usage.units, usage.cost_micro_usd);
        }
        if let Some(mut hold) = self.spend.take() {
            hold.observe_cost(usage.cost_micro_usd);
            hold.settle().await;
        }
        if !self.receipt_sinks.is_empty() {
            let mut receipt = usage.receipt.take().unwrap_or_else(|| {
                Receipt::new(std::mem::take(&mut self.model), String::new())
                    .with_provider(std::mem::take(&mut self.vendor))
            });
            if receipt.acting_agent.is_none() {
                receipt.acting_agent = self.acting_agent.take();
            }
            if receipt.cost_micro_usd.is_none() {
                receipt.cost_micro_usd = usage.cost_micro_usd;
            }
            record_receipt(&self.receipt_sinks, &receipt).await;
        }
    }

    /// Releases the hold of a call that failed, recording nothing and returning the units
    /// it held.
    pub async fn release(mut self) {
        if let Some(tracker) = self.budget.take() {
            tracker.release_units(&self.held);
        }
        if let Some(hold) = self.spend.take() {
            hold.settle().await;
        }
    }
}

impl Drop for UsageHold {
    fn drop(&mut self) {
        // An abandoned call — its future dropped mid-flight — returns the units it held.
        if let Some(tracker) = self.budget.take() {
            tracker.release_units(&self.held);
        }
    }
}

/// Runs one call billed in units under the [current](ModelCallScope::current) scope, or
/// unmetered when there is none. See [`ModelCallScope::meter`].
///
/// Media clients call this so a call made inside a tool counts against the run the tool
/// belongs to.
///
/// # Errors
///
/// See [`ModelCallScope::meter`].
///
/// # Example
///
/// ```
/// use adk_core::{MeteredUsage, UsageCall, UsageUnit, UsageVector, meter_usage};
///
/// # async fn demo() -> adk_core::Result<()> {
/// let call = UsageCall::new("muse", "muse-image-1.0").with_max_cost_micro_usd(10_000);
/// let images = meter_usage(call, async {
///     Ok((1, MeteredUsage::new(UsageVector::new().with(UsageUnit::Images, 1))))
/// })
/// .await?;
/// assert_eq!(images, 1);
/// # Ok(())
/// # }
/// ```
pub async fn meter_usage<T, F>(call: UsageCall, future: F) -> Result<T>
where
    F: Future<Output = Result<(T, MeteredUsage)>>,
{
    match ModelCallScope::current() {
        Some(scope) => scope.meter(call, future).await,
        None => future.await.map(|(value, _)| value),
    }
}

/// Settles `hold` from the responses of `responses` once the stream ends.
fn commit_on_completion(responses: LlmResponseStream, hold: ModelSpendHold) -> LlmResponseStream {
    // Dropping the stream early drops the hold, which settles it on the runtime.
    Box::pin(futures::stream::unfold(Some((responses, Some(hold))), |state| async move {
        let (mut responses, mut hold) = state?;
        match responses.next().await {
            Some(item) => {
                match (&item, hold.as_mut()) {
                    (Ok(response), Some(open)) => {
                        open.observe(response);
                        // Committed before the caller sees the final response, so the next
                        // call's reservation already counts this one's cost.
                        if response.turn_complete
                            && !response.partial
                            && let Some(open) = hold.take()
                        {
                            open.settle().await;
                        }
                    }
                    (Err(error), Some(open)) => {
                        open.observe_error(error);
                        // An error that reports usage ends a billed response; it commits
                        // before the caller sees the error, as a final response does.
                        if error.usage_metadata().is_some()
                            && let Some(open) = hold.take()
                        {
                            open.settle().await;
                        }
                    }
                    (_, None) => {}
                }
                Some((item, Some((responses, hold))))
            }
            None => {
                if let Some(open) = hold {
                    open.settle().await;
                }
                None
            }
        }
    }))
}

/// Attaches the call's receipt to its turn-complete response and stores it in the draft's
/// sinks; a stream that ends without one stores the receipt when it ends.
fn receipt_on_completion(responses: LlmResponseStream, draft: ReceiptDraft) -> LlmResponseStream {
    // Dropping the stream early drops the draft, which stores the receipt on the runtime.
    Box::pin(futures::stream::unfold(Some((responses, Some(draft))), |state| async move {
        let (mut responses, mut draft) = state?;
        let item = match responses.next().await {
            Some(Ok(mut response)) => {
                if let Some(open) = draft.as_mut() {
                    open.observe(&response);
                }
                if response.turn_complete
                    && !response.partial
                    && let Some(mut open) = draft.take()
                    && let Some(receipt) = open.finish()
                {
                    receipt.attach(&mut response.provider_metadata);
                    open.record(&receipt).await;
                }
                Ok(response)
            }
            Some(Err(error)) => {
                // A rejected response the provider billed has no response to carry its
                // receipt, so the receipt is stored before the caller sees the error.
                let billed = draft.as_mut().is_some_and(|open| open.observe_error(&error));
                if billed
                    && let Some(mut open) = draft.take()
                    && let Some(receipt) = open.finish()
                {
                    open.record(&receipt).await;
                }
                Err(error)
            }
            None => {
                if let Some(mut open) = draft
                    && let Some(receipt) = open.finish()
                {
                    open.record(&receipt).await;
                }
                return None;
            }
        };
        Some((item, Some((responses, draft))))
    }))
}

/// Calls `model` under the [current](ModelCallScope::current) scope, or unmetered when
/// there is none.
///
/// Built-in compaction summarizers and the MCP sampling handler call models through this
/// function; use it in a custom [`BaseEventsSummarizer`](crate::BaseEventsSummarizer) or
/// sampling handler so its calls count against the run.
///
/// # Errors
///
/// See [`ModelCallScope::generate`].
///
/// # Example
///
/// ```rust,ignore
/// let stream = adk_core::generate_metered(model.as_ref(), request, false).await?;
/// ```
pub async fn generate_metered(
    model: &dyn Llm,
    request: LlmRequest,
    stream: bool,
) -> Result<LlmResponseStream> {
    match ModelCallScope::current() {
        Some(scope) => scope.generate(model, request, stream).await,
        None => model.generate_content(request, stream).await,
    }
}

/// An [`Llm`] that meters every call against a [`ModelCallScope`].
///
/// With an explicit scope ([`with_scope`](Self::with_scope)) every call counts against
/// it; otherwise calls count against the [current](ModelCallScope::current) scope and run
/// unmetered outside one. Wrap the model of a custom summarizer or judge with it; do not
/// wrap an agent's own model, whose calls the agent already meters.
///
/// # Example
///
/// ```rust,ignore
/// use std::sync::Arc;
/// use adk_core::{MeteredLlm, ModelCallScope};
///
/// let judge_model = Arc::new(MeteredLlm::new(model).with_scope(scope));
/// ```
pub struct MeteredLlm {
    inner: Arc<dyn Llm>,
    scope: Option<ModelCallScope>,
}

impl MeteredLlm {
    /// Wraps `inner`, metering against the current scope.
    pub fn new(inner: Arc<dyn Llm>) -> Self {
        Self { inner, scope: None }
    }

    /// Meters every call against `scope`, whether or not another scope is current.
    pub fn with_scope(mut self, scope: ModelCallScope) -> Self {
        self.scope = Some(scope);
        self
    }
}

#[async_trait]
impl Llm for MeteredLlm {
    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn generate_content(&self, req: LlmRequest, stream: bool) -> Result<LlmResponseStream> {
        match self.scope.clone().or_else(ModelCallScope::current) {
            Some(scope) => scope.generate(self.inner.as_ref(), req, stream).await,
            None => self.inner.generate_content(req, stream).await,
        }
    }

    fn schema_adapter(&self) -> &dyn SchemaAdapter {
        self.inner.schema_adapter()
    }

    fn uses_interactions_api(&self) -> bool {
        self.inner.uses_interactions_api()
    }

    fn max_cost_micro_usd(&self, request: &LlmRequest) -> Option<u64> {
        self.inner.max_cost_micro_usd(request)
    }

    fn context_window(&self) -> Option<u64> {
        self.inner.context_window()
    }

    fn data_locality(&self) -> crate::DataLocality {
        self.inner.data_locality()
    }

    fn data_destinations(&self) -> Vec<crate::DataDestination> {
        self.inner.data_destinations()
    }

    fn native_web_search(&self) -> Option<crate::NativeWebSearch> {
        self.inner.native_web_search()
    }

    fn native_compaction(&self) -> Option<crate::NativeCompaction> {
        self.inner.native_compaction()
    }

    async fn prewarm(&self) -> Result<()> {
        self.inner.prewarm().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::{InMemorySpendLedger, RunBudget, SpendLimits, SpendPeriod, UsageUnit};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn image_call(images: u64) -> UsageCall {
        UsageCall::new("muse", "muse-image-1.0").with_max_cost_micro_usd(images * 10_000)
    }

    fn images(count: u64) -> MeteredUsage {
        MeteredUsage::new(UsageVector::new().with(UsageUnit::Images, count))
            .with_cost_micro_usd(count * 10_000)
    }

    fn capped(micro_usd: u64) -> Arc<InMemorySpendLedger> {
        Arc::new(InMemorySpendLedger::new(
            SpendLimits::new().limit(SpendKey::org("acme").per(SpendPeriod::Day), micro_usd),
        ))
    }

    /// A ledger that suspends in each write, as one over a database does.
    #[derive(Debug)]
    struct Suspending(Arc<InMemorySpendLedger>);

    #[async_trait::async_trait]
    impl SpendLedger for Suspending {
        async fn reserve(&self, key: &SpendKey, amount: u64) -> Result<ReservationId> {
            tokio::task::yield_now().await;
            self.0.reserve(key, amount).await
        }

        async fn commit(&self, id: ReservationId, amount: u64) -> Result<()> {
            tokio::task::yield_now().await;
            self.0.commit(id, amount).await
        }

        async fn release(&self, id: ReservationId) -> Result<()> {
            tokio::task::yield_now().await;
            self.0.release(id).await
        }

        async fn spent(&self, key: &SpendKey, period: SpendPeriod) -> Result<u64> {
            self.0.spent(key, period).await
        }
    }

    #[tokio::test]
    async fn a_cancelled_settlement_records_its_cost_and_frees_its_hold() {
        let org = SpendKey::org("acme");
        for pauses in 1..4 {
            let ledger = capped(100);
            let mut hold = ModelSpendHold::reserve(
                Arc::new(Suspending(ledger.clone())),
                org.clone().with_vendor("reserved"),
                80,
            )
            .await
            .unwrap();
            // The provider reports itself, so the settlement moves the hold in three writes.
            hold.observe(&LlmResponse {
                provider: Some("reported".into()),
                usage_metadata: Some(crate::UsageMetadata {
                    cost: Some(0.00003),
                    ..Default::default()
                }),
                ..Default::default()
            });
            let mut settle = Box::pin(hold.settle());
            for _ in 0..pauses {
                if futures::poll!(&mut settle).is_ready() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            drop(settle);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let spent = ledger.spent(&org, SpendPeriod::Day).await.unwrap();
            assert_eq!(spent, 30, "dropped after suspension {pauses}");
            ledger.reserve(&org, 70).await.expect("the settled hold no longer counts");
        }
    }

    #[tokio::test]
    async fn a_unit_call_over_the_cap_is_refused_before_it_is_sent() {
        let ledger = capped(5_000);
        let scope = ModelCallScope::new().with_spend_ledger(ledger.clone(), "acme");
        let sent = AtomicBool::new(false);
        let refused = scope
            .meter(image_call(1), async {
                sent.store(true, Ordering::SeqCst);
                Ok(((), images(1)))
            })
            .await
            .unwrap_err();
        assert_eq!(refused.code, crate::SPEND_LIMIT_EXCEEDED_CODE);
        assert!(!sent.load(Ordering::SeqCst));
        assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_unit_call_commits_its_cost_to_the_ledger_and_the_budget() {
        let ledger = capped(1_000_000);
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_cost_usd(1.0)));
        let scope = ModelCallScope::new()
            .with_budget(tracker.clone())
            .with_spend_ledger(ledger.clone(), "acme");
        scope.meter(image_call(2), async { Ok(((), images(2))) }).await.unwrap();

        let key = SpendKey::org("acme").with_vendor("muse");
        assert_eq!(ledger.spent(&key, SpendPeriod::Day).await.unwrap(), 20_000);
        assert_eq!(tracker.usage().cost_micro_usd, 20_000);
        assert_eq!(tracker.usage().model_calls, 0);
        assert_eq!(tracker.units(), UsageVector::new().with(UsageUnit::Images, 2));
    }

    #[tokio::test]
    async fn refused_usage_that_already_happened_is_recorded_past_the_cap() {
        let ledger = capped(25_000);
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new()));
        let sink = Arc::new(crate::InMemoryReceiptSink::new());
        let scope = ModelCallScope::new()
            .with_budget(tracker.clone())
            .with_spend_ledger(ledger.clone(), "acme")
            .with_receipt_sink(sink.clone())
            .with_acting_agent(AgentId::new("urn:adk:agent:desk/router").unwrap());
        scope.meter(image_call(2), async { Ok(((), images(2))) }).await.unwrap();
        // Two more images do not fit, and once committed the ledger is past its cap, so a
        // third does not fit an empty reservation either.
        for _ in 0..2 {
            assert!(scope.begin_usage(&image_call(2)).await.is_err());
            scope.commit_unreserved(&image_call(2), images(2)).await.unwrap();
        }

        let key = SpendKey::org("acme").with_vendor("muse");
        assert_eq!(ledger.spent(&key, SpendPeriod::Day).await.unwrap(), 60_000);
        assert_eq!(tracker.usage().cost_micro_usd, 60_000);
        assert_eq!(tracker.units(), UsageVector::new().with(UsageUnit::Images, 6));
        let receipts = sink.receipts().await;
        assert_eq!(receipts.len(), 3);
        let refused = &receipts[2];
        assert_eq!(
            (refused.requested_model.as_str(), refused.provider.as_deref(), refused.cost_micro_usd),
            ("muse-image-1.0", Some("muse"), Some(20_000))
        );
        assert_eq!(
            refused.acting_agent.as_ref().map(AgentId::as_str),
            Some("urn:adk:agent:desk/router")
        );
    }

    #[tokio::test]
    async fn unpriced_unreserved_usage_counts_as_unpriced_and_commits_no_cost() {
        let ledger = capped(1_000);
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_cost_usd(5.0)));
        let scope = ModelCallScope::new()
            .with_budget(tracker.clone())
            .with_spend_ledger(ledger.clone(), "acme");
        let tokens = UsageVector::new().with(UsageUnit::InputTokens, 900);
        scope
            .commit_unreserved(&UsageCall::new("deepgram", "nova-3"), MeteredUsage::new(tokens))
            .await
            .unwrap();
        assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap(), 0);
        assert_eq!(tracker.check().unwrap_err().code(), "budget.cost_unknown");
    }

    #[tokio::test]
    async fn a_failed_unit_call_releases_its_hold_and_counts_nothing() {
        let ledger = capped(10_000);
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new()));
        let scope = ModelCallScope::new()
            .with_budget(tracker.clone())
            .with_spend_ledger(ledger.clone(), "acme");
        let failed = scope
            .meter(image_call(1), async {
                Err::<((), MeteredUsage), _>(crate::AdkError::model("down"))
            })
            .await
            .unwrap_err();
        assert_eq!(failed.message, "down");
        assert_eq!(tracker.units(), UsageVector::new());
        // The released hold leaves the whole cap for the next call.
        scope.meter(image_call(1), async { Ok(((), images(1))) }).await.unwrap();
        assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap(), 10_000);
    }

    #[tokio::test]
    async fn an_unpriced_unit_call_is_refused_under_a_ledger_cap() {
        let scope = ModelCallScope::new().with_spend_ledger(capped(1_000_000), "acme");
        let sent = AtomicBool::new(false);
        let refused = scope
            .meter(UsageCall::new("deepgram", "nova-3"), async {
                sent.store(true, Ordering::SeqCst);
                Ok(((), MeteredUsage::default()))
            })
            .await
            .unwrap_err();
        assert_eq!(refused.code, crate::SPEND_LIMIT_EXCEEDED_CODE);
        assert!(!sent.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn an_unpriced_unit_call_is_refused_under_a_budget_cost_cap() {
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_cost_usd(5.0)));
        let scope = ModelCallScope::new().with_budget(tracker.clone());
        let sent = AtomicBool::new(false);
        let refused = scope
            .meter(UsageCall::new("deepgram", "nova-3"), async {
                sent.store(true, Ordering::SeqCst);
                Ok(((), MeteredUsage::default()))
            })
            .await
            .unwrap_err();
        assert_eq!(refused.code, "budget.cost_unknown");
        assert!(!sent.load(Ordering::SeqCst));
        // Nothing ran, so nothing is recorded against later calls.
        assert!(tracker.check().is_ok());

        let opted_out = Arc::new(BudgetTracker::new(
            RunBudget::new().max_cost_usd(5.0).allow_unpriced_models(),
        ));
        let scope = ModelCallScope::new().with_budget(opted_out.clone());
        scope
            .meter(UsageCall::new("deepgram", "nova-3"), async {
                Ok(((), MeteredUsage::new(UsageVector::new().with(UsageUnit::AudioMillis, 800))))
            })
            .await
            .unwrap();
        assert_eq!(opted_out.units(), UsageVector::new().with(UsageUnit::AudioMillis, 800));
    }

    #[tokio::test]
    async fn an_unpriced_unit_call_without_a_cap_commits_the_estimate() {
        let ledger = Arc::new(InMemorySpendLedger::default());
        let scope = ModelCallScope::new()
            .with_spend_ledger(ledger.clone(), "acme")
            .with_spend_estimate(LlmSpendEstimate::per_call(7_000));
        scope
            .meter(UsageCall::new("deepgram", "nova-3"), async {
                Ok(((), MeteredUsage::default()))
            })
            .await
            .unwrap();
        let key = SpendKey::org("acme").with_vendor("deepgram");
        assert_eq!(ledger.spent(&key, SpendPeriod::Day).await.unwrap(), 7_000);
    }

    /// The messages of the warnings logged while it is the default subscriber.
    #[derive(Clone, Default)]
    struct Warnings(Arc<std::sync::Mutex<Vec<String>>>);

    impl tracing::Subscriber for Warnings {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Message(String);
            impl tracing::field::Visit for Message {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            if *event.metadata().level() == tracing::Level::WARN {
                let mut message = Message(String::new());
                event.record(&mut message);
                self.0.lock().unwrap().push(message.0);
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[tokio::test]
    async fn a_response_without_a_cost_warns_only_when_its_bound_is_positive() {
        let warnings = Warnings::default();
        let _default = tracing::subscriber::set_default(warnings.clone());
        let ledger = Arc::new(InMemorySpendLedger::default());
        // A local model bounds its cost at zero; a cloud model at a positive amount.
        for bound in [0, 7_000] {
            let mut hold = ModelSpendHold::reserve(ledger.clone(), SpendKey::org("acme"), bound)
                .await
                .unwrap();
            hold.observe_cost(None);
            hold.settle().await;
        }
        assert_eq!(ledger.spent(&SpendKey::org("acme"), SpendPeriod::Day).await.unwrap(), 7_000);
        assert_eq!(
            *warnings.0.lock().unwrap(),
            ["model response reported no cost; committing the reserved bound or estimate"]
        );
    }

    #[tokio::test]
    async fn a_unit_call_is_refused_once_the_budget_is_spent() {
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_cost_micro_usd(10_000)));
        let scope = ModelCallScope::new().with_budget(tracker.clone());
        scope.meter(image_call(1), async { Ok(((), images(1))) }).await.unwrap();
        let refused = scope.meter(image_call(1), async { Ok(((), images(1))) }).await.unwrap_err();
        assert_eq!(refused.code, "budget.cost");
    }

    #[tokio::test]
    async fn the_free_function_meters_against_the_current_scope() {
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new()));
        let scope = ModelCallScope::new().with_budget(tracker.clone());
        scope.within(meter_usage(image_call(1), async { Ok(((), images(1))) })).await.unwrap();
        assert_eq!(tracker.usage().cost_micro_usd, 10_000);
        // Outside any scope the call runs unmetered.
        meter_usage(image_call(1), async { Ok(((), images(1))) }).await.unwrap();
        assert_eq!(tracker.usage().cost_micro_usd, 10_000);
    }

    #[test]
    fn vendor_is_read_from_the_model_family() {
        assert_eq!(vendor_for_model("gemini-3.7-flash"), "gemini");
        assert_eq!(vendor_for_model("models/gemini-3.1-pro-preview"), "gemini");
        assert_eq!(vendor_for_model("claude-opus-4-8"), "anthropic");
        assert_eq!(vendor_for_model("gpt-5.2"), "openai");
        assert_eq!(vendor_for_model("o3-mini"), "openai");
        assert_eq!(vendor_for_model("deepseek-v4"), "deepseek");
        assert_eq!(vendor_for_model("muse-image-1.0"), "muse");
        assert_eq!(vendor_for_model("llama-4-scout"), "unknown");
    }

    #[test]
    fn the_estimate_without_an_output_price_is_the_per_call_amount() {
        let mut request = LlmRequest::new("gemini-3.7-flash", vec![]);
        request.config = Some(crate::GenerateContentConfig {
            max_output_tokens: Some(1_000),
            ..Default::default()
        });
        assert_eq!(LlmSpendEstimate::per_call(7).estimate(&request), 7);
        assert_eq!(LlmSpendEstimate::default().estimate(&request), 50_000);
    }

    struct Searching;

    #[async_trait]
    impl Llm for Searching {
        fn name(&self) -> &str {
            "searching"
        }

        async fn generate_content(&self, _: LlmRequest, _: bool) -> Result<LlmResponseStream> {
            Ok(Box::pin(futures::stream::empty()))
        }

        fn native_web_search(&self) -> Option<crate::NativeWebSearch> {
            Some(crate::NativeWebSearch::new(
                "gemini",
                crate::NativeWebSearchTool::GoogleSearch,
                false,
            ))
        }
    }

    #[test]
    fn the_metered_wrapper_reports_the_native_search_of_the_model_it_wraps() {
        let metered = MeteredLlm::new(Arc::new(Searching));
        assert_eq!(
            metered.native_web_search(),
            Some(crate::NativeWebSearch::new(
                "gemini",
                crate::NativeWebSearchTool::GoogleSearch,
                false
            ))
        );
    }

    /// Answers every call with one complete response reporting `cost`, served by `provider`.
    struct Priced {
        name: &'static str,
        provider: &'static str,
        cost: f64,
        sent: std::sync::atomic::AtomicUsize,
    }

    impl Priced {
        fn new(name: &'static str, provider: &'static str, cost: f64) -> Self {
            Self { name, provider, cost, sent: std::sync::atomic::AtomicUsize::new(0) }
        }
    }

    #[async_trait]
    impl Llm for Priced {
        fn name(&self) -> &str {
            self.name
        }

        async fn generate_content(&self, _: LlmRequest, _: bool) -> Result<LlmResponseStream> {
            self.sent.fetch_add(1, Ordering::SeqCst);
            let mut response = LlmResponse::new(crate::Content::new("model").with_text("ok"));
            response.provider = Some(self.provider.to_string());
            response.model = Some(self.name.to_string());
            response.usage_metadata = Some(crate::UsageMetadata {
                prompt_token_count: 10,
                candidates_token_count: 5,
                total_token_count: 15,
                cost: Some(self.cost),
                ..Default::default()
            });
            Ok(Box::pin(futures::stream::iter([Ok(response)])))
        }

        fn max_cost_micro_usd(&self, _: &LlmRequest) -> Option<u64> {
            Some(50_000)
        }
    }

    /// Sends every request to both of its models and answers with the second one's stream.
    struct BothModels {
        first: Arc<Priced>,
        second: Arc<Priced>,
    }

    #[async_trait]
    impl Llm for BothModels {
        fn name(&self) -> &str {
            "both"
        }

        async fn generate_content(
            &self,
            req: LlmRequest,
            stream: bool,
        ) -> Result<LlmResponseStream> {
            self.second.generate_content(req, stream).await
        }

        async fn generate_content_metered(
            &self,
            scope: &ModelCallScope,
            req: LlmRequest,
            stream: bool,
        ) -> Result<LlmResponseStream> {
            let mut first = req.clone();
            first.model = self.first.name.to_string();
            let mut drained = scope.generate(self.first.as_ref(), first, stream).await?;
            while drained.next().await.is_some() {}
            let mut second = req;
            second.model = self.second.name.to_string();
            scope.generate(self.second.as_ref(), second, stream).await
        }
    }

    #[tokio::test]
    async fn a_model_that_meters_its_own_calls_records_each_under_its_provider() {
        let ledger = capped(1_000_000);
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new()));
        let scope = ModelCallScope::new()
            .with_budget(tracker.clone())
            .with_spend_ledger(ledger.clone(), "acme");
        let model = BothModels {
            first: Arc::new(Priced::new("gpt-6.1-sol", "openai", 0.001)),
            second: Arc::new(Priced::new("claude-haiku-5-5", "anthropic", 0.002)),
        };

        let mut responses =
            scope.generate(&model, LlmRequest::new("both", vec![]), false).await.unwrap();
        while responses.next().await.is_some() {}

        let spent = |vendor: &'static str| {
            let ledger = ledger.clone();
            async move {
                ledger
                    .spent(&SpendKey::org("acme").with_vendor(vendor), SpendPeriod::Day)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(spent("openai").await, 1_000);
        assert_eq!(spent("anthropic").await, 2_000);
        assert_eq!(tracker.usage().model_calls, 2);
        assert_eq!(tracker.usage().total_tokens, 30);
        assert_eq!(tracker.usage().cost_micro_usd, 3_000);
    }

    #[tokio::test]
    async fn a_model_with_the_default_is_metered_as_one_call() {
        let ledger = capped(1_000_000);
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new()));
        let scope = ModelCallScope::new()
            .with_budget(tracker.clone())
            .with_spend_ledger(ledger.clone(), "acme");
        let model = Priced::new("claude-haiku-5-5", "anthropic", 0.002);

        let mut responses = scope
            .generate(&model, LlmRequest::new("claude-haiku-5-5", vec![]), false)
            .await
            .unwrap();
        while responses.next().await.is_some() {}

        let key = SpendKey::org("acme").with_vendor("anthropic");
        assert_eq!(ledger.spent(&key, SpendPeriod::Day).await.unwrap(), 2_000);
        assert_eq!(tracker.usage().model_calls, 1);
    }

    /// Fails every call with an error from `openrouter` that reports `usage`: from
    /// `generate_content`, or with `in_stream` as the only item of its stream.
    struct Rejected {
        in_stream: bool,
        usage: Option<crate::UsageMetadata>,
    }

    impl Rejected {
        fn error(&self) -> AdkError {
            let error = AdkError::model("unfinished tool call").with_provider("openrouter");
            match &self.usage {
                Some(usage) => error.with_usage_metadata(usage.clone()),
                None => error,
            }
        }
    }

    #[async_trait]
    impl Llm for Rejected {
        fn name(&self) -> &str {
            "qwen/qwen3.7-max"
        }

        async fn generate_content(&self, _: LlmRequest, _: bool) -> Result<LlmResponseStream> {
            if self.in_stream {
                Ok(Box::pin(futures::stream::iter([Err::<LlmResponse, _>(self.error())])))
            } else {
                Err(self.error())
            }
        }

        fn max_cost_micro_usd(&self, _: &LlmRequest) -> Option<u64> {
            Some(50_000)
        }
    }

    #[tokio::test]
    async fn a_rejected_response_counts_the_usage_its_error_reports_once() {
        let billed = crate::UsageMetadata {
            prompt_token_count: 10,
            candidates_token_count: 5,
            total_token_count: 15,
            cost: Some(0.002),
            ..Default::default()
        };
        for (in_stream, usage) in
            [(false, Some(billed.clone())), (true, Some(billed)), (false, None), (true, None)]
        {
            let reported = usage.is_some();
            let ledger = capped(1_000_000);
            let tracker = Arc::new(BudgetTracker::new(RunBudget::new()));
            let sink = Arc::new(crate::InMemoryReceiptSink::new());
            let scope = ModelCallScope::new()
                .with_budget(tracker.clone())
                .with_spend_ledger(ledger.clone(), "acme")
                .with_receipt_sink(sink.clone());
            let model = Rejected { in_stream, usage };

            // The stream stays open: the cost and the receipt are recorded before the caller
            // sees the error.
            let (message, _open) = match scope
                .generate(&model, LlmRequest::new("qwen/qwen3.7-max", vec![]), false)
                .await
            {
                Err(error) => (error.message, None),
                Ok(mut responses) => {
                    let error = responses.next().await.unwrap().unwrap_err();
                    (error.message, Some(responses))
                }
            };

            assert_eq!(message, "unfinished tool call");
            let usage = tracker.usage();
            let expected = if reported { (15, 2_000) } else { (0, 0) };
            assert_eq!(
                (usage.model_calls, (usage.total_tokens, usage.cost_micro_usd)),
                (1, expected),
                "in_stream {in_stream}"
            );
            let key = SpendKey::org("acme").with_vendor("openrouter");
            assert_eq!(
                ledger.spent(&key, SpendPeriod::Day).await.unwrap(),
                expected.1,
                "in_stream {in_stream}"
            );
            let receipts = sink.receipts().await;
            let receipts: Vec<_> = receipts
                .iter()
                .map(|receipt| {
                    (
                        receipt.requested_model.as_str(),
                        receipt.provider.as_deref(),
                        receipt.cost_micro_usd,
                    )
                })
                .collect();
            let expected_receipts = if reported {
                vec![("qwen/qwen3.7-max", Some("openrouter"), Some(2_000))]
            } else {
                vec![]
            };
            assert_eq!(receipts, expected_receipts, "in_stream {in_stream}");
        }
    }

    #[tokio::test]
    async fn a_frozen_scope_refuses_a_call_before_it_is_reserved_or_sent() {
        let ledger = capped(1_000_000);
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new()));
        let control = crate::GovernanceControl::new();
        let scope = ModelCallScope::new()
            .with_budget(tracker.clone())
            .with_spend_ledger(ledger.clone(), "acme")
            .with_governance(control.clone());
        let model = Priced::new("claude-haiku-5-5", "anthropic", 0.002);
        control.freeze("incident");

        let refused = scope
            .generate(&model, LlmRequest::new("claude-haiku-5-5", vec![]), false)
            .await
            .err()
            .unwrap();
        assert_eq!(refused.code, crate::GOVERNANCE_FROZEN_CODE);
        assert_eq!(model.sent.load(Ordering::SeqCst), 0);
        assert_eq!(tracker.usage().model_calls, 0);

        let unmetered = ModelCallScope::new().with_governance(control.clone());
        let refused = unmetered
            .generate(&model, LlmRequest::new("claude-haiku-5-5", vec![]), false)
            .await
            .err()
            .unwrap();
        assert_eq!(refused.code, crate::GOVERNANCE_FROZEN_CODE);
        let refused =
            unmetered.meter(image_call(1), async { Ok(((), images(1))) }).await.unwrap_err();
        assert_eq!(refused.code, crate::GOVERNANCE_FROZEN_CODE);
        assert_eq!(model.sent.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_run_scope_carries_the_run_kill_switches() {
        let control = crate::GovernanceControl::new();
        let config = RunConfig::builder().governance(control.clone()).build();
        let scope = ModelCallScope::for_run(&config, "acme", "assistant");
        assert!(scope.check_governance().is_ok());
        control.freeze("incident");
        assert_eq!(scope.check_governance().unwrap_err().code, crate::GOVERNANCE_FROZEN_CODE);
    }

    /// Streams a partial chunk carrying the request id, then the responses in `last`.
    struct Streaming {
        last: Vec<LlmResponse>,
    }

    impl Streaming {
        /// A partial chunk, then a turn-complete response served by a dated snapshot on the
        /// `flex` tier, with cached and cache-written prompt tokens.
        fn complete() -> Self {
            let mut last = LlmResponse::new(crate::Content::new("model").with_text("done"));
            last.model = Some("gpt-6.3-astra-2026-12-11".to_string());
            last.provider = Some("openai".to_string());
            last.usage_metadata = Some(crate::UsageMetadata {
                prompt_token_count: 1_000,
                candidates_token_count: 200,
                total_token_count: 1_200,
                thinking_token_count: Some(50),
                cache_read_input_token_count: Some(600),
                cache_creation_input_token_count: Some(100),
                cost: Some(0.0125),
                ..Default::default()
            });
            crate::ProviderEcho::new()
                .with_service_tier("flex")
                .attach(&mut last.provider_metadata);
            Self { last: vec![last] }
        }
    }

    #[async_trait]
    impl Llm for Streaming {
        fn name(&self) -> &str {
            "gpt-6.3-astra"
        }

        async fn generate_content(&self, _: LlmRequest, _: bool) -> Result<LlmResponseStream> {
            let mut first = LlmResponse {
                content: Some(crate::Content::new("model").with_text("do")),
                partial: true,
                ..Default::default()
            };
            crate::ProviderEcho::new()
                .with_request_id("req_42")
                .attach(&mut first.provider_metadata);
            let responses = std::iter::once(first).chain(self.last.clone()).map(Ok);
            Ok(Box::pin(futures::stream::iter(responses.collect::<Vec<_>>())))
        }

        fn max_cost_micro_usd(&self, _: &LlmRequest) -> Option<u64> {
            Some(50_000)
        }
    }

    fn painting_request() -> LlmRequest {
        LlmRequest::new(
            "gpt-6.3-astra",
            vec![
                crate::Content::new("user")
                    .with_text("paint the harbour")
                    .with_inline_data("image/png", vec![0x89, 0x50, 0x4e, 0x47]),
            ],
        )
    }

    async fn drain(mut responses: LlmResponseStream) -> Vec<LlmResponse> {
        let mut drained = Vec::new();
        while let Some(response) = responses.next().await {
            drained.push(response.unwrap());
        }
        drained
    }

    #[tokio::test]
    async fn a_metered_call_attaches_its_receipt_and_stores_it() {
        let sink = Arc::new(crate::InMemoryReceiptSink::new());
        let ledger = capped(1_000_000);
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new()));
        let mut config =
            RunConfig::builder().spend_ledger(ledger.clone()).receipt_sink(sink.clone()).build();
        config.budget_tracker = Some(tracker.clone());
        let scope = ModelCallScope::for_run(&config, "studio", "painter");
        let request = painting_request();
        let digest = Receipt::digest_request(&request);

        let responses =
            drain(scope.generate(&Streaming::complete(), request, true).await.unwrap()).await;

        assert_eq!(responses.len(), 2);
        assert_eq!(Receipt::of_response(responses[0].provider_metadata.as_ref()), None);
        let attached = Receipt::of_response(responses[1].provider_metadata.as_ref()).unwrap();
        let stored = sink.receipts().await;
        assert_eq!(stored, vec![attached.clone()]);

        let expected = Receipt {
            id: attached.id.clone(),
            at: attached.at,
            usage: crate::ModalityUsage {
                input_text: 1_000,
                output_text: 150,
                reasoning: 50,
                cache_read: 600,
                cache_write_short: 100,
                ..Default::default()
            },
            ..Receipt::new("gpt-6.3-astra", digest)
                .with_served_model("gpt-6.3-astra-2026-12-11")
                .with_tier_served("flex")
                .with_provider("openai")
                .with_cost_micro_usd(12_500)
                .with_request_id("req_42")
                .with_acting_agent(AgentId::new("urn:adk:agent:studio/painter").unwrap())
        };
        assert_eq!(attached, expected);
        // The ledger and the budget count the cost the receipt records.
        assert_eq!(ledger.spent(&SpendKey::org("studio"), SpendPeriod::Day).await.unwrap(), 12_500);
        assert_eq!(tracker.usage().cost_micro_usd, 12_500);
    }

    /// The digest covers the whole history, so a run that only counts a budget or a spend
    /// ledger must not compute one at every call.
    #[tokio::test]
    async fn a_scope_without_a_receipt_reader_digests_no_input() {
        let tracker = Arc::new(BudgetTracker::new(RunBudget::new().max_cost_usd(1.0)));
        let budgeted = ModelCallScope::new().with_budget(tracker.clone());
        for (scope, digested) in [
            (budgeted.clone(), false),
            (budgeted.clone().reading_receipts(), true),
            (budgeted.with_receipt_sink(Arc::new(crate::InMemoryReceiptSink::new())), true),
        ] {
            let responses = drain(
                scope.generate(&Streaming::complete(), painting_request(), true).await.unwrap(),
            )
            .await;

            let receipt = Receipt::of_response(responses[1].provider_metadata.as_ref()).unwrap();
            let expected =
                if digested { Receipt::digest_request(&painting_request()) } else { String::new() };
            assert_eq!(receipt.input_digest, expected);
            assert_eq!(
                serde_json::to_value(&receipt).unwrap().get("inputDigest").is_some(),
                digested
            );
        }
        assert!(tracker.usage().cost_micro_usd > 0);
    }

    #[tokio::test]
    async fn a_scope_with_only_a_sink_meters_its_calls() {
        let sink = Arc::new(crate::InMemoryReceiptSink::new());
        let scope = ModelCallScope::new().with_receipt_sink(sink.clone());
        assert!(!scope.is_unmetered());

        let responses =
            drain(scope.generate(&Streaming::complete(), painting_request(), true).await.unwrap())
                .await;

        let attached = Receipt::of_response(responses[1].provider_metadata.as_ref()).unwrap();
        assert_eq!(attached.acting_agent, None);
        assert_eq!(sink.receipts().await, vec![attached]);
    }

    #[tokio::test]
    async fn an_unmetered_scope_makes_no_receipt() {
        let responses = drain(
            ModelCallScope::new()
                .generate(&Streaming::complete(), painting_request(), true)
                .await
                .unwrap(),
        )
        .await;
        assert!(
            responses.iter().all(|r| Receipt::of_response(r.provider_metadata.as_ref()).is_none())
        );
    }

    #[tokio::test]
    async fn a_call_refused_or_failed_before_any_response_stores_no_receipt() {
        struct Failing;

        #[async_trait]
        impl Llm for Failing {
            fn name(&self) -> &str {
                "failing"
            }

            async fn generate_content(&self, _: LlmRequest, _: bool) -> Result<LlmResponseStream> {
                Err(crate::AdkError::model("provider unavailable"))
            }
        }

        let sink = Arc::new(crate::InMemoryReceiptSink::new());
        let scope = ModelCallScope::new().with_receipt_sink(sink.clone());
        assert!(scope.generate(&Failing, painting_request(), false).await.is_err());

        let spent = Arc::new(BudgetTracker::new(RunBudget::new().max_model_calls(0)));
        let refused = scope.clone().with_budget(spent);
        assert!(refused.generate(&Streaming::complete(), painting_request(), false).await.is_err());

        tokio::task::yield_now().await;
        assert!(sink.receipts().await.is_empty());
    }

    #[tokio::test]
    async fn a_stream_without_a_complete_response_stores_its_receipt_when_it_ends() {
        let sink = Arc::new(crate::InMemoryReceiptSink::new());
        let scope = ModelCallScope::new().with_receipt_sink(sink.clone());
        let unfinished = Streaming { last: Vec::new() };

        let responses =
            drain(scope.generate(&unfinished, painting_request(), true).await.unwrap()).await;

        assert!(
            responses.iter().all(|r| Receipt::of_response(r.provider_metadata.as_ref()).is_none())
        );
        let stored = sink.receipts().await;
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].request_id.as_deref(), Some("req_42"));
        assert_eq!(stored[0].cost_micro_usd, None);
    }

    #[tokio::test]
    async fn a_stream_dropped_mid_call_stores_its_receipt_on_the_runtime() {
        let sink = Arc::new(crate::InMemoryReceiptSink::new());
        let scope = ModelCallScope::new().with_receipt_sink(sink.clone());
        let mut responses =
            scope.generate(&Streaming::complete(), painting_request(), true).await.unwrap();
        assert!(responses.next().await.unwrap().unwrap().partial);
        drop(responses);

        for _ in 0..50 {
            if !sink.receipts().await.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        let stored = sink.receipts().await;
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].request_id.as_deref(), Some("req_42"));
    }

    #[tokio::test]
    async fn a_failing_sink_leaves_the_response_unchanged() {
        #[derive(Debug)]
        struct Offline;

        #[async_trait]
        impl ReceiptSink for Offline {
            async fn record(&self, _: &Receipt) -> Result<()> {
                Err(crate::AdkError::model("receipt store offline"))
            }
        }

        let scope = ModelCallScope::new().with_receipt_sink(Arc::new(Offline));
        let responses =
            drain(scope.generate(&Streaming::complete(), painting_request(), true).await.unwrap())
                .await;
        assert_eq!(responses.len(), 2);
        assert!(Receipt::of_response(responses[1].provider_metadata.as_ref()).is_some());
    }

    #[tokio::test]
    async fn each_provider_call_of_a_self_metering_model_has_its_own_receipt() {
        let sink = Arc::new(crate::InMemoryReceiptSink::new());
        let scope = ModelCallScope::new().with_receipt_sink(sink.clone());
        let model = BothModels {
            first: Arc::new(Priced::new("gpt-6.1-sol", "openai", 0.001)),
            second: Arc::new(Priced::new("claude-haiku-5-5", "anthropic", 0.002)),
        };

        drain(scope.generate(&model, LlmRequest::new("both", vec![]), false).await.unwrap()).await;

        let stored: Vec<(String, Option<String>, Option<u64>)> = sink
            .receipts()
            .await
            .into_iter()
            .map(|receipt| (receipt.requested_model, receipt.provider, receipt.cost_micro_usd))
            .collect();
        assert_eq!(
            stored,
            vec![
                ("gpt-6.1-sol".to_string(), Some("openai".to_string()), Some(1_000)),
                ("claude-haiku-5-5".to_string(), Some("anthropic".to_string()), Some(2_000)),
            ]
        );
    }

    #[tokio::test]
    async fn a_unit_call_stores_the_receipt_its_client_attached() {
        let sink = Arc::new(crate::InMemoryReceiptSink::new());
        let scope = ModelCallScope::new()
            .with_receipt_sink(sink.clone())
            .with_acting_agent(AgentId::new("urn:adk:agent:studio/painter").unwrap());
        let attached = Receipt::new("muse-image-1.0", "sha256:ab").with_request_id("req_7");

        scope
            .meter(image_call(1), {
                let attached = attached.clone();
                async move { Ok(((), images(1).with_receipt(attached))) }
            })
            .await
            .unwrap();

        let expected = attached
            .with_cost_micro_usd(10_000)
            .with_acting_agent(AgentId::new("urn:adk:agent:studio/painter").unwrap());
        assert_eq!(sink.receipts().await, vec![expected]);
    }

    #[tokio::test]
    async fn a_unit_call_without_a_receipt_gets_one_built_from_the_call() {
        let sink = Arc::new(crate::InMemoryReceiptSink::new());
        let scope = ModelCallScope::new().with_receipt_sink(sink.clone());

        scope.meter(image_call(2), async { Ok(((), images(2))) }).await.unwrap();
        let failed: Result<()> =
            scope.meter(image_call(1), async { Err(crate::AdkError::model("refused")) }).await;
        assert!(failed.is_err());

        let stored = sink.receipts().await;
        assert_eq!(stored.len(), 1, "a failed call stores no receipt");
        let expected = Receipt {
            id: stored[0].id.clone(),
            at: stored[0].at,
            ..Receipt::new("muse-image-1.0", "").with_provider("muse").with_cost_micro_usd(20_000)
        };
        assert_eq!(stored[0], expected);
    }
}
