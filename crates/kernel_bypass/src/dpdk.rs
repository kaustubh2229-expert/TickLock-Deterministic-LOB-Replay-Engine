use crate::ffi_dpdk::{self, rte_mbuf, rte_mempool, rte_ring};
use crate::source::{PacketSource, RawFrame};
use crate::sys::{rdtscp, TscCalibrator};
use crate::BypassError;
use core::ffi::c_void;
use core::marker::PhantomData;
use core::ptr::NonNull;
use packet_ingest::LINKTYPE_ETHERNET;
use std::ffi::CString;

/// Maximum RX burst drained per `rte_eth_rx_burst` call (fits cleanly in L1D stack memory).
pub const DPDK_MAX_BURST: usize = 64;

/// Configuration for initializing a DPDK Ethernet RX queue during `SimPhase::Init`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DpdkConfig {
    pub port_id: u16,
    pub queue_id: u16,
    pub rx_descriptors: u16,
    pub mbuf_pool_size: u32,
    pub mbuf_cache_size: u32,
    pub promiscuous: bool,
    pub enable_rss: bool,
    pub verify_core_numa: Option<usize>,
}

impl Default for DpdkConfig {
    fn default() -> Self {
        Self {
            port_id: 0,
            queue_id: 0,
            rx_descriptors: 2048,
            mbuf_pool_size: 16_383, // 2^14 - 1 (optimal DPDK mempool sizing)
            mbuf_cache_size: 256,
            promiscuous: true,
            enable_rss: false,
            verify_core_numa: None,
        }
    }
}
/// Initializes DPDK EAL during `SimPhase::Init` using caller-supplied EAL arguments.
pub fn init_dpdk_eal(args: &[&str]) -> Result<i32, BypassError> {
    let mut c_args = Vec::with_capacity(args.len());
    for a in args {
        c_args.push(CString::new(*a).map_err(|_| {
            BypassError::InvalidConfig(
                "interior NUL in EAL
arg",
            )
        })?);
    }
    let mut ptrs: Vec<*mut core::ffi::c_char> =
        c_args.iter().map(|s| s.as_ptr().cast_mut()).collect();

    // SAFETY: `ptrs` holds valid NUL-terminated C strings for the duration of `rte_eal_init`.
    let rc = unsafe { ffi_dpdk::kb_rte_eal_init(ptrs.len() as i32, ptrs.as_mut_ptr()) };
    if rc < 0 {
        return Err(BypassError::DpdkError {
            op: "rte_eal_init",
            code: rc,
        });
    }
    Ok(rc)
}

/// Safe RAII guard ensuring `rte_pktmbuf_free_bulk` runs even if the packet callback unwinds.
struct MbufBulkGuard<'a> {
    mbufs: &'a mut [*mut rte_mbuf],
    count: usize,
}

impl Drop for MbufBulkGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        if self.count > 0 {
            // SAFETY: `self.mbufs[..self.count]` are valid live pointers returned by `rte_eth_rx_burst`.
            unsafe {
                ffi_dpdk::kb_rte_pktmbuf_free_bulk(self.mbufs.as_mut_ptr(), self.count as u32);
            }
        }
    }
}

/// Zero-copy DPDK RX busy-poll source using `rte_eth_rx_burst`, `rte_pktmbuf_mtod`,
/// and `rte_pktmbuf_free_bulk`. Zero heap allocations during `poll_burst`.
pub struct DpdkPollSource {
    port_id: u16,
    queue_id: u16,
    socket_id: u32,
    mempool: NonNull<rte_mempool>,
    calibrator: TscCalibrator,
    mbuf_scratch: [*mut rte_mbuf; DPDK_MAX_BURST],
}

// SAFETY: `DpdkPollSource` exclusively owns its RX queue (`port_id`, `queue_id`) and mempool handle. unsafe impl Send for DpdkPollSource {}

impl DpdkPollSource {
    /// Configures the DPDK port, allocates its NUMA-local mbuf pool, sets up the RX queue,
    /// and starts the device. Must be called during `SimPhase::Init`.
    pub fn open(config: DpdkConfig, calibrator: TscCalibrator) -> Result<Self, BypassError> {
        // SAFETY: `kb_rte_eth_dev_socket_id` queries EAL metadata for `port_id`.
        let raw_sock = unsafe { ffi_dpdk::kb_rte_eth_dev_socket_id(config.port_id) };
        let socket_id = if raw_sock < 0 { 0u32 } else { raw_sock as u32 };

        if let Some(core_id) = config.verify_core_numa {
            crate::sys::verify_numa_locality(core_id, socket_id)?;
        }

        let pool_name = CString::new(format!("lob_mbuf_p{}_q{}", config.port_id, config.queue_id))
            .map_err(|_| BypassError::InvalidConfig("invalid pool name"))?;

        // SAFETY: Valid NUL-terminated pool name and validated socket ID.
        let mp_ptr = unsafe {
            ffi_dpdk::kb_rte_pktmbuf_pool_create(
                pool_name.as_ptr(),
                config.mbuf_pool_size,
                config.mbuf_cache_size,
                0,
                ffi_dpdk::RTE_MBUF_DEFAULT_BUF_SIZE,
                socket_id as i32,
            )
        };
        let mempool = NonNull::new(mp_ptr).ok_or(BypassError::DpdkError {
            op: "rte_pktmbuf_pool_create",
            code: -12,
        })?;

        // SAFETY: Port/queue configuration calls checked sequentially; mempool freed on failure.
        unsafe {
            let rc = ffi_dpdk::kb_rte_eth_dev_configure_rx(
                config.port_id,
                config.queue_id + 1,
                0,
                config.enable_rss as u8,
            );
            if rc < 0 {
                ffi_dpdk::kb_rte_mempool_free(mempool.as_ptr());
                return Err(BypassError::DpdkError {
                    op: "rte_eth_dev_configure",
                    code: rc,
                });
            }

            let rc = ffi_dpdk::kb_rte_eth_rx_queue_setup(
                config.port_id,
                config.queue_id,
                config.rx_descriptors,
                socket_id,
                mempool.as_ptr(),
            );
            if rc < 0 {
                ffi_dpdk::kb_rte_mempool_free(mempool.as_ptr());
                return Err(BypassError::DpdkError {
                    op: "rte_eth_rx_queue_setup",
                    code: rc,
                });
            }

            let rc = ffi_dpdk::kb_rte_eth_dev_start(config.port_id);
            if rc < 0 {
                ffi_dpdk::kb_rte_mempool_free(mempool.as_ptr());
                return Err(BypassError::DpdkError {
                    op: "rte_eth_dev_start",
                    code: rc,
                });
            }

            if config.promiscuous {
                let _ = ffi_dpdk::kb_rte_eth_promiscuous_enable(config.port_id);
            }
        }

        Ok(Self {
            port_id: config.port_id,
            queue_id: config.queue_id,
            socket_id,
            mempool,
            calibrator,
            mbuf_scratch: [core::ptr::null_mut(); DPDK_MAX_BURST],
        })
    }

    #[inline]
    #[must_use]
    pub const fn socket_id(&self) -> u32 {
        self.socket_id
    }
}

impl PacketSource for DpdkPollSource {
    #[inline]
    fn poll_burst<F>(&mut self, max_burst: usize, mut on_frame: F) -> Result<usize, BypassError>
    where
        F: FnMut(&RawFrame<'_>),
    {
        let req = max_burst.min(DPDK_MAX_BURST) as u16;
        if req == 0 {
            return Ok(0);
        }

        // SAFETY: `self.mbuf_scratch` has capacity `DPDK_MAX_BURST >= req`.
        let nb_rx = unsafe {
            ffi_dpdk::kb_rte_eth_rx_burst(
                self.port_id,
                self.queue_id,
                self.mbuf_scratch.as_mut_ptr(),
                req,
            )
        } as usize;

        if nb_rx == 0 {
            return Ok(0);
        }

        let rx_tsc = rdtscp();
        let capture_ts = self.calibrator.tsc_to_timestamp(rx_tsc);

        // Guard reclaims all `nb_rx` mbufs via `rte_pktmbuf_free_bulk` when burst finishes.
        let guard = MbufBulkGuard {
            mbufs: &mut self.mbuf_scratch,
            count: nb_rx,
        };

        for idx in 0..guard.count {
            let mbuf = guard.mbufs[idx];
            // SAFETY: `mbuf` is a valid non-null packet buffer returned by `rte_eth_rx_burst`;
            // `data_ptr` is valid for `data_len` bytes until `guard` drops.
            let frame_slice = unsafe {
                let data_ptr = ffi_dpdk::kb_rte_pktmbuf_mtod(mbuf);
                let data_len = ffi_dpdk::kb_rte_pktmbuf_data_len(mbuf) as usize;
                core::slice::from_raw_parts(data_ptr, data_len)
            };

            let raw = RawFrame {
                capture_ts,
                rx_tsc,
                frame_offset: 0,
                link_type: LINKTYPE_ETHERNET,
                rx_queue: self.queue_id,
                frame: frame_slice,
            };
            on_frame(&raw);
        }

        drop(guard);
        Ok(nb_rx)
    }

    #[inline]
    fn is_exhausted(&self) -> bool {
        false
    }
}

impl DpdkPollSource {
    /// Submits already-allocated mbufs directly to the NIC TX descriptor ring.
    #[inline]
    pub fn tx_burst(&mut self, packets: &mut [*mut rte_mbuf]) -> usize {
        if packets.is_empty() {
            return 0;
        }
        // SAFETY: The caller owns valid TX-ready mbufs from a configured mempool; DPDK consumes
        // at most the returned count and the unsent suffix remains caller-owned.
        unsafe {
            ffi_dpdk::kb_rte_eth_tx_burst(
                self.port_id,
                self.queue_id,
                packets.as_mut_ptr(),
                packets.len() as u16,
            ) as usize
        }
    }
}

impl Drop for DpdkPollSource {
    fn drop(&mut self) {
        // SAFETY: Port and mempool were created by `DpdkPollSource::open`.
        unsafe {
            let _ = ffi_dpdk::kb_rte_eth_dev_stop(self.port_id);
            ffi_dpdk::kb_rte_mempool_free(self.mempool.as_ptr());
        }
    }
}
/// Safe SPSC pointer-burst wrapper around DPDK `rte_ring` (`RING_F_SP_ENQ | RING_F_SC_DEQ`).
pub struct DpdkRing<T> {
    raw: NonNull<rte_ring>,
    _marker: PhantomData<*mut T>,
}

// SAFETY: `rte_ring` SPSC enqueue/dequeue is thread-safe between one producer and one consumer. unsafe impl<T: Send> Send for DpdkRing<T> {}

impl<T> DpdkRing<T> {
    /// Creates a power-of-two DPDK SPSC `rte_ring` on `socket_id` during `SimPhase::Init`.
    pub fn create_spsc(name: &str, capacity: u32, socket_id: i32) -> Result<Self, BypassError> {
        if !capacity.is_power_of_two() {
            return Err(BypassError::InvalidConfig(
                "rte_ring capacity must be power of two",
            ));
        }
        let cname = CString::new(name).map_err(|_| {
            BypassError::InvalidConfig(
                "invalid ring
name",
            )
        })?;
        let flags = ffi_dpdk::RING_F_SP_ENQ | ffi_dpdk::RING_F_SC_DEQ;
        // SAFETY: Valid NUL-terminated name and power-of-two capacity.
        let ptr =
            unsafe { ffi_dpdk::kb_rte_ring_create(cname.as_ptr(), capacity, socket_id, flags) };
        let raw = NonNull::new(ptr).ok_or(BypassError::DpdkError {
            op: "rte_ring_create",
            code: -12,
        })?;
        Ok(Self {
            raw,
            _marker: PhantomData,
        })
    }

    /// Enqueues a burst of raw pointers (`*mut T`) without locking or heap allocation.
    #[inline]
    pub fn enqueue_burst(&self, objs: &[*mut T]) -> usize {
        if objs.is_empty() {
            return 0;
        }
        // SAFETY: `*mut T` has identical ABI layout to `*mut c_void` for sized `T`.
        unsafe {
            ffi_dpdk::kb_rte_ring_enqueue_burst(
                self.raw.as_ptr(),
                objs.as_ptr().cast::<*mut c_void>(),
                objs.len() as u32,
                core::ptr::null_mut(),
            ) as usize
        }
    }

    /// Dequeues a burst of raw pointers (`*mut T`) without locking or heap allocation.
    #[inline]
    pub fn dequeue_burst(&self, out: &mut [*mut T]) -> usize {
        if out.is_empty() {
            return 0;
        }
        // SAFETY: `*mut T` has identical ABI layout to `*mut c_void` for sized `T`.
        unsafe {
            ffi_dpdk::kb_rte_ring_dequeue_burst(
                self.raw.as_ptr(),
                out.as_mut_ptr().cast::<*mut c_void>(),
                out.len() as u32,
                core::ptr::null_mut(),
            ) as usize
        }
    }
}

impl<T> Drop for DpdkRing<T> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `kb_rte_ring_create`.
        unsafe {
            ffi_dpdk::kb_rte_ring_free(self.raw.as_ptr());
        }
    }
}
