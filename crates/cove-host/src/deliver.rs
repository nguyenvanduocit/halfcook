//! Rules for a message from another agent: who may claim which sender, and the prompt it becomes.
use std::time::Duration;

use cove_net::Caller;
use cove_proto::AgentAddr;

/// How long a delivery to an idle session waits for its turn to start before answering anyway.
pub const START_WAIT: Duration = Duration::from_secs(60);

/// Whether `caller` may deliver a message signed `from`. A local caller already holds every request
/// of this host; a tailnet caller may only name its own host; a token holder is a person, not a host.
#[must_use]
pub fn allowed(caller: &Caller, from: &AgentAddr) -> bool {
    match caller {
        Caller::Local => true,
        Caller::Tailnet { hostname } => *hostname == from.host,
        Caller::Token { .. } => false,
    }
}

/// The prompt a delivered message becomes: one `From:` line, a blank line, the text.
#[must_use]
pub fn prompt_text(from: &AgentAddr, text: &str) -> String {
    format!("From: {from}\n\n{text}")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn addr(s: &str) -> AgentAddr {
        s.parse().unwrap()
    }

    #[test]
    fn tailnet_sender_must_name_its_own_host() {
        let caller = Caller::Tailnet {
            hostname: "a".into(),
        };
        assert!(!allowed(&caller, &addr("b/01X")));
        assert!(allowed(&caller, &addr("a/01X")));
        assert!(allowed(&caller, &addr("a")));
    }

    #[test]
    fn local_sender_is_trusted() {
        assert!(allowed(&Caller::Local, &addr("anyone/01X")));
    }

    #[test]
    fn prompt_text_has_one_from_line() {
        assert_eq!(prompt_text(&addr("a/01JF"), "hi"), "From: a/01JF\n\nhi");
        assert_eq!(prompt_text(&addr("a"), "hi"), "From: a\n\nhi");
    }
}
