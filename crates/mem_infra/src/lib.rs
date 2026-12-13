#![deny(unsafe_op_in_unsafe_fn)]
#![allow(
    clippy::manual_is_multiple_of,
    clippy::needless_lifetimes,
    clippy::mut_from_ref
)]

pub mod alloc_guard;
pub mod arena;
pub mod slab;
pub mod spsc;

pub use alloc_guard::{
    current_phase, enter_running_scope, set_phase, snapshot_stats, AllocStats, RunningGuard,
    SimAllocGuard, SimPhase,
};
pub use arena::{pin_current_thread, ArenaConfig, ArenaMemory, HugePageSize};
pub use slab::{SlabAllocator, SlabIndex, SlabSlot, FREE_LIST_END};
pub use spsc::{OwnedConsumer, OwnedProducer, SpscConsumer, SpscProducer, SpscRingBuffer};

/// Hardware cache-line size (x86_64 / ARM64 L1D line width).
pub const CACHE_LINE_SIZE: usize = 64;

/// Deterministic memory infrastructure errors.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MemError {
    ZeroCapacity,
    InvalidCapacity,
    OsMappingFailed(i32),
    ArenaExhausted { requested: usize, remaining: usize },
    ArithmeticOverflow,
    SlabExhausted,
    InvalidIndex(u32),
    DoubleFree(u32),
}
