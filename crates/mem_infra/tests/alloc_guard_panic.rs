use core::hint::black_box;
use mem_infra::enter_running_scope;

mem_infra::install_alloc_guard!();

#[test]
#[should_panic(expected = "ZERO-ALLOC VIOLATION")]
fn panics_immediately_on_heap_allocation_in_running_state() {
    let _running = enter_running_scope();
    let _forbidden = black_box(Box::new([0u64; 16]));
}
