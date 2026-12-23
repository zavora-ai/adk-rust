//! The kernel-hosted harness the scenario and live tests run (spec 3.3 WP-A scenario).

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use adk_core::audit_log::{AuditRecordDraft, AuditRecorder, AuditTrail, InMemoryAuditRecorder};
use adk_core::{
    ApprovalPolicy, ApprovalService, ApproverSelector, DurableRunStore, Event,
    InMemoryApprovalStore, InMemoryRunStore, Llm, RequestContext, StoreApprovalService, Tool,
};
use adk_harness::{Harness, HarnessAgent, HarnessMode, InstructionsConfig};
use adk_kernel::control::ControlPlaneConfig;
use adk_kernel::{InMemoryProcessStore, Kernel, KernelConfig, ProcessStore};
use adk_runner::Runner;
use adk_server::background::DurableWorkerConfig;
use adk_session::{
    AppendEventRequest, CreateRequest, DeleteRequest, GetRequest, InMemorySessionService,
    ListRequest, Session, SessionService,
};
use adk_surface::{Caller, LocalSource, Origin, Place, SurfaceEngine, SurfaceKind};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

pub const APP: &str = "home";
pub const OWNER: &str = "ana";

pub struct Scenario {
    pub _dir: tempfile::TempDir,
    pub path: std::path::PathBuf,
    pub model: Arc<dyn Llm>,
    pub kernel: Kernel,
    pub runs: Arc<dyn DurableRunStore>,
    pub service: Arc<dyn ApprovalService>,
    pub sessions: Arc<dyn SessionService>,
    pub audit: InMemoryAuditRecorder,
    pub engine: SurfaceEngine,
}

/// A kernel hosting a harness agent on `model`, with the engine over it.
pub async fn scenario(model: Arc<dyn Llm>) -> Scenario {
    scenario_with(model, ControlPlaneConfig::default().without_socket(), true).await
}

/// The harness of [`scenario`] with its own runner, and a kernel serving `control`; with
/// `hosted` false, the engine runs the harness directly and the kernel is not started.
pub async fn scenario_with(
    model: Arc<dyn Llm>,
    control: ControlPlaneConfig,
    hosted: bool,
) -> Scenario {
    build(model, control, hosted, None, None, in_memory(), None).await
}

/// The hosted harness of [`scenario`] on a kernel that writes the `/proc` ledger to `ledger`
/// and serves `control` (spec 3.3 §10 K3, K4).
pub async fn scenario_with_ledger(
    model: Arc<dyn Llm>,
    control: ControlPlaneConfig,
    ledger: adk_kernel::proc::Ledger,
) -> Scenario {
    build(model, control, true, Some(ledger), None, in_memory(), None).await
}

/// The hosted harness of [`scenario`], whose record of each standing rule it creates takes
/// `delay` to write, as a busy store does: the rule is stored only once it is on record.
pub async fn scenario_slow_to_record_rules(model: Arc<dyn Llm>, delay: Duration) -> Scenario {
    let control = ControlPlaneConfig::default().without_socket();
    build(model, control, true, None, Some(delay), in_memory(), None).await
}

/// The harness of [`scenario_with`], whose session store records no held call until the
/// returned gate opens: a decision made before that reaches a run that has not said yet what
/// it waits for.
pub async fn scenario_slow_to_record_holds(
    model: Arc<dyn Llm>,
    hosted: bool,
) -> (Scenario, HoldGate) {
    let gate = HoldGate(Arc::new(tokio::sync::Semaphore::new(0)));
    let sessions = Arc::new(SlowHolds { inner: in_memory(), gate: gate.clone() });
    let control = ControlPlaneConfig::default().without_socket();
    (build(model, control, hosted, None, None, sessions, None).await, gate)
}

/// The harness of [`scenario_with`] running on its own, with `tool` beside its own tools.
pub async fn scenario_with_tool(model: Arc<dyn Llm>, tool: Arc<dyn Tool>) -> Scenario {
    let control = ControlPlaneConfig::default().without_socket();
    build(model, control, false, None, None, in_memory(), Some(tool)).await
}

fn in_memory() -> Arc<dyn SessionService> {
    Arc::new(InMemorySessionService::new())
}

/// Keeps the events of held calls out of a [`SlowHolds`] session store until it opens.
#[derive(Clone)]
pub struct HoldGate(Arc<tokio::sync::Semaphore>);

impl HoldGate {
    pub fn open(&self) {
        self.0.close();
    }

    /// Lets the next held call's event through, and no other.
    pub fn pass_one(&self) {
        self.0.add_permits(1);
    }

    async fn pass(&self, event: &Event) {
        if event.actions.tool_confirmation.is_some() {
            // Fails once the gate is open.
            if let Ok(permit) = self.0.acquire().await {
                permit.forget();
            }
        }
    }
}

/// A session store that writes a held call's event only once its gate opens.
struct SlowHolds {
    inner: Arc<dyn SessionService>,
    gate: HoldGate,
}

#[async_trait::async_trait]
impl SessionService for SlowHolds {
    async fn create(&self, req: CreateRequest) -> adk_core::Result<Box<dyn Session>> {
        self.inner.create(req).await
    }

    async fn get(&self, req: GetRequest) -> adk_core::Result<Box<dyn Session>> {
        self.inner.get(req).await
    }

    async fn list(&self, req: ListRequest) -> adk_core::Result<Vec<Box<dyn Session>>> {
        self.inner.list(req).await
    }

    async fn delete(&self, req: DeleteRequest) -> adk_core::Result<()> {
        self.inner.delete(req).await
    }

    async fn append_event(&self, session_id: &str, event: Event) -> adk_core::Result<()> {
        self.gate.pass(&event).await;
        self.inner.append_event(session_id, event).await
    }

    async fn append_event_for_identity(&self, req: AppendEventRequest) -> adk_core::Result<()> {
        self.gate.pass(&req.event).await;
        self.inner.append_event_for_identity(req).await
    }
}

/// An audit log whose `harness.rule.created` records take `delay` to write.
#[derive(Debug)]
struct SlowRuleRecords {
    inner: InMemoryAuditRecorder,
    delay: Duration,
}

#[async_trait::async_trait]
impl AuditRecorder for SlowRuleRecords {
    fn digest(&self, value: &Value) -> String {
        self.inner.digest(value)
    }

    async fn record(&self, draft: AuditRecordDraft) -> adk_core::Result<()> {
        if draft.action == "harness.rule.created" {
            tokio::time::sleep(self.delay).await;
        }
        self.inner.record(draft).await
    }
}

async fn build(
    model: Arc<dyn Llm>,
    control: ControlPlaneConfig,
    hosted: bool,
    ledger: Option<adk_kernel::proc::Ledger>,
    rule_delay: Option<Duration>,
    sessions: Arc<dyn SessionService>,
    tool: Option<Arc<dyn Tool>>,
) -> Scenario {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let runs: Arc<dyn DurableRunStore> = Arc::new(InMemoryRunStore::new());
    let service: Arc<dyn ApprovalService> = Arc::new(
        StoreApprovalService::new(Arc::new(InMemoryApprovalStore::new()))
            .with_run_store(Arc::clone(&runs))
            .with_router(
                ApprovalPolicy::new([
                    ApproverSelector::group("owner"),
                    ApproverSelector::group("operator"),
                ])
                .allow_self_approval(),
            ),
    );
    let audit = InMemoryAuditRecorder::new();
    let harness_audit: Arc<dyn AuditRecorder> = match rule_delay {
        Some(delay) => Arc::new(SlowRuleRecords { inner: audit.clone(), delay }),
        None => Arc::new(audit.clone()),
    };
    let mut agent = HarnessAgent::builder("finance");
    if let Some(tool) = tool {
        agent = agent.tool(tool);
    }
    let agent = Arc::new(
        agent
            .model(model.clone())
            .workspace(adk_devtools::Workspace::new(&path))
            .project_instructions(InstructionsConfig {
                user_file: None,
                require_trust: false,
                ..InstructionsConfig::default()
            })
            .without_compaction()
            .without_default_members()
            .mode(HarnessMode::Ask)
            .approval_service(Arc::clone(&service))
            // The harness's own records (standing rules, spec 3.1 §9.3) beside the surface's.
            .audit_log(harness_audit)
            .build()
            .unwrap(),
    );
    let runner = agent
        .configure_runner(
            Runner::builder()
                .app_name(APP)
                .agent(agent.clone())
                .session_service(Arc::clone(&sessions)),
        )
        .audit_log(Arc::new(audit.clone()))
        .build()
        .unwrap();
    let harness =
        Arc::new(Harness::with_runner(agent, runner).unwrap().with_run_store(Arc::clone(&runs)));
    let mut builder = harness.kernel();
    if let Some(ledger) = ledger {
        builder = builder.ledger(ledger);
    }
    let kernel = builder
        .config(
            KernelConfig::default()
                .with_app_name(APP)
                .with_worker(
                    DurableWorkerConfig::default()
                        .with_worker_id("k1")
                        // A lease a starved runner keeps: a lost one drops the attempt after
                        // a model reply, and the scripted model has no reply to give again.
                        .with_lease_ttl(Duration::from_secs(30))
                        .with_poll_interval(Duration::from_millis(20)),
                )
                .with_scheduler_tick(Duration::from_millis(50))
                .with_control(control),
        )
        .process_store(Arc::new(InMemoryProcessStore::new()) as Arc<dyn ProcessStore>)
        .build()
        .unwrap();
    let mut source = LocalSource::builder(APP)
        .sessions(Arc::clone(&sessions))
        .approvals(Arc::clone(&service))
        .harness(harness);
    if hosted {
        kernel.start().await.unwrap();
        source = source.kernel(kernel.clone(), APP);
    }
    let source = source.build().unwrap();
    let engine = SurfaceEngine::builder(Arc::new(source))
        .audit(AuditTrail::new(Arc::new(audit.clone())))
        .places([Place::web(), Place::phone(), Place::chat("Telegram")])
        .agent_name(APP, "Finance")
        .poll_interval(Duration::from_millis(20))
        .build();
    Scenario { _dir: dir, path, model, kernel, runs, service, sessions, audit, engine }
}

/// Polls `probe` until it answers, for at most `within`.
pub async fn eventually<T, F, Fut>(what: &str, within: Duration, mut probe: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let started = tokio::time::Instant::now();
    while started.elapsed() <= within {
        if let Some(value) = probe().await {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

pub fn web() -> Caller {
    Caller::human(OWNER, SurfaceKind::Web, Origin::Pointer).with_groups(["owner"])
}

pub fn telegram() -> Caller {
    Caller::human(OWNER, SurfaceKind::Chat, Origin::Chat { channel: "Telegram".into() })
        .with_groups(["owner"])
}

/// The kernel's control plane and the surface API in one router under `/api`, behind a
/// stand-in for the server's auth middleware that authenticates the owner.
pub fn api(kernel: &Kernel, engine: &SurfaceEngine) -> axum::Router {
    let routes =
        adk_kernel::control::router(kernel.clone()).merge(adk_surface::web::router(engine.clone()));
    axum::Router::new().nest("/api", routes).layer(axum::Extension(Some(RequestContext {
        user_id: OWNER.into(),
        scopes: vec!["owner".into(), "operator".into()],
        metadata: Default::default(),
    })))
}

pub async fn call(
    router: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}
