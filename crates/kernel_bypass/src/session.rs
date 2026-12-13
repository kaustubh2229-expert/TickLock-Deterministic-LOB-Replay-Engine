//! Deterministic OUCH session lifecycle shared by simulation and NIC transports.

use core_types::TimestampNs;

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SessionState {
    Disconnected = 0,
    LoginPending = 1,
    Established = 2,
    Halted = 3,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SessionAction {
    SendLogin,
    SendHeartbeat { sequence: u64 },
    CancelAll { sequence: u64 },
    SendLogout,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SessionConfig {
    pub heartbeat_interval_ns: u64,
    pub cancel_on_disconnect: bool,
}
impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval_ns: 1_000_000_000,
            cancel_on_disconnect: true,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SessionMachine {
    state: SessionState,
    next_sequence: u64,
    last_activity: TimestampNs,
    config: SessionConfig,
}
impl SessionMachine {
    pub const fn new(config: SessionConfig) -> Self {
        Self {
            state: SessionState::Disconnected,
            next_sequence: 1,
            last_activity: TimestampNs::ZERO,
            config,
        }
    }
    pub const fn state(&self) -> SessionState {
        self.state
    }
    pub const fn next_sequence(&self) -> u64 {
        self.next_sequence
    }
    pub fn begin_login(&mut self, now: TimestampNs) -> SessionAction {
        self.state = SessionState::LoginPending;
        self.last_activity = now;
        SessionAction::SendLogin
    }
    pub fn accept_login(&mut self, now: TimestampNs) {
        self.state = SessionState::Established;
        self.last_activity = now;
    }
    pub fn on_activity(&mut self, now: TimestampNs) {
        self.last_activity = now;
    }
    pub fn tick(&mut self, now: TimestampNs) -> Option<SessionAction> {
        if self.state == SessionState::Established
            && now.saturating_sub(self.last_activity) >= self.config.heartbeat_interval_ns
        {
            let sequence = self.next_sequence;
            self.next_sequence = self.next_sequence.saturating_add(1);
            self.last_activity = now;
            return Some(SessionAction::SendHeartbeat { sequence });
        }
        None
    }
    pub fn disconnect(&mut self, now: TimestampNs) -> Option<SessionAction> {
        self.state = SessionState::Halted;
        self.last_activity = now;
        if self.config.cancel_on_disconnect {
            let sequence = self.next_sequence;
            self.next_sequence = self.next_sequence.saturating_add(1);
            Some(SessionAction::CancelAll { sequence })
        } else {
            None
        }
    }
    pub fn logout(&mut self) -> SessionAction {
        self.state = SessionState::Disconnected;
        SessionAction::SendLogout
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn heartbeat_and_disconnect_are_sequence_deterministic() {
        let mut s = SessionMachine::new(SessionConfig {
            heartbeat_interval_ns: 10,
            cancel_on_disconnect: true,
        });
        assert_eq!(s.begin_login(TimestampNs(1)), SessionAction::SendLogin);
        s.accept_login(TimestampNs(2));
        assert_eq!(
            s.tick(TimestampNs(12)),
            Some(SessionAction::SendHeartbeat { sequence: 1 })
        );
        assert_eq!(
            s.disconnect(TimestampNs(12)),
            Some(SessionAction::CancelAll { sequence: 2 })
        );
        assert_eq!(s.state(), SessionState::Halted);
    }
}
