//! A file a reply cites, opened by a click on its path: the image or text of a file on the session's host, in
//! the side panel.
use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Element, div, text};
use shadcn::theme;

use crate::app::{App, Pane, Shot, column, send};
use crate::net::Cmd;
use crate::side_tabs::SideTab;

/// A cited text file, as far as its host has answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Read {
    Loading,
    /// `truncated`: the host sent only the file's start.
    Ready {
        text: String,
        truncated: bool,
    },
    /// The path was a bare name several files in the project have: their paths, to pick one.
    Choices(Vec<String>),
    Failed(String),
}

/// Extensions shown as an image; the host reads these with `ReadImage`.
const IMAGES: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

/// Extensions that make a bare name (no `/`) a file: `Cargo.toml`, `README.md`, `main.rs`.
const NAMED: [&str; 27] = [
    "rs", "md", "toml", "json", "lock", "yml", "yaml", "txt", "log", "sh", "ts", "tsx", "js", "jsx",
    "swift", "go", "py", "html", "css", "svg", "plist", "xml", "png", "jpg", "jpeg", "gif", "webp",
];

/// The file an inline code span `code` cites, without a `:line`, `:line-line` or `:line:column` after it; `None`
/// unless it reads as a path: no spaces or URL, and a `/` or a known extension.
pub(crate) fn cited_path(code: &str) -> Option<&str> {
    let path = code.split_once(':').map_or(code, |(path, at)| {
        if at.split([':', '-']).all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            path
        } else {
            ""
        }
    });
    let allowed = |c: char| c.is_alphanumeric() || "._-/~@+".contains(c);
    if path.is_empty() || path.starts_with('-') || !path.chars().all(allowed) {
        return None;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let known = name
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && NAMED.contains(&ext.to_ascii_lowercase().as_str()));
    ((path.contains('/') && !path.ends_with('/')) || known).then_some(path)
}

fn is_image(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGES.contains(&ext.to_ascii_lowercase().as_str()))
}

/// The cache key of `path` in `pane`'s open session: the image cache's key for a path, shared with replies.
fn key(pane: Pane, path: &str) -> Option<String> {
    let (host, session) = pane.open.get_untracked()?;
    Some(format!("{host}\n{}\n{path}", session.0))
}

/// Opens `path` of `pane`'s session in the side panel, read afresh from its host.
pub(crate) fn open(app: &App, pane: Pane, path: String) {
    let (Some((host, session)), Some(key)) = (pane.open.get_untracked(), key(pane, &path)) else {
        return;
    };
    if is_image(&path) {
        app.s.texts.update(|m| {
            m.remove(&key);
        });
        app.s.images.update(|m| {
            m.insert(key.clone(), Shot::Loading);
        });
        send(
            app,
            Cmd::ReadImage {
                host: host.clone(),
                session: session.clone(),
                path: path.clone(),
                key,
            },
        );
    } else {
        app.s.texts.update(|m| {
            m.insert(key.clone(), Read::Loading);
        });
        send(
            app,
            Cmd::ReadFile {
                host: host.clone(),
                session: session.clone(),
                path: path.clone(),
                key,
            },
        );
    }
    let open = Some((host, session));
    pane.side.update(|s| s.open(open.as_ref(), SideTab::File(path)));
}

/// The panel's view of `path`: the image at its own size (at most the panel's width), or the text, selectable.
pub(crate) fn file_view(app: App, pane: Pane, path: String) -> Element {
    let Some(key) = key(pane, &path) else {
        return Element::Empty;
    };
    let muted = |s: String| {
        text(s)
            .text_size(13.0)
            .text_color(theme().muted_foreground)
            .into_element()
    };
    let texts = app.s.texts;
    if is_image(&path) {
        let images = app.s.images;
        let app = app.clone();
        return dynamic_view(
            move || {
                let choices = texts.with(|m| match m.get(&key) {
                    Some(Read::Choices(paths)) => Some(paths.clone()),
                    _ => None,
                });
                (choices, images.with(|m| m.get(&key).cloned()))
            },
            move |(choices, shot): &(Option<Vec<String>>, Option<Shot>)| match (choices, shot) {
                (Some(paths), _) => choices_view(&app, pane, &path, paths),
                (None, Some(Shot::Ready(img))) => {
                    let (_, h) = img.size();
                    let height = f32::from(u16::try_from(h).unwrap_or(u16::MAX));
                    crate::items::picture(img, height).into_element()
                }
                (None, Some(Shot::Failed(e))) => muted(format!("Could not open {e}")),
                (None, Some(Shot::Loading) | None) => muted("Loading…".to_owned()),
            },
        )
        .into_element();
    }
    dynamic_view(
        move || texts.with(|m| m.get(&key).cloned()),
        move |read: &Option<Read>| match read {
            Some(Read::Ready { text, truncated }) => column(8.0)
                .min_width(0.0)
                .child(
                    div()
                        .font_family(FontFamily::GEIST_MONO)
                        .text_size(12.0)
                        .line_height(18.0)
                        .child(crate::chat_text::plain(text)),
                )
                .children(
                    truncated.then(|| muted("The file goes on; only its start is shown.".to_owned())),
                )
                .into_element(),
            Some(Read::Choices(paths)) => choices_view(&app, pane, &path, paths),
            Some(Read::Failed(e)) => muted(format!("Could not open: {e}")),
            Some(Read::Loading) | None => muted("Loading…".to_owned()),
        },
    )
    .into_element()
}

/// The files named `name`, one per row; a click opens that one.
fn choices_view(app: &App, pane: Pane, name: &str, paths: &[String]) -> Element {
    let t = theme();
    column(4.0)
        .min_width(0.0)
        .child(
            text(format!("{} files are named {name}:", paths.len()))
                .text_size(13.0)
                .text_color(t.muted_foreground),
        )
        .children(paths.iter().map(|path| {
            let (app, path) = (app.clone(), path.clone());
            div()
                .named("file-choice")
                .role(gui::Role::Link)
                .cursor(gui::Cursor::Pointer)
                .padding_y(2.0)
                .font_family(FontFamily::GEIST_MONO)
                .text_size(12.5)
                .text_color(t.primary)
                .child(text(path.clone()).underline(true))
                .on_click(move |_| open(&app, pane, path.clone()))
        }))
        .into_element()
}

#[cfg(test)]
mod tests {
    use super::cited_path;

    #[test]
    fn reads_paths_not_code() {
        for (code, path) in [
            ("crates/cove/target/mock-terminal-desktop.png", "crates/cove/target/mock-terminal-desktop.png"),
            ("crates/cove/src/app.rs:1148", "crates/cove/src/app.rs"),
            ("items.rs:311-340", "items.rs"),
            ("../shadcn-rs", "../shadcn-rs"),
            ("~/.local/bin/refx", "~/.local/bin/refx"),
            ("Cargo.toml", "Cargo.toml"),
        ] {
            assert_eq!(cited_path(code), Some(path), "{code}");
        }
        for code in [
            "gui::open", "pane.open", "0.13", "cargo sweep", "https://x.dev/a.png", "foo()", "-p", "id",
            "src/", "a:b",
        ] {
            assert_eq!(cited_path(code), None, "{code}");
        }
    }
}
