//! Pasted images, stored once per session by content hash.
use std::path::{Path, PathBuf};

use base64::Engine as _;
use cove_proto::{ImageId, ImageInput, SessionId};
use sha2::{Digest as _, Sha256};

use crate::store::StoreError;

/// Largest image accepted, decoded.
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// Most images in one prompt.
pub const MAX_IMAGES_PER_PROMPT: usize = 10;

pub struct ImageStore {
    dir: PathBuf,
}

impl ImageStore {
    #[must_use]
    pub fn new(state_dir: &Path) -> ImageStore {
        ImageStore {
            dir: state_dir.join("sessions"),
        }
    }

    pub fn put(
        &self,
        session: &SessionId,
        image: &ImageInput,
    ) -> Result<(ImageId, PathBuf), StoreError> {
        let ext = ext_of(&image.media_type).ok_or_else(|| {
            StoreError::InvalidImage(format!(
                "{} is not PNG, JPEG, GIF or WebP",
                image.media_type
            ))
        })?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&image.data_base64)
            .map_err(|e| StoreError::InvalidImage(format!("bad image data: {e}")))?;
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(StoreError::InvalidImage(format!(
                "image is {} bytes; the limit is {MAX_IMAGE_BYTES}",
                bytes.len()
            )));
        }
        let id = ImageId(hex(&Sha256::digest(&bytes)));
        let dir = self.dir.join(session.0.as_str()).join("images");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.{ext}", id.0));
        if !path.exists() {
            let tmp = dir.join(format!("{}.tmp", id.0));
            std::fs::write(&tmp, &bytes)?;
            std::fs::rename(&tmp, &path)?;
        }
        Ok((id, path))
    }

    /// The image's media type and bytes.
    pub fn get(&self, session: &SessionId, id: &ImageId) -> Result<(String, Vec<u8>), StoreError> {
        let not_found = || StoreError::NotFound(format!("image {id}"));
        // Both ids name folders: a session id is a ULID, an image id a sha256.
        let plain = !session.0.is_empty() && session.0.bytes().all(|b| b.is_ascii_alphanumeric());
        if !plain || id.0.len() != 64 || !id.0.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(not_found());
        }
        let dir = self.dir.join(session.0.as_str()).join("images");
        for (media, ext) in TYPES {
            match std::fs::read(dir.join(format!("{}.{ext}", id.0))) {
                Ok(bytes) => return Ok(((*media).to_owned(), bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(not_found())
    }
}

/// The image file at `path` (absolute, `~/`-relative or relative to `base`) and its media type, told by its first
/// bytes; refused unless it is a PNG, JPEG, GIF or WebP of at most [`MAX_IMAGE_BYTES`].
pub fn read_file(base: &Path, path: &str) -> Result<(String, Vec<u8>), StoreError> {
    let path = path.strip_prefix("file://").unwrap_or(path);
    let full = match path.strip_prefix("~/") {
        Some(rest) => crate::folders::home_dir().join(rest),
        None => base.join(path),
    };
    let not_found = || StoreError::NotFound(format!("image {path}"));
    let meta = match std::fs::metadata(&full) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Err(not_found()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(not_found()),
        Err(e) => return Err(e.into()),
    };
    if meta.len() > MAX_IMAGE_BYTES as u64 {
        return Err(StoreError::InvalidImage(format!(
            "image is {} bytes; the limit is {MAX_IMAGE_BYTES}",
            meta.len()
        )));
    }
    let bytes = std::fs::read(&full)?;
    let media = sniff(&bytes)
        .ok_or_else(|| StoreError::InvalidImage(format!("{path} is not PNG, JPEG, GIF or WebP")))?;
    Ok((media.to_owned(), bytes))
}

/// The media type `bytes` start like, among the ones a prompt takes.
fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

const TYPES: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
];

fn ext_of(media_type: &str) -> Option<&'static str> {
    TYPES
        .iter()
        .find(|(m, _)| *m == media_type)
        .map(|(_, e)| *e)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(media_type: &str, bytes: &[u8]) -> ImageInput {
        ImageInput {
            media_type: media_type.into(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    #[test]
    fn image_limits() {
        let dir = tempfile::tempdir().unwrap();
        let store = ImageStore::new(dir.path());
        let s = SessionId("s1".into());
        let png = b"\x89PNG\r\n\x1a\nfake";

        let (id, path) = store.put(&s, &input("image/png", png)).unwrap();
        assert_eq!(id.0.len(), 64);
        assert!(path.ends_with(format!("s1/images/{}.png", id.0)));
        let (id2, _) = store.put(&s, &input("image/png", png)).unwrap();
        assert_eq!(id, id2);
        assert_eq!(
            store.get(&s, &id).unwrap(),
            ("image/png".to_owned(), png.to_vec())
        );

        let big = vec![0u8; MAX_IMAGE_BYTES + 1];
        assert!(matches!(
            store.put(&s, &input("image/jpeg", &big)),
            Err(StoreError::InvalidImage(_))
        ));
        assert!(matches!(
            store.put(&s, &input("text/plain", b"hi")),
            Err(StoreError::InvalidImage(_))
        ));
        assert!(matches!(
            store.get(&s, &ImageId("../../state".into())),
            Err(StoreError::NotFound(_))
        ));
    }
}
