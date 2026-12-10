use crate::BypassError;
use core::mem::{align_of, size_of};
use core_types::TimestampNs;

/// Default right-shift for fixed-point TSC-to-nanosecond scaling (`ns = (delta_tsc * mult) >> 32`).
pub const TSC_SHIFT_DEFAULT: u32 = 32;

/// Serializing hardware timestamp counter read (`RDTSCP` on x86_64, `CNTVCT_EL0` on aarch64).
/// Returns `(tsc_cycles, processor_aux)`. On Linux x86_64, `IA32_TSC_AUX` encodes:
/// - `cpu_id = aux & 0xFFF`
/// - `numa_node = (aux >> 12) & 0xFFF`
#[inline(always)]
#[must_use]
pub fn rdtscp_raw() -> (u64, u32) {
    #[cfg(target_arch = "x86_64")]
    {
        let mut aux: u32 = 0;
        // SAFETY: `rdtscp` is baseline on modern x86_64 server CPUs (AMD64/Intel Nehalem+);
        // reads only hardware timestamp counter and IA32_TSC_AUX into registers.
        let tsc = unsafe { core::arch::x86_64::__rdtscp(&mut aux) };
        (tsc, aux)
    }
    #[cfg(target_arch = "aarch64")]
    {
        let cnt: u64;
        // SAFETY: Reading EL0 virtual counter register `cntvct_el0` with `isb` barrier is unprivileged.
        unsafe {
            core::arch::asm!(
               "isb",
               "mrs {cnt}, cntvct_el0",
               cnt = out(reg) cnt,
               options(nomem, nostack, preserves_flags)
            );
        }
        (cnt, 0)
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        (0, 0)
    }
}

/// Reads the hardware timestamp counter with instruction serialization (zero syscalls).
#[inline(always)]
#[must_use]
pub fn rdtscp() -> u64 {
    rdtscp_raw().0
}

/// Decodes `(tsc, cpu_id, numa_node)` from Linux `IA32_TSC_AUX` via a single `RDTSCP` instruction.
#[inline(always)]
#[must_use]
pub fn rdtscp_with_core_numa() -> (u64, u32, u32) {
    let (tsc, aux) = rdtscp_raw();
    (tsc, aux & 0x0FFF, (aux >> 12) & 0x0FFF)
}

/// Cache-line-aligned (`64B`) integer-only TSC cycle-to-nanosecond calibrator.
/// Calibrated once during `SimPhase::Init`; hot-path conversion uses pure `u128` multiply-shift.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TscCalibrator {
    pub base_tsc: u64,
    pub base_ns: u64,
    pub mult: u64,
    pub tsc_hz: u64,
    pub shift: u32,
    _pad: [u8; 28],
}

const _: () = {
    assert!(size_of::<TscCalibrator>() == 64);
    assert!(align_of::<TscCalibrator>() == 64);
};

impl TscCalibrator {
    /// Deterministic constructor from a known TSC frequency in Hz (no OS sleep, ideal for tests).
    pub fn from_hz(tsc_hz: u64, base_tsc: u64, base_ns: u64) -> Result<Self, BypassError> {
        if tsc_hz == 0 {
            return Err(BypassError::InvalidConfig("tsc_hz must be non-zero"));
        }
        let (mult, shift) = compute_mult_shift(1_000_000_000, tsc_hz)?;
        Ok(Self {
            base_tsc,
            base_ns,
            mult,
            tsc_hz,
            shift,
            _pad: [0u8; 28],
        })
    }

    /// Calibrates `RDTSCP` against Linux `CLOCK_MONOTONIC_RAW` over `window_ms` milliseconds
    /// during `SimPhase::Init`.
    #[cfg(unix)]
    pub fn calibrate(window_ms: u32) -> Result<Self, BypassError> {
        let dur_ms = window_ms.max(5) as u64;
        let t0_ns = monotonic_raw_ns()?;
        let c0 = rdtscp();

        let target_ns = t0_ns.saturating_add(dur_ms.saturating_mul(1_000_000));
        loop {
            let now = monotonic_raw_ns()?;
            if now >= target_ns {
                let c1 = rdtscp();
                let delta_ns = now.saturating_sub(t0_ns);
                let delta_cycles = c1.saturating_sub(c0);
                if delta_ns == 0 || delta_cycles == 0 {
                    return Err(BypassError::CalibrationFailed);
                }

                let (mult, shift) = compute_mult_shift(delta_ns, delta_cycles)?;
                let tsc_hz = (((delta_cycles as u128) * 1_000_000_000u128) / (delta_ns as u128))
                    .min(u64::MAX as u128) as u64;

                return Ok(Self {
                    base_tsc: c1,
                    base_ns: now,
                    mult,
                    tsc_hz,
                    shift,
                    _pad: [0u8; 28],
                });
            }
            core::hint::spin_loop();
        }
    }

    /// Fallback calibration on non-Unix hosts using a 3.0 GHz nominal reference.
    #[cfg(not(unix))]
    pub fn calibrate(_window_ms: u32) -> Result<Self, BypassError> {
        Self::from_hz(3_000_000_000, rdtscp(), 0)
    }

    /// Converts an elapsed cycle delta into nanoseconds using exact fixed-point integer math.
    #[inline(always)]
    #[must_use]
    pub const fn cycles_to_ns(&self, delta_cycles: u64) -> u64 {
        let half = 1u128 << (self.shift - 1);
        let wide = ((delta_cycles as u128) * (self.mult as u128) + half) >> self.shift;
        if wide > u64::MAX as u128 {
            u64::MAX
        } else {
            wide as u64
        }
    }

    /// Converts a raw `RDTSCP` reading into a calibrated monotonic `TimestampNs` (zero syscalls).
    #[inline(always)]
    #[must_use]
    pub const fn tsc_to_timestamp(&self, tsc: u64) -> TimestampNs {
        if tsc >= self.base_tsc {
            let delta_ns = self.cycles_to_ns(tsc - self.base_tsc);
            TimestampNs(self.base_ns.saturating_add(delta_ns))
        } else {
            let delta_ns = self.cycles_to_ns(self.base_tsc - tsc);
            TimestampNs(self.base_ns.saturating_sub(delta_ns))
        }
    }

    /// Reads `RDTSCP` and returns the calibrated `TimestampNs` directly on the hot path.
    #[inline(always)]
    #[must_use]
    pub fn now_ns(&self) -> TimestampNs {
        self.tsc_to_timestamp(rdtscp())
    }
}

/// Computes `(mult, shift)` maximizing fractional precision while guaranteeing `mult <= u64::MAX`.
const fn compute_mult_shift(delta_ns: u64, delta_cycles: u64) -> Result<(u64, u32), BypassError> {
    if delta_ns == 0 || delta_cycles == 0 {
        return Err(BypassError::CalibrationFailed);
    }
    let mut shift = TSC_SHIFT_DEFAULT;
    loop {
        let num = (delta_ns as u128) << shift;
        let q = (num + (delta_cycles as u128 / 2)) / (delta_cycles as u128);
        if q <= u64::MAX as u128 && q > 0 {
            return Ok((q as u64, shift));
        }
        if shift <= 1 {
            return Err(BypassError::CalibrationFailed);
        }
        shift -= 1;
    }
}

#[cfg(unix)]
fn monotonic_raw_ns() -> Result<u64, BypassError> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    #[cfg(target_os = "linux")]
    let clock_id = libc::CLOCK_MONOTONIC_RAW;
    #[cfg(not(target_os = "linux"))]
    let clock_id = libc::CLOCK_MONOTONIC;

    // SAFETY: `ts` is a valid stack pointer to `libc::timespec`.
    let rc = unsafe { libc::clock_gettime(clock_id, &mut ts) };
    if rc != 0 {
        return Err(BypassError::CalibrationFailed);
    }
    Ok((ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64))
}

/// Pins the calling thread exclusively to Linux logical CPU `core_id` via `sched_setaffinity`,
/// then verifies the resulting affinity mask with `sched_getaffinity`.
#[cfg(target_os = "linux")]
pub fn pin_current_thread_to_core(core_id: usize) -> Result<(), BypassError> {
    if core_id >= libc::CPU_SETSIZE as usize {
        return Err(BypassError::InvalidConfig("core_id exceeds CPU_SETSIZE"));
    }

    // SAFETY: Zero-initialized `cpu_set_t` populated via POSIX/Linux macros and passed to `sched_setaffinity`.
    unsafe {
        let mut set: libc::cpu_set_t = core::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        libc::CPU_SET(core_id, &mut set);

        let rc = libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &set);
        if rc != 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
            return Err(BypassError::AffinityFailed(err));
        }

        let mut verify: libc::cpu_set_t = core::mem::zeroed();
        libc::CPU_ZERO(&mut verify);
        if libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut verify) != 0
            || !libc::CPU_ISSET(core_id, &verify)
        {
            return Err(BypassError::AffinityFailed(-1));
        }
    }

    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn pin_current_thread_to_core(_core_id: usize) -> Result<(), BypassError> {
    Err(BypassError::UnsupportedPlatform)
}

/// Returns the logical CPU currently executing the calling thread on Linux.
#[cfg(target_os = "linux")]
#[must_use]
pub fn current_cpu_id() -> Option<usize> {
    // SAFETY: `sched_getcpu` is thread-safe and requires no pointers.
    let cpu = unsafe { libc::sched_getcpu() };
    if cpu >= 0 {
        Some(cpu as usize)
    } else {
        None
    }
}

#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn current_cpu_id() -> Option<usize> {
    None
}

/// Parses a Linux sysfs CPU list (e.g. `"0-7,16-23\n"`) with zero heap allocations.
#[must_use]
pub fn cpulist_contains(cpulist: &str, core_id: usize) -> bool {
    for part in cpulist.trim().split(',') {
        if part.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = part.split_once('-') {
            if let (Ok(start), Ok(end)) = (
                start_s.trim().parse::<usize>(),
                end_s.trim().parse::<usize>(),
            ) {
                if core_id >= start && core_id <= end {
                    return true;
                }
            }
        } else if let Ok(single) = part.trim().parse::<usize>() {
            if single == core_id {
                return true;
            }
        }
    }
    false
}

/// Resolves the Linux NUMA node owning `core_id` by inspecting `/sys/devices/system/node/ node*/cpulist`.
/// Call during `SimPhase::Init`.
#[cfg(target_os = "linux")]
#[must_use]
pub fn core_numa_node(core_id: usize) -> Option<u32> {
    for node in 0u32..64 {
        let path = format!("/sys/devices/system/node/node{node}/cpulist");
        let Ok(content) = std::fs::read_to_string(&path) else {
            if node == 0 {
                return Some(0);
            }
            break;
        };
        if cpulist_contains(&content, core_id) {
            return Some(node);
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn core_numa_node(_core_id: usize) -> Option<u32> {
    None
}

/// Reads the NUMA node of a Linux network interface (e.g. `"eth0"`, `"enp1s0f0"`) or PCI BDF
/// (e.g. `"0000:3b:00.0"`) from sysfs. Call during `SimPhase::Init`.
#[cfg(target_os = "linux")]
#[must_use]
pub fn nic_numa_node(iface_or_pci: &str) -> Option<u32> {
    let sysfs_path = if iface_or_pci.contains(':') {
        format!("/sys/bus/pci/devices/{iface_or_pci}/numa_node")
    } else {
        format!("/sys/class/net/{iface_or_pci}/device/numa_node")
    };
    let raw = std::fs::read_to_string(sysfs_path).ok()?;
    let val: i32 = raw.trim().parse().ok()?;
    // Linux reports `-1` on single-socket systems without ACPI SRAT tables -> treat as node 0.
    if val < 0 {
        Some(0)
    } else {
        Some(val as u32)
    }
}

#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn nic_numa_node(_iface_or_pci: &str) -> Option<u32> {
    None
}

/// Verifies that `core_id` resides on `expected_numa_node` to prevent cross-socket QPI/UPI stalls.
pub fn verify_numa_locality(core_id: usize, expected_numa_node: u32) -> Result<(), BypassError> {
    let actual = core_numa_node(core_id).ok_or(BypassError::UnsupportedPlatform)?;
    if actual != expected_numa_node {
        return Err(BypassError::NumaMismatch {
            core_id,
            core_numa: actual,
            device_numa: expected_numa_node,
        });
    }
    Ok(())
}
