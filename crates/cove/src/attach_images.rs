//! Images for a prompt: the clipboard's image (⌘V) checked against the host's limits, with a thumbnail, and the
//! images of sent messages decoded for display.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cove_proto::ImageInput;
use gui::ImageSource;

/// Largest image the host takes, in bytes.
pub const MAX_BYTES: usize = 5 * 1024 * 1024;
/// Most images one prompt carries.
pub const MAX_IMAGES: usize = 10;
/// Most pixels (width, height) a composer thumbnail keeps: it shows 64 points high, twice that on a Retina screen.
const THUMB: (u32, u32) = (1024, 128);
/// Most pixels (width, height) an image in a sent message keeps: it shows 120 points high, at most a pane wide.
pub const SENT: (u32, u32) = (2048, 240);
/// Most pixels (width, height) an image in a reply keeps: it shows up to 320 points high, at most a pane wide.
pub const REPLY: (u32, u32) = (2048, 640);

/// An image waiting in the composer.
#[derive(Debug, Clone, PartialEq)]
pub struct Attached {
    pub id: u64,
    pub input: ImageInput,
    pub thumb: ImageSource,
}

// The thumbnail compares by identity (the same decoded pixels), which is an equivalence.
impl Eq for Attached {}

/// The media type of image bytes by their signature; `None` for a type Claude does not take.
#[must_use]
pub fn media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("image/webp")
    } else {
        None
    }
}

/// The media type of `bytes` when one more image may join the `already` waiting; else why not, as shown.
pub fn check(bytes: &[u8], already: usize) -> Result<&'static str, String> {
    if already >= MAX_IMAGES {
        return Err(format!("At most {MAX_IMAGES} images per prompt."));
    }
    let media = media_type(bytes)
        .ok_or_else(|| "Only PNG, JPEG, GIF and WebP images can be attached.".to_owned())?;
    if bytes.len() > MAX_BYTES {
        return Err(format!(
            "The image is {} KiB; the limit is 5 MiB.",
            bytes.len() / 1024
        ));
    }
    Ok(media)
}

/// `bytes` as an image for the prompt, after `already` others; else why it was refused.
pub fn attach(bytes: &[u8], already: usize, id: u64) -> Result<Attached, String> {
    let media = check(bytes, already)?;
    let thumb = decode(bytes, THUMB)?;
    Ok(Attached {
        id,
        input: ImageInput {
            media_type: media.to_owned(),
            data_base64: STANDARD.encode(bytes),
        },
        thumb,
    })
}

/// An image (base64) decoded for display, scaled down to fit `fit` pixels.
pub fn shown(data_base64: &str, fit: (u32, u32)) -> Result<ImageSource, String> {
    let bytes = STANDARD
        .decode(data_base64)
        .map_err(|e| format!("bad image data: {e}"))?;
    decode(&bytes, fit)
}

/// `bytes` decoded and scaled down, keeping the aspect, to fit `(width, height)` pixels.
pub fn decode(bytes: &[u8], (width, height): (u32, u32)) -> Result<ImageSource, String> {
    let img =
        image::load_from_memory(bytes).map_err(|e| format!("Could not read the image: {e}"))?;
    let img = if img.width() > width || img.height() > height {
        img.thumbnail(width, height)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    ImageSource::from_rgba(rgba.width(), rgba.height(), rgba.as_raw())
        .ok_or_else(|| "Could not show the image.".to_owned())
}

/// Files the user picks in macOS's file chooser (`osascript`'s `choose file`), each with its name, read whole;
/// none when they cancel. Blocks until the chooser closes: call it off the UI thread.
pub fn pick_files() -> Result<Vec<(String, Vec<u8>)>, String> {
    let script = [
        "set picked to choose file with prompt \"Attach files\" with multiple selections allowed",
        "set out to \"\"",
        "repeat with f in picked",
        "set out to out & POSIX path of f & linefeed",
        "end repeat",
        "return out",
    ];
    let mut cmd = std::process::Command::new("osascript");
    for line in script {
        cmd.arg("-e").arg(line);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("Could not open the file chooser: {e}"))?;
    if !out.status.success() {
        // -128: the user cancelled.
        let err = String::from_utf8_lossy(&out.stderr);
        return if err.contains("-128") {
            Ok(Vec::new())
        } else {
            Err(format!("The file chooser failed: {}", err.trim()))
        };
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|p| {
            let name = std::path::Path::new(p)
                .file_name()
                .map_or_else(|| p.to_owned(), |n| n.to_string_lossy().into_owned());
            std::fs::read(p)
                .map(|bytes| (name, bytes))
                .map_err(|e| format!("Could not read {p}: {e}"))
        })
        .collect()
}

/// The clipboard's image as PNG bytes; `None` when it holds none. Reads the clipboard, never writes it.
pub fn clipboard_png() -> Result<Option<Vec<u8>>, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("clipboard: {e}"))?;
    let img = match clipboard.get_image() {
        Ok(img) => img,
        Err(arboard::Error::ContentNotAvailable) => return Ok(None),
        Err(e) => return Err(format!("clipboard: {e}")),
    };
    let (w, h) = (
        u32::try_from(img.width).map_err(|e| e.to_string())?,
        u32::try_from(img.height).map_err(|e| e.to_string())?,
    );
    let rgba = image::RgbaImage::from_raw(w, h, img.bytes.into_owned())
        .ok_or_else(|| "clipboard: the image's size does not match its pixels".to_owned())?;
    let mut png = std::io::Cursor::new(Vec::new());
    rgba.write_to(&mut png, image::ImageFormat::Png)
        .map_err(|e| format!("clipboard: {e}"))?;
    Ok(Some(png.into_inner()))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn limits_and_types() {
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::new(400, 200)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let a = attach(&png, 0, 7).unwrap();
        assert_eq!(
            (a.input.media_type.as_str(), a.thumb.size()),
            ("image/png", (256, 128))
        );
        assert_eq!(STANDARD.decode(&a.input.data_base64).unwrap(), png);
        assert_eq!(
            check(&png, MAX_IMAGES),
            Err("At most 10 images per prompt.".to_owned())
        );
        assert!(check(b"%PDF-1.7", 0).unwrap_err().starts_with("Only PNG"));
        assert_eq!(media_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        let mut big = png.clone();
        big.resize(MAX_BYTES + 1, 0);
        assert!(check(&big, 0).unwrap_err().contains("limit is 5 MiB"));
    }
}
