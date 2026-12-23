//! Cron sleepers whose time comes before they sleep (spec 3.2 §7.4): a tick wakes a process
//! that is still queued or parking, once, and does not wait for it to wake the others; and an
//! expression is watched from when its first sleeper was spawned.

use crate::common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use adk_core::{
    GovernanceControl, InMemoryRunStore, ManualClock, MissedFirePolicy, NewRun, OnConflict,
    RunRecord, RunState,
};
use adk_kernel::stores::InMemoryCronWatermarkStore;
use adk_kernel::{
    CronWatermarkStore, Kernel, KernelBuilder, ProcessFilter, ProcessKind, ProcessSpec,
    ProcessStore, ProgressSource, QueueClass, RunUsage, Wake, WakeReason, WakeSet, keys,
};
use adk_model::ScriptedResponse;
use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use common::*;
use tokio::sync::Semaphore;

const HOURLY: &str = "0 0 * * * *";
const YEARLY: &str = "0 0 0 1 1 *";

fn at(hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 23, hour, minute, second).unwrap()
}

/// A world and its cron cursors on a manual clock that stands at 08:59:50.
struct Morning {
    world: World,
    clock: ManualClock,
    watermarks: Arc<InMemoryCronWatermarkStore>,
}

impl Morning {
    fn new() -> Self {
        let clock = ManualClock::new(at(8, 59, 50));
        let mut world = World::new((0..5).map(|_| ScriptedResponse::text("done")).collect());
        world.runs = Arc::new(InMemoryRunStore::new().with_clock(Arc::new(clock.clone())));
        Self { world, clock, watermarks: Arc::new(InMemoryCronWatermarkStore::new()) }
    }

    /// A replica whose leases outlast the moves of the clock.
    fn kernel(
        &self,
        name: &str,
        tick: Duration,
        extend: impl FnOnce(KernelBuilder) -> KernelBuilder,
    ) -> Kernel {
        let worker = World::worker(name).with_lease_ttl(Duration::from_secs(60));
        self.world.kernel_configured(
            name,
            &GovernanceControl::new(),
            |config| {
                config
                    .with_clock(Arc::new(self.clock.clone()))
                    .with_worker(worker)
                    .with_scheduler_tick(tick)
            },
            |builder| extend(builder.watermark_store(self.watermarks.clone())),
        )
    }

    /// Waits until a pass of the kernel's cron loop has watched `expr`.
    async fn watched(&self, expr: &str) {
        let cursor = format!("kernel:{expr}");
        eventually("the kernel to watch the expression", || async {
            self.watermarks.read(&cursor).await.unwrap()
        })
        .await;
    }

    /// The key of the wake that `pid`'s latest turn was told.
    async fn woken_by(&self, pid: &str) -> Option<String> {
        let row = self.world.processes.get(pid).await.unwrap().unwrap();
        WakeReason::recorded(&row).map(|reason| reason.key)
    }
}

/// Spawns `run` asleep on `expr`; returns its pid.
async fn routine(kernel: &Kernel, run: NewRun, expr: &str) -> String {
    let wake = WakeSet::any_of([Wake::Cron { expr: expr.into(), missed: MissedFirePolicy::Skip }]);
    let spec = ProcessSpec::new(ProcessKind::Scheduled).with_wake(wake);
    kernel.processes().spawn(run, spec).await.unwrap().meta.pid
}

const TICK: Duration = Duration::from_millis(50);

/// One sleeper is asleep and one still queued, behind a process on its concurrency key, when
/// the hour strikes: the first runs at once, and the second as soon as it can be claimed, by a
/// kernel started since. Each runs once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tick_wakes_a_sleeper_that_is_still_queued_without_holding_up_the_others() {
    let morning = Morning::new();
    let runs = &morning.world.runs;
    let first = morning.kernel("k1", TICK, |builder| builder);
    first.start().await.unwrap();
    let asleep = routine(&first, run_on(QueueClass::Background, "a"), HOURLY).await;
    in_state(runs, &asleep, RunState::Waiting).await;
    let on_key = |text| {
        run_on(QueueClass::Background, text).with_concurrency_key("key", OnConflict::Enqueue)
    };
    let ahead = routine(&first, on_key("next year"), YEARLY).await;
    let queued = routine(&first, on_key("b"), HOURLY).await;
    morning.watched(HOURLY).await;

    morning.clock.set(at(9, 0, 1));
    in_state(runs, &asleep, RunState::Completed).await;
    assert_eq!(runs.get(&queued).await.unwrap().unwrap().state, RunState::Queued);
    assert_eq!(morning.world.model_calls(), 1, "the sleeper did not wait for the queued one");
    eventually("the tick to reach the queued sleeper", || async {
        morning.world.processes.get(&queued).await.unwrap()?.wake.is_none().then_some(())
    })
    .await;
    first.stop().await.unwrap();

    let second = morning.kernel("k2", TICK, |builder| builder);
    second.start().await.unwrap();
    second.processes().kill(&ahead, "make way").await.unwrap();
    in_state(runs, &queued, RunState::Completed).await;
    let nine = Some(keys::cron(&format!("kernel:{HOURLY}"), at(9, 0, 0)));
    assert_eq!(morning.woken_by(&asleep).await, nine);
    assert_eq!(morning.woken_by(&queued).await, nine);

    // Both series sleep until ten.
    eventually("both successors to sleep", || async {
        let asleep = ProcessFilter::default().states([RunState::Waiting]);
        (second.processes().ps(asleep).await.unwrap().len() == 2).then_some(())
    })
    .await;
    tokio::time::sleep(6 * TICK).await;
    assert_eq!(morning.world.model_calls(), 2, "one run each for nine o'clock");
    second.stop().await.unwrap();
}

/// Holds the first claim of a run, between the worker taking it and the run parking.
struct HoldFirstClaim {
    armed: AtomicBool,
    claimed: Semaphore,
    release: Semaphore,
}

#[async_trait]
impl ProgressSource for HoldFirstClaim {
    async fn usage(&self, _run: &RunRecord) -> adk_kernel::Result<Option<RunUsage>> {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.claimed.add_permits(1);
            self.release.acquire().await.unwrap().forget();
        }
        Ok(None)
    }
}

/// The hour strikes while a worker is parking the sleeper: it parks, and runs at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tick_that_finds_its_sleeper_parking_runs_it_once_it_has_parked() {
    let morning = Morning::new();
    let runs = &morning.world.runs;
    let hold = Arc::new(HoldFirstClaim {
        armed: AtomicBool::new(true),
        claimed: Semaphore::new(0),
        release: Semaphore::new(0),
    });
    let kernel = morning.kernel("k1", TICK, |builder| builder.progress_source(hold.clone()));
    kernel.start().await.unwrap();
    let pid = routine(&kernel, run_on(QueueClass::Background, "a"), HOURLY).await;
    hold.claimed.acquire().await.unwrap().forget();
    morning.watched(HOURLY).await;
    assert_eq!(runs.get(&pid).await.unwrap().unwrap().state, RunState::Running);

    morning.clock.set(at(9, 0, 1));
    eventually("the tick to reach the parking sleeper", || async {
        morning.world.processes.get(&pid).await.unwrap()?.wake.is_none().then_some(())
    })
    .await;
    assert_eq!(morning.world.model_calls(), 0);
    hold.release.add_permits(1);
    in_state(runs, &pid, RunState::Completed).await;
    let row = morning.world.processes.get(&pid).await.unwrap().unwrap();
    assert_eq!((row.suspended_by, row.suspend_requested), (None, false));
    tokio::time::sleep(6 * TICK).await;
    assert_eq!(morning.world.model_calls(), 1);
    kernel.stop().await.unwrap();
}

/// The hour strikes between the spawn and the kernel's next look at its sleepers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sleeper_spawned_just_before_its_time_wakes_at_it() {
    let morning = Morning::new();
    let kernel = morning.kernel("k1", Duration::from_secs(1), |builder| builder);
    kernel.start().await.unwrap();
    // The kernel looked just now, so its next look is a second away.
    routine(&kernel, run_on(QueueClass::Background, "next year"), YEARLY).await;
    morning.watched(YEARLY).await;

    let pid = routine(&kernel, run_on(QueueClass::Background, "a"), HOURLY).await;
    morning.clock.set(at(9, 0, 1));
    in_state(&morning.world.runs, &pid, RunState::Completed).await;
    assert_eq!(morning.world.model_calls(), 1);
    kernel.stop().await.unwrap();
}
