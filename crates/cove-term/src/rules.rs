//! Small rules the host applies to its terminal clients: how large a terminal may be, who decides
//! the size, and when a slow client is dropped.

/// The largest terminal: 1000 columns by 500 rows, beyond any window at a readable font. A screen
/// takes about 48 bytes a cell, so 65535×65535 from a bad client would abort the host.
pub const MAX_COLS: u16 = 1000;
pub const MAX_ROWS: u16 = 500;

/// A size a client asked for, cut to [`MAX_COLS`]×[`MAX_ROWS`]. Every size from the wire goes
/// through it: a larger window shows the terminal at the largest size, as an app that is not the
/// size owner does.
#[must_use]
pub fn bound_size(cols: u16, rows: u16) -> (u16, u16) {
    (cols.min(MAX_COLS), rows.min(MAX_ROWS))
}

/// One attached client of a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientId(pub u64);

/// Who decides the terminal's size: the client that most recently attached or typed. The sizes
/// the others asked for are remembered and applied when they become the owner.
#[derive(Debug, Default)]
pub struct SizeOwner {
    /// Least recent first; the last entry is the owner.
    clients: Vec<(ClientId, (u16, u16))>,
    applied: Option<(u16, u16)>,
}

impl SizeOwner {
    /// A client attached or resized its window. A new client becomes the owner; a known one
    /// only has its size remembered unless it already is the owner. Returns the size to apply,
    /// if it changed, within [`bound_size`].
    pub fn request(&mut self, client: ClientId, cols: u16, rows: u16) -> Option<(u16, u16)> {
        let (cols, rows) = bound_size(cols, rows);
        match self.clients.iter_mut().find(|c| c.0 == client) {
            Some(known) => known.1 = (cols, rows),
            None => self.clients.push((client, (cols, rows))),
        }
        if self.clients.last().map(|c| c.0) == Some(client) {
            self.apply_owner()
        } else {
            None
        }
    }

    /// A client typed. It becomes the owner; returns the size to apply, if it changed.
    pub fn typed(&mut self, client: ClientId) -> Option<(u16, u16)> {
        let at = self.clients.iter().position(|c| c.0 == client)?;
        let entry = self.clients.remove(at);
        self.clients.push(entry);
        self.apply_owner()
    }

    /// A client left. Ownership passes to the most recent remaining client; returns the size to
    /// apply, if it changed.
    pub fn left(&mut self, client: ClientId) -> Option<(u16, u16)> {
        self.clients.retain(|c| c.0 != client);
        self.apply_owner()
    }

    fn apply_owner(&mut self) -> Option<(u16, u16)> {
        let size = self.clients.last()?.1;
        if self.applied == Some(size) {
            return None;
        }
        self.applied = Some(size);
        Some(size)
    }
}

/// The most a client may have waiting to be sent before it is dropped and re-snapshotted.
pub const MAX_PENDING: usize = 1024 * 1024;

/// Whether a frame fits in a client's queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Push {
    Queued,
    /// The client is too far behind: drop it and send a fresh snapshot.
    Overflow,
}

/// Bytes queued for one slow client.
#[derive(Debug, Default)]
pub struct ClientQueue {
    pending: usize,
}

impl ClientQueue {
    /// A frame of `frame_len` bytes is about to be queued.
    pub fn push(&mut self, frame_len: usize) -> Push {
        let total = self.pending.saturating_add(frame_len);
        if total > MAX_PENDING {
            return Push::Overflow;
        }
        self.pending = total;
        Push::Queued
    }

    /// `len` queued bytes reached the client.
    pub fn sent(&mut self, len: usize) {
        self.pending = self.pending.saturating_sub(len);
    }
}
