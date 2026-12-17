//! cove wire protocol: message types, JSON codec, API revision range. Pure: no I/O.
#![forbid(unsafe_code)]

pub mod addr;
pub mod codec;
pub mod msg;

pub use addr::{AddrError, AgentAddr, SessionLink};
pub use codec::{
    CodecError, FILE_BUDGET, MAX_FIELD, MAX_FILES, MAX_MESSAGE, auto_title, cap_fields, decode,
    encode,
};
pub use msg::*;

/// API revision this build speaks.
pub const API_REVISION: u32 = 1;
/// Oldest client revision this build accepts.
pub const MIN_SUPPORTED_REVISION: u32 = 1;

/// Whether a peer speaking `client` revision is accepted.
#[must_use]
pub fn revision_supported(client: u32) -> bool {
    (MIN_SUPPORTED_REVISION..=API_REVISION).contains(&client)
}
