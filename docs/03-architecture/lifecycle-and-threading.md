# Lifecycle and threading model

The standard CLI is a synchronous single-run process. It constructs the runner, opens the capture, allocates fixed state, calibrates the TSC, replays packets, emits reports, and exits. SPSC rings provide explicit producer/consumer ownership; they are not a general multi-producer queue.

`strategy_abi::IntentRing` is an SPSC atomic ring. Dynamic strategy callbacks are synchronous and receive borrowed views; plugins must not retain pointers after callbacks. The Python view similarly borrows caller-owned L2 arrays.

The repository contains stress and loom-oriented tests for queue behavior, but it does not provide a general scheduler, actor runtime, service lifecycle, or crash-recovery protocol.

