//! Binary frames between host and app for one terminal: one kind byte, fixed fields big-endian,
//! then the payload.

use thiserror::Error;

/// A snapshot chunk carries at most this many bytes.
pub const MAX_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    SnapshotBegin { seq: u64, cols: u16, rows: u16 },
    SnapshotChunk(Vec<u8>),
    SnapshotEnd,
    Output { seq: u64, bytes: Vec<u8> },
    Exit { code: Option<i32> },
    Input(Vec<u8>),
    /// From the host: the terminal's size changed (its size owner resized it), and every app shows it at this size.
    /// From an app: its box now fits this size, which the terminal takes while that app owns the size.
    Resize { cols: u16, rows: u16 },
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("empty frame")]
    Empty,
    #[error("unknown frame kind {0}")]
    UnknownKind(u8),
    #[error("frame is shorter than its kind needs")]
    Truncated,
    #[error("frame has {0} bytes after its end")]
    Trailing(usize),
    #[error("snapshot chunk of {0} bytes exceeds {MAX_CHUNK}")]
    ChunkTooLarge(usize),
}

const SNAPSHOT_BEGIN: u8 = 1;
const SNAPSHOT_CHUNK: u8 = 2;
const SNAPSHOT_END: u8 = 3;
const OUTPUT: u8 = 4;
const EXIT: u8 = 5;
const INPUT: u8 = 6;
const RESIZE: u8 = 7;

pub fn encode(f: &Frame) -> Vec<u8> {
    let mut out = Vec::new();
    match f {
        Frame::SnapshotBegin { seq, cols, rows } => {
            out.push(SNAPSHOT_BEGIN);
            out.extend_from_slice(&seq.to_be_bytes());
            out.extend_from_slice(&cols.to_be_bytes());
            out.extend_from_slice(&rows.to_be_bytes());
        }
        Frame::SnapshotChunk(bytes) => {
            out.push(SNAPSHOT_CHUNK);
            out.extend_from_slice(bytes);
        }
        Frame::SnapshotEnd => out.push(SNAPSHOT_END),
        Frame::Output { seq, bytes } => {
            out.push(OUTPUT);
            out.extend_from_slice(&seq.to_be_bytes());
            out.extend_from_slice(bytes);
        }
        Frame::Exit { code } => {
            out.push(EXIT);
            out.push(u8::from(code.is_some()));
            out.extend_from_slice(&code.unwrap_or(0).to_be_bytes());
        }
        Frame::Input(bytes) => {
            out.push(INPUT);
            out.extend_from_slice(bytes);
        }
        Frame::Resize { cols, rows } => {
            out.push(RESIZE);
            out.extend_from_slice(&cols.to_be_bytes());
            out.extend_from_slice(&rows.to_be_bytes());
        }
    }
    out
}

pub fn decode(b: &[u8]) -> Result<Frame, FrameError> {
    let (&kind, rest) = b.split_first().ok_or(FrameError::Empty)?;
    let mut r = Reader(rest);
    let frame = match kind {
        SNAPSHOT_BEGIN => Frame::SnapshotBegin {
            seq: u64::from_be_bytes(r.take()?),
            cols: u16::from_be_bytes(r.take()?),
            rows: u16::from_be_bytes(r.take()?),
        },
        SNAPSHOT_CHUNK => {
            let bytes = r.rest();
            if bytes.len() > MAX_CHUNK {
                return Err(FrameError::ChunkTooLarge(bytes.len()));
            }
            Frame::SnapshotChunk(bytes)
        }
        SNAPSHOT_END => Frame::SnapshotEnd,
        OUTPUT => Frame::Output {
            seq: u64::from_be_bytes(r.take()?),
            bytes: r.rest(),
        },
        EXIT => {
            let [has_code] = r.take()?;
            let code = i32::from_be_bytes(r.take()?);
            Frame::Exit {
                code: (has_code != 0).then_some(code),
            }
        }
        INPUT => Frame::Input(r.rest()),
        RESIZE => Frame::Resize {
            cols: u16::from_be_bytes(r.take()?),
            rows: u16::from_be_bytes(r.take()?),
        },
        other => return Err(FrameError::UnknownKind(other)),
    };
    match r.0.len() {
        0 => Ok(frame),
        n => Err(FrameError::Trailing(n)),
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], FrameError> {
        let (head, tail) = self
            .0
            .split_first_chunk::<N>()
            .ok_or(FrameError::Truncated)?;
        self.0 = tail;
        Ok(*head)
    }

    fn rest(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0).to_vec()
    }
}
