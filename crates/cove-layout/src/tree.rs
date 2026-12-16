//! The tiled layer: a binary tree of splits whose leaves are panes, and the geometry drawn from it.
//! Rectangles are fractions of the area the layer fills (`0.0..=1.0`), so the tree needs no window size.
use serde::{Deserialize, Serialize};

/// A pane, by a number its workspace gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PaneId(pub u64);

/// How a split divides its area: `Row` puts its halves side by side, `Column` stacks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Axis {
    Row,
    Column,
}

/// Where a new or moved pane goes beside another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    fn axis(self) -> Axis {
        match self {
            Side::Left | Side::Right => Axis::Row,
            Side::Top | Side::Bottom => Axis::Column,
        }
    }

    /// The new pane takes the first half: left of or above the other.
    fn first(self) -> bool {
        matches!(self, Side::Left | Side::Top)
    }
}

/// Where a pane dragged over another lands: beside it, or in its place (the two swap).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropZone {
    Edge(Side),
    Swap,
}

#[derive(Clone, Copy, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const UNIT: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };

    #[must_use]
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }

    /// The part of this pane's area a pane dropped in `zone` takes.
    #[must_use]
    pub fn zone(self, zone: DropZone) -> Rect {
        let (hw, hh) = (self.w / 2.0, self.h / 2.0);
        match zone {
            DropZone::Swap => self,
            DropZone::Edge(Side::Left) => Rect { w: hw, ..self },
            DropZone::Edge(Side::Right) => Rect {
                x: self.x + hw,
                w: hw,
                ..self
            },
            DropZone::Edge(Side::Top) => Rect { h: hh, ..self },
            DropZone::Edge(Side::Bottom) => Rect {
                y: self.y + hh,
                h: hh,
                ..self
            },
        }
    }

    fn halves(self, axis: Axis, ratio: f32) -> (Rect, Rect) {
        match axis {
            Axis::Row => {
                let wa = self.w * ratio;
                (
                    Rect { w: wa, ..self },
                    Rect {
                        x: self.x + wa,
                        w: self.w - wa,
                        ..self
                    },
                )
            }
            Axis::Column => {
                let ha = self.h * ratio;
                (
                    Rect { h: ha, ..self },
                    Rect {
                        y: self.y + ha,
                        h: self.h - ha,
                        ..self
                    },
                )
            }
        }
    }
}

/// The drop zone at a point inside a pane, as fractions of its width (`u`) and height (`v`): the middle
/// swaps, the band along each edge places beside it on that edge.
#[must_use]
pub fn drop_zone(u: f32, v: f32) -> DropZone {
    if (0.3..0.7).contains(&u) && (0.3..0.7).contains(&v) {
        return DropZone::Swap;
    }
    let edges = [
        (u, Side::Left),
        (1.0 - u, Side::Right),
        (v, Side::Top),
        (1.0 - v, Side::Bottom),
    ];
    let nearest = edges
        .into_iter()
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(Side::Right, |(_, s)| s);
    DropZone::Edge(nearest)
}

const MIN_RATIO: f32 = 0.12;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Node {
    Pane(PaneId),
    Split(Split),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Split {
    pub id: u64,
    pub axis: Axis,
    /// The first half's share of the split's area.
    pub ratio: f32,
    /// The user dragged the divider: balancing leaves this ratio alone.
    pub pinned: bool,
    pub a: Box<Node>,
    pub b: Box<Node>,
}

/// The line between a split's halves, where the user drags to resize it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Divider {
    pub split: u64,
    pub axis: Axis,
    /// The area of the whole split the divider divides.
    pub parent: Rect,
    pub ratio: f32,
    pub pinned: bool,
}

impl Divider {
    /// The ratio that puts this divider at a point of the layer (fractions).
    #[must_use]
    pub fn ratio_at(&self, x: f32, y: f32) -> f32 {
        match self.axis {
            Axis::Row => (x - self.parent.x) / self.parent.w,
            Axis::Column => (y - self.parent.y) / self.parent.h,
        }
    }
}

/// Each pane's area and each divider, in tree order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Geometry {
    pub panes: Vec<(PaneId, Rect)>,
    pub dividers: Vec<Divider>,
}

impl Geometry {
    #[must_use]
    pub fn rect(&self, id: PaneId) -> Option<Rect> {
        self.panes.iter().find(|(p, _)| *p == id).map(|(_, r)| *r)
    }

    /// The pane under a point of the layer, other than `except`, and the drop zone the point is in.
    #[must_use]
    pub fn drop_target(&self, x: f32, y: f32, except: PaneId) -> Option<(PaneId, DropZone)> {
        self.panes
            .iter()
            .find(|(p, r)| *p != except && r.contains(x, y))
            .map(|(p, r)| (*p, drop_zone((x - r.x) / r.w, (y - r.y) / r.h)))
    }
}

impl Node {
    #[must_use]
    pub fn panes(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect(&self, out: &mut Vec<PaneId>) {
        match self {
            Node::Pane(p) => out.push(*p),
            Node::Split(s) => {
                s.a.collect(out);
                s.b.collect(out);
            }
        }
    }

    #[must_use]
    pub fn contains(&self, id: PaneId) -> bool {
        match self {
            Node::Pane(p) => *p == id,
            Node::Split(s) => s.a.contains(id) || s.b.contains(id),
        }
    }

    #[must_use]
    pub fn geometry(&self) -> Geometry {
        let mut g = Geometry::default();
        self.place(Rect::UNIT, &mut g);
        g
    }

    fn place(&self, r: Rect, g: &mut Geometry) {
        match self {
            Node::Pane(p) => g.panes.push((*p, r)),
            Node::Split(s) => {
                g.dividers.push(Divider {
                    split: s.id,
                    axis: s.axis,
                    parent: r,
                    ratio: s.ratio,
                    pinned: s.pinned,
                });
                let (ra, rb) = r.halves(s.axis, s.ratio);
                s.a.place(ra, g);
                s.b.place(rb, g);
            }
        }
    }

    /// Puts pane `new` on `side` of pane `target`, the two halving its area.
    #[must_use]
    pub fn split(self, target: PaneId, new: PaneId, side: Side, split: u64) -> Node {
        match self {
            Node::Pane(p) if p == target => {
                let (a, b) = if side.first() {
                    (Node::Pane(new), self)
                } else {
                    (self, Node::Pane(new))
                };
                Node::Split(Split {
                    id: split,
                    axis: side.axis(),
                    ratio: 0.5,
                    pinned: false,
                    a: Box::new(a),
                    b: Box::new(b),
                })
            }
            Node::Pane(_) => self,
            Node::Split(s) => Node::Split(Split {
                a: Box::new(s.a.split(target, new, side, split)),
                b: Box::new(s.b.split(target, new, side, split)),
                ..s
            }),
        }
    }

    /// The tree without pane `id`: its sibling takes the place of their split. `None` when it was the only pane.
    #[must_use]
    pub fn remove(self, id: PaneId) -> Option<Node> {
        match self {
            Node::Pane(p) => (p != id).then_some(self),
            Node::Split(s) => match (s.a.remove(id), s.b.remove(id)) {
                (Some(a), Some(b)) => Some(Node::Split(Split {
                    a: Box::new(a),
                    b: Box::new(b),
                    ..s
                })),
                (one, None) | (None, one) => one,
            },
        }
    }

    /// Panes `x` and `y` trade places.
    pub fn swap(&mut self, x: PaneId, y: PaneId) {
        match self {
            Node::Pane(p) if *p == x => *p = y,
            Node::Pane(p) if *p == y => *p = x,
            Node::Pane(_) => {}
            Node::Split(s) => {
                s.a.swap(x, y);
                s.b.swap(x, y);
            }
        }
    }

    /// Sets split `id`'s ratio, kept off the edges, and pins it.
    pub fn set_ratio(&mut self, id: u64, ratio: f32) {
        self.with_split(id, &mut |s| {
            s.ratio = ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO);
            s.pinned = true;
        });
    }

    /// Lets balancing size split `id` again.
    pub fn unpin(&mut self, id: u64) {
        self.with_split(id, &mut |s| s.pinned = false);
    }

    fn with_split(&mut self, id: u64, f: &mut dyn FnMut(&mut Split)) {
        if let Node::Split(s) = self {
            if s.id == id {
                f(s);
            } else {
                s.a.with_split(id, f);
                s.b.with_split(id, f);
            }
        }
    }

    /// Sizes every unpinned split so the panes in a run of same-axis splits share its length evenly.
    pub fn balance(&mut self) {
        if let Node::Split(s) = self {
            s.a.balance();
            s.b.balance();
            if !s.pinned {
                let wa = s.a.weight(s.axis);
                s.ratio = wa / (wa + s.b.weight(s.axis));
            }
        }
    }

    /// How many panes lie along `axis`, the run of same-axis splits counted through.
    fn weight(&self, axis: Axis) -> f32 {
        match self {
            Node::Split(s) if s.axis == axis => s.a.weight(axis) + s.b.weight(axis),
            _ => 1.0,
        }
    }
}
