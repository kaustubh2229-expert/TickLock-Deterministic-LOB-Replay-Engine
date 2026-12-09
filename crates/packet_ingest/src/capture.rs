use crate::wire::{read_file_u16, read_file_u32, read_file_u64};
use crate::IngestError;
use core_types::TimestampNs;

pub const LINKTYPE_ETHERNET: u32 = 1;
const MAX_INTERFACES: usize = 16;

// PCAP magic numbers on disk (raw byte patterns)
const PCAP_MAGIC_BE_US: [u8; 4] = [0xA1, 0xB2, 0xC3, 0xD4];
const PCAP_MAGIC_LE_US: [u8; 4] = [0xD4, 0xC3, 0xB2, 0xA1];
const PCAP_MAGIC_BE_NS: [u8; 4] = [0xA1, 0xB2, 0x3C, 0x4D];
const PCAP_MAGIC_LE_NS: [u8; 4] = [0x4D, 0x3C, 0xB2, 0xA1];

// PCAPNG block type identifiers
const PCAPNG_BT_SHB: u32 = 0x0A0D_0D0A;
const PCAPNG_BT_IDB: u32 = 0x0000_0001;
const PCAPNG_BT_EPB: u32 = 0x0000_0006;

// PCAPNG SHB byte-order magic (0x1A2B3C4D in section endianness)
const PCAPNG_BOM_BE: [u8; 4] = [0x1A, 0x2B, 0x3C, 0x4D];
const PCAPNG_BOM_LE: [u8; 4] = [0x4D, 0x3C, 0x2B, 0x1A];

// PCAPNG IDB option codes
const OPT_ENDOFOPT: u16 = 0;
const OPT_IF_TSRESOL: u16 = 9;
const OPT_IF_TSOFFSET: u16 = 14;

/// Detected capture container format.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CaptureFormat {
      PcapMicrosecond,
      PcapNanosecond,
      PcapNg,
}

/// Zero-copy raw L2 frame extracted from a PCAP or PCAPNG record.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RawPacketRef<'a> {
    pub capture_ts: TimestampNs,
    pub link_type: u32,
    /// Byte offset of `frame` from byte 0 of the `mmap` capture buffer.
    pub frame_offset: usize,
    pub orig_len: u32,
    pub frame: &'a [u8],
}

#[derive(Copy, Clone, Debug)]
enum TsResolution {
    DecimalMul(u64),
    DecimalDiv(u64),
    BinaryShift(u32),
}

#[derive(Copy, Clone, Debug)]
struct InterfaceMeta {
    link_type: u32,
    ts_res: TsResolution,
    ts_offset_ns: i128,
}

impl InterfaceMeta {
    const DEFAULT: Self = Self {
         link_type: LINKTYPE_ETHERNET,
         ts_res: TsResolution::DecimalMul(1_000), // PCAPNG default: 10^-6 (microseconds)
         ts_offset_ns: 0,
    };

    #[inline]
    fn ticks_to_ns(&self, ticks: u64) -> TimestampNs {
         let base_ns: u128 = match self.ts_res {
             TsResolution::DecimalMul(mult) => (ticks as
u128).saturating_mul(mult as u128),
             TsResolution::DecimalDiv(div) => (ticks as u128) / (div as
u128),
             TsResolution::BinaryShift(shift) => {
                 (ticks as u128).saturating_mul(1_000_000_000) >> shift
             }
         };
         let adjusted = (base_ns as
i128).saturating_add(self.ts_offset_ns);
         let clamped = adjusted.clamp(0, u64::MAX as i128) as u64;
         TimestampNs(clamped)
   }
}

#[inline(always)]
const fn need_swap_for_file(file_is_be: bool) -> bool {
    file_is_be ^ cfg!(target_endian = "big")
}

#[inline(always)]
const fn pad4(len: usize) -> Option<usize> {
    match len.checked_add(3) {
        Some(v) => Some(v & !3),
        None => None,
    }
}

enum CursorState {
    Pcap {
        need_swap: bool,
        subsec_mult: u64,
        link_type: u32,
    },
    PcapNg {
        need_swap: bool,
        interfaces: [InterfaceMeta; MAX_INTERFACES],
        interface_count: usize,
    },
}

/// Streaming zero-copy cursor over an in-memory or `mmap`-backed PCAP/PCAPNG buffer.
pub struct CaptureCursor<'a> {
    data: &'a [u8],
    offset: usize,
    format: CaptureFormat,
    state: CursorState,
}

impl<'a> CaptureCursor<'a> {
    /// Parses the global header (PCAP) or initial Section Header Block (PCAPNG) with zero heap allocation.
    pub fn new(data: &'a [u8]) -> Result<Self, IngestError> {
        if data.len() < 4 {
            return Err(IngestError::TruncatedHeader);
        }

        let magic = [data[0], data[1], data[2], data[3]];
        match magic {
            PCAP_MAGIC_LE_US => Self::init_pcap(data, false, 1_000,
CaptureFormat::PcapMicrosecond),
            PCAP_MAGIC_BE_US => Self::init_pcap(data, true, 1_000,
CaptureFormat::PcapMicrosecond),
            PCAP_MAGIC_LE_NS => Self::init_pcap(data, false, 1,
CaptureFormat::PcapNanosecond),
            PCAP_MAGIC_BE_NS => Self::init_pcap(data, true, 1,
CaptureFormat::PcapNanosecond),
            [0x0A, 0x0D, 0x0D, 0x0A] => Self::init_pcapng(data),
            _ => Err(IngestError::InvalidMagic(magic)),
        }
    }

    fn init_pcap(
        data: &'a [u8],
        file_is_be: bool,
        subsec_mult: u64,
        format: CaptureFormat,
    ) -> Result<Self, IngestError> {
        if data.len() < 24 {
            return Err(IngestError::TruncatedHeader);
        }
        let need_swap = need_swap_for_file(file_is_be);
        let link_type = read_file_u32(data, 20,
need_swap).ok_or(IngestError::TruncatedHeader)?;
        Ok(Self {
            data,
            offset: 24,
            format,
            state: CursorState::Pcap {
                need_swap,
                subsec_mult,
                link_type,
            },
        })
    }

    fn init_pcapng(data: &'a [u8]) -> Result<Self, IngestError> {
        // Defer parsing of the first SHB to `next_pcapng` so multi-section files share one path.
        if data.len() < 28 {
            return Err(IngestError::TruncatedHeader);
        }
        let bom = [data[8], data[9], data[10], data[11]];
        let file_is_be = match bom {
            PCAPNG_BOM_LE => false,
            PCAPNG_BOM_BE => true,
            _ => return Err(IngestError::InvalidMagic(bom)),
         };

         Ok(Self {
             data,
             offset: 0,
             format: CaptureFormat::PcapNg,
             state: CursorState::PcapNg {
                 need_swap: need_swap_for_file(file_is_be),
                 interfaces: [InterfaceMeta::DEFAULT; MAX_INTERFACES],
                 interface_count: 0,
             },
         })
    }

    #[inline]
    #[must_use]
    pub const fn format(&self) -> CaptureFormat {
        self.format
    }

    #[inline]
    #[must_use]
    pub const fn byte_offset(&self) -> usize {
        self.offset
    }

    #[inline]
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.data.len()
    }

    /// Advances to the next raw packet record without allocating or copying payload bytes.
    #[inline]
    pub fn next_packet(&mut self) -> Result<Option<RawPacketRef<'a>>,
IngestError> {
        match self.state {
            CursorState::Pcap {
                need_swap,
                subsec_mult,
                link_type,
            } => self.next_pcap(need_swap, subsec_mult, link_type),
            CursorState::PcapNg { .. } => self.next_pcapng(),
        }
    }

    #[inline]
    fn next_pcap(
        &mut self,
        need_swap: bool,
        subsec_mult: u64,
        link_type: u32,
    ) -> Result<Option<RawPacketRef<'a>>, IngestError> {
        if self.offset >= self.data.len() {
            return Ok(None);
        }
        let hdr_end = self
            .offset
            .checked_add(16)
            .ok_or(IngestError::TruncatedPacket)?;
        if hdr_end > self.data.len() {
            return Err(IngestError::TruncatedPacket);
        }

        let ts_sec =
            read_file_u32(self.data, self.offset,
need_swap).ok_or(IngestError::TruncatedPacket)?;
        let ts_subsec = read_file_u32(self.data, self.offset + 4,
need_swap)
            .ok_or(IngestError::TruncatedPacket)?;
        let incl_len = read_file_u32(self.data, self.offset + 8,
need_swap)
            .ok_or(IngestError::TruncatedPacket)?;
        let orig_len = read_file_u32(self.data, self.offset + 12,
need_swap)
            .ok_or(IngestError::TruncatedPacket)?;

        let frame_offset = hdr_end;
        let frame_end = frame_offset
            .checked_add(incl_len as usize)
            .ok_or(IngestError::TruncatedPacket)?;
        if frame_end > self.data.len() {
            return Err(IngestError::TruncatedPacket);
        }

        self.offset = frame_end;

        // Branchless microsecond/nanosecond conversion via `subsec_mult` (1_000 or 1).
        let capture_ns = (ts_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add((ts_subsec as
u64).saturating_mul(subsec_mult));

        Ok(Some(RawPacketRef {
                capture_ts: TimestampNs(capture_ns),
                link_type,
                frame_offset,
                orig_len,
                frame: &self.data[frame_offset..frame_end],
         }))
    }

    fn next_pcapng(&mut self) -> Result<Option<RawPacketRef<'a>>,
IngestError> {
        while self.offset < self.data.len() {
            let block_start = self.offset;
            if block_start
                .checked_add(12)
                .map_or(true, |end| end > self.data.len())
            {
                return Err(IngestError::TruncatedPacket);
            }

            // Peek raw type to detect Section Header Block (0x0A0D0D0A is endian-palindromic).
            let raw_type_bytes = [
                self.data[block_start],
                self.data[block_start + 1],
                self.data[block_start + 2],
                self.data[block_start + 3],
            ];
            let is_shb = raw_type_bytes == [0x0A, 0x0D, 0x0D, 0x0A];

            if is_shb {
                if block_start + 28 > self.data.len() {
                    return Err(IngestError::TruncatedHeader);
                }
                let bom = [
                    self.data[block_start + 8],
                    self.data[block_start + 9],
                    self.data[block_start + 10],
                    self.data[block_start + 11],
                ];
                let file_is_be = match bom {
                    PCAPNG_BOM_LE => false,
                    PCAPNG_BOM_BE => true,
                    _ => return Err(IngestError::InvalidMagic(bom)),
                };
                let new_swap = need_swap_for_file(file_is_be);
                let total_len = read_file_u32(self.data, block_start +
4, new_swap)
                    .ok_or(IngestError::TruncatedHeader)? as usize;
                   let block_end = Self::validate_block_bounds(
                        self.data,
                        block_start,
                        total_len,
                        28,
                        new_swap,
                   )?;

                   if let CursorState::PcapNg {
                       ref mut need_swap,
                       ref mut interface_count,
                       ..
                   } = self.state
                   {
                       *need_swap = new_swap;
                       *interface_count = 0;
                   }
                   self.offset = block_end;
                   continue;
              }

              let need_swap = match self.state {
                  CursorState::PcapNg { need_swap, .. } => need_swap,
                  CursorState::Pcap { .. } => unreachable!(),
              };

              let block_type = read_file_u32(self.data, block_start,
need_swap)
                  .ok_or(IngestError::TruncatedPacket)?;
              let total_len = read_file_u32(self.data, block_start + 4,
need_swap)
                   .ok_or(IngestError::TruncatedPacket)? as usize;

              if block_type == PCAPNG_BT_SHB {
                  // Already handled above; unreachable.
                  return Err(IngestError::MalformedBlock);
              }

            let block_end =
                Self::validate_block_bounds(self.data, block_start,
total_len, 12, need_swap)?;

            match block_type {
                PCAPNG_BT_IDB => {
                    if total_len < 20 {
                        return Err(IngestError::MalformedBlock);
                    }
                    let link_type = read_file_u16(self.data,
block_start + 8, need_swap)
                         .ok_or(IngestError::MalformedBlock)? as u32;
                     let opts_slice = &self.data[block_start +
16..block_end - 4];
                     let meta = Self::parse_idb_options(link_type,
opts_slice, need_swap)?;

                     if let CursorState::PcapNg {
                         ref mut interfaces,
                         ref mut interface_count,
                         ..
                     } = self.state
                     {
                         if *interface_count >= MAX_INTERFACES {
                             return
Err(IngestError::TooManyInterfaces);
                         }
                         interfaces[*interface_count] = meta;
                         *interface_count += 1;
                     }
                     self.offset = block_end;
                }
                PCAPNG_BT_EPB => {
                     if total_len < 32 {
                         return Err(IngestError::MalformedBlock);
                     }
                     let iface_id = read_file_u32(self.data,
block_start + 8, need_swap)
                         .ok_or(IngestError::MalformedBlock)? as usize;
                     let ts_high = read_file_u32(self.data, block_start
+ 12, need_swap)
                         .ok_or(IngestError::MalformedBlock)?;
                     let ts_low = read_file_u32(self.data, block_start
+ 16, need_swap)
                         .ok_or(IngestError::MalformedBlock)?;
                     let cap_len = read_file_u32(self.data, block_start
+ 20, need_swap)
                         .ok_or(IngestError::MalformedBlock)? as usize;
                     let orig_len = read_file_u32(self.data,
block_start + 24, need_swap)
                         .ok_or(IngestError::MalformedBlock)?;

                     let frame_offset = block_start + 28;
                     let frame_end = frame_offset
                         .checked_add(cap_len)
                         .ok_or(IngestError::TruncatedPacket)?;
                     if frame_end > block_end - 4 {
                         return Err(IngestError::TruncatedPacket);
                   }

                    let meta = match self.state {
                         CursorState::PcapNg {
                             ref interfaces,
                             interface_count,
                             ..
                         } => {
                             if iface_id >= interface_count {
                                 return
Err(IngestError::UnknownInterface(iface_id as u32));
                             }
                             interfaces[iface_id]
                         }
                         CursorState::Pcap { .. } => unreachable!(),
                    };

                    let ticks = ((ts_high as u64) << 32) | (ts_low as
u64);
                    let capture_ts = meta.ticks_to_ns(ticks);

                    self.offset = block_end;
                    return Ok(Some(RawPacketRef {
                         capture_ts,
                         link_type: meta.link_type,
                         frame_offset,
                         orig_len,
                         frame: &self.data[frame_offset..frame_end],
                    }));
                }
                _ => {
                    // Deterministically skip non-packet blocks (e.g., ISB, NRB, custom metadata).
                    self.offset = block_end;
                }
            }
        }

        Ok(None)
    }

    fn validate_block_bounds(
        data: &[u8],
        block_start: usize,
        total_len: usize,
        min_len: usize,
        need_swap: bool,
    ) -> Result<usize, IngestError> {
        if total_len < min_len || (total_len & 3) != 0 {
            return Err(IngestError::MalformedBlock);
        }
        let block_end = block_start
            .checked_add(total_len)
            .ok_or(IngestError::TruncatedPacket)?;
        if block_end > data.len() {
            return Err(IngestError::TruncatedPacket);
        }
        let trailing_len = read_file_u32(data, block_end - 4,
need_swap)
            .ok_or(IngestError::TruncatedPacket)? as usize;
        if trailing_len != total_len {
            return Err(IngestError::MalformedBlock);
        }
        Ok(block_end)
    }

    fn parse_idb_options(
        link_type: u32,
        opts: &[u8],
        need_swap: bool,
    ) -> Result<InterfaceMeta, IngestError> {
        let mut meta = InterfaceMeta {
            link_type,
            ..InterfaceMeta::DEFAULT
        };

        let mut pos = 0;
        while pos + 4 <= opts.len() {
            let opt_code =
                read_file_u16(opts, pos,
need_swap).ok_or(IngestError::MalformedBlock)?;
            let opt_len =
                read_file_u16(opts, pos + 2,
need_swap).ok_or(IngestError::MalformedBlock)? as usize;
            pos += 4;

            if opt_code == OPT_ENDOFOPT {
                break;
            }

            let padded_len =
pad4(opt_len).ok_or(IngestError::MalformedBlock)?;
            if pos
                .checked_add(padded_len)
                .map_or(true, |end| end > opts.len())
            {
                    return Err(IngestError::MalformedBlock);
               }

            match opt_code {
                OPT_IF_TSRESOL if opt_len >= 1 => {
                    let raw = opts[pos];
                    let is_binary = (raw & 0x80) != 0;
                    let exp = (raw & 0x7F) as u32;
                    if is_binary {
                         if exp > 63 {
                             return
Err(IngestError::UnsupportedTimestampResolution(raw));
                         }
                         meta.ts_res = TsResolution::BinaryShift(exp);
                    } else if exp <= 9 {
                         meta.ts_res =
TsResolution::DecimalMul(10u64.pow(9 - exp));
                    } else if exp <= 18 {
                         meta.ts_res =
TsResolution::DecimalDiv(10u64.pow(exp - 9));
                    } else {
                         return
Err(IngestError::UnsupportedTimestampResolution(raw));
                    }
                }
                OPT_IF_TSOFFSET if opt_len >= 8 => {
                    let raw_secs = read_file_u64(opts, pos, need_swap)
                         .ok_or(IngestError::MalformedBlock)? as i64;
                    meta.ts_offset_ns = (raw_secs as
i128).saturating_mul(1_000_000_000);
                }
                _ => {}
            }

            pos += padded_len;
        }

        Ok(meta)
    }
}
