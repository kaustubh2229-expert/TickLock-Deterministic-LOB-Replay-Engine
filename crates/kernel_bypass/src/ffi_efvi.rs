use core::ffi::{c_char, c_int};

#[repr(C)]
pub struct kb_efvi_ctx {
    _private: [u8; 0],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct kb_efvi_rx_slot {
    pub data: *const u8,
    pub len: u32,
    pub pkt_id: u32,
    pub hw_ts_ns: u64,
}

impl Default for kb_efvi_rx_slot {
    fn default() -> Self {
        Self {
            data: core::ptr::null(),
            len: 0,
            pkt_id: 0,
            hw_ts_ns: 0,
        }
    }
}

extern "C" {
    pub fn kb_efvi_open(
        iface_name: *const c_char,
        ring_capacity: u32,
        enable_hw_ts: u8,
        out_err: *mut c_int,
    ) -> *mut kb_efvi_ctx;

    pub fn kb_efvi_poll_rx_burst(
        ctx: *mut kb_efvi_ctx,
        out_slots: *mut kb_efvi_rx_slot,
        max_slots: u32,
    ) -> u32;

    pub fn kb_efvi_repost_rx_bulk(ctx: *mut kb_efvi_ctx, slots: *const kb_efvi_rx_slot, count: u32);
    pub fn kb_efvi_transmit(
        ctx: *mut kb_efvi_ctx,
        dma_addr: u64,
        len: u16,
        request_id: u32,
    ) -> c_int;

    pub fn kb_efvi_close(ctx: *mut kb_efvi_ctx);
}
