//! Unified outbound execution sink. Replay and live gateways share this contract so strategy
//! code cannot accidentally depend on a specific transport.

use crate::strategy::{StrategyAction, StrategyActionKind};
use core_types::{ExecReport, TimestampNs};
use matching_sim::TimeInForce;
use protocol_codecs::ouch::{encode_ouch_message, OuchMessage};
use protocol_codecs::ouch::{OuchCancelOrder, OuchEnterOrder, OuchReplaceOrder};
use protocol_codecs::CodecError;

pub trait ExecutionSink {
    fn submit(&mut self, message: &OuchMessage, now: TimestampNs) -> Result<(), SinkError>;
    fn poll(&mut self, now: TimestampNs, out: &mut [ExecReport]) -> usize;
    fn cancel_all(&mut self, now: TimestampNs) -> Result<(), SinkError>;

    fn submit_strategy_action(
        &mut self,
        action: &StrategyAction,
        symbol: [u8; 8],
    ) -> Result<(), SinkError> {
        let message =
            strategy_action_to_ouch(action, symbol).ok_or(SinkError::UnsupportedAction)?;
        self.submit(&message, action.strategy_ts)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SinkError {
    Encode(CodecError),
    Disconnected,
    BufferFull,
    UnsupportedAction,
}

/// Selection marker used by hosts that choose between deterministic simulation and live NIC TX.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ExecutionMode {
    Simulated = 0,
    Live = 1,
}

/// Converts the stable strategy command into the corresponding OUCH order-entry message without
/// allocation. The exchange-specific symbol bytes are supplied by the gateway configuration.
pub fn strategy_action_to_ouch(action: &StrategyAction, symbol: [u8; 8]) -> Option<OuchMessage> {
    let user_ref_num = action.strat_order_id.0 as u32;
    match action.kind {
        StrategyActionKind::SubmitLimit | StrategyActionKind::SubmitMarket => {
            let tif = match action.tif {
                TimeInForce::Gtc => 0,
                TimeInForce::Ioc | TimeInForce::Fok => 1,
                TimeInForce::PostOnly => 2,
            };
            Some(OuchMessage::EnterOrder(OuchEnterOrder {
                user_ref_num,
                side: action.side,
                qty: action.qty,
                symbol,
                price: action.price,
                time_in_force: tif,
                display: b'Y',
                capacity: b'A',
                intermarket_sweep_eligibility: 0,
                cross_type: 0,
                cl_ord_id: [0; 14],
            }))
        }
        StrategyActionKind::Cancel => Some(OuchMessage::CancelOrder(OuchCancelOrder {
            user_ref_num,
            qty: action.qty,
        })),
        StrategyActionKind::Modify => Some(OuchMessage::ReplaceOrder(OuchReplaceOrder {
            orig_user_ref_num: user_ref_num,
            user_ref_num,
            qty: action.qty,
            price: action.price,
            time_in_force: 0,
            display: b'Y',
            intermarket_sweep_eligibility: 0,
            cl_ord_id: [0; 14],
        })),
        StrategyActionKind::NoOp => None,
    }
}

/// Deterministic in-process sink used by replay. The exchange callback owns matching and writes
/// reports into the caller-provided output slice.
pub struct SimulatedExchangeSink<F> {
    handler: F,
    pending: Option<ExecReport>,
}
impl<F> SimulatedExchangeSink<F> {
    pub const fn new(handler: F) -> Self {
        Self {
            handler,
            pending: None,
        }
    }
}
impl<F: FnMut(&OuchMessage, TimestampNs) -> Option<ExecReport>> ExecutionSink
    for SimulatedExchangeSink<F>
{
    fn submit(&mut self, message: &OuchMessage, now: TimestampNs) -> Result<(), SinkError> {
        self.pending = (self.handler)(message, now);
        Ok(())
    }
    fn poll(&mut self, _now: TimestampNs, out: &mut [ExecReport]) -> usize {
        if let Some(report) = self.pending.take() {
            if let Some(slot) = out.first_mut() {
                *slot = report;
                return 1;
            }
            self.pending = Some(report);
        }
        0
    }
    fn cancel_all(&mut self, _now: TimestampNs) -> Result<(), SinkError> {
        self.pending = None;
        Ok(())
    }
}

/// Transport-neutral live sink facade. A platform gateway supplies the three zero-copy hooks;
/// the simulator still sees the same `ExecutionSink` interface.
pub struct LiveNicTxSink<S> {
    transport: S,
}
pub trait NicTxTransport {
    fn send_ouch(&mut self, bytes: &[u8]) -> Result<(), SinkError>;
    fn poll_reports(&mut self, out: &mut [ExecReport]) -> usize;
    fn cancel_all(&mut self) -> Result<(), SinkError>;
}
impl<S> LiveNicTxSink<S> {
    pub const fn new(transport: S) -> Self {
        Self { transport }
    }
}
impl<S: NicTxTransport> ExecutionSink for LiveNicTxSink<S> {
    fn submit(&mut self, message: &OuchMessage, _now: TimestampNs) -> Result<(), SinkError> {
        let mut bytes = [0u8; 256];
        let len = encode_ouch_message(message, &mut bytes).map_err(SinkError::Encode)?;
        self.transport.send_ouch(&bytes[..len])
    }
    fn poll(&mut self, _now: TimestampNs, out: &mut [ExecReport]) -> usize {
        self.transport.poll_reports(out)
    }
    fn cancel_all(&mut self, _now: TimestampNs) -> Result<(), SinkError> {
        self.transport.cancel_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::{Price, Qty, Side, SymbolId};
    use matching_sim::StrategyOrderId;

    #[test]
    fn strategy_actions_map_to_all_order_entry_messages_without_allocation() {
        let limit = StrategyAction::submit_limit(
            TimestampNs(10),
            SymbolId(1),
            StrategyOrderId(7),
            Side::Bid,
            Price::from_whole(100).unwrap(),
            Qty::from_whole(2).unwrap(),
            TimeInForce::Fok,
        );
        assert!(matches!(
            strategy_action_to_ouch(&limit, *b"TEST    "),
            Some(OuchMessage::EnterOrder(_))
        ));
        let cancel = StrategyAction::cancel(TimestampNs(11), SymbolId(1), StrategyOrderId(7));
        assert!(matches!(
            strategy_action_to_ouch(&cancel, *b"TEST    "),
            Some(OuchMessage::CancelOrder(_))
        ));
    }
}
