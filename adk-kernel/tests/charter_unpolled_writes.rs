//! The writes an agent's tool makes to the charter stores hold no lock and no connection while the
//! agent's stream is not polled. `charter_store_sqlite` and `charter_store_postgres` run the check.

#![cfg(all(feature = "charter", any(feature = "sqlite", feature = "postgres")))]

use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};

use adk_core::conformance::paused_caller::holds_nobody_up;
use adk_core::principal::SubjectRef;
use adk_kernel::charter::{
    AutonomyChange, AutonomyReason, AutonomyStore, JobAutonomy, SignalStore, signal_key,
};
use awp_types::{AutonomyLevel, Bounded, Signal, SignalKind};
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

/// Pauses each write at each of its suspension points while `other` uses the stores' pool, which
/// has one connection.
pub(crate) async fn writes_hold_nobody_up<O: Future>(
    signals: &impl SignalStore,
    autonomy: &impl AutonomyStore,
    other: impl Fn() -> O,
) {
    let next = AtomicU32::new(0);
    // A new topic each time, so each call opens a record.
    let record = || {
        let signal = Signal {
            id: Uuid::new_v4(),
            kind: SignalKind::ContentGap {
                topic: Bounded::new(format!("topic {}", next.fetch_add(1, Ordering::Relaxed)), 80)
                    .unwrap(),
                question_count: 1,
                samples: vec![],
            },
            emitted_by: "concierge".into(),
            emitted_at: Utc::now(),
        };
        async move {
            let key = signal_key(&"back-office".into(), &signal);
            let id = Uuid::new_v4().to_string();
            signals.record(&key, &signal, "concierge", Utc::now(), &id).await.unwrap();
            id
        }
    };
    holds_nobody_up("record", record, &other).await;
    let close = || async { assert!(signals.close(&record().await).await.unwrap()) };
    holds_nobody_up("record, then close", close, &other).await;
    let hit = || async { signals.hit("concierge", Utc::now()).await.unwrap() };
    holds_nobody_up("hit", hit, &other).await;

    let apply = || async {
        let (site, level, at) = (Uuid::new_v4(), AutonomyLevel::Propose, Utc::now());
        let change: AutonomyChange = serde_json::from_value(json!({
            "site": site,
            "job": "seo",
            "revision": 1,
            "to": level,
            "reason": AutonomyReason::Initial { charter_version: Some(1) },
            "by": SubjectRef::service("kernel:autonomy"),
            "at": at,
        }))
        .unwrap();
        assert!(autonomy.apply(JobAutonomy::new(site, "seo", level, at), change).await.unwrap());
    };
    holds_nobody_up("apply", apply, &other).await;
}
