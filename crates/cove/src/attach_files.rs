//! Files a prompt carries, shown as chips: in the composer before sending, and in the sent message.

use cove_proto::FileInput;
use gui::prelude::*;
use gui::{Element, Icon, div, icon, text};
use shadcn::theme;

use crate::app::row;

/// A file waiting in the composer: only what the user gave; the host makes the rest when the prompt is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedFile {
    /// Tells this file apart from the others in the composer.
    pub id: u64,
    pub name: String,
    pub bytes: Vec<u8>,
}

impl AttachedFile {
    #[must_use]
    pub fn size(&self) -> u64 {
        u64::try_from(self.bytes.len()).unwrap_or(u64::MAX)
    }

    /// The file as a prompt carries it.
    #[must_use]
    pub fn into_input(self) -> FileInput {
        FileInput {
            data_base64: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                &self.bytes,
            ),
            name: self.name,
        }
    }
}

/// Why one more file is refused when `count` files are already taken and it brings what one message carries to
/// `total` bytes ([`cove_proto::MAX_FILES`], [`cove_proto::FILE_BUDGET`]); `None` when it fits.
#[must_use]
pub fn refusal(count: usize, total: usize) -> Option<String> {
    if count >= cove_proto::MAX_FILES {
        Some(format!("At most {} files per prompt.", cove_proto::MAX_FILES))
    } else if total > cove_proto::FILE_BUDGET {
        Some(format!(
            "Files and images of one prompt are at most {} together.",
            human_size(cove_proto::FILE_BUDGET as u64)
        ))
    } else {
        None
    }
}

/// `n` bytes as people read them: `5 B`, `12.3 KB`, `4.0 MB`.
#[must_use]
pub fn human_size(n: u64) -> String {
    #[allow(clippy::cast_precision_loss)] // display only
    let f = n as f64;
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", f / 1024.0)
    } else {
        format!("{:.1} MB", f / (1024.0 * 1024.0))
    }
}

/// One file: its icon, name and size in a bordered pill, then `trailing` (a remove button, or nothing).
pub fn chip(name: &str, size: u64, trailing: Element) -> Element {
    let t = theme();
    row(6.0)
        .align_items(Align::Center)
        .padding_x(8.0)
        .padding_y(4.0)
        .radius(8.0)
        .border(1.0)
        .border_color(t.border)
        .background(t.muted)
        .child(
            icon(Icon::FileText)
                .size(14.0)
                .text_color(t.muted_foreground),
        )
        .child(
            div()
                .max_width(220.0)
                .child(text(name.to_owned()).text_size(13.0).truncate(true)),
        )
        .child(
            text(human_size(size))
                .text_size(12.0)
                .text_color(t.muted_foreground),
        )
        .child(trailing)
        .into_element()
}

/// Where the user wants `name` saved, from macOS's save dialog (`osascript`'s `choose file name`); `None` when they
/// cancel. Blocks until the dialog closes: call it off the UI thread.
pub fn choose_save_path(name: &str) -> Result<Option<std::path::PathBuf>, String> {
    let quoted = name.replace('\\', "\\\\").replace('"', "\\\"");
    let out = std::process::Command::new("osascript")
        .arg("-e")
        .arg(format!(
            "POSIX path of (choose file name with prompt \"Save file\" default name \"{quoted}\")"
        ))
        .output()
        .map_err(|e| format!("Could not open the save dialog: {e}"))?;
    if !out.status.success() {
        // -128: the user cancelled.
        let err = String::from_utf8_lossy(&out.stderr);
        return if err.contains("-128") {
            Ok(None)
        } else {
            Err(format!("The save dialog failed: {}", err.trim()))
        };
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Ok((!path.is_empty()).then(|| std::path::PathBuf::from(path)))
}
