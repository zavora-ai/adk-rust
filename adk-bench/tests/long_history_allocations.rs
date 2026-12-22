//! Per-turn framework work must not grow with the parts of a session a turn does not use.
//!
//! Bytes allocated per turn are counted on the test's thread, so the measure is deterministic
//! where timings are not: a turn that copies the whole session allocates in proportion to it.
//! Work that reads the history without copying it shows only as CPU time, so metering is held to
//! a ratio between two runs of the same process as well.

use adk_bench::{LongHistoryBench, LongHistoryConfig, LongHistoryMetering, LongHistoryMode};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// The system allocator, counting the bytes each thread asks for.
struct ThreadCounting;

thread_local! {
    static ALLOCATED: Cell<usize> = const { Cell::new(0) };
}

fn count(bytes: usize) {
    // A thread being torn down has no counter left; its bytes are not measured.
    let _ = ALLOCATED.try_with(|allocated| allocated.set(allocated.get() + bytes));
}

// SAFETY: every call forwards to `System` with the caller's layout and pointer unchanged.
unsafe impl GlobalAlloc for ThreadCounting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: ThreadCounting = ThreadCounting;

fn allocated() -> usize {
    ALLOCATED.with(Cell::get)
}

/// Bytes allocated by each of `turns` turns.
async fn bytes_per_turn(config: &LongHistoryConfig, turns: usize) -> Vec<usize> {
    let bench = LongHistoryBench::new(config).await.unwrap();
    let mut bytes = Vec::with_capacity(turns);
    for _ in 0..turns {
        let before = allocated();
        bench.turn().await.unwrap();
        bytes.push(allocated() - before);
    }
    bytes
}

fn mean(bytes: &[usize]) -> usize {
    bytes.iter().sum::<usize>() / bytes.len()
}

/// With `history_max_events`, a turn loads and copies only the window, so turn 300 costs what
/// turn 100 does although the session holds three times the events.
#[tokio::test]
async fn a_history_window_keeps_the_cost_of_a_turn_flat() {
    let config = LongHistoryConfig { history_max_events: Some(40), ..LongHistoryConfig::default() };
    let bytes = bytes_per_turn(&config, 300).await;

    let (early, late) = (mean(&bytes[50..100]), mean(&bytes[250..300]));
    assert!(
        late * 10 < early * 12,
        "turns 250-300 allocated {late} bytes each, turns 50-100 {early}: the window is not \
         bounding the work"
    );
}

/// Without a window, each turn copies the history it loads and sends the model. Every stored
/// event adds about 7 KB to each later turn (one copy into the invocation, and the history of
/// each of the turn's two model calls); one more full copy of the history per turn, as the
/// runner made before it moved the loaded events, adds about 2.5 KB.
#[tokio::test]
async fn a_turn_copies_the_history_a_bounded_number_of_times() {
    let bytes = bytes_per_turn(&LongHistoryConfig::default(), 300).await;

    // Four events per turn: the growth per turn over four is the cost per stored event.
    let (early, late) = (mean(&bytes[50..100]), mean(&bytes[250..300]));
    let per_event = (late - early) / (200 * 4);
    assert!(
        per_event < 8 * 1024,
        "each stored event adds {per_event} bytes to every later turn; a turn copies the \
         history more often than it did"
    );
}

/// Bytes `metering` allocates per model call of one run with `steps` tool calls, over what the
/// same run allocates unmetered.
async fn metering_bytes_per_call(metering: LongHistoryMetering, steps: usize) -> usize {
    let config =
        LongHistoryConfig { mode: LongHistoryMode::Loop, steps, ..LongHistoryConfig::default() };
    let mut run = [0; 2];
    for (bytes, metering) in run.iter_mut().zip([LongHistoryMetering::Unmetered, metering]) {
        let bench = LongHistoryBench::metered(&config, metering).await.unwrap();
        let before = allocated();
        bench.turn().await.unwrap();
        *bytes = allocated() - before;
    }
    run[1].saturating_sub(run[0]) / (steps + 1)
}

/// Metering counts a call; it does not copy the conversation. A budget adds about 30 KB to a
/// call and a receipt sink about 12 KB more, however long the run is: an input digest that builds
/// the request's JSON grows with every step.
#[tokio::test]
async fn metering_a_call_allocates_nothing_that_grows_with_the_history() {
    for (metering, limit) in
        [(LongHistoryMetering::Budget, 45 * 1024), (LongHistoryMetering::Receipts, 60 * 1024)]
    {
        let short = metering_bytes_per_call(metering, 50).await;
        let long = metering_bytes_per_call(metering, 300).await;
        assert!(
            long < limit && long * 5 < short * 6,
            "{metering:?} allocates {long} bytes a model call over 300 steps and {short} over 50"
        );
    }
}

/// CPU time of this thread, which runs the whole bench.
#[cfg(unix)]
fn thread_cpu_time() -> std::time::Duration {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `clock_gettime` writes one `timespec` through a valid, exclusive pointer.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut time) };
    assert_eq!(status, 0);
    std::time::Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// Hashing or scanning the history allocates nothing, so a budget's CPU time is compared too:
/// a budgeted run costs what an unmetered one does. The runs alternate, the fastest of each
/// counts, and the thread's own clock leaves out time spent waiting for a busy machine. Large
/// tool results make reading them outweigh the rest of a step.
#[cfg(unix)]
#[tokio::test]
async fn a_budget_does_not_make_a_long_run_slower() {
    let config = LongHistoryConfig {
        mode: LongHistoryMode::Loop,
        steps: 100,
        tool_payload_bytes: 8 * 1024,
        ..LongHistoryConfig::default()
    };
    let kinds = [LongHistoryMetering::Unmetered, LongHistoryMetering::Budget];
    let mut fastest = [std::time::Duration::MAX; 2];
    for _ in 0..3 {
        for (fastest, metering) in fastest.iter_mut().zip(kinds) {
            let bench = LongHistoryBench::metered(&config, metering).await.unwrap();
            let before = thread_cpu_time();
            bench.turn().await.unwrap();
            *fastest = (*fastest).min(thread_cpu_time() - before);
        }
    }
    let [unmetered, budgeted] = fastest;
    assert!(
        budgeted.as_secs_f64() < unmetered.as_secs_f64() * 1.5,
        "a budgeted run took {budgeted:?} of CPU time and an unmetered one {unmetered:?}: \
         metering reads the history at every model call"
    );
}
