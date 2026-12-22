//! A model wrapper around a fallback chain keeps one hold and one receipt per provider call.

use std::sync::{Arc, Mutex};

use adk_core::{
    Content, FinishReason, InMemoryReceiptSink, InMemorySpendLedger, Llm, LlmRequest, LlmResponse,
    ModelCallScope, ReservationId, Result, SpendKey, SpendLedger, SpendPeriod, UsageMetadata,
};
use adk_model::{FallbackLlm, FallbackTrigger, ScriptedLlm, ScriptedResponse};
use async_trait::async_trait;
use futures::StreamExt;

/// Keeps the vendor of each hold.
#[derive(Debug, Default)]
struct Holds {
    ledger: InMemorySpendLedger,
    vendors: Mutex<Vec<String>>,
}

#[async_trait]
impl SpendLedger for Holds {
    async fn reserve(&self, key: &SpendKey, amount_micro_usd: u64) -> Result<ReservationId> {
        self.vendors.lock().unwrap().push(key.vendor.clone().unwrap_or_default());
        self.ledger.reserve(key, amount_micro_usd).await
    }
    async fn commit(&self, id: ReservationId, actual_micro_usd: u64) -> Result<()> {
        self.ledger.commit(id, actual_micro_usd).await
    }
    // The default reserves nothing under the provider a response reports, which is no hold.
    async fn commit_unreserved(&self, key: &SpendKey, actual_micro_usd: u64) -> Result<()> {
        self.ledger.commit_unreserved(key, actual_micro_usd).await
    }
    async fn release(&self, id: ReservationId) -> Result<()> {
        self.ledger.release(id).await
    }
    async fn spent(&self, key: &SpendKey, period: SpendPeriod) -> Result<u64> {
        self.ledger.spent(key, period).await
    }
}

/// A response from `model` at `provider` that `provider` bills.
fn billed(model: &str, provider: &str, finish: FinishReason, cost: f64) -> ScriptedResponse {
    ScriptedResponse::response(LlmResponse {
        content: Some(Content::new("model").with_text("ok")),
        finish_reason: Some(finish),
        turn_complete: true,
        model: Some(model.to_string()),
        provider: Some(provider.to_string()),
        usage_metadata: Some(UsageMetadata {
            prompt_token_count: 10,
            total_token_count: 10,
            cost: Some(cost),
            ..Default::default()
        }),
        ..Default::default()
    })
}

/// Checks that `wrap` around a chain whose first provider refuses, and bills for it, is metered
/// as the two provider calls it makes.
async fn assert_metered_per_provider(wrap: impl FnOnce(Arc<dyn Llm>) -> Arc<dyn Llm>) {
    let refuses = [billed("gpt-6.1-sol", "openai", FinishReason::Refusal, 0.001)];
    let answers = [billed("claude-haiku-5-5", "anthropic", FinishReason::Stop, 0.002)];
    let chain = FallbackLlm::builder(Arc::new(ScriptedLlm::new("gpt-6.1-sol", refuses)))
        .fallback(Arc::new(ScriptedLlm::new("claude-haiku-5-5", answers)))
        .fall_back_on(FallbackTrigger::Refusal)
        .build();
    let model = wrap(Arc::new(chain));
    let holds = Arc::new(Holds::default());
    let receipts = Arc::new(InMemoryReceiptSink::new());
    let scope = ModelCallScope::new()
        .with_spend_ledger(holds.clone(), "acme")
        .with_receipt_sink(receipts.clone());
    let request = LlmRequest::new("gpt-6.1-sol", vec![Content::new("user").with_text("hello")]);

    let responses: Vec<_> =
        scope.generate(model.as_ref(), request, false).await.unwrap().collect().await;

    assert!(responses.iter().all(Result::is_ok), "{responses:?}");
    assert_eq!(*holds.vendors.lock().unwrap(), ["openai", "anthropic"]);
    let billed: Vec<_> = receipts
        .receipts()
        .await
        .into_iter()
        .map(|receipt| (receipt.provider, receipt.cost_micro_usd))
        .collect();
    assert_eq!(
        billed,
        [(Some("openai".to_string()), Some(1_000)), (Some("anthropic".to_string()), Some(2_000))]
    );
}

#[cfg(any(feature = "memory", feature = "mcp"))]
#[tokio::test]
async fn a_chain_at_a_set_effort_is_metered_per_provider() {
    use crate::posture::AtEffort;

    assert_metered_per_provider(|chain| AtEffort::wrap(chain, adk_core::Effort::Low)).await;
}

#[cfg(feature = "web")]
#[tokio::test]
async fn a_chain_with_the_web_tool_fallback_is_metered_per_provider() {
    use crate::web::ProviderWebTools;
    use crate::web::provider::{ProviderSearchFallback, ProviderWebToolset};

    assert_metered_per_provider(|chain| {
        let toolset = ProviderWebToolset::new(
            ProviderWebTools::off(),
            chain.as_ref(),
            None,
            false,
            Arc::new(crate::mode::InMemoryModeStore::new()),
            crate::mode::HarnessMode::Ask,
        );
        Arc::new(ProviderSearchFallback::new(chain, Arc::new(toolset.unwrap())))
    })
    .await;
}
