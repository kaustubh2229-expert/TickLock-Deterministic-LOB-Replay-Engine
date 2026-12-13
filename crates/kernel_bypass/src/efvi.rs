use crate::ffi_efvi::{self, kb_efvi_ctx, kb_efvi_rx_slot};
use crate::source::{PacketSource, RawFrame};
use crate::sys::{rdtscp, TscCalibrator};
use crate::BypassError;
use core::ptr::NonNull;
use core_types::TimestampNs;
use packet_ingest::LINKTYPE_ETHERNET;
use std::ffi::CString;

pub const EFVI_MAX_BURST: usize = 64;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EfViConfig<'a> {
    pub iface_name: &'a str,
    pub ring_capacity: u32,
    pub enable_hw_timestamps: bool,
    pub verify_core_numa: Option<usize>,
}

struct EfViRepostGuard<'a> {
    ctx: NonNull<kb_efvi_ctx>,
    slots: &'a [kb_efvi_rx_slot],
    count: usize,
}

impl Drop for EfViRepostGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        if self.count > 0 {
            // SAFETY: Reposts all consumed RX descriptors back to the Solarflare NIC ring.
            unsafe {
                ffi_efvi::kb_efvi_repost_rx_bulk(
                    self.ctx.as_ptr(),
                    self.slots.as_ptr(),
                    self.count as u32,
                );
            }
        }
    }
}

/// Zero-copy Solarflare OpenOnload `ef_vi` busy-poll source with hardware RX timestamping
/// and deterministic bulk descriptor reposting.
pub struct EfViPollSource {
    ctx: NonNull<kb_efvi_ctx>,
    calibrator: TscCalibrator,
    slot_scratch: [kb_efvi_rx_slot; EFVI_MAX_BURST],
}

// SAFETY: `EfViPollSource` exclusively owns its `ef_vi` virtual interface and DMA ring. unsafe impl Send for EfViPollSource {}

impl EfViPollSource {
    pub fn open(config: EfViConfig<'_>, calibrator: TscCalibrator) -> Result<Self, BypassError> {
        if !config.ring_capacity.is_power_of_two() {
            return Err(BypassError::InvalidConfig(
                "ef_vi ring_capacity must be power of two",
            ));
        }

        if let (Some(core_id), Some(dev_numa)) = (
            config.verify_core_numa,
            crate::sys::nic_numa_node(config.iface_name),
        ) {
            crate::sys::verify_numa_locality(core_id, dev_numa)?;
        }

        let cname = CString::new(config.iface_name)
            .map_err(|_| BypassError::InvalidConfig("invalid iface name"))?;
        let mut err_code: i32 = 0;

        // SAFETY: Valid NUL-terminated interface name and stack error out-pointer.
        let ptr = unsafe {
            ffi_efvi::kb_efvi_open(
                cname.as_ptr(),
                config.ring_capacity,
                config.enable_hw_timestamps as u8,
                &mut err_code,
            )
        };
        let ctx = NonNull::new(ptr).ok_or(BypassError::EfViError {
            op: "kb_efvi_open",
            code: err_code,
        })?;

        Ok(Self {
            ctx,
            calibrator,
            slot_scratch: [kb_efvi_rx_slot::default(); EFVI_MAX_BURST],
        })
    }
}

impl PacketSource for EfViPollSource {
    #[inline]
    fn poll_burst<F>(&mut self, max_burst: usize, mut on_frame: F) -> Result<usize, BypassError>
    where
        F: FnMut(&RawFrame<'_>),
    {
        let req = max_burst.min(EFVI_MAX_BURST) as u32;
        if req == 0 {
            return Ok(0);
        }

        // SAFETY: `self.slot_scratch` holds `EFVI_MAX_BURST >= req` slots.
        let nb_rx = unsafe {
            ffi_efvi::kb_efvi_poll_rx_burst(self.ctx.as_ptr(), self.slot_scratch.as_mut_ptr(), req)
        } as usize;

        if nb_rx == 0 {
            return Ok(0);
        }

        let rx_tsc = rdtscp();
        let sw_ts = self.calibrator.tsc_to_timestamp(rx_tsc);

        let guard = EfViRepostGuard {
            ctx: self.ctx,
            slots: &self.slot_scratch,
            count: nb_rx,
        };

        for slot in guard.slots.iter().take(guard.count) {
            // SAFETY: `slot.data` points into registered DMA memory valid until `guard` reposts it.
            let frame_slice = unsafe { core::slice::from_raw_parts(slot.data, slot.len as usize) };
            let capture_ts = if slot.hw_ts_ns != 0 {
                TimestampNs(slot.hw_ts_ns)
            } else {
                sw_ts
            };

            let raw = RawFrame {
                capture_ts,
                rx_tsc,
                frame_offset: 0,
                link_type: LINKTYPE_ETHERNET,
                rx_queue: 0,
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

impl EfViPollSource {
    /// Submits one registered DMA buffer as an ef_vi TX descriptor.
    #[inline]
    pub fn transmit_dma(
        &mut self,
        dma_addr: u64,
        len: u16,
        request_id: u32,
    ) -> Result<(), BypassError> {
        // SAFETY: `dma_addr` is required to belong to the registered ef_vi memory region owned by
        // this source; the descriptor remains owned by the NIC until its completion event.
        let rc =
            unsafe { ffi_efvi::kb_efvi_transmit(self.ctx.as_ptr(), dma_addr, len, request_id) };
        if rc < 0 {
            Err(BypassError::EfViError {
                op: "ef_vi_transmit",
                code: rc,
            })
        } else {
            Ok(())
        }
    }
}

impl Drop for EfViPollSource {
    fn drop(&mut self) {
        // SAFETY: `self.ctx` was created by `kb_efvi_open`.
        unsafe {
            ffi_efvi::kb_efvi_close(self.ctx.as_ptr());
        }
    }
}
