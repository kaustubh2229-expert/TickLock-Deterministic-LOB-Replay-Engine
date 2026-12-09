use core::ptr;

pub const ETH_HEADER_LEN: usize = 14;
pub const VLAN_TAG_LEN: usize = 4;
pub const IPV4_MIN_HEADER_LEN: usize = 20;
pub const UDP_HEADER_LEN: usize = 8;

pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const ETHERTYPE_VLAN_8021Q: u16 = 0x8100;
pub const ETHERTYPE_VLAN_8021AD: u16 = 0x88A8;
pub const IP_PROTO_UDP: u8 = 17;

/// Branchless endian swap controlled by `do_swap` (compiles to `bswap` + `cmov`/bitmask).
#[inline(always)]
#[must_use]
pub const fn swap_u16_branchless(val: u16, do_swap: bool) -> u16 {
     let mask = (do_swap as u16).wrapping_neg();
     (val & !mask) | (val.swap_bytes() & mask)
}

#[inline(always)]
#[must_use]
pub const fn swap_u32_branchless(val: u32, do_swap: bool) -> u32 {
     let mask = (do_swap as u32).wrapping_neg();
     (val & !mask) | (val.swap_bytes() & mask)
}

#[inline(always)]
#[must_use]
pub const fn swap_u64_branchless(val: u64, do_swap: bool) -> u64 {
     let mask = (do_swap as u64).wrapping_neg();
     (val & !mask) | (val.swap_bytes() & mask)
}

/// Bounds-checked unaligned read of a native-order `u16` with branchless file-endian swap.
#[inline(always)]
#[must_use]
pub fn read_file_u16(buf: &[u8], offset: usize, need_swap: bool) ->
Option<u16> {
    if offset.checked_add(2)? > buf.len() {
        return None;
    }
    // SAFETY: Bounds check guarantees `offset..offset + 2` lies inside `buf`.
    let native = unsafe {
ptr::read_unaligned(buf.as_ptr().add(offset).cast::<u16>()) };
    Some(swap_u16_branchless(native, need_swap))
}

#[inline(always)]
#[must_use]
pub fn read_file_u32(buf: &[u8], offset: usize, need_swap: bool) ->
Option<u32> {
    if offset.checked_add(4)? > buf.len() {
        return None;
    }
    // SAFETY: Bounds check guarantees `offset..offset + 4` lies inside `buf`.
    let native = unsafe {
ptr::read_unaligned(buf.as_ptr().add(offset).cast::<u32>()) };
    Some(swap_u32_branchless(native, need_swap))
}

#[inline(always)]
#[must_use]
pub fn read_file_u64(buf: &[u8], offset: usize, need_swap: bool) ->
Option<u64> {
    if offset.checked_add(8)? > buf.len() {
        return None;
    }
    // SAFETY: Bounds check guarantees `offset..offset + 8` lies inside `buf`.
    let native = unsafe {
ptr::read_unaligned(buf.as_ptr().add(offset).cast::<u64>()) };
    Some(swap_u64_branchless(native, need_swap))
}

/// Bounds-checked zero-copy network-order (big-endian) readers using branchless `from_be`.
#[inline(always)]
#[must_use]
pub fn read_be_u16(buf: &[u8], offset: usize) -> Option<u16> {
    if offset.checked_add(2)? > buf.len() {
        return None;
    }
    // SAFETY: Bounds check guarantees `offset..offset + 2` lies inside `buf`.
    let raw = unsafe {
ptr::read_unaligned(buf.as_ptr().add(offset).cast::<u16>()) };
    Some(u16::from_be(raw))
}

#[inline(always)]
#[must_use]
pub fn read_be_u32(buf: &[u8], offset: usize) -> Option<u32> {
    if offset.checked_add(4)? > buf.len() {
         return None;
    }
    // SAFETY: Bounds check guarantees `offset..offset + 4` lies inside `buf`.
    let raw = unsafe {
ptr::read_unaligned(buf.as_ptr().add(offset).cast::<u32>()) };
    Some(u32::from_be(raw))
}

#[inline(always)]
#[must_use]
pub fn read_be_u64(buf: &[u8], offset: usize) -> Option<u64> {
    if offset.checked_add(8)? > buf.len() {
         return None;
    }
    // SAFETY: Bounds check guarantees `offset..offset + 8` lies inside `buf`.
    let raw = unsafe {
ptr::read_unaligned(buf.as_ptr().add(offset).cast::<u64>()) };
    Some(u64::from_be(raw))
}

/// Zero-copy dissected UDP datagram metadata referencing the original `mmap` frame slice.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ParsedUdpFrame<'a> {
    pub src_ip: u32,
    pub dst_ip: u32,
    pub src_port: u16,
    pub dst_port: u16,
    pub vlan_tagged: bool,
    /// Byte offset of `payload` relative to the start of the Ethernet II frame.
    pub payload_offset_in_frame: usize,
    /// Zero-copy UDP payload slice backed directly by the `mmap` buffer.
    pub payload: &'a [u8],
}

/// Dissects Ethernet II (+ up to 2 802.1Q/802.1ad VLAN tags) -> IPv4 -> UDP without copying bytes.
/// Returns `None` for non-IPv4, fragmented IPv4, non-UDP, or truncated frames.
#[inline]
#[must_use]
pub fn parse_eth_ipv4_udp(frame: &[u8]) -> Option<ParsedUdpFrame<'_>>
{
    if frame.len() < ETH_HEADER_LEN {
        return None;
    }

    let mut ethertype = read_be_u16(frame, 12)?;
    let mut l3_offset = ETH_HEADER_LEN;
    let mut vlan_tagged = false;

    // Peel up to 2 VLAN tags (802.1Q / QinQ 802.1ad).
    for _ in 0..2 {
        if ethertype == ETHERTYPE_VLAN_8021Q || ethertype ==
ETHERTYPE_VLAN_8021AD {
             vlan_tagged = true;
             let next_et_offset = l3_offset.checked_add(2)?;
             ethertype = read_be_u16(frame, next_et_offset)?;
             l3_offset = l3_offset.checked_add(VLAN_TAG_LEN)?;
        } else {
             break;
        }
    }

    if ethertype != ETHERTYPE_IPV4 {
        return None;
    }

    let ip_slice = frame.get(l3_offset..)?;
    if ip_slice.len() < IPV4_MIN_HEADER_LEN {
        return None;
    }

    let ver_ihl = ip_slice[0];
    if (ver_ihl >> 4) != 4 {
        return None;
    }

    let ihl_bytes = ((ver_ihl & 0x0F) as usize) * 4;
    if ihl_bytes < IPV4_MIN_HEADER_LEN || ihl_bytes > ip_slice.len() {
        return None;
    }

    let ip_total_len = read_be_u16(ip_slice, 2)? as usize;
    if ip_total_len < ihl_bytes || ip_total_len > ip_slice.len() {
        return None;
    }

    // Reject fragmented packets (MF bit 0x2000 or non-zero fragment offset 0x1FFF).
    let flags_frag = read_be_u16(ip_slice, 6)?;
    if (flags_frag & 0x3FFF) != 0 {
        return None;
    }

    if ip_slice[9] != IP_PROTO_UDP {
        return None;
    }

    let src_ip = read_be_u32(ip_slice, 12)?;
    let dst_ip = read_be_u32(ip_slice, 16)?;

    let l4_offset = l3_offset.checked_add(ihl_bytes)?;
    let ip_payload_len = ip_total_len - ihl_bytes;
    let udp_slice =
frame.get(l4_offset..l4_offset.checked_add(ip_payload_len)?)?;
    if udp_slice.len() < UDP_HEADER_LEN {
        return None;
    }

    let src_port = read_be_u16(udp_slice, 0)?;
    let dst_port = read_be_u16(udp_slice, 2)?;
    let udp_len = read_be_u16(udp_slice, 4)? as usize;

    if udp_len < UDP_HEADER_LEN || udp_len > udp_slice.len() {
        return None;
    }

    let payload_offset_in_frame =
l4_offset.checked_add(UDP_HEADER_LEN)?;
    let payload_len = udp_len - UDP_HEADER_LEN;
    let payload_end =
payload_offset_in_frame.checked_add(payload_len)?;
    let payload = frame.get(payload_offset_in_frame..payload_end)?;

    Some(ParsedUdpFrame {
        src_ip,
        dst_ip,
        src_port,
        dst_port,
           vlan_tagged,
           payload_offset_in_frame,
           payload,
     })
}
