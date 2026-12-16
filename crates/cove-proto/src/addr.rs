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
    use crate::{Request, SessionId, decode, encode};

    #[test]
    fn agent_addr_round_trips() {
        let a: AgentAddr = "cove-host-mini/01JF".parse().unwrap();
        assert_eq!(a.host, "cove-host-mini");
        assert_eq!(a.session, Some(SessionId("01JF".into())));
        assert_eq!(a.to_string(), "cove-host-mini/01JF");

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
        };
        let text = encode(&req).unwrap();
        assert!(text.contains(r#""from":"a/01X""#), "{text}");
        assert_eq!(decode::<Request>(&text).unwrap(), req);
    }
}
