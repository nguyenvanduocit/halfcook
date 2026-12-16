//! Which session status changes deserve a macOS notification (pure).
use cove_proto::{ControlPush, ErrorKind, SessionId, SessionStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub title: String,
    pub body: String,
    pub session: SessionId,
}

/// The notification for `push`, given the session's previous status. Nothing when the session is
/// on screen in a focused window: the person already sees it.
#[must_use]
pub fn decide(
    prev: SessionStatus,
    push: &ControlPush,
    visible: Option<&SessionId>,
    focused: bool,
) -> Option<Note> {
    let ControlPush::StatusChanged {
        session,
        title,
        status,
        reason,
        ..
    } = push
    else {
        return None;
    };
    if focused && visible == Some(session) {
        return None;
    }
    let body = match (prev, *status, reason) {
        (p, SessionStatus::WaitingForUser, _) if p != SessionStatus::WaitingForUser => {
            "needs your answer".to_owned()
        }
        (_, SessionStatus::Stopped, Some(kind)) => format!("stopped: {}", kind_name(*kind)),
        (SessionStatus::Running | SessionStatus::WaitingForUser, SessionStatus::Idle, None) => {
            "finished".to_owned()
        }
        (
            SessionStatus::Running | SessionStatus::WaitingForUser,
            SessionStatus::Idle,
            Some(kind),
        ) => {
            format!("ended with an error: {}", kind_name(*kind))
        }
        _ => return None,
    };
    Some(Note {
        title: title.clone(),
        body,
        session: session.clone(),
    })
}

fn kind_name(kind: ErrorKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.replace('_', " ")))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use cove_proto::ProjectId;

    use super::*;

    fn push(status: SessionStatus, reason: Option<ErrorKind>) -> ControlPush {
        ControlPush::StatusChanged {
            session: SessionId("s1".into()),
            project: ProjectId("p".into()),
            title: "fix login".into(),
            status,
            reason,
        }
    }

    fn s1() -> SessionId {
        SessionId("s1".into())
    }

    #[test]
    fn waiting_notifies_when_not_visible() {
        let n = decide(
            SessionStatus::Running,
            &push(SessionStatus::WaitingForUser, None),
            None,
            true,
        )
        .unwrap();
        assert_eq!(
            (n.title.as_str(), n.body.as_str(), n.session),
            ("fix login", "needs your answer", s1())
        );
        // Visible but the window is not focused: still notify.
        assert!(
            decide(
                SessionStatus::Running,
                &push(SessionStatus::WaitingForUser, None),
                Some(&s1()),
                false
            )
            .is_some()
        );
        // Already waiting: no repeat.
        assert!(
            decide(
                SessionStatus::WaitingForUser,
                &push(SessionStatus::WaitingForUser, None),
                None,
                true
            )
            .is_none()
        );
    }

    #[test]
    fn finished_notifies() {
        let n = decide(
            SessionStatus::Running,
            &push(SessionStatus::Idle, None),
            None,
            false,
        )
        .unwrap();
        assert_eq!(n.body, "finished");
        assert!(
            decide(
                SessionStatus::Idle,
                &push(SessionStatus::Idle, None),
                None,
                false
            )
            .is_none()
        );
        assert!(
            decide(
                SessionStatus::Idle,
                &push(SessionStatus::Running, None),
                None,
                false
            )
            .is_none()
        );
    }

    #[test]
    fn visible_and_focused_is_silent() {
        assert!(
            decide(
                SessionStatus::Running,
                &push(SessionStatus::WaitingForUser, None),
                Some(&s1()),
                true
            )
            .is_none()
        );
        assert!(
            decide(
                SessionStatus::Running,
                &push(SessionStatus::Idle, None),
                Some(&s1()),
                true
            )
            .is_none()
        );
        let other = SessionId("s2".into());
        assert!(
            decide(
                SessionStatus::Running,
                &push(SessionStatus::Idle, None),
                Some(&other),
                true
            )
            .is_some()
        );
    }

    #[test]
    fn stopped_with_reason_names_it() {
        let n = decide(
            SessionStatus::Running,
            &push(SessionStatus::Stopped, Some(ErrorKind::AuthExpired)),
            None,
            false,
        )
        .unwrap();
        assert_eq!(n.body, "stopped: auth expired");
        assert!(
            decide(
                SessionStatus::Idle,
                &push(SessionStatus::Stopped, None),
                None,
                false
            )
            .is_none()
        );
    }
}
