//! Heap-allocation accounting for the MLX Whisper greedy decode loop.
//!
//! Lives in its own integration test binary on purpose: counting allocations
//! needs an instrumented `#[global_allocator]`, and that can only be installed
//! once per binary. The bench (`benches/mlx_whisper.rs`) stays uninstrumented
//! so its timings are not taxed by the counter.
//!
//! Scope: this counts allocations made through **Rust's** global allocator on
//! the decoding thread only (a thread-local flag gates the counter). MLX's C++
//! runtime allocates its graph nodes and device buffers with its own allocator
//! (`malloc`/`new` and the Metal buffer cache), which Rust's global allocator
//! never sees, and MLX's own worker threads are excluded by the flag. The
//! claim proven here is narrower and is the one our code controls: after
//! warmup, a decode step makes zero Rust heap allocations — no `Vec`,
//! `String`, `Box` or `format!` in the hot path, including inside the
//! `mlx-rs` wrappers we call.

#![cfg(all(feature = "mlx", target_os = "macos", target_arch = "aarch64"))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_audio::mlx::__bench::DecodeProbe;

/// `System` plus a counter of allocations made while the calling thread has
/// counting enabled.
struct CountingAlloc;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    // `const` init with a `Copy` type: no lazy registration, no destructor,
    // so reading it from inside the allocator never allocates or recurses.
    static COUNTING: Cell<bool> = const { Cell::new(false) };
}

fn record() {
    // `try_with`: the flag may already be gone during thread teardown.
    if COUNTING.try_with(Cell::get).unwrap_or(false) {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged, so `System`'s `GlobalAlloc` contract carries over; `record` only
// touches an atomic and a const-initialised thread-local, neither of which
// allocates.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record();
        // SAFETY: forwarded verbatim; the caller upholds `alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record();
        // SAFETY: forwarded verbatim; the caller upholds `alloc_zeroed`'s contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record();
        // SAFETY: forwarded verbatim; `ptr` came from this allocator, i.e. `System`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded verbatim; `ptr` came from this allocator, i.e. `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const WARMUP_STEPS: usize = 2;
const MEASURED_STEPS: usize = 32;

/// Serialises `count_allocations` across test threads so two tests running in
/// one process (`cargo test`) never enable `COUNTING` concurrently and share
/// increments in `ALLOCATIONS`.
static COUNT_LOCK: Mutex<()> = Mutex::new(());

struct CountingGuard;

impl Drop for CountingGuard {
    fn drop(&mut self) {
        COUNTING.set(false);
    }
}

/// Runs `f` with allocation counting enabled on this thread; returns the
/// number of allocations (including reallocations) it made.
fn count_allocations<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let _serial = COUNT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    COUNTING.set(true);
    let _guard = CountingGuard;
    let out = f();
    drop(_guard);
    (out, ALLOCATIONS.load(Ordering::Relaxed) - before)
}

#[test]
fn counter_sees_rust_allocations() {
    // Guards against a vacuous pass: the counter must see a plain `Vec`.
    let (v, allocations) = count_allocations(|| std::hint::black_box(vec![1u8; 64]));
    drop(v);
    assert_eq!(allocations, 1);
}

#[test]
fn decode_steps_do_not_allocate_after_warmup() {
    let mut probe = DecodeProbe::random_small().unwrap();
    assert!(probe.remaining() >= WARMUP_STEPS + MEASURED_STEPS, "probe context too short");
    for _ in 0..WARMUP_STEPS {
        probe.step().unwrap();
    }

    let (result, allocations) = count_allocations(|| {
        let mut last = 0;
        for _ in 0..MEASURED_STEPS {
            match probe.step() {
                Ok(id) => last = id,
                Err(e) => return Err(e),
            }
        }
        Ok(last)
    });
    result.unwrap();
    assert_eq!(
        allocations, 0,
        "{allocations} Rust heap allocations across {MEASURED_STEPS} decode steps"
    );
}

#[test]
fn greedy_window_does_not_allocate_after_warmup() {
    let mut probe = DecodeProbe::random_small().unwrap();
    // Warm up one full window (cross-KV prime, prompt prefill, 60 decode steps).
    let expected_tokens = probe.greedy_window().unwrap();
    assert_eq!(expected_tokens, 60);

    let (result, allocations) = count_allocations(|| probe.greedy_window());
    assert_eq!(result.unwrap(), expected_tokens);
    assert_eq!(
        allocations, 0,
        "{allocations} Rust heap allocations across a full greedy decode window"
    );
}
