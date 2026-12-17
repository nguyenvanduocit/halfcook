//! Which changes of a watched session are worth a notice, and the prompt each becomes (pure).
use cove_proto::{AgentAddr, ErrorKind, SessionStatus};

/// Something a watcher hears about the session it watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// The session went idle with nothing left to do.
    Finished,
    /// The session went idle after its turn ended in an error.
    Failed(ErrorKind),
    /// The session waits for a permission answer or a question.
    NeedsAnswer,
    Stopped(Option<ErrorKind>),
    /// The connection to the session's host dropped.
    Lost,
    /// The connection to the session's host came back; the session is in this status.
    Back(SessionStatus),
}

/// What a notice that carries an outcome says about the watched session's events since the watcher's last notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// It messaged the watcher with `send` in that span: the watcher already has its answer.
    Sent,
    /// Its closing text in that span, and its errors.
    Closing(String),
}

impl Notice {
    /// The session has nothing running after this notice, so a watch for one turn ends here.
    #[must_use]
    pub fn ends_turn(self) -> bool {
        match self {
            Notice::Finished | Notice::Failed(_) | Notice::Stopped(_) => true,
            Notice::Back(status) => matches!(status, SessionStatus::Idle | SessionStatus::Stopped),
            Notice::NeedsAnswer | Notice::Lost => false,
        }
    }

    /// The session's events since the last notice are worth summing up: it just stopped working.
    #[must_use]
    pub fn carries_outcome(self) -> bool {
        matches!(
            self,
            Notice::Finished | Notice::Failed(_) | Notice::Back(SessionStatus::Idle)
        )
    }

    /// The prompt text: one line naming `target`, then what `outcome` says when given.
    #[must_use]
    pub fn text(self, target: &AgentAddr, outcome: Option<&Outcome>) -> String {
        let line = match self {
            Notice::Finished => format!("{target} finished."),
            Notice::Failed(kind) => {
                format!("{target} ended with an error: {}.", kind_name(kind))
            }
            Notice::NeedsAnswer => format!("{target} is waiting for an answer."),
            Notice::Stopped(Some(kind)) => format!("{target} stopped: {}.", kind_name(kind)),
            Notice::Stopped(None) => format!("{target} stopped."),
            Notice::Lost => format!(
                "Lost the connection to {}. {target} may still be working; a notice follows when the connection is back.",
                target.host
            ),
            Notice::Back(status) => format!(
                "The connection to {} is back. {target} is {}.",
                target.host,
                status_name(status)
            ),
        };
        match outcome {
            Some(Outcome::Sent) => format!(
                "{line} It already messaged you; `result` on {target} gives its last turn's text."
            ),
            Some(Outcome::Closing(o)) if !o.trim().is_empty() => format!("{line}\n\n{}", o.trim()),
            _ => line,
        }
    }
}

/// The notice for a status change from `prev` to `status`, which ended with `reason`.
#[must_use]
pub fn on_status(
    prev: SessionStatus,
    status: SessionStatus,
    reason: Option<ErrorKind>,
) -> Option<Notice> {
    use SessionStatus::{Idle, Running, Stopped, WaitingForUser};
    match (prev, status, reason) {
        (p, WaitingForUser, _) if p != WaitingForUser => Some(Notice::NeedsAnswer),
        (p, Stopped, reason) if p != Stopped || reason.is_some() => Some(Notice::Stopped(reason)),
        (Running | WaitingForUser, Idle, None) => Some(Notice::Finished),
        (_, Idle, Some(kind)) => Some(Notice::Failed(kind)),
        _ => None,
    }
}

fn kind_name(kind: ErrorKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.replace('_', " ")))
        .unwrap_or_default()
}

fn status_name(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Idle => "idle",
        SessionStatus::Running => "running",
        SessionStatus::WaitingForUser => "waiting for an answer",
        SessionStatus::Stopped => "stopped",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use SessionStatus::{Idle, Running, Stopped, WaitingForUser};

    #[test]
    fn status_changes_map_to_notices() {
        assert_eq!(on_status(Running, Idle, None), Some(Notice::Finished));
        assert_eq!(
            on_status(Running, Idle, Some(ErrorKind::RateLimited)),
            Some(Notice::Failed(ErrorKind::RateLimited))
        );
        assert_eq!(
            on_status(Running, WaitingForUser, None),
            Some(Notice::NeedsAnswer)
        );
        assert_eq!(on_status(WaitingForUser, WaitingForUser, None), None);
        assert_eq!(on_status(Idle, Running, None), None);
        assert_eq!(on_status(Idle, Idle, None), None);
        assert_eq!(
            on_status(Running, Stopped, None),
            Some(Notice::Stopped(None))
        );
    }

    #[test]
    fn text_names_the_session_and_attaches_the_outcome() {
        let target: AgentAddr = "kiot/01S".parse().unwrap();
        let closing = |s: &str| Outcome::Closing(s.into());
        assert_eq!(
            Notice::Failed(ErrorKind::AuthExpired).text(&target, Some(&closing("token revoked\n"))),
            "kiot/01S ended with an error: auth expired.\n\ntoken revoked"
        );
        assert_eq!(
            Notice::Finished.text(&target, Some(&closing("  "))),
            "kiot/01S finished."
        );
        assert_eq!(
            Notice::Finished.text(&target, Some(&Outcome::Sent)),
            "kiot/01S finished. It already messaged you; `result` on kiot/01S gives its last turn's text."
        );
    }
}
