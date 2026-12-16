//! A session's prompt queue: the host keeps it, the coding-agent block edits it. The block hands back the whole
//! list after an edit; [`queue_ops`] finds the requests that make the host's list match (pure).
use chatcn::planning::QueuedMessage;
use cove_proto::{QueuedPrompt, Request, SessionId};

use crate::app::{App, Pane, send_open};

/// One change to the host's queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QueueOp {
    Remove(String),
    Edit { id: String, text: String },
    Reorder(Vec<String>),
}

impl QueueOp {
    fn request(self, session: SessionId) -> Request {
        match self {
            QueueOp::Remove(id) => Request::RemoveQueued { session, id },
            QueueOp::Edit { id, text } => Request::EditQueued { session, id, text },
            QueueOp::Reorder(ids) => Request::ReorderQueue { session, ids },
        }
    }
}

/// The requests that turn `old` into `new` (`(id, text)` pairs). Ids not in `old` are ignored: the block only
/// edits what the host sent it.
pub(crate) fn queue_ops(old: &[QueuedPrompt], new: &[(String, String)]) -> Vec<QueueOp> {
    let kept: Vec<&(String, String)> = new
        .iter()
        .filter(|(id, _)| old.iter().any(|q| q.id == *id))
        .collect();
    let mut ops: Vec<QueueOp> = old
        .iter()
        .filter(|q| !kept.iter().any(|(id, _)| *id == q.id))
        .map(|q| QueueOp::Remove(q.id.clone()))
        .collect();
    for (id, text) in &kept {
        if old.iter().any(|q| q.id == *id && q.text != *text) {
            ops.push(QueueOp::Edit {
                id: id.clone(),
                text: text.clone(),
            });
        }
    }
    let remaining: Vec<&String> = old
        .iter()
        .map(|q| &q.id)
        .filter(|id| kept.iter().any(|(k, _)| k == *id))
        .collect();
    let order: Vec<&String> = kept.iter().map(|(id, _)| id).collect();
    if remaining != order {
        ops.push(QueueOp::Reorder(order.into_iter().cloned().collect()));
    }
    ops
}

/// Sends what the block changed in `pane`'s queue to the host; the host's next live state shows the result.
pub(crate) fn edit_queue(app: &App, pane: Pane, next: &[QueuedMessage]) {
    let new: Vec<(String, String)> = next
        .iter()
        .map(|m| (m.id.clone(), m.text.clone()))
        .collect();
    let ops = pane.live.with_untracked(|l| queue_ops(&l.queue, &new));
    for op in ops {
        send_open(app, pane, |session| op.request(session));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(id: &str, text: &str) -> QueuedPrompt {
        QueuedPrompt {
            id: id.to_owned(),
            text: text.to_owned(),
            images: vec![],
        }
    }
    fn n(id: &str, text: &str) -> (String, String) {
        (id.to_owned(), text.to_owned())
    }

    #[test]
    fn removes_edits_and_reorders() {
        let old = [q("a", "one"), q("b", "two"), q("c", "three")];
        assert_eq!(
            queue_ops(&old, &[n("a", "one"), n("c", "three")]),
            [QueueOp::Remove("b".into())]
        );
        assert_eq!(
            queue_ops(&old, &[n("a", "uno"), n("b", "two"), n("c", "three")]),
            [QueueOp::Edit {
                id: "a".into(),
                text: "uno".into()
            }]
        );
        assert_eq!(
            queue_ops(&old, &[n("c", "three"), n("a", "one"), n("b", "two")]),
            [QueueOp::Reorder(vec!["c".into(), "a".into(), "b".into()])]
        );
    }
}
