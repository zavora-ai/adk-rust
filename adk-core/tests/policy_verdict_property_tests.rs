//! Policy verdicts on the governed path (spec 3.8 §7.11, §9.2 V-I1, V-I2, V-I3).
//!
//! - Property 1 (512 cases): layered verdicts, the decision gate's advice and a declared effect
//!   never make the governed path's outcome weaker than the strictest layer's verdict.
//! - Property 2 (256 cases): `PolicyVerdict::stricter` and `GateAdvice::apply_verdict` never lower
//!   a verdict, and combining is order-independent in strength.

use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    ApprovalScope, CallFacts, DecisionGate, EffectClass, GateAdvice, GateCall, GovernedCall,
    PolicyCall, PolicyDecision, PolicyVerdict, Result, RunConfig, StrictestPolicy, ToolGate,
    ToolGateOutcome, ToolPolicy, ToolPolicyRequest, async_trait, authorize_tool_call_outcome,
};
use proptest::prelude::*;
use serde_json::json;

/// A policy with one verdict for every call.
#[derive(Debug)]
struct Fixed(PolicyVerdict);

#[async_trait]
impl ToolPolicy for Fixed {
    async fn evaluate(&self, _request: &ToolPolicyRequest) -> PolicyDecision {
        PolicyDecision::deny("evaluate_verdict was not used")
    }

    async fn evaluate_verdict(
        &self,
        _request: &ToolPolicyRequest,
        _call: &PolicyCall<'_>,
    ) -> PolicyVerdict {
        self.0.clone()
    }
}

/// A gate that raises, or not, every call.
struct Advice(bool);

#[async_trait]
impl DecisionGate for Advice {
    async fn assess(&self, _call: &GateCall<'_>) -> Result<GateAdvice> {
        Ok(if self.0 { GateAdvice::require_approval("held") } else { GateAdvice::Proceed })
    }
}

fn verdict() -> impl Strategy<Value = PolicyVerdict> {
    let open = chrono::Utc::now() + chrono::Duration::hours(1);
    let closed = chrono::Utc::now() - chrono::Duration::hours(1);
    prop_oneof![
        Just(PolicyVerdict::Allow),
        Just(PolicyVerdict::require_approval("held")),
        Just(PolicyVerdict::require_approval("open window").expires_at(open)),
        Just(PolicyVerdict::require_approval("closed window").expires_at(closed)),
        Just(PolicyVerdict::not_now(Duration::from_millis(1), "busy")),
        Just(PolicyVerdict::return_unmade("not made")),
        Just(PolicyVerdict::deny("no")),
    ]
}

/// How strong a verdict is, `Allow` weakest.
fn strength(verdict: &PolicyVerdict) -> u8 {
    match verdict {
        PolicyVerdict::Allow => 0,
        PolicyVerdict::RequireApproval { .. } => 1,
        PolicyVerdict::NotNow { .. } => 2,
        PolicyVerdict::ReturnUnmade { .. } => 3,
        PolicyVerdict::Deny { .. } => 4,
        _ => 4,
    }
}

/// Whether `outcome` is at least as strong as `verdict`: only `Allow` lets a call run without a
/// person, and only `Deny` refuses it outright.
fn holds(verdict: &PolicyVerdict, outcome: &ToolGateOutcome) -> bool {
    match (verdict, outcome) {
        (PolicyVerdict::Allow, _) => true,
        (PolicyVerdict::RequireApproval { .. }, ToolGateOutcome::Execute { .. }) => false,
        (PolicyVerdict::RequireApproval { .. }, _) => true,
        (PolicyVerdict::NotNow { .. }, outcome) => {
            matches!(outcome, ToolGateOutcome::NotNow { .. })
        }
        (PolicyVerdict::ReturnUnmade { .. }, outcome) => {
            matches!(outcome, ToolGateOutcome::ReturnUnmade { .. })
        }
        (PolicyVerdict::Deny { .. }, outcome) => matches!(outcome, ToolGateOutcome::Refuse { .. }),
        _ => false,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Property 1.
    #[test]
    fn verdicts_never_weaken_the_outcome(
        layers in proptest::collection::vec(verdict(), 1..4),
        raise in any::<bool>(),
        class in proptest::sample::select(EffectClass::ALL.to_vec()),
        declared in proptest::option::of(proptest::sample::select(EffectClass::ALL.to_vec())),
    ) {
        let strictest = layers
            .iter()
            .cloned()
            .reduce(PolicyVerdict::stricter)
            .unwrap_or(PolicyVerdict::Allow);
        let policy = StrictestPolicy::new(
            layers.iter().cloned().map(|verdict| Arc::new(Fixed(verdict)) as Arc<dyn ToolPolicy>).collect(),
        );
        let config = RunConfig::builder().tool_policy(Arc::new(policy)).build();
        let advice = Advice(raise);
        let gate = ToolGate::new(&config, "agent", "inv-1", ApprovalScope::new("app", "u", "s"))
            .with_decision_gate(&advice);
        let facts = CallFacts::default().with_effect_class(class).with_declared_effect(declared);
        let call = GovernedCall::new("act", "call-1", json!({}));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        let outcome = runtime.block_on(authorize_tool_call_outcome(&gate, call, facts)).unwrap();

        prop_assert!(holds(&strictest, &outcome), "{strictest:?} became {outcome:?}");
        // The gate's advice can only hold a call the layers allow.
        if raise && strictest == PolicyVerdict::Allow {
            prop_assert!(matches!(outcome, ToolGateOutcome::Pending { .. }), "{outcome:?}");
        }
        // A closed window never runs the call, nor holds it for a decision that cannot come.
        if strictest.approval_expires_at().is_some_and(|at| at <= chrono::Utc::now()) {
            prop_assert!(matches!(outcome, ToolGateOutcome::Refuse { .. }), "{outcome:?}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Property 2.
    #[test]
    fn combining_and_advice_never_lower_a_verdict(a in verdict(), b in verdict(), raise in any::<bool>()) {
        let both = a.clone().stricter(b.clone());
        prop_assert!(strength(&both) >= strength(&a).max(strength(&b)));
        prop_assert_eq!(strength(&both), strength(&b.clone().stricter(a.clone())));
        let advice = if raise { GateAdvice::require_approval("held") } else { GateAdvice::Proceed };
        let advised = advice.apply_verdict(a.clone());
        prop_assert!(strength(&advised) >= strength(&a));
        if !raise {
            prop_assert_eq!(advised, a);
        }
    }
}
