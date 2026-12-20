//! Policy verdicts on the governed path (spec 3.8 §7.11, §9.2 V-I1, V-I2, V-I3).
//!
//! - Property 1 (512 cases): layered verdicts, the decision gate's advice and a declared effect
//!   never make the governed path's outcome weaker than the strictest layer's verdict.
//! - Property 2 (256 cases): `PolicyVerdict::stricter` and `GateAdvice::apply_verdict` never lower
//!   a verdict, and combining is order-independent in strength.
//! - Property 3 (256 cases): a policy that holds a set of effect classes holds every call of a
//!   class in it, whatever class the model declares.
//! - Property 4 (256 cases): a standing grant approves only calls of its own class with no graver
//!   declaration.

use std::sync::Arc;
use std::time::Duration;

use adk_core::{
    ApprovalScope, ApprovalStore, CallFacts, DecisionGate, EffectClass, GateAdvice, GateCall,
    GovernedCall, InMemoryApprovalStore, PolicyCall, PolicyDecision, PolicyVerdict, Result,
    RunConfig, StandingGrant, StrictestPolicy, ToolGate, ToolGateOutcome, ToolPolicy,
    ToolPolicyRequest, async_trait, authorize_tool_call_outcome,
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

/// Holds every call of a class in its set, matching on `effective_effect()` as a policy written
/// before `PolicyCall::has_effect` does, or on `has_effect`.
#[derive(Debug)]
struct HoldsClasses {
    held: Vec<EffectClass>,
    by_has_effect: bool,
}

#[async_trait]
impl ToolPolicy for HoldsClasses {
    async fn evaluate(&self, _request: &ToolPolicyRequest) -> PolicyDecision {
        PolicyDecision::Allow
    }

    async fn evaluate_verdict(
        &self,
        _request: &ToolPolicyRequest,
        call: &PolicyCall<'_>,
    ) -> PolicyVerdict {
        let matched = if self.by_has_effect {
            self.held.iter().any(|class| call.has_effect(*class))
        } else {
            self.held.contains(&call.effective_effect())
        };
        if matched { PolicyVerdict::require_approval("held class") } else { PolicyVerdict::Allow }
    }
}

/// The governed path's outcome for a call of `class` declared `declared` under `policy`.
fn categorical_outcome(
    policy: HoldsClasses,
    class: EffectClass,
    declared: Option<EffectClass>,
) -> ToolGateOutcome {
    let config = RunConfig::builder().tool_policy(Arc::new(policy)).build();
    let gate = ToolGate::new(&config, "agent", "inv-1", ApprovalScope::new("app", "u", "s"));
    let facts = CallFacts::default().with_effect_class(class).with_declared_effect(declared);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap();
    runtime
        .block_on(authorize_tool_call_outcome(
            &gate,
            GovernedCall::new("act", "call-1", json!({})),
            facts,
        ))
        .unwrap()
}

/// E-CORE-3: the documented `HoldOutbound` policy holds `send_email` however the model
/// declares it.
#[test]
fn a_graver_declaration_does_not_escape_a_categorical_hold() {
    for declared in [None, Some(EffectClass::Delete), Some(EffectClass::Other)] {
        let policy = HoldsClasses {
            held: vec![
                EffectClass::SendExternal,
                EffectClass::PublishPublic,
                EffectClass::Financial,
            ],
            by_has_effect: false,
        };
        let outcome = categorical_outcome(policy, EffectClass::SendExternal, declared);
        assert!(matches!(outcome, ToolGateOutcome::Pending { .. }), "{declared:?}: {outcome:?}");
    }
}

/// A decision gate that holds sending, matching on `effective_effect()`.
struct HoldsSending;

#[async_trait]
impl DecisionGate for HoldsSending {
    async fn assess(&self, call: &GateCall<'_>) -> Result<GateAdvice> {
        Ok(if call.effective_effect() == EffectClass::SendExternal {
            GateAdvice::require_approval("sends outside")
        } else {
            GateAdvice::Proceed
        })
    }
}

/// E-CORE-3: a declaration does not escape a decision gate that matches a category either.
#[test]
fn a_graver_declaration_does_not_escape_a_categorical_gate() {
    let config = RunConfig::default();
    let gate = ToolGate::new(&config, "agent", "inv-1", ApprovalScope::new("app", "u", "s"))
        .with_decision_gate(&HoldsSending);
    let facts = CallFacts::default()
        .with_effect_class(EffectClass::SendExternal)
        .with_declared_effect(Some(EffectClass::Delete));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    let outcome = runtime
        .block_on(authorize_tool_call_outcome(
            &gate,
            GovernedCall::new("send_email", "call-1", json!({})),
            facts,
        ))
        .unwrap();
    assert!(matches!(outcome, ToolGateOutcome::Pending { .. }), "{outcome:?}");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Property 3: a policy that holds a set of classes holds every call of a class in the set,
    /// whatever the model declares; matched with `has_effect`, it holds the declared class too.
    #[test]
    fn a_declaration_never_moves_a_call_out_of_a_held_category(
        held in proptest::sample::subsequence(EffectClass::ALL.to_vec(), 1..4),
        class in proptest::sample::select(EffectClass::ALL.to_vec()),
        declared in proptest::option::of(proptest::sample::select(EffectClass::ALL.to_vec())),
        by_has_effect in any::<bool>(),
    ) {
        let must_hold = held.contains(&class)
            || (by_has_effect && declared.is_some_and(|declared| held.contains(&declared)));
        let outcome = categorical_outcome(HoldsClasses { held, by_has_effect }, class, declared);
        if must_hold {
            prop_assert!(matches!(outcome, ToolGateOutcome::Pending { .. }), "{outcome:?}");
        }
    }
}

/// The classes a standing grant may cover.
fn grantable() -> Vec<EffectClass> {
    EffectClass::ALL
        .iter()
        .copied()
        .filter(|class| !class.is_never_auto_allowed() && *class != EffectClass::Other)
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Property 4 (E-CORE-1): a live grant of class `g` approves a held call only when the tool's
    /// own class is `g` and the model declares nothing graver.
    #[test]
    fn a_grant_approves_only_its_own_class(
        granted in proptest::sample::select(grantable()),
        class in proptest::sample::select(EffectClass::ALL.to_vec()),
        declared in proptest::option::of(proptest::sample::select(EffectClass::ALL.to_vec())),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        let store = Arc::new(InMemoryApprovalStore::new());
        let scope = ApprovalScope::new("app", "u", "s");
        runtime
            .block_on(store.grant_standing(StandingGrant::new(scope.clone(), granted).for_task("t")))
            .unwrap();
        let config = RunConfig::builder()
            .tool_policy(Arc::new(Fixed(PolicyVerdict::require_approval("held"))))
            .approval_store(store)
            .task("t")
            .build();
        let gate = ToolGate::new(&config, "agent", "inv-1", scope);
        let facts = CallFacts::default().with_effect_class(class).with_declared_effect(declared);
        let outcome = runtime
            .block_on(authorize_tool_call_outcome(&gate, GovernedCall::new("act", "c1", json!({})), facts))
            .unwrap();
        let covered = class == granted
            && declared.is_none_or(|declared| declared <= granted && !declared.is_never_auto_allowed());
        prop_assert_eq!(matches!(outcome, ToolGateOutcome::Execute { .. }), covered, "{:?}", outcome);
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
