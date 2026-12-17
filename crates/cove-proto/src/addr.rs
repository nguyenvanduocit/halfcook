//! Where an agent lives: `<host>/<session>`, or just `<host>` for a client that is not a cove session.
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::SessionId;

/// An agent's address. `session` is `None` for an MCP client that is not a cove session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AgentAddr {
    pub host: String,
    pub session: Option<SessionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not an agent address (want <host>/<session> or <host>): {0:?}")]
pub struct AddrError(pub String);

impl fmt::Display for AgentAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.session {
            Some(s) => write!(f, "{}/{s}", self.host),
            None => f.write_str(&self.host),
        }
    }
}

impl FromStr for AgentAddr {
    type Err = AddrError;

    fn from_str(s: &str) -> Result<Self, AddrError> {
        let bad = || AddrError(s.to_owned());
        let (host, session) = match s.split_once('/') {
            Some((h, rest)) if !rest.is_empty() && !rest.contains('/') => {
                (h, Some(SessionId(rest.to_owned())))
            }
            Some(_) => return Err(bad()),
            None => (s, None),
        };
        if host.is_empty() {
            return Err(bad());
        }
        Ok(AgentAddr {
            host: host.to_owned(),
            session,
        })
    }
}

/// A link to a session that names its host by ID, so it survives a rename of the host's tailnet node:
/// `cove://hosts/<host-id>/sessions/<session>`. A host older than host IDs goes by its tailnet name instead.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionLink {
    pub host_id: String,
    pub session: SessionId,
}

impl SessionLink {
    const PREFIX: &'static str = "cove://hosts/";
    const SESSIONS: &'static str = "/sessions/";

    /// Whether `s` is meant as a link rather than an address.
    #[must_use]
    pub fn is_link(s: &str) -> bool {
        s.starts_with(Self::PREFIX)
    }
}

impl fmt::Display for SessionLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}{}{}{}",
            Self::PREFIX,
            self.host_id,
            Self::SESSIONS,
            self.session
        )
    }
}

impl FromStr for SessionLink {
    type Err = AddrError;

    fn from_str(s: &str) -> Result<Self, AddrError> {
        let bad = || AddrError(s.to_owned());
        let (host_id, session) = s
            .strip_prefix(Self::PREFIX)
            .and_then(|rest| rest.split_once(Self::SESSIONS))
            .ok_or_else(bad)?;
        let plain = |part: &str| !part.is_empty() && !part.contains('/');
        if !plain(host_id) || !plain(session) {
            return Err(bad());
        }
        Ok(SessionLink {
            host_id: host_id.to_owned(),
            session: SessionId(session.to_owned()),
        })
    }
}

impl Serialize for AgentAddr {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for AgentAddr {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{Priority, Request, SessionId, decode, encode};

    #[test]
    fn agent_addr_round_trips() {
        let a: AgentAddr = "cove-host-mini/01JF".parse().unwrap();
        assert_eq!(a.host, "cove-host-mini");
        assert_eq!(a.session, Some(SessionId("01JF".into())));
        assert_eq!(a.to_string(), "cove-host-mini/01JF");

        let l: SessionLink = "cove://hosts/h-01/sessions/01JF".parse().unwrap();
        assert_eq!(l.host_id, "h-01");
        assert_eq!(l.session, SessionId("01JF".into()));
        assert_eq!(l.to_string(), "cove://hosts/h-01/sessions/01JF");
        for bad in [
            "cove://hosts//sessions/x",
            "cove://hosts/h/sessions/",
            "cove://hosts/h/x/sessions/y",
            "h/x",
        ] {
            assert!(bad.parse::<SessionLink>().is_err(), "{bad}");
        }

        let h: AgentAddr = "cove-host-mini".parse().unwrap();
        assert_eq!(h.session, None);
        assert_eq!(h.to_string(), "cove-host-mini");

        for bad in ["", "/x", "h/", "h/a/b"] {
            assert!(
                bad.parse::<AgentAddr>().is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn deliver_serializes() {
        let req = Request::Deliver {
            session: SessionId("01JF".into()),
            from: "a/01X".parse().unwrap(),
            text: "hi".into(),
            files: vec![],
            priority: Priority::Next,
        };
        let text = encode(&req).unwrap();
        assert!(text.contains(r#""from":"a/01X""#), "{text}");
        assert_eq!(decode::<Request>(&text).unwrap(), req);
    }
}
