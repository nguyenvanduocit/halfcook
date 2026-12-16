//! A window's panes: the tiled layer, floating panes over it, which pane has focus, the zoomed pane, the
//! focus history and the closed panes that can come back. It knows panes by id only; what a pane shows is
//! the app's business.
use serde::{Deserialize, Serialize};

use crate::tree::{Axis, DropZone, Node, PaneId, Rect, Side, Split};

/// A pane over the tiled layer, in its own box (fractions of the layer's area).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Floating {
    pub id: PaneId,
    pub rect: Rect,
    /// Waiting as a capsule in the layer's corner instead of drawn.
    pub minimized: bool,
}

/// A closed pane and where it was: the tiled layer as it was then, or its floating box.
#[derive(Clone, Debug, PartialEq)]
struct Closed {
    id: PaneId,
    tree: Option<Node>,
    floating: Option<Floating>,
}

/// How layout changes size the panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// Even out the panes when one opens or closes; dividers the user dragged stay put.
    pub autobalance: bool,
}

const HISTORY: usize = 50;
const UNDO: usize = 20;

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Workspace {
    tree: Option<Node>,
    /// Drawn in this order: the last is on top.
    floating: Vec<Floating>,
    focus: Option<PaneId>,
    zoom: Option<PaneId>,
    /// The panes focused before, the latest last.
    #[serde(skip)]
    back: Vec<PaneId>,
    #[serde(skip)]
    closed: Vec<Closed>,
    /// The number the next pane or split gets.
    next: u64,
}

impl Workspace {
    /// One pane filling the layer, focused.
    #[must_use]
    pub fn single() -> (Workspace, PaneId) {
        let id = PaneId(0);
        (
            Workspace {
                tree: Some(Node::Pane(id)),
                focus: Some(id),
                next: 1,
                ..Workspace::default()
            },
            id,
        )
    }

    #[must_use]
    pub fn tree(&self) -> Option<&Node> {
        self.tree.as_ref()
    }

    #[must_use]
    pub fn floating(&self) -> &[Floating] {
        &self.floating
    }

    #[must_use]
    pub fn focus(&self) -> Option<PaneId> {
        self.focus
    }

    #[must_use]
    pub fn zoom(&self) -> Option<PaneId> {
        self.zoom
    }

    /// Every open pane: the tiled ones in tree order, then the floating ones.
    #[must_use]
    pub fn panes(&self) -> Vec<PaneId> {
        let mut out = self.tree.as_ref().map(Node::panes).unwrap_or_default();
        out.extend(self.floating.iter().map(|f| f.id));
        out
    }

    #[must_use]
    pub fn contains(&self, id: PaneId) -> bool {
        self.is_tiled(id) || self.is_floating(id)
    }

    #[must_use]
    pub fn is_tiled(&self, id: PaneId) -> bool {
        self.tree.as_ref().is_some_and(|t| t.contains(id))
    }

    #[must_use]
    pub fn is_floating(&self, id: PaneId) -> bool {
        self.floating.iter().any(|f| f.id == id)
    }

    /// The closed panes that can come back, the latest last.
    #[must_use]
    pub fn closed(&self) -> Vec<PaneId> {
        self.closed.iter().map(|c| c.id).collect()
    }

    fn fresh(&mut self) -> u64 {
        let n = self.next;
        self.next += 1;
        n
    }

    fn tidy(&mut self, o: Options) {
        if o.autobalance
            && let Some(t) = &mut self.tree
        {
            t.balance();
        }
    }

    fn visible(&self, id: PaneId) -> bool {
        self.is_tiled(id) || self.floating.iter().any(|f| f.id == id && !f.minimized)
    }

    /// The tiled pane a new one goes beside: the focused one, else the one focused last.
    fn anchor(&self) -> Option<PaneId> {
        self.focus
            .filter(|f| self.is_tiled(*f))
            .or_else(|| self.back.iter().rev().copied().find(|b| self.is_tiled(*b)))
    }

    /// Puts pane `id` in the tiled layer: on `side` of `beside`, else to the right of everything.
    fn insert(&mut self, id: PaneId, beside: Option<PaneId>, side: Side) {
        let split = self.fresh();
        self.tree = Some(match (self.tree.take(), beside) {
            (None, _) => Node::Pane(id),
            (Some(t), Some(b)) if t.contains(b) => t.split(b, id, side, split),
            (Some(t), _) => Node::Split(Split {
                id: split,
                axis: Axis::Row,
                ratio: 0.5,
                pinned: false,
                a: Box::new(t),
                b: Box::new(Node::Pane(id)),
            }),
        });
    }

    /// Focuses `id`: a floating pane comes to the top (and back from the corner), and a zoom on another
    /// tiled pane ends.
    pub fn set_focus(&mut self, id: PaneId) {
        if !self.contains(id) {
            return;
        }
        self.back.retain(|b| *b != id);
        if let Some(prev) = self.focus.filter(|p| *p != id) {
            self.back.retain(|b| *b != prev);
            self.back.push(prev);
            if self.back.len() > HISTORY {
                self.back.remove(0);
            }
        }
        if let Some(i) = self.floating.iter().position(|f| f.id == id) {
            let mut f = self.floating.remove(i);
            f.minimized = false;
            self.floating.push(f);
        }
        if self.zoom.is_some_and(|z| z != id) && self.is_tiled(id) {
            self.zoom = None;
        }
        self.focus = Some(id);
    }

    /// After the focused pane went away or out of sight: focus the latest visible pane focused before.
    fn refocus(&mut self) {
        if self.focus.is_some_and(|f| self.visible(f)) {
            return;
        }
        let prev = self.back.iter().rev().copied().find(|b| self.visible(*b));
        let any = self.tree.as_ref().and_then(|t| t.panes().first().copied());
        let floating = self
            .floating
            .iter()
            .rev()
            .find(|f| !f.minimized)
            .map(|f| f.id);
        self.focus = prev.or(any).or(floating);
        let open: Vec<PaneId> = self.panes();
        self.back.retain(|b| open.contains(b));
    }

    /// Opens a new pane on `side` of `target` (else of the focused tiled pane) and focuses it.
    pub fn split(&mut self, target: Option<PaneId>, side: Side, o: Options) -> PaneId {
        let id = PaneId(self.fresh());
        let beside = target
            .filter(|t| self.is_tiled(*t))
            .or_else(|| self.anchor());
        self.insert(id, beside, side);
        self.zoom = None;
        self.tidy(o);
        self.set_focus(id);
        id
    }

    /// Closes pane `id`; [`Workspace::reopen`] brings it back.
    pub fn close(&mut self, id: PaneId, o: Options) {
        if !self.contains(id) {
            return;
        }
        let floating = self.floating.iter().find(|f| f.id == id).copied();
        self.closed.push(Closed {
            id,
            tree: self.tree.clone(),
            floating,
        });
        if self.closed.len() > UNDO {
            self.closed.remove(0);
        }
        if floating.is_some() {
            self.floating.retain(|f| f.id != id);
        } else {
            self.tree = self.tree.take().and_then(|t| t.remove(id));
            self.tidy(o);
        }
        if self.zoom == Some(id) {
            self.zoom = None;
        }
        self.refocus();
    }

    /// Brings back the pane closed last: in its old place when the tiled layer has not changed since, else
    /// beside the focused pane. Returns its id.
    pub fn reopen(&mut self, o: Options) -> Option<PaneId> {
        let c = self.closed.pop()?;
        if let Some(f) = c.floating {
            self.floating.push(f);
        } else {
            let mut now = self.tree.as_ref().map(Node::panes).unwrap_or_default();
            let mut then: Vec<PaneId> = c
                .tree
                .as_ref()
                .map(Node::panes)
                .unwrap_or_default()
                .into_iter()
                .filter(|p| *p != c.id)
                .collect();
            now.sort();
            then.sort();
            if now == then && c.tree.is_some() {
                self.tree = c.tree;
            } else {
                let beside = self.anchor();
                self.insert(c.id, beside, Side::Right);
                self.tidy(o);
            }
        }
        self.set_focus(c.id);
        Some(c.id)
    }

    /// Moves tiled pane `src` beside `target`, or swaps the two; a floating `src` docks beside `target`.
    pub fn move_pane(&mut self, src: PaneId, target: PaneId, zone: DropZone, o: Options) {
        if src == target || !self.is_tiled(target) {
            return;
        }
        let split = self.fresh();
        let Some(tree) = self.tree.take() else { return };
        self.tree = Some(match zone {
            DropZone::Swap if self.is_floating(src) => tree,
            DropZone::Swap => {
                let mut t = tree;
                t.swap(src, target);
                t
            }
            DropZone::Edge(side) => {
                self.floating.retain(|f| f.id != src);
                match tree.remove(src) {
                    Some(t) => t.split(target, src, side, split),
                    None => Node::Pane(src),
                }
            }
        });
        self.tidy(o);
        self.set_focus(src);
    }

    /// Drags split `split`'s divider so its first half takes `ratio`; balancing leaves it there after.
    pub fn resize(&mut self, split: u64, ratio: f32) {
        if let Some(t) = &mut self.tree {
            t.set_ratio(split, ratio);
        }
    }

    /// Lets balancing size split `split` again, and balances now.
    pub fn unpin(&mut self, split: u64) {
        if let Some(t) = &mut self.tree {
            t.unpin(split);
            t.balance();
        }
    }

    /// Zooms tiled pane `id` over the layer, or ends its zoom.
    pub fn toggle_zoom(&mut self, id: PaneId) {
        if !self.is_tiled(id) {
            return;
        }
        self.zoom = if self.zoom == Some(id) {
            None
        } else {
            Some(id)
        };
        self.set_focus(id);
    }

    /// Lifts tiled pane `id` out of the layer into a floating box.
    pub fn float(&mut self, id: PaneId, o: Options) {
        if !self.is_tiled(id) {
            return;
        }
        let n = self.floating.len() as f32;
        let rect = Rect {
            x: 0.22 + n * 0.03,
            y: 0.14 + n * 0.04,
            w: 0.5,
            h: 0.6,
        };
        self.tree = self.tree.take().and_then(|t| t.remove(id));
        if self.zoom == Some(id) {
            self.zoom = None;
        }
        self.floating.push(Floating {
            id,
            rect,
            minimized: false,
        });
        self.tidy(o);
        self.set_focus(id);
    }

    /// Puts floating pane `id` back in the tiled layer, beside the tiled pane focused last.
    pub fn dock(&mut self, id: PaneId, o: Options) {
        if !self.is_floating(id) {
            return;
        }
        self.floating.retain(|f| f.id != id);
        let beside = self.anchor();
        self.insert(id, beside, Side::Right);
        self.tidy(o);
        self.set_focus(id);
    }

    /// Moves or sizes floating pane `id`'s box, kept reachable inside the layer.
    pub fn place(&mut self, id: PaneId, rect: Rect) {
        if let Some(f) = self.floating.iter_mut().find(|f| f.id == id) {
            let w = rect.w.clamp(0.15, 1.0);
            let h = rect.h.clamp(0.15, 1.0);
            f.rect = Rect {
                x: rect.x.clamp(0.08 - w, 0.92),
                y: rect.y.clamp(0.0, 0.94),
                w,
                h,
            };
        }
    }

    /// Sends floating pane `id` to the corner; focusing it brings it back.
    pub fn minimize(&mut self, id: PaneId) {
        if let Some(f) = self.floating.iter_mut().find(|f| f.id == id) {
            f.minimized = true;
            self.refocus();
        }
    }
}
