//! The window's pane layout as plain data, with no drawing in it: a split tree of tiled panes, floating
//! panes over it, focus, zoom and closed-pane undo. The app draws it and sends it the user's gestures.
mod tree;
mod workspace;

pub use tree::{Axis, Divider, DropZone, Geometry, Node, PaneId, Rect, Side, Split, drop_zone};
pub use workspace::{Floating, Options, Workspace};
