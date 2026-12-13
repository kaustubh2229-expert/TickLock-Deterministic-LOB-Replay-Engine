# `mem_infra`

Owns `ArenaMemory`, `SlabAllocator`, fixed-capacity `SpscRingBuffer`, allocation guards, huge-page configuration, and Unix affinity helpers. Arena allocations require initialization-time ownership discipline; SPSC producer/consumer handles must not be aliased across roles. `loom` is an optional test feature. Unsafe pointer operations are localized in arena/slab/queue internals and must preserve alignment, bounds, and initialization invariants.

