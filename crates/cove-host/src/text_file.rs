//! Text files a reply cites, read by path for the client's file view.
use std::io::Read as _;
use std::path::Path;

use crate::store::StoreError;

/// Most bytes of a file sent; a longer one is cut at a character boundary and marked truncated.
pub const MAX_TEXT_BYTES: usize = 512 * 1024;

/// The text of the file at `path` (see [`crate::folders::resolve`]), its first [`MAX_TEXT_BYTES`] at most, and
/// whether more followed; refused unless it is UTF-8 without NUL bytes.
pub fn read(base: &Path, path: &str) -> Result<(String, bool), StoreError> {
    let full = crate::folders::resolve(base, path);
    let not_found = || StoreError::NotFound(format!("file {path}"));
    let file = match std::fs::File::open(&full) {
        Ok(f) if f.metadata()?.is_file() => f,
        Ok(_) => return Err(not_found()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(not_found()),
        Err(e) => return Err(e.into()),
    };
    let mut bytes = Vec::new();
    // One byte past the limit tells whether the file goes on.
    let limit = u64::try_from(MAX_TEXT_BYTES.saturating_add(1)).unwrap_or(u64::MAX);
    file.take(limit).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > MAX_TEXT_BYTES;
    bytes.truncate(MAX_TEXT_BYTES);
    let not_text = || StoreError::InvalidFile(format!("{path} is not a text file"));
    if bytes.contains(&0) {
        return Err(not_text());
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        // The cut can split a character; anything else is not UTF-8.
        Err(e) if truncated && e.utf8_error().error_len().is_none() => {
            let valid = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).map_err(|_| not_text())?
        }
        Err(_) => return Err(not_text()),
    };
    Ok((text, truncated))
}
