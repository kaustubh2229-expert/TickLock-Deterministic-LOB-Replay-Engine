use core_types::{DeterministicClock, MarketEvent};

pub struct OrderBookEngine {
    pub clock: DeterministicClock,
}

impl Default for OrderBookEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl OrderBookEngine {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            clock: DeterministicClock::new(),
        }
    }

    pub fn on_event(&mut self, event: &MarketEvent) -> Result<u64,
core_types::ClockError> {
        self.clock.advance(event.recv_ts)
    }
}
