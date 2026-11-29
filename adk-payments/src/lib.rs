#![cfg_attr(docsrs, feature(doc_cfg))]
#![allow(clippy::result_large_err)]

//! Protocol-neutral agentic commerce and payment orchestration for ADK-Rust.
//!
//! One canonical commerce kernel ([`kernel`]) and durable transaction journal
//! ([`journal`]) sit behind the ACP and AP2 adapters ([`protocol`]). Agent-facing
//! payment tools ([`tools`]) are scope-guarded and run checkouts and payments through
//! payment policies, a spend ledger, and an optional audit trail ([`guardrail`],
//! [`auth`]). Raw payment artifacts are kept as evidence, not transcript text.
//!
//! The crate tracks these protocol baselines:
//! - ACP stable `2026-01-30`
//! - ACP experimental extensions as an unreleased compatibility channel
//! - AP2 `v0.1-alpha` as of `2026-03-22`
//!
//! # Features
//!
//! No feature is on by default; the kernel, journal, tools and policies need none.
//!
//! | Feature | Enables |
//! |---------|---------|
//! | `acp` | ACP `2026-01-30` checkout routes, delegated payment, completion, cancelation and status |
//! | `acp-experimental` | ACP discovery, delegate authentication and signed webhooks; implies `acp` |
//! | `ap2` | AP2 `v0.1-alpha` mandates, payment execution, receipts and interventions |
//! | `ap2-a2a` | AP2 A2A-oriented helpers and Agent Card metadata; implies `ap2` |
//! | `ap2-mcp` | AP2 MCP-safe continuation, intervention and receipt views; implies `ap2` |
//! | `wallet` | The owner-funded site wallet: category mandates, caps checked before execution, holds, rails, anomaly pauses and reconciliation |
//! | `sqlite`, `postgres`, `redis` | Durable wallet stores `SqliteWalletStore`, `PostgresWalletStore` and `RedisWalletStore`; each implies `wallet` and the same `adk-session` backend |
//!
//! # Example
//!
//! ```
//! use adk_payments::{
//!     ACP_DELEGATE_AUTH_BASELINE, ACP_EXPERIMENTAL_CHANNEL, ACP_STABLE_BASELINE,
//!     AP2_ALPHA_BASELINE, AP2_ALPHA_BASELINE_DATE,
//! };
//!
//! assert_eq!(ACP_STABLE_BASELINE, "2026-01-30");
//! assert_eq!(ACP_EXPERIMENTAL_CHANNEL, "unreleased");
//! assert_eq!(ACP_DELEGATE_AUTH_BASELINE, "2026-01-28");
//! assert_eq!(AP2_ALPHA_BASELINE, "v0.1-alpha");
//! assert_eq!(AP2_ALPHA_BASELINE_DATE, "2026-03-22");
//! ```
//!
//! # Stability
//!
//! Beta — AP2 is an alpha specification and ACP's extensions a draft; `wallet` and its stores are
//! Experimental. See [STABILITY.md](https://github.com/zavora-ai/adk-rust/blob/main/STABILITY.md).

/// ACP stable protocol baseline supported by this crate.
pub const ACP_STABLE_BASELINE: &str = "2026-01-30";

/// ACP experimental compatibility channel supported behind `acp-experimental`.
pub const ACP_EXPERIMENTAL_CHANNEL: &str = "unreleased";

/// ACP experimental delegated-authentication baseline version.
pub const ACP_DELEGATE_AUTH_BASELINE: &str = "2026-01-28";

/// AP2 protocol baseline supported by this crate.
pub const AP2_ALPHA_BASELINE: &str = "v0.1-alpha";

/// Date of the AP2 alpha research baseline tracked by this crate.
pub const AP2_ALPHA_BASELINE_DATE: &str = "2026-03-22";

pub mod auth;
pub mod domain;
pub mod guardrail;
pub mod journal;
pub mod kernel;
pub mod protocol;
pub mod server;
pub mod tools;
#[cfg(feature = "wallet")]
#[cfg_attr(docsrs, doc(cfg(feature = "wallet")))]
pub mod wallet;
