//! Single-use tickets that open a session's data connection. Pure: time is passed in.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use base64::Engine as _;
use cove_proto::{AttachFrom, SessionId, TerminalId, Ticket};

use crate::{Caller, DATA_PROTOCOL, DOWNLOAD_PROTOCOL, FORWARD_PROTOCOL, TERMINAL_PROTOCOL};

/// How long a ticket stays valid after it is issued.
pub const TICKET_TTL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TicketError {
    #[error("unknown ticket")]
    Unknown,
    #[error("ticket already used")]
    Used,
    #[error("ticket expired")]
    Expired,
    #[error("ticket belongs to another caller")]
    WrongCaller,
    #[error("ticket is for another subprotocol")]
    WrongSubprotocol,
}

/// What a ticket opens. Each target has one subprotocol, and only that one redeems it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A session's events from `from` on.
    Events { session: SessionId, from: AttachFrom },
    /// A terminal's byte stream, sized `cols` x `rows`.
    Terminal {
        terminal: TerminalId,
        cols: u16,
        rows: u16,
    },
    /// A connection to `port` of the host, through the terminal's machine.
    Forward { terminal: TerminalId, port: u16 },
    /// A regular file the host's user can read; a relative path is taken from the terminal's folder.
    Download { terminal: TerminalId, path: String },
}

impl Target {
    /// The subprotocol that redeems a ticket for this target.
    #[must_use]
    pub fn subprotocol(&self) -> &'static str {
        match self {
            Target::Events { .. } => DATA_PROTOCOL,
            Target::Terminal { .. } => TERMINAL_PROTOCOL,
            Target::Forward { .. } => FORWARD_PROTOCOL,
            Target::Download { .. } => DOWNLOAD_PROTOCOL,
        }
    }
}

struct Entry {
    caller: Caller,
    target: Target,
    issued: Instant,
    used: bool,
}

#[derive(Default)]
pub struct Tickets {
    entries: HashMap<Ticket, Entry>,
}

impl Tickets {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue(
        &mut self,
        caller: Caller,
        target: Target,
        now: Instant,
    ) -> Ticket {
        // Expired entries are useless; dropping them keeps the map bounded.
        self.entries
            .retain(|_, e| now.saturating_duration_since(e.issued) <= TICKET_TTL);
        let bytes: [u8; 32] = rand::random();
        let ticket = Ticket(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes));
        self.entries.insert(
            ticket.clone(),
            Entry {
                caller,
                target,
                issued: now,
                used: false,
            },
        );
        ticket
    }

    pub fn redeem(
        &mut self,
        ticket: &Ticket,
        caller: &Caller,
        subprotocol: &str,
        now: Instant,
    ) -> Result<Target, TicketError> {
        let entry = self.entries.get_mut(ticket).ok_or(TicketError::Unknown)?;
        if entry.used {
            return Err(TicketError::Used);
        }
        if now.saturating_duration_since(entry.issued) > TICKET_TTL {
            return Err(TicketError::Expired);
        }
        if &entry.caller != caller {
            return Err(TicketError::WrongCaller);
        }
        if subprotocol != entry.target.subprotocol() {
            return Err(TicketError::WrongSubprotocol);
        }
        entry.used = true;
        Ok(entry.target.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_rules() {
        let mut t = Tickets::new();
        let mac = Caller::Tailnet {
            hostname: "cove-macbook".into(),
        };
        let other = Caller::Tailnet {
            hostname: "cove-other".into(),
        };
        let target = Target::Events {
            session: SessionId("s1".into()),
            from: AttachFrom::Seq { seq: 6 },
        };
        let t0 = Instant::now();

        let a = t.issue(mac.clone(), target.clone(), t0);
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(&a.0)
                .unwrap()
                .len(),
            32
        );
        assert_eq!(
            t.redeem(&a, &mac, DATA_PROTOCOL, t0 + Duration::from_secs(1)),
            Ok(target.clone())
        );
        assert_eq!(
            t.redeem(&a, &mac, DATA_PROTOCOL, t0 + Duration::from_secs(2)),
            Err(TicketError::Used)
        );

        let b = t.issue(mac.clone(), target.clone(), t0);
        assert_ne!(a, b);
        assert_eq!(
            t.redeem(&b, &mac, DATA_PROTOCOL, t0 + Duration::from_secs(31)),
            Err(TicketError::Expired)
        );

        let c = t.issue(mac.clone(), target.clone(), t0);
        assert_eq!(
            t.redeem(&c, &other, DATA_PROTOCOL, t0),
            Err(TicketError::WrongCaller)
        );

        let d = t.issue(mac.clone(), target.clone(), t0);
        assert_eq!(
            t.redeem(&d, &mac, "cove.control.v1", t0),
            Err(TicketError::WrongSubprotocol)
        );

        let term = Target::Terminal {
            terminal: TerminalId("t1".into()),
            cols: 80,
            rows: 24,
        };
        let e = t.issue(mac.clone(), term.clone(), t0);
        assert_eq!(
            t.redeem(&e, &mac, DATA_PROTOCOL, t0),
            Err(TicketError::WrongSubprotocol)
        );
        assert_eq!(t.redeem(&e, &mac, TERMINAL_PROTOCOL, t0), Ok(term));

        assert_eq!(
            t.redeem(&Ticket("nope".into()), &mac, DATA_PROTOCOL, t0),
            Err(TicketError::Unknown)
        );
    }
}
