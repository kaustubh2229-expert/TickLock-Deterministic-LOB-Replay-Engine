use crate::{
     decode_side_lut, AddOrderPayload, CodecError, EventKind,
NormalizedEvent, OrderCancelPayload,
     ProtocolId, TradePayload, EMPTY_SYMBOL,
};
use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs};

pub const MAX_TEMPLATES: usize = 16;
pub const MAX_DICT_SLOTS: usize = 32;

const POW10_I128: [i128; 19] = [
     1,
     10,
     100,
     1_000,
     10_000,
     100_000,
     1_000_000,
     10_000_000,
     100_000_000,
     1_000_000_000,
     10_000_000_000,
     100_000_000_000,
     1_000_000_000_000,
     10_000_000_000_000,
   100_000_000_000_000,
   1_000_000_000_000_000,
   10_000_000_000_000_000,
   100_000_000_000_000_000,
   1_000_000_000_000_000_000,
];

/// FAST field compression operator.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FastFieldOp {
    None,
    Constant(i64),
    Default(i64),
    Copy,
    Increment,
    Delta,
}

impl FastFieldOp {
    /// Returns `true` if this field consumes 1 bit in the message PMAP.
    #[inline]
    #[must_use]
    pub const fn uses_pmap_bit(self) -> bool {
        matches!(self, Self::Default(_) | Self::Copy |
Self::Increment)
    }
}

/// Target slot inside `NormalizedEvent` populated by a FAST template field.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FastFieldKind {
    TimestampNs,
    SymbolId,
    TrackingNum,
    OrderId,
    MatchNumber,
    PriceDecimal,
    QtyDecimal,
    SideByte,
    SymbolAscii8,
    CancelReason,
}

/// Compile-time specification of one field in a `FastTemplate`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FastFieldSpec {
    pub kind: FastFieldKind,
    pub op: FastFieldOp,
    pub dict_slot: u8,
    /// Fixed decimal exponent used when `kind` is `PriceDecimal` or `QtyDecimal`
    /// (e.g., `-4` for `10^-4`, `-8` for `10^-8`).
    pub fixed_exponent: i8,
}

/// Declarative FAST/FIX message template mapped directly to a `NormalizedEvent` variant.
#[derive(Copy, Clone, Debug)]
pub struct FastTemplate {
    pub template_id: u32,
    pub event_kind: EventKind,
    pub fields: &'static [FastFieldSpec],
}

/// Built-in Template 1: Incremental Add Order (Copy symbol/side, Increment order_id, Delta ts/price).
pub const TEMPLATE_ADD_ORDER: FastTemplate = FastTemplate {
    template_id: 1,
    event_kind: EventKind::AddOrder,
    fields: &[
        FastFieldSpec {
            kind: FastFieldKind::TimestampNs,
            op: FastFieldOp::Delta,
            dict_slot: 0,
            fixed_exponent: 0,
        },
        FastFieldSpec {
            kind: FastFieldKind::SymbolId,
            op: FastFieldOp::Copy,
            dict_slot: 1,
            fixed_exponent: 0,
        },
        FastFieldSpec {
            kind: FastFieldKind::SymbolAscii8,
            op: FastFieldOp::Copy,
            dict_slot: 2,
            fixed_exponent: 0,
        },
        FastFieldSpec {
            kind: FastFieldKind::OrderId,
            op: FastFieldOp::Increment,
            dict_slot: 3,
            fixed_exponent: 0,
        },
       FastFieldSpec {
           kind: FastFieldKind::SideByte,
           op: FastFieldOp::Copy,
           dict_slot: 4,
           fixed_exponent: 0,
       },
       FastFieldSpec {
           kind: FastFieldKind::PriceDecimal,
           op: FastFieldOp::Delta,
           dict_slot: 5,
           fixed_exponent: -8,
       },
       FastFieldSpec {
           kind: FastFieldKind::QtyDecimal,
           op: FastFieldOp::Default(100_000_000),
           dict_slot: 6,
           fixed_exponent: -8,
       },
    ],
};

/// Built-in Template 2: Trade Report (Delta ts/price, Increment match_number, Copy symbol/side).
pub const TEMPLATE_TRADE: FastTemplate = FastTemplate {
    template_id: 2,
    event_kind: EventKind::Trade,
    fields: &[
        FastFieldSpec {
            kind: FastFieldKind::TimestampNs,
            op: FastFieldOp::Delta,
            dict_slot: 0,
            fixed_exponent: 0,
        },
        FastFieldSpec {
            kind: FastFieldKind::SymbolId,
            op: FastFieldOp::Copy,
            dict_slot: 1,
            fixed_exponent: 0,
        },
        FastFieldSpec {
            kind: FastFieldKind::SymbolAscii8,
            op: FastFieldOp::Copy,
            dict_slot: 2,
            fixed_exponent: 0,
        },
        FastFieldSpec {
            kind: FastFieldKind::OrderId,
            op: FastFieldOp::None,
             dict_slot: 7,
             fixed_exponent: 0,
         },
         FastFieldSpec {
             kind: FastFieldKind::MatchNumber,
             op: FastFieldOp::Increment,
             dict_slot: 8,
             fixed_exponent: 0,
         },
         FastFieldSpec {
             kind: FastFieldKind::SideByte,
             op: FastFieldOp::Copy,
             dict_slot: 4,
             fixed_exponent: 0,
         },
         FastFieldSpec {
             kind: FastFieldKind::PriceDecimal,
             op: FastFieldOp::Delta,
             dict_slot: 5,
             fixed_exponent: -8,
         },
         FastFieldSpec {
             kind: FastFieldKind::QtyDecimal,
             op: FastFieldOp::None,
             dict_slot: 9,
             fixed_exponent: -8,
         },
   ],
};

/// Built-in Template 3: Cancel Order (Delta ts, Copy symbol_id, Constant reason = b'U').
pub const TEMPLATE_CANCEL_ORDER: FastTemplate = FastTemplate {
    template_id: 3,
    event_kind: EventKind::OrderCancel,
    fields: &[
        FastFieldSpec {
            kind: FastFieldKind::TimestampNs,
            op: FastFieldOp::Delta,
            dict_slot: 0,
            fixed_exponent: 0,
        },
        FastFieldSpec {
            kind: FastFieldKind::SymbolId,
            op: FastFieldOp::Copy,
            dict_slot: 1,
            fixed_exponent: 0,
        },
        FastFieldSpec {
            kind: FastFieldKind::OrderId,
            op: FastFieldOp::Delta,
            dict_slot: 3,
            fixed_exponent: 0,
        },
        FastFieldSpec {
            kind: FastFieldKind::QtyDecimal,
            op: FastFieldOp::Default(0),
            dict_slot: 6,
            fixed_exponent: -8,
        },
        FastFieldSpec {
            kind: FastFieldKind::CancelReason,
            op: FastFieldOp::Constant(b'U' as i64),
            dict_slot: 10,
            fixed_exponent: 0,
        },
    ],
};

/// Fixed-size zero-allocation FAST field dictionary.
#[derive(Copy, Clone, Debug)]
pub struct FastDictionary {
    values: [i64; MAX_DICT_SLOTS],
    symbols: [[u8; 8]; MAX_DICT_SLOTS],
    assigned: u32,
    last_template_id: u32,
}

impl Default for FastDictionary {
    fn default() -> Self {
        Self::new()
    }
}

impl FastDictionary {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            values: [0i64; MAX_DICT_SLOTS],
            symbols: [EMPTY_SYMBOL; MAX_DICT_SLOTS],
            assigned: 0,
            last_template_id: 0,
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    #[inline]
    fn is_assigned(&self, slot: u8) -> bool {
        (self.assigned & (1u32 << slot)) != 0
    }

    #[inline]
    fn set_int(&mut self, slot: u8, val: i64) {
        self.values[slot as usize] = val;
        self.assigned |= 1u32 << slot;
    }

    #[inline]
    fn set_sym(&mut self, slot: u8, sym: [u8; 8]) {
        self.symbols[slot as usize] = sym;
        self.assigned |= 1u32 << slot;
    }
}

/// Fixed-capacity template lookup table indexed directly by `template_id` (`0..MAX_TEMPLATES`).
#[derive(Copy, Clone, Debug)]
pub struct FastTemplateRegistry {
    slots: [Option<&'static FastTemplate>; MAX_TEMPLATES],
}

impl Default for FastTemplateRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl FastTemplateRegistry {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            slots: [None; MAX_TEMPLATES],
        }
    }

    #[must_use]
    pub const fn with_builtins() -> Self {
        let mut reg = Self::empty();
        reg.slots[TEMPLATE_ADD_ORDER.template_id as usize] =
Some(&TEMPLATE_ADD_ORDER);
        reg.slots[TEMPLATE_TRADE.template_id as usize] =
Some(&TEMPLATE_TRADE);
        reg.slots[TEMPLATE_CANCEL_ORDER.template_id as usize] =
Some(&TEMPLATE_CANCEL_ORDER);
        reg
    }

    pub fn register(&mut self, template: &'static FastTemplate) ->
Result<(), CodecError> {
        let idx = template.template_id as usize;
        if idx >= MAX_TEMPLATES {
             return
Err(CodecError::UnknownTemplate(template.template_id));
        }
        self.slots[idx] = Some(template);
        Ok(())
    }

    #[inline(always)]
    #[must_use]
    pub fn get(&self, template_id: u32) -> Option<&'static
FastTemplate> {
        let idx = template_id as usize;
        if idx < MAX_TEMPLATES {
             self.slots[idx]
        } else {
             None
        }
    }
}

// --- Stop-Bit Encoded (SBE) FAST wire primitives ---

/// Decodes a Stop-Bit Encoded unsigned 64-bit integer from `buf[*pos..]`.
#[inline]
pub fn decode_fast_u64(buf: &[u8], pos: &mut usize) -> Result<u64,
CodecError> {
    let mut val = 0u64;
    let mut count = 0usize;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        count += 1;
        if count > 10 {
             return Err(CodecError::MalformedVarint);
        }
        val = (val << 7) | ((b & 0x7F) as u64);
       if (b & 0x80) != 0 {
           return Ok(val);
       }
   }
   Err(CodecError::TruncatedMessage {
       expected: *pos + 1,
       actual: buf.len(),
   })
}

/// Encodes a Stop-Bit Encoded unsigned 64-bit integer into `out[*pos..]`.
#[inline]
pub fn encode_fast_u64(val: u64, out: &mut [u8], pos: &mut usize) ->
Result<(), CodecError> {
    let mut tmp = [0u8; 10];
    let mut n = 1usize;
    tmp[0] = ((val & 0x7F) as u8) | 0x80;
    let mut rem = val >> 7;
    while rem != 0 {
        tmp[n] = (rem & 0x7F) as u8;
        rem >>= 7;
        n += 1;
    }
    if *pos + n > out.len() {
        return Err(CodecError::BufferTooSmall {
             required: *pos + n,
             actual: out.len(),
        });
    }
    for i in (0..n).rev() {
        out[*pos] = tmp[i];
        *pos += 1;
    }
    Ok(())
}

/// Decodes a Stop-Bit Encoded signed 64-bit two's-complement integer with branchless sign extension.
#[inline]
pub fn decode_fast_i64(buf: &[u8], pos: &mut usize) -> Result<i64,
CodecError> {
    if *pos >= buf.len() {
        return Err(CodecError::TruncatedMessage {
             expected: *pos + 1,
             actual: buf.len(),
        });
    }
    let first = buf[*pos];
    *pos += 1;

    // Branchless sign extension from bit 6 (0x40) of the first byte.
    let sign_ext = -(((first >> 6) & 1) as i64);
    let mut val = (((sign_ext as u64).wrapping_shl(7)) | ((first &
0x7F) as u64)) as i64;
    if (first & 0x80) != 0 {
         return Ok(val);
    }

    let mut count = 1usize;
    while *pos < buf.len() {
         let b = buf[*pos];
         *pos += 1;
         count += 1;
         if count > 10 {
             return Err(CodecError::MalformedVarint);
         }
         val = (((val as u64).wrapping_shl(7)) | ((b & 0x7F) as u64))
as i64;
         if (b & 0x80) != 0 {
             return Ok(val);
         }
    }
    Err(CodecError::TruncatedMessage {
         expected: *pos + 1,
         actual: buf.len(),
    })
}

/// Encodes a Stop-Bit Encoded signed 64-bit integer into `out[*pos..]`.
#[inline]
pub fn encode_fast_i64(val: i64, out: &mut [u8], pos: &mut usize) ->
Result<(), CodecError> {
    let mut byte_count = 10usize;
    let sign_target = if val < 0 { -1i64 } else { 0i64 };
    for k in 1..=9usize {
         let shift = 7 * k - 1;
         if (val >> shift) == sign_target {
             byte_count = k;
             break;
         }
    }

    if *pos + byte_count > out.len() {
         return Err(CodecError::BufferTooSmall {
                required: *pos + byte_count,
                actual: out.len(),
         });
    }

    for i in (0..byte_count).rev() {
        let shift = (i * 7) as u32;
        let mut byte = ((val >> shift) & 0x7F) as u8;
        if i == 0 {
            byte |= 0x80;
        }
        out[*pos] = byte;
        *pos += 1;
    }
    Ok(())
}

/// Decodes a stop-bit-terminated ASCII symbol into a space-padded `[u8; 8]` without allocating.
#[inline]
pub fn decode_fast_ascii8(buf: &[u8], pos: &mut usize) -> Result<[u8;
8], CodecError> {
    let mut sym = EMPTY_SYMBOL;
    let mut idx = 0usize;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        let ch = b & 0x7F;
        if idx < 8 && ch != 0 {
            sym[idx] = ch;
            idx += 1;
        }
        if (b & 0x80) != 0 {
            return Ok(sym);
        }
    }
    Err(CodecError::TruncatedMessage {
        expected: *pos + 1,
        actual: buf.len(),
    })
}

/// Encodes a space-padded `[u8; 8]` ASCII symbol with a trailing stop bit (`0x80`).
#[inline]
pub fn encode_fast_ascii8(sym: [u8; 8], out: &mut [u8], pos: &mut
usize) -> Result<(), CodecError> {
    let mut end = 8usize;
   while end > 0 && (sym[end - 1] == b' ' || sym[end - 1] == 0) {
       end -= 1;
   }
   if end == 0 {
       if *pos + 1 > out.len() {
            return Err(CodecError::BufferTooSmall {
                 required: *pos + 1,
                 actual: out.len(),
            });
       }
       out[*pos] = 0x80;
       *pos += 1;
       return Ok(());
   }
   if *pos + end > out.len() {
       return Err(CodecError::BufferTooSmall {
            required: *pos + end,
            actual: out.len(),
       });
   }
   for i in 0..end {
       let mut b = sym[i] & 0x7F;
       if i + 1 == end {
            b |= 0x80;
       }
       out[*pos] = b;
       *pos += 1;
   }
   Ok(())
}

/// Rescales `(mantissa * 10^exp)` into `10^-8` fixed-point `i64` using pure `i128` integer math.
#[inline]
pub fn scale_decimal_to_1e8(mantissa: i64, exp: i32) -> Result<i64,
CodecError> {
    let shift = exp + 8;
    if !(-18..=18).contains(&shift) {
        return Err(CodecError::DecimalExponentOutOfRange(exp));
    }
    let wide = if shift >= 0 {
        (mantissa as i128)
            .checked_mul(POW10_I128[shift as usize])
            .ok_or(CodecError::PriceOverflow)?
    } else {
        (mantissa as i128) / POW10_I128[(-shift) as usize]
    };
    i64::try_from(wide).map_err(|_| CodecError::PriceOverflow)
}

/// Rescales a `10^-8` fixed-point `i64` back into a FAST mantissa at `fixed_exponent`.
#[inline]
fn unscale_1e8_to_mantissa(raw_1e8: i64, fixed_exp: i8) -> Result<i64,
CodecError> {
    let shift = (fixed_exp as i32) + 8;
    if !(-18..=18).contains(&shift) {
        return Err(CodecError::DecimalExponentOutOfRange(fixed_exp as
i32));
    }
    let wide = if shift >= 0 {
        (raw_1e8 as i128) / POW10_I128[shift as usize]
    } else {
        (raw_1e8 as i128)
            .checked_mul(POW10_I128[(-shift) as usize])
            .ok_or(CodecError::PriceOverflow)?
    };
    i64::try_from(wide).map_err(|_| CodecError::PriceOverflow)
}

/// Zero-allocation FAST Presence Map (PMAP) bit cursor (supports up to 63 presence bits).
struct PmapReader {
    bits: u64,
    total_bits: u32,
    cursor: u32,
}

impl PmapReader {
    #[inline]
    fn decode(buf: &[u8], pos: &mut usize) -> Result<Self, CodecError>
{
        let mut bits = 0u64;
        let mut total_bits = 0u32;
        while *pos < buf.len() {
            let b = buf[*pos];
            *pos += 1;
            if total_bits + 7 > 63 {
                return Err(CodecError::MalformedVarint);
            }
            bits = (bits << 7) | ((b & 0x7F) as u64);
            total_bits += 7;
            if (b & 0x80) != 0 {
                return Ok(Self {
                     bits,
                     total_bits,
                         cursor: 0,
                  });
             }
         }
         Err(CodecError::TruncatedMessage {
             expected: *pos + 1,
             actual: buf.len(),
         })
    }

    #[inline(always)]
    fn next_bit(&mut self) -> bool {
        if self.cursor >= self.total_bits {
            return false;
        }
        let shift = (self.total_bits - 1) - self.cursor;
        self.cursor += 1;
        ((self.bits >> shift) & 1) != 0
    }
}

/// Zero-allocation template-driven FAST/FIX binary decoder.
pub struct FastDecoder {
    registry: FastTemplateRegistry,
    dict: FastDictionary,
}

impl Default for FastDecoder {
    fn default() -> Self {
        Self::new(FastTemplateRegistry::with_builtins())
    }
}

impl FastDecoder {
    #[must_use]
    pub const fn new(registry: FastTemplateRegistry) -> Self {
        Self {
            registry,
            dict: FastDictionary::new(),
        }
    }

    #[inline]
    pub fn reset_dictionary(&mut self) {
        self.dict.reset();
    }

    /// Decodes one FAST message from `buf` into a 64-byte `NormalizedEvent` and returns bytes consumed.
    pub fn decode_message(&mut self, buf: &[u8]) ->
Result<(NormalizedEvent, usize), CodecError> {
        if buf.is_empty() {
            return Err(CodecError::EmptyBuffer);
        }

        let mut pos = 0usize;
        let mut pmap = PmapReader::decode(buf, &mut pos)?;

        // PMAP bit 0 controls TemplateId Copy operator.
        let template_id = if pmap.next_bit() {
            let tid = decode_fast_u64(buf, &mut pos)? as u32;
            self.dict.last_template_id = tid;
            tid
        } else {
            self.dict.last_template_id
        };

        let template = self
            .registry
            .get(template_id)
            .ok_or(CodecError::UnknownTemplate(template_id))?;

        let mut ts = TimestampNs::ZERO;
        let mut symbol_id = SymbolId(0);
        let mut tracking_num = 0u16;
        let mut order_id = OrderId(0);
        let mut match_number = 0u64;
        let mut price = Price::ZERO;
        let mut qty = Qty::ZERO;
        let mut side = Side::Bid;
        let mut symbol = EMPTY_SYMBOL;
        let mut cancel_reason = 0u8;

        for spec in template.fields {
            if (spec.dict_slot as usize) >= MAX_DICT_SLOTS {
                 return Err(CodecError::DictionaryOverflow);
            }

            if matches!(spec.kind, FastFieldKind::SymbolAscii8) {
                 let sym = match spec.op {
                     FastFieldOp::Copy => {
                         if pmap.next_bit() {
                             let s = decode_fast_ascii8(buf, &mut
pos)?;
                             self.dict.set_sym(spec.dict_slot, s);
                             s
                         } else {
                             self.dict.symbols[spec.dict_slot as usize]
                         }
                     }
                     _ => decode_fast_ascii8(buf, &mut pos)?,
                 };
                 symbol = sym;
                 continue;
            }

            let val = self.decode_int_field(spec, &mut pmap, buf, &mut
pos)?;

            match spec.kind {
                FastFieldKind::TimestampNs => ts = TimestampNs(val as
u64),
                 FastFieldKind::SymbolId => symbol_id = SymbolId(val as
u32),
                 FastFieldKind::TrackingNum => tracking_num = val as
u16,
                 FastFieldKind::OrderId => order_id = OrderId(val as
u64),
                 FastFieldKind::MatchNumber => match_number = val as
u64,
                FastFieldKind::PriceDecimal => {
                     price = Price::from_raw(scale_decimal_to_1e8(val,
spec.fixed_exponent as i32)?);
                }
                FastFieldKind::QtyDecimal => {
                     qty = Qty::from_raw(scale_decimal_to_1e8(val,
spec.fixed_exponent as i32)?);
                }
                FastFieldKind::SideByte => side = decode_side_lut(val
as u8)?,
                FastFieldKind::CancelReason => cancel_reason = val as
u8,
                FastFieldKind::SymbolAscii8 => unreachable!(),
            }
        }

        let ev = match template.event_kind {
            EventKind::AddOrder => NormalizedEvent::add_order(
                ProtocolId::FastFix,
                ts,
                symbol_id,
                tracking_num,
                AddOrderPayload {
                     order_id,
                         price,
                         qty,
                         symbol,
                         mpid: *b"    ",
                         time_in_force: 0,
                         side,
                         has_mpid: 0,
                         display: b'Y',
                         capacity: 0,
                         flags: 0,
                     },
                 ),
                 EventKind::Trade => NormalizedEvent::trade(
                     ProtocolId::FastFix,
                     ts,
                     symbol_id,
                     tracking_num,
                     TradePayload {
                          order_id,
                          match_number,
                          price,
                          qty,
                          symbol,
                          side,
                          cross_type: 0,
                          is_cross: 0,
                          _pad: [0u8; 5],
                     },
                 ),
                 EventKind::OrderCancel => NormalizedEvent::order_cancel(
                     ProtocolId::FastFix,
                     ts,
                     symbol_id,
                     tracking_num,
                     OrderCancelPayload {
                          order_id,
                          canceled_qty: qty,
                          reason: cancel_reason,
                          is_full_delete: if qty.raw() == 0 { 1 } else { 0
},
                         _pad: [0u8; 30],
                     },
                 ),
                 _ => return Err(CodecError::UnknownTemplate(template_id)),
           };

           Ok((ev, pos))
      }

    #[inline]
    fn decode_int_field(
        &mut self,
        spec: &FastFieldSpec,
        pmap: &mut PmapReader,
        buf: &[u8],
        pos: &mut usize,
    ) -> Result<i64, CodecError> {
        let slot = spec.dict_slot;
        match spec.op {
            FastFieldOp::None => decode_fast_i64(buf, pos),
            FastFieldOp::Constant(c) => Ok(c),
            FastFieldOp::Default(d) => {
                if pmap.next_bit() {
                     decode_fast_i64(buf, pos)
                } else {
                     Ok(d)
                }
            }
            FastFieldOp::Copy => {
                if pmap.next_bit() {
                     let v = decode_fast_i64(buf, pos)?;
                     self.dict.set_int(slot, v);
                     Ok(v)
                } else {
                     Ok(self.dict.values[slot as usize])
                }
            }
            FastFieldOp::Increment => {
                if pmap.next_bit() {
                     let v = decode_fast_i64(buf, pos)?;
                     self.dict.set_int(slot, v);
                     Ok(v)
                } else {
                     let next = self.dict.values[slot as
usize].wrapping_add(1);
                     self.dict.set_int(slot, next);
                     Ok(next)
                }
            }
            FastFieldOp::Delta => {
                let delta = decode_fast_i64(buf, pos)?;
                let base = if self.dict.is_assigned(slot) {
                     self.dict.values[slot as usize]
                } else {
                     0
                };
                  let next = base.wrapping_add(delta);
                  self.dict.set_int(slot, next);
                  Ok(next)
             }
        }
   }
}

/// Matching stateful FAST/FIX encoder for synthetic feed generation and round-trip testing.
pub struct FastEncoder {
    registry: FastTemplateRegistry,
    dict: FastDictionary,
}

impl Default for FastEncoder {
    fn default() -> Self {
        Self::new(FastTemplateRegistry::with_builtins())
    }
}

impl FastEncoder {
    #[must_use]
    pub const fn new(registry: FastTemplateRegistry) -> Self {
        Self {
            registry,
            dict: FastDictionary::new(),
        }
    }

    #[inline]
    pub fn reset_dictionary(&mut self) {
        self.dict.reset();
    }

    /// Encodes `ev` using `template_id` into `out` with zero heap allocations.
    pub fn encode_message(
        &mut self,
        template_id: u32,
        ev: &NormalizedEvent,
        out: &mut [u8],
    ) -> Result<usize, CodecError> {
        let template = self
            .registry
            .get(template_id)
            .ok_or(CodecError::UnknownTemplate(template_id))?;

        let mut body = [0u8; 128];
        let mut body_pos = 0usize;

        let mut pmap_bits = [false; 63];
        let mut pmap_len = 0usize;

        // Bit 0: TemplateId Copy operator
        let tid_present = self.dict.last_template_id != template_id;
        pmap_bits[pmap_len] = tid_present;
        pmap_len += 1;
        if tid_present {
             encode_fast_u64(template_id as u64, &mut body, &mut
body_pos)?;
             self.dict.last_template_id = template_id;
        }

        for spec in template.fields {
             if (spec.dict_slot as usize) >= MAX_DICT_SLOTS {
                 return Err(CodecError::DictionaryOverflow);
             }

             if matches!(spec.kind, FastFieldKind::SymbolAscii8) {
                 let sym = extract_symbol(ev);
                 match spec.op {
                     FastFieldOp::Copy => {
                         let present =
!self.dict.is_assigned(spec.dict_slot)
                              || self.dict.symbols[spec.dict_slot as
usize] != sym;
                         pmap_bits[pmap_len] = present;
                         pmap_len += 1;
                         if present {
                              encode_fast_ascii8(sym, &mut body, &mut
body_pos)?;
                              self.dict.set_sym(spec.dict_slot, sym);
                         }
                     }
                     _ => encode_fast_ascii8(sym, &mut body, &mut
body_pos)?,
                 }
                 continue;
             }

             let val = extract_int_field(ev, spec)?;
             let slot = spec.dict_slot;

             match spec.op {
                 FastFieldOp::None => encode_fast_i64(val, &mut body,
&mut body_pos)?,
                FastFieldOp::Constant(_) => {}
                FastFieldOp::Default(d) => {
                    let present = val != d;
                    pmap_bits[pmap_len] = present;
                    pmap_len += 1;
                    if present {
                         encode_fast_i64(val, &mut body, &mut
body_pos)?;
                    }
                }
                FastFieldOp::Copy => {
                    let present = !self.dict.is_assigned(slot)
                         || self.dict.values[slot as usize] != val;
                    pmap_bits[pmap_len] = present;
                    pmap_len += 1;
                    if present {
                         encode_fast_i64(val, &mut body, &mut
body_pos)?;
                         self.dict.set_int(slot, val);
                    }
                }
                FastFieldOp::Increment => {
                    let expected = self.dict.values[slot as
usize].wrapping_add(1);
                    let present = !self.dict.is_assigned(slot) || val
!= expected;
                    pmap_bits[pmap_len] = present;
                    pmap_len += 1;
                    if present {
                         encode_fast_i64(val, &mut body, &mut
body_pos)?;
                    }
                    self.dict.set_int(slot, val);
                }
                FastFieldOp::Delta => {
                    let base = if self.dict.is_assigned(slot) {
                         self.dict.values[slot as usize]
                    } else {
                         0
                    };
                    let delta = val.wrapping_sub(base);
                    encode_fast_i64(delta, &mut body, &mut body_pos)?;
                    self.dict.set_int(slot, val);
                }
             }
        }

       // Pack PMAP bits MSB-first into 7-bit stop-bit-encoded bytes.
       let pmap_bytes = pmap_len.div_ceil(7).max(1);
       let total = pmap_bytes + body_pos;
       if out.len() < total {
           return Err(CodecError::BufferTooSmall {
                required: total,
                actual: out.len(),
           });
       }

       for byte_idx in 0..pmap_bytes {
           let mut b = 0u8;
           for bit_in_byte in 0..7 {
               let global_bit = byte_idx * 7 + bit_in_byte;
               if global_bit < pmap_len && pmap_bits[global_bit] {
                   b |= 1u8 << (6 - bit_in_byte);
               }
           }
           if byte_idx + 1 == pmap_bytes {
               b |= 0x80;
           }
           out[byte_idx] = b;
       }
       out[pmap_bytes..total].copy_from_slice(&body[..body_pos]);
       Ok(total)
    }
}

fn extract_symbol(ev: &NormalizedEvent) -> [u8; 8] {
    if let Some(a) = ev.as_add() {
        a.symbol
    } else if let Some(t) = ev.as_trade() {
        t.symbol
    } else {
        EMPTY_SYMBOL
    }
}

fn extract_int_field(ev: &NormalizedEvent, spec: &FastFieldSpec) ->
Result<i64, CodecError> {
    match spec.kind {
        FastFieldKind::TimestampNs => Ok(ev.timestamp.as_nanos() as
i64),
        FastFieldKind::SymbolId => Ok(ev.symbol_id.0 as i64),
        FastFieldKind::TrackingNum => Ok(ev.tracking_num as i64),
        FastFieldKind::OrderId => {
            if let Some(a) = ev.as_add() {
                Ok(a.order_id.0 as i64)
           } else if let Some(t) = ev.as_trade() {
               Ok(t.order_id.0 as i64)
           } else if let Some(c) = ev.as_cancel() {
               Ok(c.order_id.0 as i64)
           } else {
               Ok(0)
           }
        }
        FastFieldKind::MatchNumber => Ok(ev.as_trade().map_or(0, |t|
t.match_number as i64)),
        FastFieldKind::PriceDecimal => {
            let p = if let Some(a) = ev.as_add() {
                a.price
            } else if let Some(t) = ev.as_trade() {
                t.price
            } else {
                Price::ZERO
            };
            unscale_1e8_to_mantissa(p.raw(), spec.fixed_exponent)
        }
        FastFieldKind::QtyDecimal => {
            let q = if let Some(a) = ev.as_add() {
                a.qty
            } else if let Some(t) = ev.as_trade() {
                t.qty
            } else if let Some(c) = ev.as_cancel() {
                c.canceled_qty
            } else {
                Qty::ZERO
            };
            unscale_1e8_to_mantissa(q.raw(), spec.fixed_exponent)
        }
        FastFieldKind::SideByte => {
            let side = if let Some(a) = ev.as_add() {
                a.side
            } else if let Some(t) = ev.as_trade() {
                t.side
            } else {
                Side::Bid
            };
            Ok(match side {
                Side::Bid => b'B' as i64,
                Side::Ask => b'S' as i64,
            })
        }
        FastFieldKind::CancelReason => Ok(ev.as_cancel().map_or(0, |c|
c.reason as i64)),
        FastFieldKind::SymbolAscii8 => Ok(0),
     }
}
