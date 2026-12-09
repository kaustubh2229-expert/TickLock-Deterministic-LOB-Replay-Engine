use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};
use latency_impact::Xoroshiro256StarStar;
use packet_ingest::LINKTYPE_ETHERNET;
use protocol_codecs::itch::ITCH_PRICE_TO_1E8;
use protocol_codecs::{
    encode_itch_event, AddOrderPayload, NormalizedEvent, OrderCancelPayload, OrderExecutedPayload,
    ProtocolId, StockDirectoryPayload, TradePayload,
};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

/// Number of ITCH 5.0 messages packed per UDP datagram (MoldUDP64-style framing).
pub const MSGS_PER_UDP_PACKET: usize = 25;
/// Framing header bytes inside each UDP payload: 16B `BigEndianFeedHeader` + 2B `msg_count`.
pub const UDP_FEED_PREFIX_LEN: usize = 18;

const TICK_RAW: i64 = 1_000_000; // $0.01 in 10^-8 fixed-point
const ACTIVE_TRACK_CAP: usize = 4096;

#[derive(Copy, Clone)]
struct LiveHistOrder {
    order_id: OrderId,
    qty_shares: u32,
}

/// Deterministically writes `total_events` NASDAQ ITCH 5.0 events into a nanosecond PCAP file.
pub fn generate_synthetic_itch_pcap<P: AsRef<Path>>(
    path: P,
    total_events: u64,
    symbol_id: SymbolId,
    seed: u64,
) -> io::Result<u64> {
    let file = File::create(path)?;
    let mut writer = BufWriter::with_capacity(1 << 20, file);

    // Little-endian nanosecond PCAP global header (24 bytes).
    writer.write_all(&0xA1B2_3C4Du32.to_le_bytes())?;
    writer.write_all(&2u16.to_le_bytes())?;
    writer.write_all(&4u16.to_le_bytes())?;
    writer.write_all(&0u32.to_le_bytes())?;
    writer.write_all(&0u32.to_le_bytes())?;
    writer.write_all(&65535u32.to_le_bytes())?;
    writer.write_all(&LINKTYPE_ETHERNET.to_le_bytes())?;

    let mut rng = Xoroshiro256StarStar::from_seed(seed);
    let mut live = vec![
        LiveHistOrder {
            order_id: OrderId(0),
            qty_shares: 0,
        };
        ACTIVE_TRACK_CAP
    ];
    let mut live_len = 0usize;

    let mut next_oid = 1u64;
    let mut next_match = 1u64;
    let mut mid_ticks = 10_000i64; // $100.00
    let mut ts_ns = 1_700_000_000_000_000_000u64;

    let mut events_written = 0u64;
    let mut pkt_seq = 1u64;

    let mut udp_payload = [0u8; 1472];
    let mut msg_scratch = [0u8; 64];
    let mut frame_hdr = [0u8; 42]; // 14B Eth + 20B IPv4 + 8B UDP
                                   // Static Ethernet + IPv4 + UDP header fields
    frame_hdr[0..6].copy_from_slice(&[0x01, 0x00, 0x5E, 0x00, 0x01, 0x01]);
    frame_hdr[6..12].copy_from_slice(&[0x00, 0x1B, 0x21, 0xAA, 0xBB, 0xCC]);
    frame_hdr[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    frame_hdr[14] = 0x45; // IPv4, IHL=5
    frame_hdr[15] = 0x00;
    frame_hdr[18..20].copy_from_slice(&0x1234u16.to_be_bytes());
    frame_hdr[20..22].copy_from_slice(&0x4000u16.to_be_bytes()); // DF=1
    frame_hdr[22] = 64; // TTL
    frame_hdr[23] = 17; // UDP
    frame_hdr[26..30].copy_from_slice(&[10, 10, 0, 1]);
    frame_hdr[30..34].copy_from_slice(&[239, 10, 0, 1]);
    frame_hdr[34..36].copy_from_slice(&12_000u16.to_be_bytes());
    frame_hdr[36..38].copy_from_slice(&24_000u16.to_be_bytes());

    while events_written < total_events {
        let mut payload_pos = UDP_FEED_PREFIX_LEN;
        let mut batch_msgs = 0u16;
        let pkt_exch_ts = ts_ns;

        while (batch_msgs as usize) < MSGS_PER_UDP_PACKET && events_written < total_events {
            let r = rng.next_u64();
            ts_ns = ts_ns.wrapping_add(150 + (r & 0xFF));
            let itch_ts = TimestampNs(ts_ns & 0x0000_FFFF_FFFF_FFFF);

            if (events_written & 1023) == 0 {
                let drift = ((r % 5) as i64) - 2;
                mid_ticks = (mid_ticks + drift).clamp(5_000, 15_000);
            }

            let ev = if events_written == 0 {
                NormalizedEvent::stock_directory(
                    ProtocolId::Itch50,
                    itch_ts,
                    symbol_id,
                    0,
                    StockDirectoryPayload {
                        symbol: *b"SIMSYM  ",
                        round_lot_size: 100,
                        etp_leverage_factor: 0,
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
                )
            } else {
                let action_sel = if live_len < 64 {
                    0
                } else if live_len >= ACTIVE_TRACK_CAP - 4 {
                    6
                } else {
                    (r % 10) as u8
                };

                match action_sel {
                    0..=4 => {
                        // Add Order ('A')
                        let side = if (r & 0x100) == 0 {
                            Side::Bid
                        } else {
                            Side::Ask
                        };
                        let offset = ((r >> 12) % 12) as i64;
                        let price_ticks = if side == Side::Bid {
                            mid_ticks - 1 - offset
                        } else {
                            mid_ticks + 1 + offset
                        };
                        let shares = (((r >> 20) % 200) as u32) + 10;
                        let oid = OrderId(next_oid);
                        next_oid += 1;

                        if live_len < ACTIVE_TRACK_CAP {
                            live[live_len] = LiveHistOrder {
                                order_id: oid,
                                qty_shares: shares,
                            };
                            live_len += 1;
                        }

                        // Ensure price is a clean multiple of ITCH 10^-4 resolution.
                        let px_raw =
                            ((price_ticks * TICK_RAW) / ITCH_PRICE_TO_1E8) * ITCH_PRICE_TO_1E8;
                        NormalizedEvent::add_order(
                            ProtocolId::Itch50,
                            itch_ts,
                            symbol_id,
                            0,
                            AddOrderPayload {
                                order_id: oid,
                                price: Price::from_raw(px_raw),
                                qty: Qty::from_raw((shares as i64) * SCALE_FACTOR),
                                symbol: *b"SIMSYM  ",
                                mpid: *b"    ",
                                time_in_force: 0,
                                side,
                                has_mpid: 0,
                                display: b'Y',
                                capacity: 0,
                                flags: 0,
                            },
                        )
                    }
                    5 | 6 => {
                        // Delete ('D') or Partial Cancel ('X')
                        let pick = (r as usize) % live_len;
                        let target = live[pick];
                        let partial = (r & 0x200) != 0 && target.qty_shares > 10;
                        if partial {
                            let dec = (target.qty_shares / 2).max(1);
                            live[pick].qty_shares -= dec;
                            NormalizedEvent::order_cancel(
                                ProtocolId::Itch50,
                                itch_ts,
                                symbol_id,
                                0,
                                OrderCancelPayload {
                                    order_id: target.order_id,
                                    canceled_qty: Qty::from_raw((dec as i64) * SCALE_FACTOR),
                                    reason: 0,
                                    is_full_delete: 0,
                                    _pad: [0u8; 30],
                                },
                            )
                        } else {
                            live_len -= 1;
                            live[pick] = live[live_len];
                            NormalizedEvent::order_cancel(
                                ProtocolId::Itch50,
                                itch_ts,
                                symbol_id,
                                0,
                                OrderCancelPayload {
                                    order_id: target.order_id,
                                    canceled_qty: Qty::ZERO,
                                    reason: 0,
                                    is_full_delete: 1,
                                    _pad: [0u8; 30],
                                },
                            )
                        }
                    }
                    7 | 8 => {
                        // Order Executed ('E')
                        let pick = (r as usize) % live_len;
                        let target = live[pick];
                        let exec_sh = (((r >> 16) % (target.qty_shares as u64)) as u32 + 1)
                            .min(target.qty_shares);
                        if exec_sh >= target.qty_shares {
                            live_len -= 1;
                            live[pick] = live[live_len];
                        } else {
                            live[pick].qty_shares -= exec_sh;
                        }
                        let mnum = next_match;
                        next_match += 1;
                        NormalizedEvent::order_executed(
                            ProtocolId::Itch50,
                            itch_ts,
                            symbol_id,
                            0,
                            OrderExecutedPayload {
                                order_id: target.order_id,
                                match_number: mnum,
                                exec_price: Price::ZERO,
                                exec_qty: Qty::from_raw((exec_sh as i64) * SCALE_FACTOR),
                                liquidity_flag: 0,
                                printable: b'Y',
                                has_price: 0,
                                _pad: [0u8; 13],
                            },
                        )
                    }
                    _ => {
                        // Non-Cross Trade ('P')
                        let mnum = next_match;
                        next_match += 1;
                        let px_ticks = mid_ticks + (((r >> 16) % 3) as i64 - 1);
                        let px_raw =
                            ((px_ticks * TICK_RAW) / ITCH_PRICE_TO_1E8) * ITCH_PRICE_TO_1E8;
                        let sh = (((r >> 24) % 50) as i64) + 5;
                        NormalizedEvent::trade(
                            ProtocolId::Itch50,
                            itch_ts,
                            symbol_id,
                            0,
                            TradePayload {
                                order_id: OrderId(0),
                                match_number: mnum,
                                price: Price::from_raw(px_raw),
                                qty: Qty::from_raw(sh * SCALE_FACTOR),
                                symbol: *b"SIMSYM  ",
                                side: Side::Bid,
                                cross_type: 0,
                                is_cross: 0,
                                _pad: [0u8; 5],
                            },
                        )
                    }
                }
            };

            let encoded_len = encode_itch_event(&ev, &mut msg_scratch)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?;
            if payload_pos + encoded_len > udp_payload.len() {
                break;
            }
            udp_payload[payload_pos..payload_pos + encoded_len]
                .copy_from_slice(&msg_scratch[..encoded_len]);
            payload_pos += encoded_len;
            batch_msgs += 1;
            events_written += 1;
        }

        // Write 16-byte BigEndianFeedHeader + 2-byte msg_count.
        udp_payload[0..8].copy_from_slice(&pkt_seq.to_be_bytes());

        udp_payload[8..16].copy_from_slice(&pkt_exch_ts.to_be_bytes());

        udp_payload[16..18].copy_from_slice(&batch_msgs.to_be_bytes());

        let udp_len = (8 + payload_pos) as u16;
        let ip_len = (20 + udp_len as usize) as u16;
        let frame_len = (14 + ip_len as usize) as u32;

        frame_hdr[16..18].copy_from_slice(&ip_len.to_be_bytes());
        frame_hdr[38..40].copy_from_slice(&udp_len.to_be_bytes());

        let cap_ns = pkt_exch_ts + 450;
        let sec = (cap_ns / 1_000_000_000) as u32;
        let nsec = (cap_ns % 1_000_000_000) as u32;

        writer.write_all(&sec.to_le_bytes())?;
        writer.write_all(&nsec.to_le_bytes())?;
        writer.write_all(&frame_len.to_le_bytes())?;
        writer.write_all(&frame_len.to_le_bytes())?;
        writer.write_all(&frame_hdr)?;
        writer.write_all(&udp_payload[..payload_pos])?;

        pkt_seq += 1;
    }

    writer.flush()?;
    Ok(events_written)
}
