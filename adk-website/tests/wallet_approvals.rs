//! A payment that waits for the owner is made once they approve it (spec 3.5 §7.14): in the site's
//! back office, and for a caller over A2A.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_agent::LlmAgentBuilder;
use adk_core::{Agent, ErrorCategory, ErrorComponent, SubjectRef};
use adk_harness::website::PublicKit;
use adk_harness::{Harness, HarnessDecision};
use adk_model::{ScriptedLlm, ScriptedResponse};
use adk_payments::wallet::{
    InMemoryWalletProvider, Mandate, Payee, PayeeRule, PaymentQuery, PaymentRail, PaymentRequest,
    PaymentState, RailFunding, RailPayment, RailRef, RailSettlement, SpendCategory, Wallet,
    WalletCaller, WalletPolicy, wallet_pay_tool,
};
use adk_server::a2a::v1::server::A2aV1Server;
use adk_session::InMemorySessionService;
use adk_website::kinds::CharterInputs;
use adk_website::team::{AgentRole, TeamKit};
use awp_types::{AutonomyLevel, Role, SiteKind};
use axum::body::Body;
use axum::http::Request;
use common::*;
use serde_json::{Value, json};
use tower::ServiceExt;

/// The most the owner's mandate pays at once without asking.
const LIMIT: u64 = 20_000;

/// The host's account. It does not answer the first `silent` payments.
struct HostAccount {
    silent: usize,
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl PaymentRail for HostAccount {
    fn rail(&self) -> RailRef {
        RailRef::new("hostco")
    }

    fn funding(&self) -> RailFunding {
        RailFunding::Wallet
    }

    async fn execute(&self, payment: &RailPayment) -> adk_core::Result<RailSettlement> {
        let earlier = self.calls.fetch_add(1, Ordering::SeqCst);
        if earlier < self.silent {
            return Err(adk_core::AdkError::new(
                ErrorComponent::Tool,
                ErrorCategory::Timeout,
                "hostco.timeout",
                "the host did not answer",
            ));
        }
        Ok(RailSettlement {
            reference: format!("hostco-{earlier}"),
            amount: payment.amount,
            settled_at: chrono::Utc::now(),
            proof: None,
        })
    }
}

/// The owner's wallet, which pays hosting from `account`.
fn hosting_wallet(silent: usize) -> (Wallet, Arc<HostAccount>) {
    let account = Arc::new(HostAccount { silent, calls: AtomicUsize::new(0) });
    let mandate =
        Mandate::new(100_000, LIMIT, account.rail()).with_payee(PayeeRule::Id("hostco".into()));
    let policy = WalletPolicy::new("KES").with_mandate(SpendCategory::Hosting, mandate);
    let provider = InMemoryWalletProvider::stored_value("treasury", "KES", 200_000);
    let wallet = Wallet::builder("juniper-example", policy, Arc::new(provider))
        .rail(account.clone())
        .owner(SubjectRef::human(OWNER))
        .build()
        .unwrap();
    (wallet, account)
}

fn hosting(amount: u64, invoice: &str) -> Value {
    json!({
        "category": "hosting",
        "payee": { "id": "hostco" },
        "amount": amount,
        "currency": "KES",
        "description": "Hosting for the month",
        "railData": { "invoice": invoice },
    })
}

/// The Finance agent pays running costs with the owner's approval of each payment. One over the
/// limit is made on that approval, and the owner is not asked for it a second time.
#[tokio::test]
async fn a_running_cost_over_the_limit_is_paid_once_the_owner_approved_it() {
    let site = Site::new(SiteKind::Business, "Juniper Bakery", "juniper.example", &["en"]).await;
    let languages = vec!["en".parse().unwrap()];
    let inputs =
        CharterInputs::new(site.site.id, "Juniper Bakery", OWNER, "Bread.", languages, "KES");
    let mut charter = site.template.draft_charter(&site.team, &inputs);
    let running_costs = charter.authority.iter_mut().find(|job| job.job == "running-costs");
    running_costs.unwrap().level = AutonomyLevel::ActWithApproval;
    site.commit(&charter, &[(Role::Owner, OWNER)]).await;
    let (wallet, account) = hosting_wallet(0);
    let root = tempfile::tempdir().unwrap();
    let public = {
        let (partitions, table, search) =
            (site.partitions.clone(), site.table.clone(), site.search.clone());
        let signals = site.partitions.signal_sink(site.signals.clone(), site.agenda.clone());
        move || PublicKit {
            partitions: partitions.clone(),
            table: table.clone(),
            search: search.clone(),
            signals: signals.clone(),
            reply: None,
            capabilities: Vec::new(),
        }
    };
    let kit = TeamKit {
        model: Arc::new(ScriptedLlm::new(
            "scripted",
            [
                call("wallet_pay", hosting(LIMIT + 5_000, "2026-12")),
                ScriptedResponse::text("The hosting is paid."),
            ],
        )),
        root: root.path().to_path_buf(),
        back_office: site.back_office_kit(&charter),
        public: Arc::new(public),
        standing_rules: site.rules.clone(),
        configure: Arc::new(|_, builder| {
            builder.project_instructions(no_user_file()).without_compaction()
        }),
        wallet: Some(wallet.clone()),
    };
    let finance = site.team.build(&kit).await.unwrap().agent(AgentRole::Finance).unwrap().clone();
    let runner = finance
        .configure_runner(
            adk_runner::Runner::builder()
                .app_name(site.site.name.clone())
                .agent(finance.clone())
                .session_service(site.sessions.clone()),
        )
        .build()
        .unwrap();
    let harness = Harness::with_runner(finance, runner).unwrap();
    let owner = user(OWNER);
    let session = harness.open_session(&owner, None).await.unwrap();
    collect(harness.send(&owner, &session, "Pay the hosting.").await.unwrap()).await;
    let pending = harness.pending_approvals(&owner, &session).await.unwrap();
    assert_eq!((pending.len(), account.calls.load(Ordering::SeqCst)), (1, 0));

    let approve = HarnessDecision::Approve;
    harness.decide(&owner, &session, &pending[0].fingerprint, approve).await.unwrap();
    let events = collect(harness.resume(&owner, &session).await.unwrap()).await;
    let answer = response(&events, "wallet_pay", 0);
    assert_eq!(answer["status"], "settled");
    // The card before the call showed the amount and not the limit, so the answer names it.
    let limit = format!("{} is over the mandate's limit of {LIMIT} per payment", LIMIT + 5_000);
    assert_eq!(answer["overLimit"], limit);
    assert_eq!(harness.pending_approvals(&owner, &session).await.unwrap(), []);
    assert_eq!(wallet.held().await.unwrap(), []);
    assert_eq!(account.calls.load(Ordering::SeqCst), 1);
}

/// Sends `parts` to the agent behind `router` over A2A, as an answer in `task` when given, and
/// returns the task.
async fn send(router: &axum::Router, parts: Value, task: Option<&Value>) -> Value {
    let mut message = json!({
        "messageId": uuid::Uuid::new_v4().to_string(),
        "role": "ROLE_USER",
        "parts": parts,
    });
    if let Some(task) = task {
        message["taskId"] = task["id"].clone();
    }
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "SendMessage",
        "params": { "message": message },
    });
    let request = Request::post("/a2a/v1")
        .header("content-type", "application/json")
        .header("a2a-version", "1.0")
        .body(Body::from(body.to_string()))
        .unwrap();
    let answer = router.clone().oneshot(request).await.unwrap();
    let answer = axum::body::to_bytes(answer.into_body(), usize::MAX).await.unwrap();
    let answer: Value = serde_json::from_slice(&answer).unwrap();
    assert!(answer["result"]["task"].is_object(), "{answer}");
    answer["result"]["task"].clone()
}

/// What `task` asks its caller to confirm.
fn asked(task: &Value) -> &Value {
    assert_eq!(task["status"]["state"], "TASK_STATE_INPUT_REQUIRED", "{task}");
    &task["status"]["message"]["parts"][0]["data"]
}

/// Over A2A an answer names the call it is for and not what was asked. The answer to the question
/// before the call pays what is over a limit, and does not pay what may repeat another payment:
/// the caller is asked about that one, and told which payment it may repeat.
#[tokio::test]
async fn an_answer_over_a2a_does_not_approve_a_repeat_it_was_not_asked_about() {
    for (amount, silent, questions) in [(LIMIT + 5_000, 0, 1), (5_000, 1, 2)] {
        let (wallet, account) = hosting_wallet(silent);
        if silent > 0 {
            let first = PaymentRequest::new(
                "invoice-1",
                SpendCategory::Hosting,
                Payee::new("hostco"),
                amount,
                "KES",
            )
            .with_rail_data(json!({ "invoice": "2026-12" }));
            wallet.pay(first, &WalletCaller::agent("finance")).await.unwrap_err();
        }
        let agent = LlmAgentBuilder::new("finance")
            .model(Arc::new(ScriptedLlm::new(
                "scripted",
                [
                    call("wallet_pay", hosting(amount, "2026-12 reissued")),
                    ScriptedResponse::text("The hosting is paid."),
                ],
            )))
            .tool(Arc::new(wallet_pay_tool(wallet.clone())))
            .require_tool_confirmation("wallet_pay")
            .build()
            .unwrap();
        let config = adk_runner::Runner::builder()
            .app_name("finance")
            .agent(Arc::new(agent) as Arc<dyn Agent>)
            .session_service(Arc::new(InMemorySessionService::new()))
            .build_config();
        let router = A2aV1Server::builder(Arc::new(config), "http://finance").build().router();

        let mut task = send(&router, json!([{ "text": "Pay the hosting." }]), None).await;
        for question in 1..=questions {
            assert_eq!(account.calls.load(Ordering::SeqCst), silent, "question {question}");
            let question_for = asked(&task)["args"]["originalFunctionCall"]["args"].clone();
            let mut expected = hosting(amount, "2026-12 reissued");
            if question == 2 {
                let first = wallet.uncertain().await.unwrap().remove(0);
                expected["mayRepeat"] = json!([first.id]);
            }
            assert_eq!(question_for, expected);
            let answer = json!([{
                "data": {
                    "id": asked(&task)["id"],
                    "name": "adk_request_confirmation",
                    "response": { "confirmed": true },
                },
                "metadata": { "adk_type": "function_response" },
            }]);
            task = send(&router, answer, Some(&task)).await;
        }
        assert_eq!(task["status"]["state"], "TASK_STATE_COMPLETED", "{task}");
        assert_eq!(account.calls.load(Ordering::SeqCst), silent + 1);
        let settled = PaymentQuery::new("juniper-example").state(PaymentState::Settled);
        assert_eq!(wallet.payments(settled).await.unwrap().len(), 1);
    }
}
