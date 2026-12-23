# Wallet

The `wallet` feature of `adk-payments` gives a site an owner-funded wallet it pays its own
costs from — model tokens, hosting, domains, advertising — under the owner's mandates
(spec 3.5 §7.14). Money is boxed: caps are checked before any money moves, a payment over a
limit waits for the owner, a spending burst pauses its category, and the site can never
open accounts, add payment methods, change payees or raise a cap.

> **Note:** the wallet is Experimental. It tracks spec 3.5 and may change without notice.

```toml
[dependencies]
adk-payments = { version = "3.1.0", features = ["wallet"] }
```

Add `ap2` for the AP2 rail: `features = ["wallet", "ap2"]`.

## Parts

| Part | Types | Role |
|------|-------|------|
| Policy | `WalletPolicy`, `Mandate`, `SpendCategory`, `PayeeRule`, `RailRef`, `AnomalyRule`, `Cadence` | The owner's rules: a mandate per category, the anomaly rule, the reconciliation cadence |
| Funding | `WalletProvider`, `CardIssuer`, `PrepaidCardProvider` | Where the owner's money sits: stored value with a payment provider, or a prepaid virtual card from an issuing platform |
| Rails | `PaymentRail`, `UseBasedRail`, `ProviderBillingRail`, `Ap2Rail` | How money reaches a payee |
| Payments | `Wallet`, `PaymentRequest`, `PaymentOutcome`, `WalletStore` | The checks, holds, owner decisions and journal |
| Oversight | `WalletAlarmHook`, `ReconciliationReport`, `WalletKpiSource` | Anomaly and reconciliation alarms, monthly reconciliation, profit and loss |
| Tools | `WalletToolset` | `wallet_pay` and `wallet_status` for agents |
| Commerce receipts | `ReceiptSigner`, `ReceiptVerifier`, `issue_receipt`, `verify_receipt` | The hook a site's delegated receipt key signs commerce receipts through |

Built-in in-memory implementations (`InMemoryWalletProvider`, `InMemoryCardIssuer`,
`InMemoryBillingAccount`, `InMemoryUseBasedScheme`, `InMemoryWalletStore`,
`InMemoryAlarmHook`) exist so tests are hermetic; none is a default over another provider or
rail. `wallet::conformance` checks any `WalletProvider`, `WalletStore` or `PaymentRail`.

## The policy

`WalletPolicy` follows spec 3.5 §7.14. Amounts are minor units of the wallet's currency.

| Field | Meaning | Default |
|-------|---------|---------|
| `currency` | ISO 4217 code of every amount | — |
| `period` | The window caps are summed over: `day`, `month` or `lifetime` | `month` |
| `categories` | A `Mandate` per `SpendCategory` (`hosting`, `models`, `advertising`, `domains`, `other`); a category without one cannot be spent in | empty |
| `anomaly` | The multiple of the trailing daily average that pauses a category | 3× over 14 days, after 7 days of history |
| `reconciliation` | How often the wallet reconciles against its providers | `monthly` |

A `Mandate` has `cap_per_period`, `max_per_payment`, `payees` and `rail`. A mandate with no
payee rules allows no payee; `PayeeRule::Any`, `PayeeRule::Id` and `PayeeRule::Domain`
(the domain and its subdomains) name them.

## What a payment goes through

`Wallet::pay` checks, in order, before any money moves:

| Check | Fails as |
|-------|----------|
| The category has a mandate | Refused, `wallet.no_mandate` |
| The wallet's currency and an amount above zero | Refused |
| A payee rule allows the payee | Refused, `wallet.payee_outside_mandate` |
| The mandate's rail is held and its data describes this payment | Refused |
| The same payment is not [being made](#the-same-payment-asked-for-again) under another key | Refused, `wallet.payment_in_progress` |
| The same payment is not [uncertain](#uncertain-payments) under another key | Refused, `wallet.payment_uncertain`; held for the owner when only the rail data differs |
| The same payment was not confirmed as paid after it had been uncertain | Held for the owner, until the owner has approved one |
| The category is not paused | Refused, `wallet.category_paused` |
| The amount is within `max_per_payment` | Held for the owner |
| The category stays within `cap_per_period` | Held for the owner |
| The anomaly rule | The category is paused, a P1 alarm raised, the payment refused |

It then reserves the amount in the spend ledger, debits the provider for a wallet-funded
rail, pays through the rail and commits the reservation. A failed rail voids the debit and
releases the reservation. Every refusal carries `awpError: payment_policy_rejected` in its
details for the AWP error envelope.

The cap is checked by the spend ledger: `WalletPolicy::spend_limits(wallet_id)` gives one
limit per category on the scope `wallet:{id}/{category}`, and a ledger built with them
refuses an over-cap reservation atomically, even across processes. Without a ledger the
wallet builds an `InMemorySpendLedger` with those limits. Amounts in the ledger are
millionths of the currency's major unit, so a USD wallet records micro-USD like model
calls do.

A payment key makes each payment exactly once: a repeated key returns the first outcome,
and the same key for another payment is refused with `wallet.key_reused`.

## The same payment, asked for again

An agent that got no answer asks again under a new key. The wallet therefore compares every
payment, one the owner approves included, with those that have no outcome yet. Two payments are the same
when they pay the same amount to the same payee with the same rail data. The payee's id is compared
without case and surrounding space; the description and the category are not compared, since an
agent may word or file it anew.

| The earlier payment | The same payment | The same amount and payee, other rail data |
|---------------------|------------------|--------------------------------------------|
| Is being made by this process | Refused, `wallet.payment_in_progress` | Paid: another purchase |
| Is being made by another process, or by one that stopped | Refused, `wallet.payment_in_progress` | Refused, `wallet.payment_in_progress` |
| Is [uncertain](#uncertain-payments) | Refused, `wallet.payment_uncertain` | Held for the owner, since a payee that issues a cart or a challenge anew gives it another id |
| Settled after this one was asked for, or up to 3 seconds before in another process | Refused, `wallet.payment_in_progress` | Paid |
| Was uncertain and is confirmed as paid, or was made after its caller gave up | Held for the owner | Paid |
| Settled before, failed or was rejected | Paid | Paid |

A refused payment does not use up its key, unless two processes were asked at the same moment: then
it is recorded as failed, and a new attempt needs a new key. A second purchase at the same price goes through once
the first has settled, so calls to a metered resource with a fixed price are paid one after the
other; give payments that belong together, such as two invoices of one amount, their own rail data.

> **Important:** Instances that share a wallet and pay one payee the same amount over and over, as
> for metered calls at a fixed price, give each payment its own rail data, such as a nonce in
> `PaymentChallenge::extra`, or pay through one instance. Otherwise one instance can shut the others
> out: a refusal because the payment has just settled says how long to wait (`retry_after`, 3
> seconds), and an instance that waits as told is refused again for as long as another one pays at
> least every 3 seconds. Nothing gives it a turn. The error is not retryable by itself, since only
> the caller knows whether it means a second payment.

A payment whose caller never heard that it was made is a special case: it was uncertain and turned
out to be paid, or the caller gave up after the rail had answered, while the wallet was storing or
auditing the outcome. The caller may ask again for what was paid. The next payment of the same
amount to the same payee with the same rail data therefore waits for the owner, and `wallet_status`
lists the first one under `confirmed`. Once the owner approves one, later ones are paid without
asking. A wallet that restarts still knows of every such payment of the last 31 days that
`Wallet::reconcile_due`, an owner or its caller's giving up marked. A process that is killed after
the outcome is stored and before the caller hears of it leaves no such mark, so the same payment
under another key is paid again; a resumed call has the same key and gets the first payment. A cart
or a challenge issued anew is another purchase from then on.

Two processes that share a store are covered too. Each stores its payment as `executing` and then
reads the open payments again, before any money moves, so of two that are asked at the same moment
at least one sees the other and pays nothing; both may, and then neither pays. The clocks of the
processes may differ by up to 3 seconds, which is why a payment another process settled a moment ago
counts as one still being made; keep them synchronised. This also needs a store in which a stored
payment is visible to every later read:

| Store | Why it holds |
|-------|--------------|
| `SqliteWalletStore` | One writer at a time on one file, and every read starts from the last commit |
| `PostgresWalletStore` | The insert commits before the read starts, and `READ COMMITTED` sees every earlier commit. Connect to the primary: a replica lags behind it |
| `RedisWalletStore` | Each step is one script and Redis runs one script at a time. Read from the primary, and note that a failover can lose the last writes |
| `InMemoryWalletStore` | One lock, in one process |

## Uncertain payments

A rail that times out may have paid. The wallet records such a payment as `uncertain`, not as
failed, keeps its debit and its budget, and raises a P2 alarm:

| What happened | State |
|---------------|-------|
| The rail or the provider returned `Timeout`, `Unavailable`, `Cancelled`, `Internal` or `Conflict`, or code `wallet.outcome_unknown` | `uncertain` |
| The rail or the provider refused: `InvalidInput`, `Unauthorized`, `Forbidden`, `NotFound`, `RateLimited`, `Unsupported` or `ResourceExhausted` | `failed` |
| The rail or the provider sent nothing, as when no connection could be opened, and says so with code `wallet.not_sent` in any category | `failed` |
| The caller gave up before the rail answered, as when a tool call times out | `uncertain`, at once |
| The caller gave up after the rail answered | `settled`, and the next same payment [waits for the owner](#the-same-payment-asked-for-again) |
| The process stopped while the payment was executing | `uncertain`, once it has been executing for `WalletBuilder::interrupted_after` (15 minutes) |

`interrupted_after` sets how long the owner's alarm waits, not when a payment can be repeated: the
same payment is refused from the moment the first one starts. Asking again with the key of an
uncertain payment is refused with `wallet.payment_uncertain`. The payment is settled in one of
three ways:

- **The rail's own statement shows it.** `Wallet::reconcile` settles it at the amount shown. The
  provider's statement does not: it shows the debit taken before the rail was asked to pay. A
  payment that stays uncertain is reported as a discrepancy.
- **An owner checks with the payee.** `Wallet::uncertain` lists the open payments and
  `Wallet::resolve_uncertain` records what the owner found. A payment that was not made has its
  debit returned and its budget freed, and can be asked for again with a new key. The process that
  still waits for the rail's answer refuses `NotPaid` with `wallet.payment_in_progress`.
- **The rail answers after all.** A payment that outlives `interrupted_after` still records its
  own outcome.

A payment settled as paid in any of these ways makes the next same one
[wait for the owner](#the-same-payment-asked-for-again).

`wallet_status` lists uncertain payments beside held ones. No tool settles one, since that takes a
person's decision: a host that shows them to the owner calls `resolve_uncertain` with the answer.

A payment whose outcome the store could not take is returned to its caller as it came out. It stays
in flight, and the wallet records it on its next call; a process that stops before that leaves it
to be found as interrupted. A debit the provider does not return stays on the failed payment as
`debit_outstanding`, and every `Wallet::reconcile` asks for it again and reports it, whichever window
it reconciles.

```rust
use adk_core::{ApprovalDecision, Result, SubjectRef};
use adk_payments::wallet::{UncertainOutcome, Wallet};

async fn settle(wallet: &Wallet, payment_id: &str, receipt: Option<String>) -> Result<()> {
    let owner = ApprovalDecision::approve(SubjectRef::human("owner@example.com"));
    let outcome = match receipt {
        Some(reference) => UncertainOutcome::Paid { reference },
        None => UncertainOutcome::NotPaid,
    };
    wallet.resolve_uncertain(payment_id, outcome, &owner).await?;
    Ok(())
}
```

## Holds and owner decisions

A held payment waits in the journal (`Wallet::held`). Only a person decides it:
`Wallet::decide` takes an `ApprovalDecision` whose approver is a human — not an agent, not
a service — and, when the wallet names owners (`WalletBuilder::owner`), one of them. An
approved payment is paid beyond the mandate as the owner's act, unless it
[may repeat others](#the-same-payment-asked-for-again): then it stays held with that
reason, which names every one of them, and needs an approval given after the wallet recorded it.
It is recorded in the
category's owner-approved scope, counts toward the category's spend for the period, and
leaves the cap unchanged. `Wallet::resume_category` lifts an anomaly pause the same way.

A decision moves the payment out of `held` with the store's compare-and-set
(`WalletStore::update_if`), so when two decisions race on one payment — the owner on the
phone and on the web, or two instances of the site — exactly one proceeds and the other is
refused with `wallet.not_held`; the ledger and the rail see the payment once.

Through the `wallet_pay` tool, a held payment is held as the tool call: the run's approval
sources (the approval store, a fingerprint approval or the confirmation handler) decide
it, the owner's card shows it, and the next run resumes the call and pays it. For a payment that
may repeat others, the confirmation request lists their ids as `mayRepeat` beside the call's
arguments. That gives the request its own fingerprint, so an approval of the same arguments given
before does not answer it. Neither does a decision by call id that came with the run in which the
wallet found the possible repeat, as an answer over A2A does: the owner is asked once more.

A host can also ask about every `wallet_pay` before it runs, with `require_tool_confirmation` or a
policy, as a site does for a job at "Act with approval". What the owner is then asked:

| The payment | Approvals |
|-------------|-----------|
| Is within its limits | One, before the call |
| Is over the limit per payment or past the category's cap | The same one: a person who approved this payment to this payee is not asked again. The question shows the amount and not the limit, so the tool's answer names the limit as `overLimit` for the agent to report |
| May repeat another | One before the call, and one for the request with `mayRepeat` |

> **Note:** For a possible repeat, an approval store asks a third time, because the approval
> before the call was used up by the first run. Two kinds of host do not get such a payment made
> through the tool when they also ask before the call: one that binds each decision to its
> request, as ACP does, and is asked the two questions in turn, and one that keeps an action
> ledger, as every harness does, which then answers the model that the call already completed. The
> payment stays held and nothing is paid. Decide it with `Wallet::decide`.

## Rails

| Rail | Name | Funding | For |
|------|------|---------|-----|
| `UseBasedRail` over a `UseBasedScheme` | `use_based` | The wallet's provider | Metered APIs and model tokens answering `402 Payment Required`, x402-style |
| `ProviderBillingRail` over a `BillingAccount` | `provider_billing:{provider}` | The owner's account at the provider | Hosting, registrars and other services that bill the owner |
| `Ap2Rail` (`ap2`) over an `Ap2MerchantEndpoint` | `ap2` | The wallet's provider | Purchases under AP2 mandates; the owner's credentials provider (`Ap2UserAuthorizer`) authorises each payment mandate |

A metered call reads the challenges with the scheme, pays one through
`Wallet::pay_challenge`, and retries with the proof the settled payment carries:

```rust
use std::sync::Arc;

use adk_payments::wallet::{
    InMemoryUseBasedScheme, InMemoryWalletProvider, Mandate, PayeeRule, PaymentChallenge,
    RailRef, SpendCategory, UseBasedRail, Wallet, WalletCaller, WalletPolicy,
};

#[tokio::main]
async fn main() -> adk_core::Result<()> {
    let policy = WalletPolicy::new("USD").with_mandate(
        SpendCategory::Models,
        Mandate::new(30_000, 500, RailRef::use_based())
            .with_payee(PayeeRule::Domain("models.example".into())),
    );
    let provider = Arc::new(InMemoryWalletProvider::stored_value("treasury", "USD", 50_000));
    let wallet = Wallet::builder("site-1", policy, provider)
        .rail(Arc::new(UseBasedRail::new(Arc::new(InMemoryUseBasedScheme::new()))))
        .build()?;

    let challenge = PaymentChallenge::new(
        "https://api.models.example/v1/generate",
        "acct-models",
        12,
        "USD",
    );
    let caller = WalletCaller::agent("urn:adk:agent:site-1/growth");
    let outcome = wallet.pay_challenge("call-1", SpendCategory::Models, &challenge, &caller).await?;
    let proof = outcome.record().use_based_proof().expect("a settled payment carries its proof");
    println!("retry with {}: {}", proof.header, proof.value);
    Ok(())
}
```

## Anomalies, reconciliation and profit and loss

- **Anomaly.** A payment that would bring a category's spend today to the rule's multiple
  of its trailing daily average pauses the category, raises a P1 `WalletAlarm` through the
  `WalletAlarmHook` and is refused. Owner-approved payments neither trigger nor count toward
  the average.
- **Reconciliation.** `Wallet::reconcile_due` reconciles the last full cadence window
  against the provider's statement and every rail that keeps its own, and reports
  payments missing from a statement, statement lines the wallet did not make, amount
  mismatches, payments still uncertain and debits that failed payments of any window left behind.
  A mismatch raises a P2 alarm.
- **KPI source.** `WalletKpiSource` answers the KPI tracker's reads for the `spend` source:
  `spend`, `spend.{category}`, and, with `CommerceOutcomes`, `revenue`, `profit`,
  `cost_per_lead` and `cost_per_sale`, in major units. A wallet answers only for its own
  site.

## Audit records

With `WalletBuilder::audit`, the wallet records `wallet.payment` (allowed, refused,
settled, failed, outcome unknown), `wallet.held` (held, approved, rejected), `wallet.anomaly` (paused,
resumed) and `wallet.reconciled`, each with the acting agent, its run, the category, payee,
amount, rail and, when the caller gives one, the charter version (spec 3.5 §9.3). Under
`AuditFailureMode::Block` a payment whose record cannot be written does not run.

## What the site cannot do

The site never opens accounts, adds payment methods, changes payees outside the mandate or
raises a cap (spec 3.5 A-I16):

- `Wallet::policy` returns the policy by shared reference, and nothing changes it after the
  wallet is built; a new policy is a new wallet the owner builds.
- `WalletProvider`, `CardIssuer`, `BillingAccount` and `PaymentRail` have no method to open
  an account, add a payment method, raise a limit or add funds.
- The agent's tools are `wallet_pay` and `wallet_status`; `wallet_pay` refuses arguments
  beyond its schema, and ignores a `mayRepeat` a host sends back from a confirmation request.
- Approving beyond a mandate and resuming a paused category take a person's decision.

## Durable stores

`InMemoryWalletStore` keeps the journal in the process. A durable store keeps payments,
held payments and paused categories through a restart and shares them between every
instance of a site (spec 3.5 §7.14):

| Store | Feature | Built from | Atomic steps |
|-------|---------|------------|--------------|
| `SqliteWalletStore` | `sqlite` | A `sqlx::SqlitePool` | `INSERT … ON CONFLICT DO NOTHING` on the wallet and idempotency key; `UPDATE … WHERE state = $expected` for a decision; `DELETE … RETURNING` to lift a pause |
| `PostgresWalletStore` | `postgres` | A `sqlx::PgPool`, or `connect(url)` | The same statements, shared by every replica |
| `RedisWalletStore` | `redis` | A `fred` client, or `connect(url)` | One Lua script per insert, update, compare-and-set, listing and resume |

Each feature turns on `wallet` and the same backend of `adk-session`, whose spend ledger
the wallet reserves in. Every store passes `wallet::conformance::wallet_store_conformance`,
which races eight decisions on one held payment and expects exactly one to proceed. A store
of your own that several instances share overrides `WalletStore::update_if` with one atomic
step; the provided method reads and then writes, which is atomic only for one instance.

| Backend | Layout | Setup |
|---------|--------|-------|
| SQLite, PostgreSQL | Tables `adk_wallet_payments` and `adk_wallet_pauses`, each payment and pause as JSON beside the columns a query selects on | `migrate()` once before use; steps are additive, recorded in `_adk_wallet_migrations`, and PostgreSQL runs them under an advisory lock so instances starting together migrate one at a time |
| Redis | Keys under the namespace `adk:wallet` (`with_namespace` sets another), one hash tag per wallet, so each script touches one Redis Cluster slot | `migrate()` records the layout version and refuses keys a newer release wrote |

A store refuses to start on a schema or layout a newer release wrote. Its errors are
`wallet.store_unavailable` (retryable) and `wallet.store_corrupt`.

The store keeps the journal; the cap is the spend ledger's. Two instances share a cap when
they share a store and a durable spend ledger built with the policy's `spend_limits`, on
the same database:

```toml
[dependencies]
adk-core = "3.1.0"
adk-payments = { version = "3.1.0", features = ["postgres"] }
adk-session = { version = "3.1.0", features = ["postgres"] }
sqlx = { version = "0.9", default-features = false, features = ["postgres", "runtime-tokio"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use std::sync::Arc;

use adk_payments::wallet::{
    InMemoryUseBasedScheme, InMemoryWalletProvider, Mandate, PayeeRule, PostgresWalletStore,
    RailRef, SpendCategory, UseBasedRail, Wallet, WalletPolicy,
};
use adk_session::PostgresSpendLedger;

#[tokio::main]
async fn main() -> adk_core::Result<()> {
    let policy = WalletPolicy::new("USD").with_mandate(
        SpendCategory::Models,
        Mandate::new(30_000, 500, RailRef::use_based())
            .with_payee(PayeeRule::Domain("models.example".into())),
    );
    let pool = sqlx::PgPool::connect("postgres://localhost/site")
        .await
        .expect("the database is reachable");
    let store = PostgresWalletStore::new(pool.clone());
    store.migrate().await?;
    let ledger = PostgresSpendLedger::from_pool(pool).with_limits(policy.spend_limits("site-1")?);
    ledger.migrate().await?;

    let provider = Arc::new(InMemoryWalletProvider::stored_value("treasury", "USD", 50_000));
    let wallet = Wallet::builder("site-1", policy, provider)
        .rail(Arc::new(UseBasedRail::new(Arc::new(InMemoryUseBasedScheme::new()))))
        .spend_ledger(Arc::new(ledger))
        .store(Arc::new(store))
        .build()?;
    println!("{} payments wait for the owner", wallet.held().await?.len());
    Ok(())
}
```

With these, a held payment and a paused category survive a restart and wait for the owner
on whichever instance comes up, a key pays once across instances, and concurrent payments
on two instances never settle past a category's cap.

## Validation

```bash
cargo test -p adk-payments --features wallet --test wallet_tests
cargo test -p adk-payments --features wallet --test wallet_s12_scenario_tests
cargo test -p adk-payments --features wallet --test wallet_property_tests
cargo test -p adk-payments --features wallet,ap2 --test wallet_s9_ap2_tests
cargo test -p adk-payments --features wallet --test wallet_live_tests -- --ignored
cargo nextest run -p adk-payments --features sqlite --test wallet_store_sqlite
DATABASE_URL=postgres://postgres:postgres@localhost:5432/postgres \
  cargo nextest run -p adk-payments --features sqlite,postgres,redis --run-ignored only --test wallet_store_postgres
REDIS_URL=redis://localhost:6379 \
  cargo nextest run -p adk-payments --features sqlite,postgres,redis --run-ignored only --test wallet_store_redis
```

## Related

- [Payments and Commerce](payments.md) - Protocol adapters and payment policies
- [Spend Ledger](spend-ledger.md) - The ledger the wallet reserves in
- [Durable Stores](durable-stores.md) - The spend ledger's SQLite, PostgreSQL and Redis backends
- [Tool Effects](../tools/tool-effects.md) - Why `wallet_pay` is `NonIdempotent`
