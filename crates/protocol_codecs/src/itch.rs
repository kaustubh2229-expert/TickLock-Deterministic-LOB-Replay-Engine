use crate::{
    decode_side_lut, read_array_unchecked, read_be_u16_unchecked, read_be_u32_unchecked,
    read_be_u48_unchecked, read_be_u64_unchecked, AddOrderPayload, CodecError, EventKind,
    NormalizedEvent, OrderCancelPayload, OrderExecutedPayload, OrderReplacePayload, ProtocolId,
    StockDirectoryPayload, TradePayload, EMPTY_SYMBOL,
};
use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};

/// ITCH 5.0 prices use 4 implied decimal places (`10^-4`); multiply by `10^4` for `10^-8` `Price`.
pub const ITCH_PRICE_TO_1E8: i64 = 10_000;

/// Fixed-capacity, zero-allocation mapping from 16-bit ITCH `stock_locate` to `[u8; 8]` symbol.
pub struct StockLocateTable<const CAP: usize = 4096> {
    symbols: [[u8; 8]; CAP],
    present: [u8; CAP],
}

impl<const CAP: usize> Default for StockLocateTable<CAP> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const CAP: usize> StockLocateTable<CAP> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            symbols: [EMPTY_SYMBOL; CAP],
            present: [0u8; CAP],
        }
    }

    #[inline]
    pub fn insert(&mut self, stock_locate: u16, symbol: [u8; 8]) {
        let idx = stock_locate as usize;
        if idx < CAP {
            self.symbols[idx] = symbol;
            self.present[idx] = 1;
        }
    }

    #[inline]
    #[must_use]
    pub fn get(&self, stock_locate: u16) -> Option<[u8; 8]> {
        let idx = stock_locate as usize;
        if idx < CAP && self.present[idx] != 0 {
            Some(self.symbols[idx])
        } else {
            None
        }
    }

    #[inline]
    #[must_use]
    pub fn get_or_empty(&self, stock_locate: u16) -> [u8; 8] {
        let idx = stock_locate as usize;
        if idx < CAP && self.present[idx] != 0 {
            self.symbols[idx]
        } else {
            EMPTY_SYMBOL
        }
    }
}

/// Exact NASDAQ ITCH 5.0 wire byte lengths indexed by message-type byte (`0` = unsupported).
pub const ITCH_MSG_LEN: [u8; 256] = {
    let mut tbl = [0u8; 256];
    tbl[b'S' as usize] = 12;
    tbl[b'R' as usize] = 39;
    tbl[b'A' as usize] = 36;
    tbl[b'F' as usize] = 40;
    tbl[b'E' as usize] = 31;
    tbl[b'C' as usize] = 36;
    tbl[b'X' as usize] = 23;
    tbl[b'D' as usize] = 19;
    tbl[b'U' as usize] = 35;
    tbl[b'P' as usize] = 44;
    tbl[b'Q' as usize] = 40;
    tbl
};

/// Returns the fixed wire length of an ITCH 5.0 message type byte, or `0` if unsupported.
#[inline(always)]
#[must_use]
pub const fn itch_message_len(msg_type: u8) -> usize {
    ITCH_MSG_LEN[msg_type as usize] as usize
}

/// Jump-table handler signature.
///
/// SAFETY contract: `base` points to at least `ITCH_MSG_LEN[msg_type]` readable bytes.
type ItchDecodeFn = unsafe fn(*const u8) -> Result<NormalizedEvent, CodecError>;

const ITCH_DISPATCH: [ItchDecodeFn; 256] = {
    let mut tbl: [ItchDecodeFn; 256] = [decode_unsupported; 256];
    tbl[b'S' as usize] = decode_s;
    tbl[b'R' as usize] = decode_r;
    tbl[b'A' as usize] = decode_a;
    tbl[b'F' as usize] = decode_f;
    tbl[b'E' as usize] = decode_e;
    tbl[b'C' as usize] = decode_c;
    tbl[b'X' as usize] = decode_x;
    tbl[b'D' as usize] = decode_d;
    tbl[b'U' as usize] = decode_u;
    tbl[b'P' as usize] = decode_p;
    tbl[b'Q' as usize] = decode_q;
    tbl
};

#[inline(always)]
const fn itch_price_to_fixed(raw_1e4: u32) -> Price {
    // Max u32 * 10_000 = 4.29e13 << i64::MAX (9.22e18); never overflows.
    Price::from_raw((raw_1e4 as i64) * ITCH_PRICE_TO_1E8)
}

#[inline(always)]
const fn itch_shares_u32_to_fixed(shares: u32) -> Qty {
    // Max u32 * 10^8 = 4.29e17 << i64::MAX (9.22e18); never overflows.
    Qty::from_raw((shares as i64) * SCALE_FACTOR)
}

#[inline(always)]
const fn itch_shares_u64_to_fixed(shares: u64) -> Result<Qty, CodecError> {
    let max_whole = (i64::MAX / SCALE_FACTOR) as u64;
    if shares > max_whole {
        return Err(CodecError::QtyOverflow);
    }
    Ok(Qty::from_raw((shares as i64) * SCALE_FACTOR))
}

/// Decodes a single NASDAQ ITCH 5.0 message from `buf` via jump-table dispatch with one upfront
/// bounds check. Automatically registers `'R'` Stock Directory records into `symbols`.
#[inline]
pub fn decode_itch_message<const CAP: usize>(
    buf: &[u8],
    symbols: &mut StockLocateTable<CAP>,
) -> Result<(NormalizedEvent, usize), CodecError> {
    if buf.is_empty() {
        return Err(CodecError::EmptyBuffer);
    }
    let tag = buf[0];
    let expected = ITCH_MSG_LEN[tag as usize] as usize;
    if expected == 0 {
        return Err(CodecError::UnsupportedMessageType(tag));
    }
    if buf.len() < expected {
        return Err(CodecError::TruncatedMessage {
            expected,
            actual: buf.len(),
        });
    }

    // SAFETY: `buf.len() >= expected == ITCH_MSG_LEN[tag]`, verified once above.
    let ev = unsafe { ITCH_DISPATCH[tag as usize](buf.as_ptr())? };

    if ev.kind == EventKind::StockDirectory {
        if let Some(dir) = ev.as_directory() {
            symbols.insert(ev.symbol_id.0 as u16, dir.symbol);
        }
    }

    Ok((ev, expected))
}

unsafe fn decode_unsupported(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: `buf.is_empty()` was checked by caller.
    Err(CodecError::UnsupportedMessageType(unsafe { *base }))
}

#[inline(always)]
unsafe fn read_itch_header(base: *const u8) -> (SymbolId, u16, TimestampNs) {
    // SAFETY: Every valid ITCH 5.0 message has length >= 12 bytes covering offsets 1..11.
    unsafe {
        let locate = read_be_u16_unchecked(base, 1) as u32;
        let tracking = read_be_u16_unchecked(base, 3);
        let ts = read_be_u48_unchecked(base, 5);
        (SymbolId(locate), tracking, TimestampNs(ts))
    }
}

/// `'S'` System Event (12 bytes).
unsafe fn decode_s(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 12 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let event_code = *base.add(11);
        Ok(NormalizedEvent::system_event(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            event_code,
        ))
    }
}

/// `'R'` Stock Directory (39 bytes).
unsafe fn decode_r(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 39 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let dir = StockDirectoryPayload {
            symbol: read_array_unchecked::<8>(base, 11),
            round_lot_size: read_be_u32_unchecked(base, 21),
            etp_leverage_factor: read_be_u32_unchecked(base, 34),
            market_category: *base.add(19),
            financial_status: *base.add(20),
            round_lots_only: *base.add(25),
            issue_classification: *base.add(26),
            issue_sub_type: read_array_unchecked::<2>(base, 27),
            authenticity: *base.add(29),
            short_sale_threshold: *base.add(30),
            ipo_flag: *base.add(31),
            luld_tier: *base.add(32),
            etp_flag: *base.add(33),
            inverse_indicator: *base.add(38),
            _pad: [0u8; 20],
        };
        Ok(NormalizedEvent::stock_directory(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            dir,
        ))
    }
}

/// `'A'` Add Order - No MPID Attribution (36 bytes).
unsafe fn decode_a(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 36 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let side = decode_side_lut(*base.add(19))?;
        let add = AddOrderPayload {
            order_id: OrderId(read_be_u64_unchecked(base, 11)),
            price: itch_price_to_fixed(read_be_u32_unchecked(base, 32)),
            qty: itch_shares_u32_to_fixed(read_be_u32_unchecked(base, 20)),
            symbol: read_array_unchecked::<8>(base, 24),
            mpid: *b"    ",
            time_in_force: 0,
            side,
            has_mpid: 0,
            display: b'Y',
            capacity: 0,
            flags: 0,
        };
        Ok(NormalizedEvent::add_order(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            add,
        ))
    }
}

/// `'F'` Add Order - MPID Attribution (40 bytes).
unsafe fn decode_f(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 40 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let side = decode_side_lut(*base.add(19))?;
        let add = AddOrderPayload {
            order_id: OrderId(read_be_u64_unchecked(base, 11)),
            price: itch_price_to_fixed(read_be_u32_unchecked(base, 32)),
            qty: itch_shares_u32_to_fixed(read_be_u32_unchecked(base, 20)),
            symbol: read_array_unchecked::<8>(base, 24),
            mpid: read_array_unchecked::<4>(base, 36),
            time_in_force: 0,
            side,
            has_mpid: 1,
            display: b'Y',
            capacity: 0,
            flags: 0,
        };
        Ok(NormalizedEvent::add_order(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            add,
        ))
    }
}

/// `'E'` Order Executed (31 bytes).
unsafe fn decode_e(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 31 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let exec = OrderExecutedPayload {
            order_id: OrderId(read_be_u64_unchecked(base, 11)),
            match_number: read_be_u64_unchecked(base, 23),
            exec_price: Price::ZERO,
            exec_qty: itch_shares_u32_to_fixed(read_be_u32_unchecked(base, 19)),
            liquidity_flag: 0,
            printable: b'Y',
            has_price: 0,
            _pad: [0u8; 13],
        };
        Ok(NormalizedEvent::order_executed(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            exec,
        ))
    }
}

/// `'C'` Order Executed With Price (36 bytes).
unsafe fn decode_c(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 36 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let exec = OrderExecutedPayload {
            order_id: OrderId(read_be_u64_unchecked(base, 11)),
            match_number: read_be_u64_unchecked(base, 23),
            exec_price: itch_price_to_fixed(read_be_u32_unchecked(base, 32)),
            exec_qty: itch_shares_u32_to_fixed(read_be_u32_unchecked(base, 19)),
            liquidity_flag: 0,
            printable: *base.add(31),
            has_price: 1,
            _pad: [0u8; 13],
        };
        Ok(NormalizedEvent::order_executed(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            exec,
        ))
    }
}

/// `'X'` Order Cancel (23 bytes).
unsafe fn decode_x(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 23 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let cancel = OrderCancelPayload {
            order_id: OrderId(read_be_u64_unchecked(base, 11)),
            canceled_qty: itch_shares_u32_to_fixed(read_be_u32_unchecked(base, 19)),
            reason: 0,
            is_full_delete: 0,
            _pad: [0u8; 30],
        };
        Ok(NormalizedEvent::order_cancel(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            cancel,
        ))
    }
}

/// `'D'` Order Delete (19 bytes).
unsafe fn decode_d(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 19 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let cancel = OrderCancelPayload {
            order_id: OrderId(read_be_u64_unchecked(base, 11)),
            canceled_qty: Qty::ZERO,
            reason: 0,
            is_full_delete: 1,
            _pad: [0u8; 30],
        };
        Ok(NormalizedEvent::order_cancel(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            cancel,
        ))
    }
}

/// `'U'` Order Replace (35 bytes).
unsafe fn decode_u(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 35 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let replace = OrderReplacePayload {
            orig_order_id: OrderId(read_be_u64_unchecked(base, 11)),
            new_order_id: OrderId(read_be_u64_unchecked(base, 19)),
            new_price: itch_price_to_fixed(read_be_u32_unchecked(base, 31)),
            new_qty: itch_shares_u32_to_fixed(read_be_u32_unchecked(base, 27)),
            time_in_force: 0,
            display: b'Y',
            _pad: [0u8; 11],
        };
        Ok(NormalizedEvent::order_replace(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            replace,
        ))
    }
}

/// `'P'` Trade Message - Non-Cross (44 bytes).
unsafe fn decode_p(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 44 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let side = decode_side_lut(*base.add(19))?;
        let trade = TradePayload {
            order_id: OrderId(read_be_u64_unchecked(base, 11)),
            match_number: read_be_u64_unchecked(base, 36),
            price: itch_price_to_fixed(read_be_u32_unchecked(base, 32)),
            qty: itch_shares_u32_to_fixed(read_be_u32_unchecked(base, 20)),
            symbol: read_array_unchecked::<8>(base, 24),
            side,
            cross_type: 0,
            is_cross: 0,
            _pad: [0u8; 5],
        };
        Ok(NormalizedEvent::trade(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            trade,
        ))
    }
}

/// `'Q'` Cross Trade Message (40 bytes).
unsafe fn decode_q(base: *const u8) -> Result<NormalizedEvent, CodecError> {
    // SAFETY: Upfront check guaranteed >= 40 bytes.
    unsafe {
        let (sym_id, tracking, ts) = read_itch_header(base);
        let qty = itch_shares_u64_to_fixed(read_be_u64_unchecked(base, 11))?;
        let trade = TradePayload {
            order_id: OrderId(0),
            match_number: read_be_u64_unchecked(base, 31),
            price: itch_price_to_fixed(read_be_u32_unchecked(base, 27)),
            qty,
            symbol: read_array_unchecked::<8>(base, 19),
            side: Side::Bid,
            cross_type: *base.add(39),
            is_cross: 1,
            _pad: [0u8; 5],
        };
        Ok(NormalizedEvent::trade(
            ProtocolId::Itch50,
            ts,
            sym_id,
            tracking,
            trade,
        ))
    }
}

// --- Zero-allocation ITCH 5.0 wire encoder (for synthetic replay generation & round-trip tests) ---

#[inline]
fn write_itch_header(out: &mut [u8], msg_type: u8, ev: &NormalizedEvent) {
    out[0] = msg_type;
    out[1..3].copy_from_slice(&(ev.symbol_id.0 as u16).to_be_bytes());
    out[3..5].copy_from_slice(&ev.tracking_num.to_be_bytes());
    let ts_bytes = ev.timestamp.as_nanos().to_be_bytes();
    out[5..11].copy_from_slice(&ts_bytes[2..8]);
}

#[inline]
fn fixed_price_to_itch_u32(p: Price) -> Result<u32, CodecError> {
    let raw = p.raw();
    if raw < 0 {
        return Err(CodecError::PriceOverflow);
    }
    u32::try_from(raw / ITCH_PRICE_TO_1E8).map_err(|_| CodecError::PriceOverflow)
}

#[inline]
fn fixed_qty_to_itch_u32(q: Qty) -> Result<u32, CodecError> {
    let raw = q.raw();
    if raw < 0 {
        return Err(CodecError::QtyOverflow);
    }
    u32::try_from(raw / SCALE_FACTOR).map_err(|_| CodecError::QtyOverflow)
}

#[inline]
fn fixed_qty_to_itch_u64(q: Qty) -> Result<u64, CodecError> {
    let raw = q.raw();
    if raw < 0 {
        return Err(CodecError::QtyOverflow);
    }
    Ok((raw / SCALE_FACTOR) as u64)
}

#[inline]
const fn side_to_itch_byte(side: Side) -> u8 {
    match side {
        Side::Bid => b'B',
        Side::Ask => b'S',
    }
}

/// Encodes a `NormalizedEvent` back into its canonical NASDAQ ITCH 5.0 binary representation.
pub fn encode_itch_event(ev: &NormalizedEvent, out: &mut [u8]) -> Result<usize, CodecError> {
    match ev.kind {
        EventKind::SystemEvent => {
            let sys = ev
                .as_system()
                .ok_or(CodecError::UnsupportedMessageType(0))?;
            if out.len() < 12 {
                return Err(CodecError::BufferTooSmall {
                    required: 12,
                    actual: out.len(),
                });
            }
            write_itch_header(out, b'S', ev);
            out[11] = sys.event_code;
            Ok(12)
        }
        EventKind::StockDirectory => {
            let dir = ev
                .as_directory()
                .ok_or(CodecError::UnsupportedMessageType(0))?;
            if out.len() < 39 {
                return Err(CodecError::BufferTooSmall {
                    required: 39,
                    actual: out.len(),
                });
            }
            write_itch_header(out, b'R', ev);
            out[11..19].copy_from_slice(&dir.symbol);
            out[19] = dir.market_category;
            out[20] = dir.financial_status;

            out[21..25].copy_from_slice(&dir.round_lot_size.to_be_bytes());
            out[25] = dir.round_lots_only;
            out[26] = dir.issue_classification;
            out[27..29].copy_from_slice(&dir.issue_sub_type);
            out[29] = dir.authenticity;
            out[30] = dir.short_sale_threshold;
            out[31] = dir.ipo_flag;
            out[32] = dir.luld_tier;
            out[33] = dir.etp_flag;

            out[34..38].copy_from_slice(&dir.etp_leverage_factor.to_be_bytes());
            out[38] = dir.inverse_indicator;
            Ok(39)
        }
        EventKind::AddOrder => {
            let add = ev.as_add().ok_or(CodecError::UnsupportedMessageType(0))?;
            let (tag, len) = if add.has_mpid != 0 {
                (b'F', 40)
            } else {
                (b'A', 36)
            };
            if out.len() < len {
                return Err(CodecError::BufferTooSmall {
                    required: len,
                    actual: out.len(),
                });
            }
            write_itch_header(out, tag, ev);

            out[11..19].copy_from_slice(&add.order_id.0.to_be_bytes());
            out[19] = side_to_itch_byte(add.side);
            out[20..24].copy_from_slice(&fixed_qty_to_itch_u32(add.qty)?.to_be_bytes());
            out[24..32].copy_from_slice(&add.symbol);

            out[32..36].copy_from_slice(&fixed_price_to_itch_u32(add.price)?.to_be_bytes());
            if add.has_mpid != 0 {
                out[36..40].copy_from_slice(&add.mpid);
            }
            Ok(len)
        }
        EventKind::OrderExecuted => {
            let ex = ev
                .as_executed()
                .ok_or(CodecError::UnsupportedMessageType(0))?;
            let (tag, len) = if ex.has_price != 0 {
                (b'C', 36)
            } else {
                (b'E', 31)
            };
            if out.len() < len {
                return Err(CodecError::BufferTooSmall {
                    required: len,
                    actual: out.len(),
                });
            }
            write_itch_header(out, tag, ev);
            out[11..19].copy_from_slice(&ex.order_id.0.to_be_bytes());

            out[19..23].copy_from_slice(&fixed_qty_to_itch_u32(ex.exec_qty)?.to_be_bytes());

            out[23..31].copy_from_slice(&ex.match_number.to_be_bytes());
            if ex.has_price != 0 {
                out[31] = ex.printable;

                out[32..36].copy_from_slice(&fixed_price_to_itch_u32(ex.exec_price)?.to_be_bytes());
            }
            Ok(len)
        }
        EventKind::OrderCancel => {
            let cx = ev
                .as_cancel()
                .ok_or(CodecError::UnsupportedMessageType(0))?;
            let (tag, len) = if cx.is_full_delete != 0 {
                (b'D', 19)
            } else {
                (b'X', 23)
            };
            if out.len() < len {
                return Err(CodecError::BufferTooSmall {
                    required: len,
                    actual: out.len(),
                });
            }
            write_itch_header(out, tag, ev);
            out[11..19].copy_from_slice(&cx.order_id.0.to_be_bytes());
            if cx.is_full_delete == 0 {
                out[19..23].copy_from_slice(&fixed_qty_to_itch_u32(cx.canceled_qty)?.to_be_bytes());
            }
            Ok(len)
        }
        EventKind::OrderReplace => {
            let rep = ev
                .as_replace()
                .ok_or(CodecError::UnsupportedMessageType(0))?;
            if out.len() < 35 {
                return Err(CodecError::BufferTooSmall {
                    required: 35,
                    actual: out.len(),
                });
            }
            write_itch_header(out, b'U', ev);

            out[11..19].copy_from_slice(&rep.orig_order_id.0.to_be_bytes());

            out[19..27].copy_from_slice(&rep.new_order_id.0.to_be_bytes());

            out[27..31].copy_from_slice(&fixed_qty_to_itch_u32(rep.new_qty)?.to_be_bytes());

            out[31..35].copy_from_slice(&fixed_price_to_itch_u32(rep.new_price)?.to_be_bytes());
            Ok(35)
        }
        EventKind::Trade => {
            let tr = ev.as_trade().ok_or(CodecError::UnsupportedMessageType(0))?;
            if tr.is_cross != 0 {
                if out.len() < 40 {
                    return Err(CodecError::BufferTooSmall {
                        required: 40,
                        actual: out.len(),
                    });
                }
                write_itch_header(out, b'Q', ev);

                out[11..19].copy_from_slice(&fixed_qty_to_itch_u64(tr.qty)?.to_be_bytes());
                out[19..27].copy_from_slice(&tr.symbol);

                out[27..31].copy_from_slice(&fixed_price_to_itch_u32(tr.price)?.to_be_bytes());

                out[31..39].copy_from_slice(&tr.match_number.to_be_bytes());
                out[39] = tr.cross_type;
                Ok(40)
            } else {
                if out.len() < 44 {
                    return Err(CodecError::BufferTooSmall {
                        required: 44,
                        actual: out.len(),
                    });
                }
                write_itch_header(out, b'P', ev);

                out[11..19].copy_from_slice(&tr.order_id.0.to_be_bytes());
                out[19] = side_to_itch_byte(tr.side);

                out[20..24].copy_from_slice(&fixed_qty_to_itch_u32(tr.qty)?.to_be_bytes());
                out[24..32].copy_from_slice(&tr.symbol);

                out[32..36].copy_from_slice(&fixed_price_to_itch_u32(tr.price)?.to_be_bytes());

                out[36..44].copy_from_slice(&tr.match_number.to_be_bytes());
                Ok(44)
            }
        }
        EventKind::Empty => Err(CodecError::UnsupportedMessageType(0)),
    }
}
