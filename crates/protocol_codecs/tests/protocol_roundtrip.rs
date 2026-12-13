use core::mem::{align_of, size_of};
use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};
use mem_infra::{enter_running_scope, snapshot_stats};
use protocol_codecs::fast::{
    decode_fast_i64, decode_fast_u64, encode_fast_i64, encode_fast_u64, scale_decimal_to_1e8,
};
use protocol_codecs::itch::ITCH_PRICE_TO_1E8;
use protocol_codecs::{
    decode_itch_message, decode_ouch_message, encode_itch_event, encode_ouch_message,
    AddOrderPayload, CodecError, EventKind, FastDecoder, FastEncoder, NormalizedEvent,
    OrderCancelPayload, OrderExecutedPayload, OrderReplacePayload, OuchCancelOrder, OuchCanceled,
    OuchEnterOrder, OuchExecuted, OuchMessage, OuchReplaceOrder, ProtocolId, StockDirectoryPayload,
    StockLocateTable, TradePayload, TEMPLATE_ADD_ORDER, TEMPLATE_CANCEL_ORDER, TEMPLATE_TRADE,
};

#[inline(always)]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn rand_symbol(rng: &mut u64) -> [u8; 8] {
    let mut sym = *b"        ";
    let len = ((splitmix64(rng) % 5) + 1) as usize;
    for slot in sym.iter_mut().take(len) {
        *slot = b'A' + (splitmix64(rng) % 26) as u8;
    }
    sym
}

fn rand_cl_ord_id(rng: &mut u64) -> [u8; 14] {
    let mut id = *b"00000000000000";
    for slot in &mut id {
        *slot = b'A' + (splitmix64(rng) % 26) as u8;
    }
    id
}

#[test]
fn canonical_sample_binary_frames_and_layout_invariants() {
    assert_eq!(size_of::<NormalizedEvent>(), 64);
    assert_eq!(align_of::<NormalizedEvent>(), 64);

    // 1. Canonical ITCH 5.0 'A' (Add Order) raw 36-byte big-endian frame:
    // locate=0x002A (42), tracking=0x0007, ts=0x0000_0001_0000_0005 (4294967301 ns),
    // order_ref=0x0000_0000_000F_4240 (1_000_000), side='B', shares=500,
    // stock="AAPL      ", price=185.2500 (1_852_500 = 0x001C_4454)
    let raw_itch_add: [u8; 36] = [
        b'A', 0x00, 0x2A, // stock_locate = 42
        0x00, 0x07, // tracking = 7
        0x00, 0x01, 0x00, 0x00, 0x00, 0x05, // 48-bit timestamp = 0x0001_0000_0005
        0x00, 0x00, 0x00, 0x00, 0x00, 0x0F, 0x42, 0x40, // order_ref = 1_000_000
        b'B', // side
        0x00, 0x00, 0x01, 0xF4, // shares = 500
        b'A', b'A', b'P', b'L', b' ', b' ', b' ', b' ', // stock
        0x00, 0x1C, 0x44, 0x54, // price = 185.2500
    ];

    let mut symbols = StockLocateTable::<256>::new();
    let (ev, consumed) = decode_itch_message(&raw_itch_add, &mut symbols).expect("decode A");
    assert_eq!(consumed, 36);
    assert_eq!(ev.protocol, ProtocolId::Itch50);
    assert_eq!(ev.kind, EventKind::AddOrder);
    assert_eq!(ev.symbol_id, SymbolId(42));
    assert_eq!(ev.tracking_num, 7);
    assert_eq!(ev.timestamp, TimestampNs(0x0001_0000_0005));

    let add = ev.as_add().expect("add payload");
    assert_eq!(add.order_id, OrderId(1_000_000));
    assert_eq!(add.side, Side::Bid);
    assert_eq!(add.qty, Qty::from_whole(500).unwrap());
    assert_eq!(add.symbol, *b"AAPL    ");
    assert_eq!(add.price, Price::from_parts(185, 25_000_000).unwrap());

    // Re-encode and verify byte-for-byte identity against the sample binary frame.
    let mut reencoded = [0u8; 64];
    let n = encode_itch_event(&ev, &mut reencoded).expect("encode A");
    assert_eq!(n, 36);
    assert_eq!(&reencoded[..36], &raw_itch_add);

    // 2. OUCH 5.0 EnterOrder frame with 4-byte optional appendage trailing after base 50 bytes.
    let enter = OuchMessage::EnterOrder(OuchEnterOrder {
        user_ref_num: 9001,
        side: Side::Ask,
        qty: Qty::from_whole(250).unwrap(),
        symbol: *b"NVDA    ",
        price: Price::from_parts(142, 75_000_000).unwrap(),
        time_in_force: 99_999,
        display: b'Y',
        capacity: b'P',
        intermarket_sweep_eligibility: b'N',
        cross_type: b'N',
        cl_ord_id: *b"STRAT000000001",
    });
    let mut ouch_frame = [0u8; 64];
    let base_n = encode_ouch_message(&enter, &mut ouch_frame).expect("encode ouch");
    assert_eq!(base_n, 50);
    // Attach a 4-byte synthetic OUCH 5.0 appendage.
    ouch_frame[48..50].copy_from_slice(&4u16.to_be_bytes());
    ouch_frame[50..54].copy_from_slice(&[0x03, 0x01, 0xAB, 0xCD]);

    let (decoded_ouch, total_ouch) = decode_ouch_message(&ouch_frame[..54]).expect("decode ouch");
    assert_eq!(total_ouch, 54);
    assert_eq!(decoded_ouch, enter);

    // Truncated appendage must fail deterministically.
    assert!(matches!(
        decode_ouch_message(&ouch_frame[..52]),
        Err(CodecError::TruncatedMessage {
            expected: 54,
            actual: 52
        })
    ));

    // 3. FAST SBE signed/unsigned edge values and integer decimal scaling.
    let signed_edges = [
        i64::MIN,
        i64::MIN + 1,
        -1_000_000_000_000,
        -65,
        -64,
        -1,
        0,
        1,
        63,
        64,
        1_000_000_000_000,
        i64::MAX - 1,
        i64::MAX,
    ];
    let mut scratch = [0u8; 16];
    for &v in &signed_edges {
        let mut wpos = 0;
        encode_fast_i64(v, &mut scratch, &mut wpos).expect(
            "encode
i64",
        );
        let mut rpos = 0;
        let got = decode_fast_i64(&scratch[..wpos], &mut rpos).expect("decode i64");
        assert_eq!(got, v);
        assert_eq!(rpos, wpos);
    }

    for &u in &[0u64, 1, 127, 128, 16383, 16384, u64::MAX >> 1, u64::MAX] {
        let mut wpos = 0;
        encode_fast_u64(u, &mut scratch, &mut wpos).expect(
            "encode
u64",
        );
        let mut rpos = 0;
        let got = decode_fast_u64(&scratch[..wpos], &mut rpos).expect("decode u64");
        assert_eq!(got, u);
        assert_eq!(rpos, wpos);
    }

    assert_eq!(scale_decimal_to_1e8(123_4500, -4).unwrap(), 123_4500_0000);
    assert_eq!(
        scale_decimal_to_1e8(-9_500_000_000, -9).unwrap(),
        -950_000_000
    );
}

#[test]
fn property_roundtrip_itch_ouch_fast_zero_heap() {
    let mut symbols = StockLocateTable::<4096>::new();
    let mut fast_enc = FastEncoder::default();
    let mut fast_dec = FastDecoder::default();
    let mut wire = [0u8; 128];
    let mut rng = 0xD1B5_4A32_D192_ED03u64;

    // Enter strict zero-allocation Running state for all 31,000+ property iterations.
    let _running = enter_running_scope();
    let before = snapshot_stats();

    // --- 1. ITCH 5.0: 11,000 randomized round-trips across all 11 message types ---
    for i in 0u64..11_000 {
        let locate = (splitmix64(&mut rng) % 4096) as u16;
        let tracking = (splitmix64(&mut rng) & 0xFFFF) as u16;
        let ts = TimestampNs(splitmix64(&mut rng) & 0x0000_FFFF_FFFF_FFFF);
        let sym = rand_symbol(&mut rng);
        let side = if (splitmix64(&mut rng) & 1) == 0 {
            Side::Bid
        } else {
            Side::Ask
        };
        let price =
            Price::from_raw(((splitmix64(&mut rng) & 0x00FF_FFFF) as i64) * ITCH_PRICE_TO_1E8);
        let qty_u32 = Qty::from_raw(((splitmix64(&mut rng) & 0x000F_FFFF) as i64) * SCALE_FACTOR);

        let expected = match i % 11 {
            0 => NormalizedEvent::system_event(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                b"OSQMEC"[(splitmix64(&mut rng) % 6) as usize],
            ),
            1 => NormalizedEvent::stock_directory(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                StockDirectoryPayload {
                    symbol: sym,
                    round_lot_size: 100,
                    etp_leverage_factor: (splitmix64(&mut rng) % 4) as u32,
                    market_category: b'Q',
                    financial_status: b'N',
                    round_lots_only: b'N',
                    issue_classification: b'C',
                    issue_sub_type: *b"Z ",
                    authenticity: b'P',
                    short_sale_threshold: b'N',
                    ipo_flag: b' ',
                    luld_tier: b'1',
                    etp_flag: b'N',
                    inverse_indicator: b'N',
                    _pad: [0u8; 20],
                },
            ),
            2 => NormalizedEvent::add_order(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                AddOrderPayload {
                    order_id: OrderId(splitmix64(&mut rng)),
                    price,
                    qty: qty_u32,
                    symbol: sym,
                    mpid: *b"    ",
                    time_in_force: 0,
                    side,
                    has_mpid: 0,
                    display: b'Y',
                    capacity: 0,
                    flags: 0,
                },
            ),
            3 => NormalizedEvent::add_order(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                AddOrderPayload {
                    order_id: OrderId(splitmix64(&mut rng)),
                    price,
                    qty: qty_u32,
                    symbol: sym,
                    mpid: *b"NSDQ",
                    time_in_force: 0,
                    side,
                    has_mpid: 1,
                    display: b'Y',
                    capacity: 0,
                    flags: 0,
                },
            ),
            4 => NormalizedEvent::order_executed(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                OrderExecutedPayload {
                    order_id: OrderId(splitmix64(&mut rng)),
                    match_number: splitmix64(&mut rng),
                    exec_price: Price::ZERO,
                    exec_qty: qty_u32,
                    liquidity_flag: 0,
                    printable: b'Y',
                    has_price: 0,
                    _pad: [0u8; 13],
                },
            ),
            5 => NormalizedEvent::order_executed(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                OrderExecutedPayload {
                    order_id: OrderId(splitmix64(&mut rng)),
                    match_number: splitmix64(&mut rng),
                    exec_price: price,
                    exec_qty: qty_u32,
                    liquidity_flag: 0,
                    printable: if (i & 1) == 0 { b'Y' } else { b'N' },
                    has_price: 1,
                    _pad: [0u8; 13],
                },
            ),
            6 => NormalizedEvent::order_cancel(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                OrderCancelPayload {
                    order_id: OrderId(splitmix64(&mut rng)),
                    canceled_qty: qty_u32,
                    reason: 0,
                    is_full_delete: 0,
                    _pad: [0u8; 30],
                },
            ),
            7 => NormalizedEvent::order_cancel(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                OrderCancelPayload {
                    order_id: OrderId(splitmix64(&mut rng)),
                    canceled_qty: Qty::ZERO,
                    reason: 0,
                    is_full_delete: 1,
                    _pad: [0u8; 30],
                },
            ),
            8 => NormalizedEvent::order_replace(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                OrderReplacePayload {
                    orig_order_id: OrderId(splitmix64(&mut rng)),
                    new_order_id: OrderId(splitmix64(&mut rng)),
                    new_price: price,
                    new_qty: qty_u32,
                    time_in_force: 0,
                    display: b'Y',
                    _pad: [0u8; 11],
                },
            ),
            9 => NormalizedEvent::trade(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                TradePayload {
                    order_id: OrderId(splitmix64(&mut rng)),
                    match_number: splitmix64(&mut rng),
                    price,
                    qty: qty_u32,
                    symbol: sym,
                    side,
                    cross_type: 0,
                    is_cross: 0,
                    _pad: [0u8; 5],
                },
            ),
            _ => NormalizedEvent::trade(
                ProtocolId::Itch50,
                ts,
                SymbolId(locate as u32),
                tracking,
                TradePayload {
                    order_id: OrderId(0),
                    match_number: splitmix64(&mut rng),
                    price,
                    qty: Qty::from_raw(
                        ((splitmix64(&mut rng) & 0x0FFF_FFFF) as i64) * SCALE_FACTOR,
                    ),
                    symbol: sym,
                    side: Side::Bid,
                    cross_type: b"OCHI"[(splitmix64(&mut rng) % 4) as usize],
                    is_cross: 1,
                    _pad: [0u8; 5],
                },
            ),
        };

        let written = encode_itch_event(&expected, &mut wire).expect("encode itch");
        let (decoded, consumed) = decode_itch_message(&wire[..written], &mut symbols).expect(
            "decode
itch",
        );
        assert_eq!(consumed, written);
        assert_eq!(decoded, expected);

        if expected.kind == EventKind::StockDirectory {
            assert_eq!(symbols.get(locate), Some(sym));
        }

        // Verify truncation guard rejects shortened slice.
        assert!(matches!(
            decode_itch_message(&wire[..written - 1], &mut symbols),
            Err(CodecError::TruncatedMessage { .. })
        ));
    }

    // --- 2. OUCH 5.0: 10,000 randomized round-trips across all 5 order-entry types ---
    for i in 0u64..10_000 {
        let side = if (splitmix64(&mut rng) & 1) == 0 {
            Side::Bid
        } else {
            Side::Ask
        };
        let price =
            Price::from_raw(((splitmix64(&mut rng) & 0xFFFF_FFFF) as i64) * ITCH_PRICE_TO_1E8);
        let qty = Qty::from_raw(((splitmix64(&mut rng) & 0x000F_FFFF) as i64) * SCALE_FACTOR);

        let msg = match i % 5 {
            0 => OuchMessage::EnterOrder(OuchEnterOrder {
                user_ref_num: splitmix64(&mut rng) as u32,
                side,
                qty,
                symbol: rand_symbol(&mut rng),
                price,
                time_in_force: (splitmix64(&mut rng) & 0xFFFF) as u32,
                display: b'Y',
                capacity: b'P',
                intermarket_sweep_eligibility: b'N',
                cross_type: b'N',
                cl_ord_id: rand_cl_ord_id(&mut rng),
            }),
            1 => OuchMessage::ReplaceOrder(OuchReplaceOrder {
                orig_user_ref_num: splitmix64(&mut rng) as u32,
                user_ref_num: splitmix64(&mut rng) as u32,
                qty,
                price,
                time_in_force: (splitmix64(&mut rng) & 0xFFFF) as u32,
                display: b'Y',
                intermarket_sweep_eligibility: b'N',
                cl_ord_id: rand_cl_ord_id(&mut rng),
            }),
            2 => OuchMessage::CancelOrder(OuchCancelOrder {
                user_ref_num: splitmix64(&mut rng) as u32,
                qty,
            }),
            3 => OuchMessage::Executed(OuchExecuted {
                timestamp: TimestampNs(splitmix64(&mut rng)),
                user_ref_num: splitmix64(&mut rng) as u32,
                executed_qty: qty,
                exec_price: price,
                liquidity_flag: b'A',
                match_number: splitmix64(&mut rng),
            }),
            _ => OuchMessage::Canceled(OuchCanceled {
                timestamp: TimestampNs(splitmix64(&mut rng)),
                user_ref_num: splitmix64(&mut rng) as u32,
                decrement_qty: qty,
                reason: b'U',
            }),
        };

        let written = encode_ouch_message(&msg, &mut wire).expect("encode ouch");
        let (decoded, consumed) = decode_ouch_message(&wire[..written]).expect("decode ouch");
        assert_eq!(consumed, written);
        assert_eq!(decoded, msg);

        let norm = decoded.to_normalized(TimestampNs(i), SymbolId(1));
        assert_eq!(norm.protocol, ProtocolId::Ouch50);
    }

    // --- 3. FAST/FIX: 10,000-message stateful stream exercising Copy/Increment/Delta/Default/Constant ---
    let mut cur_ts = 1_700_000_000_000_000_000u64;
    let mut cur_oid = 10_000u64;
    let mut cur_match = 50_000u64;
    let mut cur_price = 5_000_000_000_000_i64;
    let mut cur_sym_id = 1u32;
    let mut cur_sym = *b"SPY     ";

    for i in 0u64..10_000 {
        let r = splitmix64(&mut rng);
        cur_ts += (r & 0x3FF) + 1;
        cur_price += ((r % 21) as i64 - 10) * 100_000;
        if (i % 17) == 0 {
            cur_sym_id = ((r & 0x1F) as u32) + 1;
            cur_sym = rand_symbol(&mut rng);
        }
        let side = if ((i / 5) & 1) == 0 {
            Side::Bid
        } else {
            Side::Ask
        };

        let (tid, expected) = match i % 4 {
            0 | 1 => {
                // Alternate sequential (+1, tests Increment omission) and jumped order IDs.
                cur_oid += if (i & 1) == 0 { 1 } else { 7 };
                let qty = if (i % 3) == 0 {
                    Qty::from_whole(1).unwrap() // Matches Default(100_000_000) -> omitted from wire
                } else {
                    Qty::from_whole(((r & 0x3F) as i64) + 2).unwrap()
                };
                (
                    TEMPLATE_ADD_ORDER.template_id,
                    NormalizedEvent::add_order(
                        ProtocolId::FastFix,
                        TimestampNs(cur_ts),
                        SymbolId(cur_sym_id),
                        0,
                        AddOrderPayload {
                            order_id: OrderId(cur_oid),
                            price: Price::from_raw(cur_price),
                            qty,
                            symbol: cur_sym,
                            mpid: *b"    ",
                            time_in_force: 0,
                            side,
                            has_mpid: 0,
                            display: b'Y',
                            capacity: 0,
                            flags: 0,
                        },
                    ),
                )
            }
            2 => {
                cur_match += 1; // Sequential match number exercises Increment omission
                (
                    TEMPLATE_TRADE.template_id,
                    NormalizedEvent::trade(
                        ProtocolId::FastFix,
                        TimestampNs(cur_ts),
                        SymbolId(cur_sym_id),
                        0,
                        TradePayload {
                            order_id: OrderId(cur_oid),
                            match_number: cur_match,
                            price: Price::from_raw(cur_price),
                            qty: Qty::from_whole(((r & 0x1F) as i64) + 1).unwrap(),
                            symbol: cur_sym,
                            side,
                            cross_type: 0,
                            is_cross: 0,
                            _pad: [0u8; 5],
                        },
                    ),
                )
            }
            _ => {
                let qty = if (i & 4) == 0 {
                    Qty::ZERO // Matches Default(0) -> full delete
                } else {
                    Qty::from_whole(10).unwrap()
                };
                (
                    TEMPLATE_CANCEL_ORDER.template_id,
                    NormalizedEvent::order_cancel(
                        ProtocolId::FastFix,
                        TimestampNs(cur_ts),
                        SymbolId(cur_sym_id),
                        0,
                        OrderCancelPayload {
                            order_id: OrderId(cur_oid),
                            canceled_qty: qty,
                            reason: b'U',
                            is_full_delete: if qty.raw() == 0 { 1 } else { 0 },
                            _pad: [0u8; 30],
                        },
                    ),
                )
            }
        };

        let written = fast_enc
            .encode_message(tid, &expected, &mut wire)
            .expect("encode fast");
        let (decoded, consumed) = fast_dec
            .decode_message(&wire[..written])
            .expect("decode fast");
        assert_eq!(consumed, written);
        assert_eq!(decoded, expected);
    }

    let after = snapshot_stats();
    assert_eq!(
        after.allocs, before.allocs,
        "heap allocation during
codec round-trips"
    );
    assert_eq!(
        after.deallocs, before.deallocs,
        "heap deallocation
during codec round-trips"
    );
    assert_eq!(after.violations, 0);
    drop(_running);
}
