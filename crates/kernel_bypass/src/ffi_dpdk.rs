use core::ffi::{c_char, c_int, c_uint, c_void};

/// Opaque DPDK `struct rte_mbuf` handle.
#[repr(C)]
pub struct rte_mbuf {
    _private: [u8; 0],
}

/// Opaque DPDK `struct rte_mempool` handle.
#[repr(C)]
pub struct rte_mempool {
    _private: [u8; 0],
}

/// Opaque DPDK `struct rte_ring` handle.
#[repr(C)]
pub struct rte_ring {
    _private: [u8; 0],
}

/// DPDK `rte_ring` creation flags matching `RING_F_SP_ENQ` and `RING_F_SC_DEQ`.
pub const RING_F_SP_ENQ: c_uint = 0x0001;
pub const RING_F_SC_DEQ: c_uint = 0x0002;
pub const RTE_MBUF_DEFAULT_BUF_SIZE: u16 = 2176;

extern "C" {
    pub fn kb_rte_eal_init(argc: c_int, argv: *mut *mut c_char) -> c_int;
    pub fn kb_rte_eal_cleanup() -> c_int;

    pub fn kb_rte_pktmbuf_pool_create(
        name: *const c_char,
        n: c_uint,
        cache_size: c_uint,
        priv_size: u16,
        data_room_size: u16,
        socket_id: c_int,
    ) -> *mut rte_mempool;
    pub fn kb_rte_mempool_free(mp: *mut rte_mempool);

    pub fn kb_rte_eth_dev_socket_id(port_id: u16) -> c_int;
    pub fn kb_rte_eth_dev_configure_rx(
        port_id: u16,
        nb_rx_q: u16,
        nb_tx_q: u16,
        enable_rss: u8,
    ) -> c_int;
    pub fn kb_rte_eth_rx_queue_setup(
        port_id: u16,
        rx_queue_id: u16,
        nb_rx_desc: u16,
        socket_id: c_uint,
        mp: *mut rte_mempool,
    ) -> c_int;
    pub fn kb_rte_eth_dev_start(port_id: u16) -> c_int;
    pub fn kb_rte_eth_dev_stop(port_id: u16) -> c_int;
    pub fn kb_rte_eth_promiscuous_enable(port_id: u16) -> c_int;

    /// Hot-path DPDK RX burst wrapper (`rte_eth_rx_burst`).
    pub fn kb_rte_eth_rx_burst(
        port_id: u16,
        queue_id: u16,
        rx_pkts: *mut *mut rte_mbuf,
        nb_pkts: u16,
    ) -> u16;
    pub fn kb_rte_eth_tx_burst(
        port_id: u16,
        queue_id: u16,
        tx_pkts: *mut *mut rte_mbuf,
        nb_pkts: u16,
    ) -> u16;

    /// Hot-path zero-copy payload pointer wrapper (`rte_pktmbuf_mtod`).
    pub fn kb_rte_pktmbuf_mtod(m: *const rte_mbuf) -> *const u8;
    pub fn kb_rte_pktmbuf_data_len(m: *const rte_mbuf) -> u16;
    pub fn kb_rte_pktmbuf_pkt_len(m: *const rte_mbuf) -> u32;

    /// Hot-path bulk mbuf reclamation (`rte_pktmbuf_free_bulk`).
    pub fn kb_rte_pktmbuf_free_bulk(mbufs: *mut *mut rte_mbuf, count: c_uint);

    /// DPDK lockless ring primitives (`rte_ring`).
    pub fn kb_rte_ring_create(
        name: *const c_char,
        count: c_uint,
        socket_id: c_int,
        flags: c_uint,
    ) -> *mut rte_ring;
    pub fn kb_rte_ring_free(r: *mut rte_ring);
    pub fn kb_rte_ring_enqueue_burst(
        r: *mut rte_ring,
        obj_table: *const *mut c_void,
        n: c_uint,
        free_space: *mut c_uint,
    ) -> c_uint;
    pub fn kb_rte_ring_dequeue_burst(
        r: *mut rte_ring,
        obj_table: *mut *mut c_void,
        n: c_uint,
        available: *mut c_uint,
    ) -> c_uint;
}
