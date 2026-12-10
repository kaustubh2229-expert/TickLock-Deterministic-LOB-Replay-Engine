use crate::{
    decode_side_lut, read_array_unchecked, read_be_u16_unchecked, read_be_u32_unchecked,
    read_be_u64_unchecked, AddOrderPayload, CodecError, NormalizedEvent, OrderCancelPayload,
    OrderExecutedPayload, OrderReplacePayload, ProtocolId,
};
use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};

/// OUCH 5.0 prices use 8-byte unsigned integers at `10^-4` resolution (`* 10^4` -> `10^-8` `Price`).
pub const OUCH_PRICE_TO_1E8: i64 = 10_000;

/// Fixed base wire sizes (before trailing OUCH 5.0 optional appendages).
pub const OUCH_LEN_ENTER: usize = 50;
pub const OUCH_LEN_REPLACE: usize = 43;
pub const OUCH_LEN_CANCEL: usize = 9;
pub const OUCH_LEN_EXECUTED: usize = 36;
pub const OUCH_LEN_CANCELED: usize = 20;

const OUCH_BASE_LEN: [u8; 256] = {
    let mut tbl = [0u8; 256];
    tbl[b'O' as usize] = OUCH_LEN_ENTER as u8;
    tbl[b'U' as usize] = OUCH_LEN_REPLACE as u8;
    tbl[b'X' as usize] = OUCH_LEN_CANCEL as u8;
    tbl[b'E' as usize] = OUCH_LEN_EXECUTED as u8;
    tbl[b'C' as usize] = OUCH_LEN_CANCELED as u8;
    tbl
};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OuchEnterOrder {
    pub user_ref_num: u32,
    pub side: Side,
    pub qty: Qty,
    pub symbol: [u8; 8],
    pub price: Price,
    pub time_in_force: u32,
    pub display: u8,
    pub capacity: u8,
    pub intermarket_sweep_eligibility: u8,
    pub cross_type: u8,
    pub cl_ord_id: [u8; 14],
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OuchReplaceOrder {
    pub orig_user_ref_num: u32,
    pub user_ref_num: u32,
    pub qty: Qty,
    pub price: Price,
    pub time_in_force: u32,
    pub display: u8,
    pub intermarket_sweep_eligibility: u8,
    pub cl_ord_id: [u8; 14],
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OuchCancelOrder {
    pub user_ref_num: u32,
    pub qty: Qty,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OuchExecuted {
    pub timestamp: TimestampNs,
    pub user_ref_num: u32,
    pub executed_qty: Qty,
    pub exec_price: Price,
    pub liquidity_flag: u8,
    pub match_number: u64,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OuchCanceled {
    pub timestamp: TimestampNs,
    pub user_ref_num: u32,
    pub decrement_qty: Qty,
    pub reason: u8,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OuchMessage {
    EnterOrder(OuchEnterOrder),
    ReplaceOrder(OuchReplaceOrder),
    CancelOrder(OuchCancelOrder),
    Executed(OuchExecuted),
    Canceled(OuchCanceled),
}

impl OuchMessage {
    /// Converts any OUCH 5.0 order-entry or execution message into a 64-byte `NormalizedEvent`.
    #[inline]
    #[must_use]
    pub const fn to_normalized(
        &self,
        ingress_ts: TimestampNs,
        symbol_id: SymbolId,
    ) -> NormalizedEvent {
        match *self {
            Self::EnterOrder(m) => NormalizedEvent::add_order(
                ProtocolId::Ouch50,
                ingress_ts,
                symbol_id,
                0,
                AddOrderPayload {
                    order_id: OrderId(m.user_ref_num as u64),
                    price: m.price,
                    qty: m.qty,
                    symbol: m.symbol,
                    mpid: *b"    ",
                    time_in_force: m.time_in_force,
                    side: m.side,
                    has_mpid: 0,
                    display: m.display,
                    capacity: m.capacity,
                    flags: ((m.intermarket_sweep_eligibility as u32) << 8) | (m.cross_type as u32),
                },
            ),
            Self::ReplaceOrder(m) => NormalizedEvent::order_replace(
                ProtocolId::Ouch50,
                ingress_ts,
                symbol_id,
                0,
                OrderReplacePayload {
                    orig_order_id: OrderId(m.orig_user_ref_num as u64),
                    new_order_id: OrderId(m.user_ref_num as u64),
                    new_price: m.price,
                    new_qty: m.qty,
                    time_in_force: m.time_in_force,
                    display: m.display,
                    _pad: [0u8; 11],
                },
            ),
            Self::CancelOrder(m) => NormalizedEvent::order_cancel(
                ProtocolId::Ouch50,
                ingress_ts,
                symbol_id,
                0,
                OrderCancelPayload {
                    order_id: OrderId(m.user_ref_num as u64),
                    canceled_qty: m.qty,
                    reason: 0,
                    is_full_delete: if m.qty.raw() == 0 { 1 } else { 0 },
                    _pad: [0u8; 30],
                },
            ),
            Self::Executed(m) => NormalizedEvent::order_executed(
                ProtocolId::Ouch50,
                m.timestamp,
                symbol_id,
                0,
                OrderExecutedPayload {
                    order_id: OrderId(m.user_ref_num as u64),
                    match_number: m.match_number,
                    exec_price: m.exec_price,
                    exec_qty: m.executed_qty,
                    liquidity_flag: m.liquidity_flag,
                    printable: b'Y',
                    has_price: 1,
                    _pad: [0u8; 13],
                },
            ),
            Self::Canceled(m) => NormalizedEvent::order_cancel(
                ProtocolId::Ouch50,
                m.timestamp,
                symbol_id,
                0,
                OrderCancelPayload {
                    order_id: OrderId(m.user_ref_num as u64),
                    canceled_qty: m.decrement_qty,
                    reason: m.reason,
                    is_full_delete: 0,
                    _pad: [0u8; 30],
                },
            ),
        }
    }
}

#[inline(always)]
fn ouch_price_to_fixed(raw_1e4: u64) -> Result<Price, CodecError> {
    let max_raw = (i64::MAX / OUCH_PRICE_TO_1E8) as u64;
    if raw_1e4 > max_raw {
        return Err(CodecError::PriceOverflow);
    }
    Ok(Price::from_raw((raw_1e4 as i64) * OUCH_PRICE_TO_1E8))
}

#[inline(always)]
fn fixed_to_ouch_price(price: Price) -> Result<u64, CodecError> {
    let raw = price.raw();
    if raw < 0 {
        return Err(CodecError::PriceOverflow);
    }
    Ok((raw / OUCH_PRICE_TO_1E8) as u64)
}

#[inline(always)]
const fn ouch_qty_to_fixed(qty: u32) -> Qty {
    Qty::from_raw((qty as i64) * SCALE_FACTOR)
}

#[inline(always)]
fn fixed_to_ouch_qty(qty: Qty) -> Result<u32, CodecError> {
    let raw = qty.raw();
    if raw < 0 {
        return Err(CodecError::QtyOverflow);
    }
    u32::try_from(raw / SCALE_FACTOR).map_err(|_| CodecError::QtyOverflow)
}

#[inline(always)]
const fn side_to_ouch_byte(side: Side) -> u8 {
    match side {
        Side::Bid => b'B',
        Side::Ask => b'S',
    }
}

/// Jump-table handler signature.
///
/// SAFETY contract: `buf.len() >= OUCH_BASE_LEN[buf[0]]`.
type OuchDecodeFn = unsafe fn(&[u8]) -> Result<(OuchMessage, usize), CodecError>;

const OUCH_DISPATCH: [OuchDecodeFn; 256] = {
    let mut tbl: [OuchDecodeFn; 256] = [decode_ouch_unsupported; 256];
    tbl[b'O' as usize] = decode_enter_order;
    tbl[b'U' as usize] = decode_replace_order;
    tbl[b'X' as usize] = decode_cancel_order;
    tbl[b'E' as usize] = decode_executed;
    tbl[b'C' as usize] = decode_canceled;
    tbl
};

/// Decodes a single OUCH 5.0 message (including optional trailing appendages) with single upfront
/// base-length validation and jump-table dispatch.
#[inline]
pub fn decode_ouch_message(buf: &[u8]) -> Result<(OuchMessage, usize), CodecError> {
    if buf.is_empty() {
        return Err(CodecError::EmptyBuffer);
    }
    let tag = buf[0];
    let base_len = OUCH_BASE_LEN[tag as usize] as usize;
    if base_len == 0 {
        return Err(CodecError::UnsupportedMessageType(tag));
    }
    if buf.len() < base_len {
        return Err(CodecError::TruncatedMessage {
            expected: base_len,
            actual: buf.len(),
        });
    }
    // SAFETY: `buf.len() >= OUCH_BASE_LEN[tag]` verified once above.
    unsafe { OUCH_DISPATCH[tag as usize](buf) }
}

unsafe fn decode_ouch_unsupported(buf: &[u8]) -> Result<(OuchMessage, usize), CodecError> {
    Err(CodecError::UnsupportedMessageType(buf[0]))
}

#[inline(always)]
fn check_appendage(buf_len: usize, base_len: usize, app_len: u16) -> Result<usize, CodecError> {
    let total = base_len
        .checked_add(app_len as usize)
        .ok_or(CodecError::TruncatedMessage {
            expected: usize::MAX,
            actual: buf_len,
        })?;
    if buf_len < total {
        return Err(CodecError::TruncatedMessage {
            expected: total,
            actual: buf_len,
        });
    }
    Ok(total)
}

unsafe fn decode_enter_order(buf: &[u8]) -> Result<(OuchMessage, usize), CodecError> {
    let base = buf.as_ptr();
    // SAFETY: Upfront check guaranteed `buf.len() >= OUCH_LEN_ENTER (50)`.
    unsafe {
        let app_len = read_be_u16_unchecked(base, 48);
        let total = check_appendage(buf.len(), OUCH_LEN_ENTER, app_len)?;
        let msg = OuchEnterOrder {
            user_ref_num: read_be_u32_unchecked(base, 1),
            side: decode_side_lut(*base.add(5))?,
            qty: ouch_qty_to_fixed(read_be_u32_unchecked(base, 6)),
            symbol: read_array_unchecked::<8>(base, 10),
            price: ouch_price_to_fixed(read_be_u64_unchecked(base, 18))?,
            time_in_force: read_be_u32_unchecked(base, 26),
            display: *base.add(30),
            capacity: *base.add(31),
            intermarket_sweep_eligibility: *base.add(32),
            cross_type: *base.add(33),
            cl_ord_id: read_array_unchecked::<14>(base, 34),
        };
        Ok((OuchMessage::EnterOrder(msg), total))
    }
}

unsafe fn decode_replace_order(buf: &[u8]) -> Result<(OuchMessage, usize), CodecError> {
    let base = buf.as_ptr();
    // SAFETY: Upfront check guaranteed `buf.len() >= OUCH_LEN_REPLACE (43)`.
    unsafe {
        let app_len = read_be_u16_unchecked(base, 41);
        let total = check_appendage(buf.len(), OUCH_LEN_REPLACE, app_len)?;
        let msg = OuchReplaceOrder {
            orig_user_ref_num: read_be_u32_unchecked(base, 1),
            user_ref_num: read_be_u32_unchecked(base, 5),
            qty: ouch_qty_to_fixed(read_be_u32_unchecked(base, 9)),
            price: ouch_price_to_fixed(read_be_u64_unchecked(base, 13))?,
            time_in_force: read_be_u32_unchecked(base, 21),
            display: *base.add(25),
            intermarket_sweep_eligibility: *base.add(26),
            cl_ord_id: read_array_unchecked::<14>(base, 27),
        };
        Ok((OuchMessage::ReplaceOrder(msg), total))
    }
}

unsafe fn decode_cancel_order(buf: &[u8]) -> Result<(OuchMessage, usize), CodecError> {
    let base = buf.as_ptr();
    // SAFETY: Upfront check guaranteed `buf.len() >= OUCH_LEN_CANCEL (9)`.
    unsafe {
        let msg = OuchCancelOrder {
            user_ref_num: read_be_u32_unchecked(base, 1),
            qty: ouch_qty_to_fixed(read_be_u32_unchecked(base, 5)),
        };
        Ok((OuchMessage::CancelOrder(msg), OUCH_LEN_CANCEL))
    }
}

unsafe fn decode_executed(buf: &[u8]) -> Result<(OuchMessage, usize), CodecError> {
    let base = buf.as_ptr();
    // SAFETY: Upfront check guaranteed `buf.len() >= OUCH_LEN_EXECUTED (36)`.
    unsafe {
        let app_len = read_be_u16_unchecked(base, 34);
        let total = check_appendage(buf.len(), OUCH_LEN_EXECUTED, app_len)?;
        let msg = OuchExecuted {
            timestamp: TimestampNs(read_be_u64_unchecked(base, 1)),
            user_ref_num: read_be_u32_unchecked(base, 9),
            executed_qty: ouch_qty_to_fixed(read_be_u32_unchecked(base, 13)),
            exec_price: ouch_price_to_fixed(read_be_u64_unchecked(base, 17))?,
            liquidity_flag: *base.add(25),
            match_number: read_be_u64_unchecked(base, 26),
        };
        Ok((OuchMessage::Executed(msg), total))
    }
}

unsafe fn decode_canceled(buf: &[u8]) -> Result<(OuchMessage, usize), CodecError> {
    let base = buf.as_ptr();
    // SAFETY: Upfront check guaranteed `buf.len() >= OUCH_LEN_CANCELED (20)`.
    unsafe {
        let app_len = read_be_u16_unchecked(base, 18);
        let total = check_appendage(buf.len(), OUCH_LEN_CANCELED, app_len)?;
        let msg = OuchCanceled {
            timestamp: TimestampNs(read_be_u64_unchecked(base, 1)),
            user_ref_num: read_be_u32_unchecked(base, 9),
            decrement_qty: ouch_qty_to_fixed(read_be_u32_unchecked(base, 13)),
            reason: *base.add(17),
        };
        Ok((OuchMessage::Canceled(msg), total))
    }
}

/// Zero-allocation OUCH 5.0 wire encoder writing directly into caller-owned `out`.
pub fn encode_ouch_message(msg: &OuchMessage, out: &mut [u8]) -> Result<usize, CodecError> {
    match *msg {
        OuchMessage::EnterOrder(m) => {
            if out.len() < OUCH_LEN_ENTER {
                return Err(CodecError::BufferTooSmall {
                    required: OUCH_LEN_ENTER,
                    actual: out.len(),
                });
            }
            out[0] = b'O';
            out[1..5].copy_from_slice(&m.user_ref_num.to_be_bytes());
            out[5] = side_to_ouch_byte(m.side);

            out[6..10].copy_from_slice(&fixed_to_ouch_qty(m.qty)?.to_be_bytes());
            out[10..18].copy_from_slice(&m.symbol);

            out[18..26].copy_from_slice(&fixed_to_ouch_price(m.price)?.to_be_bytes());

            out[26..30].copy_from_slice(&m.time_in_force.to_be_bytes());
            out[30] = m.display;
            out[31] = m.capacity;
            out[32] = m.intermarket_sweep_eligibility;
            out[33] = m.cross_type;
            out[34..48].copy_from_slice(&m.cl_ord_id);
            out[48..50].copy_from_slice(&0u16.to_be_bytes());
            Ok(OUCH_LEN_ENTER)
        }
        OuchMessage::ReplaceOrder(m) => {
            if out.len() < OUCH_LEN_REPLACE {
                return Err(CodecError::BufferTooSmall {
                    required: OUCH_LEN_REPLACE,
                    actual: out.len(),
                });
            }
            out[0] = b'U';

            out[1..5].copy_from_slice(&m.orig_user_ref_num.to_be_bytes());
            out[5..9].copy_from_slice(&m.user_ref_num.to_be_bytes());

            out[9..13].copy_from_slice(&fixed_to_ouch_qty(m.qty)?.to_be_bytes());

            out[13..21].copy_from_slice(&fixed_to_ouch_price(m.price)?.to_be_bytes());

            out[21..25].copy_from_slice(&m.time_in_force.to_be_bytes());
            out[25] = m.display;
            out[26] = m.intermarket_sweep_eligibility;
            out[27..41].copy_from_slice(&m.cl_ord_id);
            out[41..43].copy_from_slice(&0u16.to_be_bytes());
            Ok(OUCH_LEN_REPLACE)
        }
        OuchMessage::CancelOrder(m) => {
            if out.len() < OUCH_LEN_CANCEL {
                return Err(CodecError::BufferTooSmall {
                    required: OUCH_LEN_CANCEL,
                    actual: out.len(),
                });
            }
            out[0] = b'X';
            out[1..5].copy_from_slice(&m.user_ref_num.to_be_bytes());

            out[5..9].copy_from_slice(&fixed_to_ouch_qty(m.qty)?.to_be_bytes());
            Ok(OUCH_LEN_CANCEL)
        }
        OuchMessage::Executed(m) => {
            if out.len() < OUCH_LEN_EXECUTED {
                return Err(CodecError::BufferTooSmall {
                    required: OUCH_LEN_EXECUTED,
                    actual: out.len(),
                });
            }
            out[0] = b'E';

            out[1..9].copy_from_slice(&m.timestamp.as_nanos().to_be_bytes());
            out[9..13].copy_from_slice(&m.user_ref_num.to_be_bytes());

            out[13..17].copy_from_slice(&fixed_to_ouch_qty(m.executed_qty)?.to_be_bytes());

            out[17..25].copy_from_slice(&fixed_to_ouch_price(m.exec_price)?.to_be_bytes());
            out[25] = m.liquidity_flag;

            out[26..34].copy_from_slice(&m.match_number.to_be_bytes());
            out[34..36].copy_from_slice(&0u16.to_be_bytes());
            Ok(OUCH_LEN_EXECUTED)
        }
        OuchMessage::Canceled(m) => {
            if out.len() < OUCH_LEN_CANCELED {
                return Err(CodecError::BufferTooSmall {
                    required: OUCH_LEN_CANCELED,
                    actual: out.len(),
                });
            }
            out[0] = b'C';

            out[1..9].copy_from_slice(&m.timestamp.as_nanos().to_be_bytes());
            out[9..13].copy_from_slice(&m.user_ref_num.to_be_bytes());
            out[13..17].copy_from_slice(&fixed_to_ouch_qty(m.decrement_qty)?.to_be_bytes());
            out[17] = m.reason;
            out[18..20].copy_from_slice(&0u16.to_be_bytes());
            Ok(OUCH_LEN_CANCELED)
        }
    }
}
