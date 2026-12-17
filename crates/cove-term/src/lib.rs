//! cove terminal core: keeps a terminal's screen, turns it into a snapshot, encodes keys and
//! frames. Pure: no I/O. The host and the app both use it, so they agree on what a screen is.
#![forbid(unsafe_code)]

pub mod frame;
pub mod keys;
pub mod rules;
pub mod screen;
pub mod snapshot;

pub use frame::{Frame, FrameError, MAX_CHUNK, decode, encode};
pub use keys::{
    Key, Mods, MouseButton, MouseEvent, MouseKind, encode_key, encode_mouse, encode_paste,
};
pub use rules::{ClientId, ClientQueue, MAX_PENDING, Push, SizeOwner};
pub use screen::{Cell, CellFlags, Cursor, GridView, Modes, MouseMode, Point, Rgb, Screen};
pub use snapshot::snapshot;
