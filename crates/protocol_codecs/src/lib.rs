#![no_std]
#![deny(
    unsafe_op_in_unsafe_fn,
    clippy::float_arithmetic,
    clippy::float_cmp
)]

pub mod fast;
pub mod itch;
pub mod ouch;

use core::fmt;
use core::mem::{align_of, size_of};
use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs};

pub use fast::{
    FastDecoder, FastDictionary, FastEncoder, FastFieldKind,
FastFieldOp, FastFieldSpec,
    FastTemplate, FastTemplateRegistry, TEMPLATE_ADD_ORDER,
TEMPLATE_CANCEL_ORDER, TEMPLATE_TRADE,
};
pub use itch::{
    decode_itch_message, encode_itch_event, itch_message_len,
StockLocateTable, ITCH_MSG_LEN,
};
pub use ouch::{
    decode_ouch_message, encode_ouch_message, OuchCancelOrder,
OuchCanceled, OuchEnterOrder,
    OuchExecuted, OuchMessage, OuchReplaceOrder,
};

/// Space-padded 8-byte ASCII symbol placeholder.
pub const EMPTY_SYMBOL: [u8; 8] = *b"        ";

/// Originating wire protocol discriminant.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProtocolId {
    #[default]
    Itch50 = 0,
    Ouch50 = 1,
    FastFix = 2,
}

/// Normalized event discriminant across ITCH 5.0, OUCH 5.0, and FAST/FIX.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum EventKind {
    #[default]
    Empty = 0,
    SystemEvent = 1,      // ITCH 'S'
    StockDirectory = 2,   // ITCH 'R'
    AddOrder = 3,         // ITCH 'A'/'F', OUCH 'O', FAST Add
    OrderExecuted = 4,    // ITCH 'E'/'C', OUCH 'E'
    OrderCancel = 5,      // ITCH 'X'/'D', OUCH 'X'/'C', FAST Cancel
    OrderReplace = 6,     // ITCH 'U', OUCH 'U'
    Trade = 7,            // ITCH 'P'/'Q', FAST Trade
}

/// Deterministic zero-allocation codec errors.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CodecError {
    EmptyBuffer,
    UnsupportedMessageType(u8),
    TruncatedMessage { expected: usize, actual: usize },
    BufferTooSmall { required: usize, actual: usize },
    InvalidSide(u8),
    PriceOverflow,
    QtyOverflow,
    MalformedVarint,
    UnknownTemplate(u32),
    DictionaryOverflow,
    DecimalExponentOutOfRange(i32),
}

// --- 48-byte C-ABI payload structs composing `EventPayload` ---

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SystemEventPayload {
    pub event_code: u8,
    pub _pad: [u8; 47],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StockDirectoryPayload {
    pub symbol: [u8; 8],
    pub round_lot_size: u32,
    pub etp_leverage_factor: u32,
    pub market_category: u8,
    pub financial_status: u8,
    pub round_lots_only: u8,
    pub issue_classification: u8,
    pub issue_sub_type: [u8; 2],
    pub authenticity: u8,
    pub short_sale_threshold: u8,
    pub ipo_flag: u8,
    pub luld_tier: u8,
    pub etp_flag: u8,
    pub inverse_indicator: u8,
    pub _pad: [u8; 20],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AddOrderPayload {
    pub order_id: OrderId,
    pub price: Price,
    pub qty: Qty,
    pub symbol: [u8; 8],
    pub mpid: [u8; 4],
    pub time_in_force: u32,
    pub side: Side,
    pub has_mpid: u8,
    pub display: u8,
    pub capacity: u8,
    pub flags: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OrderExecutedPayload {
    pub order_id: OrderId,
    pub match_number: u64,
    pub exec_price: Price,
    pub exec_qty: Qty,
    pub liquidity_flag: u8,
    pub printable: u8,
    pub has_price: u8,
    pub _pad: [u8; 13],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OrderCancelPayload {
    pub order_id: OrderId,
    pub canceled_qty: Qty,
    pub reason: u8,
    pub is_full_delete: u8,
    pub _pad: [u8; 30],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OrderReplacePayload {
    pub orig_order_id: OrderId,
    pub new_order_id: OrderId,
    pub new_price: Price,
    pub new_qty: Qty,
    pub time_in_force: u32,
    pub display: u8,
    pub _pad: [u8; 11],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TradePayload {
    pub order_id: OrderId,
    pub match_number: u64,
    pub price: Price,
    pub qty: Qty,
    pub symbol: [u8; 8],
    pub side: Side,
    pub cross_type: u8,
    pub is_cross: u8,
    pub _pad: [u8; 5],
}

/// 48-byte C-ABI union carrying variant-specific normalized fields.
#[repr(C)]
#[derive(Copy, Clone)]
pub union EventPayload {
    pub raw: [u8; 48],
    pub system: SystemEventPayload,
    pub directory: StockDirectoryPayload,
    pub add: AddOrderPayload,
    pub executed: OrderExecutedPayload,
    pub cancel: OrderCancelPayload,
    pub replace: OrderReplacePayload,
    pub trade: TradePayload,
}

/// Cache-line-aligned (`64B`) normalized market & order-entry event crossing SPSC and FFI boundaries.
#[repr(C, align(64))]
#[derive(Copy, Clone)]
pub struct NormalizedEvent {
    pub timestamp: TimestampNs, // offset 0..8
    pub symbol_id: SymbolId,     // offset 8..12
    pub tracking_num: u16,       // offset 12..14
    pub kind: EventKind,         // offset 14..15
    pub protocol: ProtocolId,    // offset 15..16
    pub payload: EventPayload,   // offset 16..64
}

impl Default for NormalizedEvent {
    #[inline]
    fn default() -> Self {
        Self {
            timestamp: TimestampNs::ZERO,
            symbol_id: SymbolId(0),
            tracking_num: 0,
            kind: EventKind::Empty,
            protocol: ProtocolId::Itch50,
            payload: EventPayload { raw: [0u8; 48] },
        }
    }
}

impl NormalizedEvent {
    #[inline]
    #[must_use]
    pub const fn system_event(
        protocol: ProtocolId,
        timestamp: TimestampNs,
        symbol_id: SymbolId,
        tracking_num: u16,
        event_code: u8,
    ) -> Self {
        Self {
            timestamp,
            symbol_id,
            tracking_num,
            kind: EventKind::SystemEvent,
            protocol,
            payload: EventPayload {
                 system: SystemEventPayload {
                     event_code,
                     _pad: [0u8; 47],
                 },
            },
        }
    }

    #[inline]
    #[must_use]
    pub const fn stock_directory(
        protocol: ProtocolId,
        timestamp: TimestampNs,
        symbol_id: SymbolId,
        tracking_num: u16,
        dir: StockDirectoryPayload,
    ) -> Self {
        Self {
            timestamp,
            symbol_id,
            tracking_num,
            kind: EventKind::StockDirectory,
            protocol,
            payload: EventPayload { directory: dir },
        }
    }

    #[inline]
    #[must_use]
    pub const fn add_order(
        protocol: ProtocolId,
        timestamp: TimestampNs,
        symbol_id: SymbolId,
        tracking_num: u16,
        add: AddOrderPayload,
    ) -> Self {
        Self {
            timestamp,
            symbol_id,
            tracking_num,
            kind: EventKind::AddOrder,
            protocol,
            payload: EventPayload { add },
        }
    }

    #[inline]
    #[must_use]
    pub const fn order_executed(
        protocol: ProtocolId,
        timestamp: TimestampNs,
        symbol_id: SymbolId,
        tracking_num: u16,
        executed: OrderExecutedPayload,
    ) -> Self {
        Self {
            timestamp,
            symbol_id,
            tracking_num,
            kind: EventKind::OrderExecuted,
            protocol,
            payload: EventPayload { executed },
         }
    }

    #[inline]
    #[must_use]
    pub const fn order_cancel(
        protocol: ProtocolId,
        timestamp: TimestampNs,
        symbol_id: SymbolId,
        tracking_num: u16,
        cancel: OrderCancelPayload,
    ) -> Self {
        Self {
            timestamp,
            symbol_id,
            tracking_num,
            kind: EventKind::OrderCancel,
            protocol,
            payload: EventPayload { cancel },
        }
    }

    #[inline]
    #[must_use]
    pub const fn order_replace(
        protocol: ProtocolId,
        timestamp: TimestampNs,
        symbol_id: SymbolId,
        tracking_num: u16,
        replace: OrderReplacePayload,
    ) -> Self {
        Self {
            timestamp,
            symbol_id,
            tracking_num,
            kind: EventKind::OrderReplace,
            protocol,
            payload: EventPayload { replace },
        }
    }

    #[inline]
    #[must_use]
    pub const fn trade(
        protocol: ProtocolId,
        timestamp: TimestampNs,
        symbol_id: SymbolId,
        tracking_num: u16,
        trade: TradePayload,
    ) -> Self {
        Self {
            timestamp,
            symbol_id,
            tracking_num,
            kind: EventKind::Trade,
            protocol,
            payload: EventPayload { trade },
        }
    }

    // --- Safe typed union accessors ---

    #[inline]
    #[must_use]
    pub const fn as_system(&self) -> Option<&SystemEventPayload> {
        match self.kind {
            // SAFETY: `self.kind == EventKind::SystemEvent` guarantees `payload.system` is active.
            EventKind::SystemEvent => Some(unsafe {
&self.payload.system }),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn as_directory(&self) -> Option<&StockDirectoryPayload>
{
        match self.kind {
            // SAFETY: `self.kind == EventKind::StockDirectory` guarantees `payload.directory` is active.
            EventKind::StockDirectory => Some(unsafe {
&self.payload.directory }),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn as_add(&self) -> Option<&AddOrderPayload> {
        match self.kind {
            // SAFETY: `self.kind == EventKind::AddOrder` guarantees `payload.add` is active.
            EventKind::AddOrder => Some(unsafe { &self.payload.add }),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn as_executed(&self) -> Option<&OrderExecutedPayload> {
        match self.kind {
            // SAFETY: `self.kind == EventKind::OrderExecuted` guarantees `payload.executed` is active.
            EventKind::OrderExecuted => Some(unsafe {
&self.payload.executed }),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn as_cancel(&self) -> Option<&OrderCancelPayload> {
        match self.kind {
            // SAFETY: `self.kind == EventKind::OrderCancel` guarantees `payload.cancel` is active.
            EventKind::OrderCancel => Some(unsafe {
&self.payload.cancel }),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn as_replace(&self) -> Option<&OrderReplacePayload> {
        match self.kind {
            // SAFETY: `self.kind == EventKind::OrderReplace` guarantees `payload.replace` is active.
            EventKind::OrderReplace => Some(unsafe {
&self.payload.replace }),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn as_trade(&self) -> Option<&TradePayload> {
        match self.kind {
            // SAFETY: `self.kind == EventKind::Trade` guarantees `payload.trade` is active.
            EventKind::Trade => Some(unsafe { &self.payload.trade }),
            _ => None,
        }
    }
}

impl PartialEq for NormalizedEvent {
    fn eq(&self, other: &Self) -> bool {
        if self.timestamp != other.timestamp
            || self.symbol_id != other.symbol_id
            || self.tracking_num != other.tracking_num
            || self.kind != other.kind
            || self.protocol != other.protocol
        {
            return false;
        }
        // SAFETY: Every constructor initializes the active variant cleanly; variants are matched by `self.kind`.
        unsafe {
            match self.kind {
                EventKind::Empty => self.payload.raw ==
other.payload.raw,
                EventKind::SystemEvent => self.payload.system ==
other.payload.system,
                EventKind::StockDirectory => self.payload.directory ==
other.payload.directory,
                EventKind::AddOrder => self.payload.add ==
other.payload.add,
                EventKind::OrderExecuted => self.payload.executed ==
other.payload.executed,
                EventKind::OrderCancel => self.payload.cancel ==
other.payload.cancel,
                EventKind::OrderReplace => self.payload.replace ==
other.payload.replace,
                EventKind::Trade => self.payload.trade ==
other.payload.trade,
            }
        }
    }
}

impl Eq for NormalizedEvent {}

impl fmt::Debug for NormalizedEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ds = f.debug_struct("NormalizedEvent");
        ds.field("protocol", &self.protocol)
            .field("kind", &self.kind)
            .field("timestamp", &self.timestamp)
            .field("symbol_id", &self.symbol_id)
            .field("tracking_num", &self.tracking_num);
        // SAFETY: Variant matches `self.kind`.
         unsafe {
             match self.kind {
                 EventKind::Empty => ds.field("payload", &"Empty"),
                 EventKind::SystemEvent => ds.field("payload",
&self.payload.system),
                 EventKind::StockDirectory => ds.field("payload",
&self.payload.directory),
                 EventKind::AddOrder => ds.field("payload",
&self.payload.add),
                 EventKind::OrderExecuted => ds.field("payload",
&self.payload.executed),
                 EventKind::OrderCancel => ds.field("payload",
&self.payload.cancel),
                 EventKind::OrderReplace => ds.field("payload",
&self.payload.replace),
                 EventKind::Trade => ds.field("payload",
&self.payload.trade),
             };
         }
         ds.finish()
    }
}

/// Branchless ASCII side lookup table: `'B'` -> 0 (`Bid`), `'S'`/`'T'`/`'E'` -> 1 (`Ask`), else `0xFF`.
pub(crate) const SIDE_LUT: [u8; 256] = {
    let mut lut = [0xFFu8; 256];
    lut[b'B' as usize] = Side::Bid as u8;
    lut[b'S' as usize] = Side::Ask as u8;
    lut[b'T' as usize] = Side::Ask as u8; // OUCH Short Sale
    lut[b'E' as usize] = Side::Ask as u8; // OUCH Short Sale Exempt
    lut
};

#[inline(always)]
pub(crate) fn decode_side_lut(byte: u8) -> Result<Side, CodecError> {
    match SIDE_LUT[byte as usize] {
         0 => Ok(Side::Bid),
         1 => Ok(Side::Ask),
         _ => Err(CodecError::InvalidSide(byte)),
    }
}

// --- Unchecked big-endian readers called ONLY after single upfront message bounds validation ---

#[inline(always)]
pub(crate) unsafe fn read_be_u16_unchecked(base: *const u8, offset:
usize) -> u16 {
    // SAFETY: Caller verified `offset + 2 <= message_len`.
    u16::from_be(unsafe {
core::ptr::read_unaligned(base.add(offset).cast::<u16>()) })
}

#[inline(always)]
pub(crate) unsafe fn read_be_u32_unchecked(base: *const u8, offset:
usize) -> u32 {
    // SAFETY: Caller verified `offset + 4 <= message_len`.
    u32::from_be(unsafe {
core::ptr::read_unaligned(base.add(offset).cast::<u32>()) })
}

#[inline(always)]
pub(crate) unsafe fn read_be_u48_unchecked(base: *const u8, offset:
usize) -> u64 {
    // SAFETY: Caller verified `offset + 6 <= message_len`.
    let hi = u32::from_be(unsafe {
core::ptr::read_unaligned(base.add(offset).cast::<u32>()) }) as u64;
    let lo =
        u16::from_be(unsafe {
core::ptr::read_unaligned(base.add(offset + 4).cast::<u16>()) }) as
u64;
    (hi << 16) | lo
}

#[inline(always)]
pub(crate) unsafe fn read_be_u64_unchecked(base: *const u8, offset:
usize) -> u64 {
    // SAFETY: Caller verified `offset + 8 <= message_len`.
    u64::from_be(unsafe {
core::ptr::read_unaligned(base.add(offset).cast::<u64>()) })
}

#[inline(always)]
pub(crate) unsafe fn read_array_unchecked<const N: usize>(base: *const
u8, offset: usize) -> [u8; N] {
    // SAFETY: Caller verified `offset + N <= message_len`.
    unsafe { core::ptr::read_unaligned(base.add(offset).cast::<[u8;
N]>()) }
}

// Compile-time ABI & cache-line invariants.
const _: () = {
    assert!(size_of::<SystemEventPayload>() == 48);
    assert!(size_of::<StockDirectoryPayload>() == 48);
    assert!(size_of::<AddOrderPayload>() == 48);
      assert!(size_of::<OrderExecutedPayload>() == 48);
      assert!(size_of::<OrderCancelPayload>() == 48);
      assert!(size_of::<OrderReplacePayload>() == 48);
      assert!(size_of::<TradePayload>() == 48);
      assert!(size_of::<EventPayload>() == 48);
      assert!(align_of::<EventPayload>() == 8);
      assert!(size_of::<NormalizedEvent>() == 64);
      assert!(align_of::<NormalizedEvent>() == 64);
};
