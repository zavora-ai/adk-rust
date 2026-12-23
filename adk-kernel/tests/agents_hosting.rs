//! Hosting the agents a person adds (spec 3.3 §5.7, §10 K7, S4, S-I15, K-I11, K-I21): the
//! kernel refuses a foreign kill switch, keeps an agent it cannot build as "Can't start",
//! rebuilds active agents after a restart, converges replicas on one store within a tick,
//! routes progress by target, holds an agent's unattended work past its daily limit, starts
//! nothing while frozen, and never hands an agenda follow-up to an added agent.

use crate::agents_support;
use crate::wake_support::CountingRuns;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use adk_core::audit_log::AuditActor;
use adk_core::principal::SubjectRef;
use adk_core::{AdkError, DurableRunStore, NewRun, RunState};
use adk_kernel::agents::{AgentDefinition, AgentStore};
use adk_kernel::stores::SqliteAgentStore;
use adk_kernel::{
    AgendaItem, AgendaOrigin, AgendaState, Partition, PartitionMode, Partitions, ProcessKind,
    ProcessMeta, ProcessSpec, ProcessStore, QueueClass, SpendDelta,
};
use agents_support::{APP, PERSON, World, add, eventually, in_state, runner};
use serde_json::json;

fn finance() -> AgentDefinition {
    AgentDefinition::new("Finance", "default").with_mode(PartitionMode::Ask)
}

fn run(target: &str, queue: &str) -> NewRun {
    NewRun::new(queue, APP, PERSON, target, json!("hello"))
        .with_session_id(format!("s-{}", uuid::Uuid::new_v4().simple()))
}

async fn spawn(kernel: &adk_kernel::Kernel, target: &str) -> String {
    kernel
        .processes()
        .spawn(run(target, QueueClass::INTERACTIVE), ProcessSpec::new(ProcessKind::Interactive))
        .await
        .unwrap()
        .meta
        .pid
}

/// A runner under another kill switch is never hosted (S-I15): the agent shows "Can't
/// start", and its run is handed back for a later claim, not failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runner_under_another_kill_switch_is_never_hosted() {
    let world = World::new();
    world.factory.foreign.store(true, Ordering::SeqCst);
    let kernel = world.kernel("k1");
    kernel.start().await.unwrap();
    add(&kernel, finance()).await;
    let view = kernel.agents().get("finance").await.unwrap().unwrap();
    let reason = view.cant_start.expect("it cannot start");
    assert!(reason.contains("kill switch is not the kernel's"), "{reason}");
    let pid = spawn(&kernel, "finance").await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let waiting = world.runs.get(&pid).await.unwrap().unwrap();
    assert_ne!(waiting.state, RunState::Failed, "an expected target is handed back");
    assert_ne!(waiting.state, RunState::Completed);
    kernel.stop().await.unwrap();
}

/// A build error keeps the record and shows the reason; the agent runs once a later version
/// builds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_build_error_shows_cant_start_and_keeps_the_record() {
    let world = World::new();
    world.factory.broken.lock().unwrap().insert("finance".into());
    let kernel = world.kernel("k1");
    kernel.start().await.unwrap();
    let record = add(&kernel, finance()).await;
    let listed = kernel.agents().list().await.unwrap();
    let reason = listed[0].cant_start.clone().expect("it cannot start");
    assert!(reason.contains("No key for Anthropic"), "{reason}");
    assert_eq!(listed[0].agent.state, adk_kernel::agents::AgentRecordState::Active);

    world.factory.broken.lock().unwrap().clear();
    let change = adk_kernel::agents::AgentAction::Change {
        id: "finance".into(),
        expected_version: record.version,
        definition: record.definition().with_description("Now with a key"),
    };
    agents_support::apply(&kernel, &agents_support::local(), change).await.unwrap();
    assert_eq!(kernel.agents().get("finance").await.unwrap().unwrap().cant_start, None);
    let pid = spawn(&kernel, "finance").await;
    in_state(&world.runs, &pid, RunState::Completed).await;
    kernel.stop().await.unwrap();
}

/// A restarted kernel rebuilds every active agent before its first claim.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_rebuilds_active_agents() {
    let world = World::new();
    let first = world.kernel("k1");
    add(&first, finance()).await;
    drop(first);
    let restarted = world.kernel("k2");
    restarted.start().await.unwrap();
    let pid = spawn(&restarted, "finance").await;
    let done = in_state(&world.runs, &pid, RunState::Completed).await;
    assert_eq!(done.target, "finance");
    restarted.stop().await.unwrap();
}

/// Two kernels on one SQLite file converge within a tick: an agent one adds serves on the
/// other, which never saw the change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_kernels_on_one_sqlite_file_converge_within_a_tick() {
    let path = std::env::temp_dir().join(format!("adk-kernel-agents-{}.db", uuid::Uuid::new_v4()));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let open = || async {
        let store = SqliteAgentStore::new(sqlx::SqlitePool::connect(&url).await.unwrap());
        store.migrate().await.unwrap();
        Arc::new(store) as Arc<dyn AgentStore>
    };
    let world = World::new();
    let (first_store, second_store) = (open().await, open().await);
    let adding = world.kernel_with("k1", |builder| builder.agent_store(first_store));
    let serving = world.kernel_with("k2", |builder| builder.agent_store(second_store));
    serving.start().await.unwrap();
    let mut events = serving.events();
    add(&adding, finance()).await;
    // The serving replica hosts it on its next tick, without having seen the change.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let record = events.recv().await.expect("the bus stays open");
            if let adk_kernel::KernelEvent::Agent { id, change, .. } = record.event
                && id == "finance"
                && change == adk_kernel::agents::AgentChange::Hosted
            {
                return;
            }
        }
    })
    .await
    .expect("hosted within a tick");
    let pid = spawn(&serving, "finance").await;
    in_state(&world.runs, &pid, RunState::Completed).await;
    serving.stop().await.unwrap();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// An added agent's processes are read through its own progress source, before its area's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn progress_is_routed_by_target_before_area() {
    let world = World::new();
    let kernel = world.kernel("k1");
    kernel.start().await.unwrap();
    add(&kernel, finance()).await;
    let mine = spawn(&kernel, "finance").await;
    let primary = spawn(&kernel, APP).await;
    in_state(&world.runs, &mine, RunState::Completed).await;
    let view = kernel.processes().get(&mine).await.unwrap().unwrap().view;
    assert_eq!(view.loop_guard.as_deref(), Some("guard of finance"));
    let other = kernel.processes().get(&primary).await.unwrap().unwrap().view;
    assert_eq!(other.loop_guard, None, "the primary agent keeps its own source");
    kernel.stop().await.unwrap();
}

/// An agent's own daily limit holds its unattended work until the next UTC day (K-I11); a
/// turn the person starts still runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agents_daily_limit_holds_its_unattended_work() {
    let world = World::new();
    let kernel = world.kernel("k1");
    kernel.start().await.unwrap();
    add(&kernel, finance().with_daily_limit(1_000)).await;
    let earlier = spawn(&kernel, "finance").await;
    in_state(&world.runs, &earlier, RunState::Completed).await;
    let today = chrono::Utc::now().date_naive();
    world
        .processes
        .add_spend(&earlier, &"default".into(), today, SpendDelta::new(1_000))
        .await
        .unwrap();

    let routine = kernel
        .processes()
        .spawn(run("finance", QueueClass::BACKGROUND), ProcessSpec::new(ProcessKind::Scheduled))
        .await
        .unwrap()
        .meta
        .pid;
    let held = eventually("the routine to be held", || async {
        world.processes.get(&routine).await.ok().flatten().filter(|meta| meta.wake.is_some())
    })
    .await;
    assert_eq!(
        held.labels.get("kernel.admission").map(String::as_str),
        Some("the agent's daily limit")
    );
    in_state(&world.runs, &routine, RunState::Waiting).await;

    let turn = spawn(&kernel, "finance").await;
    in_state(&world.runs, &turn, RunState::Completed).await;
    kernel.stop().await.unwrap();
}

/// Checking an agent's daily limit reads no run of the area while the area spent less than the
/// limit, and then only the runs that spent today: an area keeps every process it ever had.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agents_daily_limit_reads_only_the_runs_that_spent_today() {
    let runs = Arc::new(CountingRuns::default());
    let mut world = World::new();
    world.runs = Arc::clone(&runs) as Arc<dyn DurableRunStore>;
    for n in 0..10 {
        let old = ProcessMeta::new(format!("old-{n}"), QueueClass::Background, ProcessKind::Goal);
        world.processes.put(old).await.unwrap();
    }
    let kernel = world.kernel("k1");
    kernel.start().await.unwrap();
    add(&kernel, finance().with_daily_limit(1_000)).await;

    let today = chrono::Utc::now().date_naive();
    for area_spent in [900, 4_000] {
        let spent = SpendDelta::new(area_spent);
        world.processes.add_spend("old-0", &"default".into(), today, spent).await.unwrap();
        for _ in 0..5 {
            let routine = run("finance", QueueClass::BACKGROUND);
            let spec = ProcessSpec::new(ProcessKind::Scheduled);
            let pid = kernel.processes().spawn(routine, spec).await.unwrap().meta.pid;
            in_state(&world.runs, &pid, RunState::Completed).await;
        }
    }
    kernel.stop().await.unwrap();
    let reads = runs.reads.lock().unwrap();
    for n in 1..10 {
        // The kernel's daily review reads each process once.
        let count = reads.get(&format!("old-{n}")).copied().unwrap_or_default();
        assert!(count <= 1, "old-{n} was read {count} times");
    }
}

/// Raising an agent's daily limit releases the unattended work the old limit held, at once
/// rather than the next UTC day (spec 3.3 §5.7, K-I11).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_raised_daily_limit_releases_the_agents_held_work() {
    let world = World::new();
    let kernel = world.kernel("k1");
    kernel.start().await.unwrap();
    let record = add(&kernel, finance().with_daily_limit(1_000)).await;
    let today = chrono::Utc::now().date_naive();
    let earlier = spawn(&kernel, "finance").await;
    in_state(&world.runs, &earlier, RunState::Completed).await;
    world
        .processes
        .add_spend(&earlier, &"default".into(), today, SpendDelta::new(1_000))
        .await
        .unwrap();
    let routine = kernel
        .processes()
        .spawn(run("finance", QueueClass::BACKGROUND), ProcessSpec::new(ProcessKind::Scheduled))
        .await
        .unwrap()
        .meta
        .pid;
    in_state(&world.runs, &routine, RunState::Waiting).await;
    let held = world.processes.get(&routine).await.unwrap().unwrap();
    assert_eq!(
        held.labels.get("kernel.admission").map(String::as_str),
        Some("the agent's daily limit")
    );

    let change = adk_kernel::agents::AgentAction::Change {
        id: "finance".into(),
        expected_version: record.version,
        definition: record.definition().with_daily_limit(2_000),
    };
    agents_support::apply(&kernel, &agents_support::local(), change).await.unwrap();
    in_state(&world.runs, &routine, RunState::Completed).await;
    kernel.stop().await.unwrap();
}

/// Adding an agent works while everything is stopped, and nothing it does starts until the
/// freeze is lifted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adding_while_frozen_starts_nothing_until_unfreeze() {
    let world = World::new();
    let kernel = world.kernel("k1");
    kernel.start().await.unwrap();
    kernel.freeze("stop all", AuditActor::default()).await.unwrap();
    add(&kernel, finance()).await;
    let refused = kernel
        .processes()
        .spawn(run("finance", QueueClass::INTERACTIVE), ProcessSpec::new(ProcessKind::Interactive))
        .await
        .unwrap_err();
    assert_eq!(AdkError::from(refused).code, "kernel.frozen");
    kernel.unfreeze(AuditActor::default()).await.unwrap();
    let pid = spawn(&kernel, "finance").await;
    in_state(&world.runs, &pid, RunState::Completed).await;
    kernel.stop().await.unwrap();
}

/// A follow-up without a proposing run goes to its area's own agent, never to an added one,
/// even one whose id sorts first (spec 3.3 §5.7).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follow_up_without_a_proposer_never_goes_to_an_added_agent() {
    let world = World::new();
    let partitions = Partitions::in_memory();
    partitions
        .put(Partition::new("home", "home").with_mode(PartitionMode::Ask), AuditActor::default())
        .await
        .unwrap();
    let home_runner = runner("adk-rust@home", &world.sessions, &world.control);
    let kernel = world.kernel_with("k1", |builder| {
        builder.partitions(partitions).partition_agent("home", "adk-rust@home", home_runner)
    });
    let accounts =
        add(&kernel, AgentDefinition::new("Accounts", "home").with_mode(PartitionMode::Ask)).await;
    assert_eq!(accounts.id, "accounts");
    let item = AgendaItem::new(
        "item-1",
        SubjectRef::human(PERSON),
        "Tidy the inbox",
        "Weekly",
        AgendaOrigin::User,
        chrono::Utc::now(),
    )
    .with_partition("home");
    kernel.agenda().propose(item, PartitionMode::Ask).await.unwrap();
    let approved = kernel.agenda().approve("item-1", &SubjectRef::human(PERSON)).await.unwrap();
    assert!(matches!(approved.state, AgendaState::Scheduled { .. }), "{:?}", approved.state);
    let process = kernel
        .processes()
        .ps(adk_kernel::ProcessFilter::default().partition("home"))
        .await
        .unwrap()
        .into_iter()
        .find(|process| process.meta.agenda_item.as_deref() == Some("item-1"))
        .expect("the follow-up's process");
    assert_eq!(process.run.target, "adk-rust@home");
}

/// Wave 3 finding 9: pausing and resuming keep the build; a change swaps in a new build and
/// closes the old one once idle; a removal closes its build; stopping the kernel closes the
/// rest.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replaced_and_retired_builds_are_closed_and_a_pause_keeps_the_build() {
    let world = World::new();
    let kernel = world.kernel("k1");
    kernel.start().await.unwrap();
    let finance = add(&kernel, finance()).await;
    add(&kernel, AgentDefinition::new("Travel", "default").with_mode(PartitionMode::Ask)).await;
    let builds = || world.factory.builds.load(Ordering::SeqCst);
    let closed = || world.factory.closed.lock().unwrap().clone();
    assert_eq!(builds(), 2);

    let local = agents_support::local();
    let web = agents_support::web();
    kernel.agents().pause(&local, "finance").await.unwrap();
    kernel.agents().resume(&web, "finance").await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(builds(), 2, "a pause and a resume never rebuild the agent");
    assert!(closed().is_empty());

    let now = kernel.agents().get("finance").await.unwrap().unwrap().agent;
    let renamed = adk_kernel::agents::AgentAction::Change {
        id: "finance".into(),
        expected_version: now.version,
        definition: {
            let mut bills = finance.definition();
            bills.display_name = "Bills".into();
            bills
        },
    };
    agents_support::apply(&kernel, &local, renamed).await.unwrap();
    assert_eq!(builds(), 3);
    eventually("the replaced build to close", || async { (closed() == ["finance"]).then_some(()) })
        .await;

    let bills = kernel.agents().get("finance").await.unwrap().unwrap().agent;
    let remove = adk_kernel::agents::AgentAction::Remove {
        id: "finance".into(),
        expected_version: bills.version,
    };
    agents_support::apply(&kernel, &local, remove).await.unwrap();
    eventually("the removed agent's build to close", || async {
        (closed() == ["finance", "finance"]).then_some(())
    })
    .await;

    kernel.stop().await.unwrap();
    assert_eq!(closed(), ["finance", "finance", "travel"]);
}
