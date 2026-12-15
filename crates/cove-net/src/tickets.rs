//! Single-use tickets that open a session's data connection. Pure: time is passed in.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use base64::Engine as _;
use cove_proto::{AttachFrom, SessionId, Ticket};

use crate::{Caller, DATA_PROTOCOL};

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
    #[error("ticket is for {DATA_PROTOCOL}")]
    WrongSubprotocol,
}

struct Entry {
    caller: Caller,
    session: SessionId,
    from: AttachFrom,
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
        session: SessionId,
        from: AttachFrom,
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
                session,
                from,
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
    ) -> Result<(SessionId, AttachFrom), TicketError> {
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
        if subprotocol != DATA_PROTOCOL {
            return Err(TicketError::WrongSubprotocol);
        }
        entry.used = true;
        Ok((entry.session.clone(), entry.from))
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
        let s = SessionId("s1".into());
        let from = AttachFrom::Seq { seq: 6 };
        let t0 = Instant::now();

        let a = t.issue(mac.clone(), s.clone(), from, t0);
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(&a.0)
                .unwrap()
                .len(),
            32
        );
        assert_eq!(
            t.redeem(&a, &mac, DATA_PROTOCOL, t0 + Duration::from_secs(1)),
            Ok((s.clone(), from))
        );
        assert_eq!(
            t.redeem(&a, &mac, DATA_PROTOCOL, t0 + Duration::from_secs(2)),
            Err(TicketError::Used)
        );

        let b = t.issue(mac.clone(), s.clone(), from, t0);
        assert_ne!(a, b);
        assert_eq!(
            t.redeem(&b, &mac, DATA_PROTOCOL, t0 + Duration::from_secs(31)),
            Err(TicketError::Expired)
        );

        let c = t.issue(mac.clone(), s.clone(), from, t0);
        assert_eq!(
            t.redeem(&c, &other, DATA_PROTOCOL, t0),
            Err(TicketError::WrongCaller)
        );

        let d = t.issue(mac.clone(), s.clone(), from, t0);
        assert_eq!(
            t.redeem(&d, &mac, "cove.control.v1", t0),
            Err(TicketError::WrongSubprotocol)
        );

        assert_eq!(
            t.redeem(&Ticket("nope".into()), &mac, DATA_PROTOCOL, t0),
            Err(TicketError::Unknown)
        );
    }
}
