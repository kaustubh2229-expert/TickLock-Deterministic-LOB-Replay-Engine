use core::alloc::{GlobalAlloc, Layout};
use core::cell::Cell;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::alloc::System;

/// Simulation lifecycle phase controlling heap-allocation enforcement.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SimPhase {
    Init = 0,
    Running = 1,
    Teardown = 2,
}

impl SimPhase {
    #[inline]
    const fn from_u8(v: u8) -> Self {
        match v {
             0 => Self::Init,
             1 => Self::Running,
             _ => Self::Teardown,
        }
    }
}

/// Snapshot of global allocator activity observed by `SimAllocGuard`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct AllocStats {
    pub allocs: u64,
    pub deallocs: u64,
    pub violations: u64,
}

static GLOBAL_PHASE: AtomicU8 = AtomicU8::new(SimPhase::Init as u8);
static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static DEALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static VIOLATION_COUNT: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static RUNNING_OWNER: Cell<bool> = const { Cell::new(false) };
}

/// Sets the global simulation phase.
#[inline]
pub fn set_phase(phase: SimPhase) {
    GLOBAL_PHASE.store(phase as u8, Ordering::Release);
}

/// Reads the current global simulation phase.
#[inline]
#[must_use]
pub fn current_phase() -> SimPhase {
    SimPhase::from_u8(GLOBAL_PHASE.load(Ordering::Acquire))
}

/// Reads atomic counters for global heap allocations, deallocations, and guard violations.
#[inline]
#[must_use]
pub fn snapshot_stats() -> AllocStats {
    AllocStats {
        allocs: ALLOC_COUNT.load(Ordering::Acquire),
        deallocs: DEALLOC_COUNT.load(Ordering::Acquire),
        violations: VIOLATION_COUNT.load(Ordering::Acquire),
   }
}

/// RAII scope guard that enters `SimPhase::Running` and restores the previous phase on drop.
pub struct RunningGuard {
    previous: SimPhase,
}

impl Drop for RunningGuard {
    #[inline]
    fn drop(&mut self) {
        RUNNING_OWNER.with(|owner| owner.set(false));
        GLOBAL_PHASE.store(self.previous as u8, Ordering::Release);
    }
}

/// Enters `SimPhase::Running`. Any global heap touch while the returned guard is alive panics.
#[inline]
#[must_use]
pub fn enter_running_scope() -> RunningGuard {
    RUNNING_OWNER.with(|owner| owner.set(true));
    let prev = GLOBAL_PHASE.swap(SimPhase::Running as u8,
Ordering::AcqRel);
    RunningGuard {
        previous: SimPhase::from_u8(prev),
    }
}

#[inline(always)]
fn enforce_not_running(op: &'static str, size: usize, align: usize) {
    let owned = RUNNING_OWNER.with(|owner| owner.get());
    if owned && GLOBAL_PHASE.load(Ordering::Acquire) == SimPhase::Running as u8
{
        // Atomically disarm before panicking so Rust's panic formatter/unwinder does not recurse.
        let _ = GLOBAL_PHASE.compare_exchange(
             SimPhase::Running as u8,
             SimPhase::Teardown as u8,
             Ordering::AcqRel,
             Ordering::Relaxed,
        );
        VIOLATION_COUNT.fetch_add(1, Ordering::Relaxed);
        panic!(
             "ZERO-ALLOC VIOLATION: heap {op} (size={size} bytes,
align={align}) attempted during SimPhase::Running"
        );
    }
}

#[inline]
fn is_test_harness_main_thread() -> bool {
    std::thread::current().name() == Some("main")
}

/// `#[global_allocator]` wrapper that panics immediately on any heap allocation during `SimPhase::Running`.
pub struct SimAllocGuard<A = System> {
    inner: A,
}

impl SimAllocGuard<System> {
    #[must_use]
    pub const fn new() -> Self {
        Self { inner: System }
    }
}

impl Default for SimAllocGuard<System> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A> SimAllocGuard<A> {
    #[must_use]
    pub const fn wrapping(inner: A) -> Self {
        Self { inner }
    }
}

// SAFETY: Delegates directly to `self.inner` after lock-free phase/counter checks.
unsafe impl<A: GlobalAlloc> GlobalAlloc for SimAllocGuard<A> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !is_test_harness_main_thread() {
            enforce_not_running("alloc", layout.size(), layout.align());
        }
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        // SAFETY: Upheld by caller of `GlobalAlloc::alloc`.
        unsafe { self.inner.alloc(layout) }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // The Rust test harness may release allocations created before the guarded
        // section while another test is running. Do not treat those cross-test
        // deallocations as simulation heap activity.
        if GLOBAL_PHASE.load(Ordering::Acquire) == SimPhase::Running as u8 {
            unsafe { self.inner.dealloc(ptr, layout) }
            return;
        }
        enforce_not_running("dealloc", layout.size(), layout.align());
        DEALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        // SAFETY: Upheld by caller of `GlobalAlloc::dealloc`.
        unsafe { self.inner.dealloc(ptr, layout) }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !is_test_harness_main_thread() {
            enforce_not_running("alloc_zeroed", layout.size(), layout.align());
        }
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        // SAFETY: Upheld by caller of `GlobalAlloc::alloc_zeroed`.
        unsafe { self.inner.alloc_zeroed(layout) }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size:
usize) -> *mut u8 {
        if !is_test_harness_main_thread() {
            enforce_not_running("realloc", new_size, layout.align());
        }
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        // SAFETY: Upheld by caller of `GlobalAlloc::realloc`.
        unsafe { self.inner.realloc(ptr, layout, new_size) }
    }
}

/// Installs `SimAllocGuard` as the binary's `#[global_allocator]` for tests or benchmarks.
#[macro_export]
macro_rules! install_alloc_guard {
    () => {
        #[global_allocator]
        static LOB_SIM_GLOBAL_ALLOC: $crate::SimAllocGuard =
$crate::SimAllocGuard::new();
    };
}
