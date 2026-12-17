//! Claude's markdown and selectable text in transcript rows: paragraphs, headings, lists and quotes as selectable
//! text, code in shadcn code blocks, tables as a grid, images in a paragraph through the caller's [`Picture`];
//! anything else shows as its source.
use std::rc::Rc;

use gui::prelude::*;
use gui::{Color, Element, Signal, TextMark, TextRange, TextRef, div, span};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use shadcn::{Orientation, separator, theme};
use unicode_segmentation::UnicodeSegmentation;

const HIGHLIGHT: u32 = 0x464848;

pub(crate) fn plain(body: &str) -> gui::TextInput {
    gui::text_input(&gui::TextField::new(body))
        .multiline()
        .read_only(true)
        .tab_stop(false)
        .selection_color(Some(Color::hex(HIGHLIGHT)))
        .min_width(0.0)
}

/// Draws an image a reply names: its source (path or URL) and alt text.
pub(crate) type Picture<'a> = &'a dyn Fn(&str, &str) -> Element;

/// What a reply's links reach: the images it shows, and the files it cites in code spans, opened by a click.
pub(crate) struct Links<'a> {
    pub(crate) picture: Picture<'a>,
    pub(crate) open: Rc<dyn Fn(String)>,
}

/// Claude's reply `md`, block by block.
pub(crate) fn reply(md: &str, links: &Links<'_>) -> Element {
    let mut col = crate::app::column(8.0)
        .min_width(0.0)
        .text_size(15.0)
        .line_height(22.0)
        .text_color(theme().foreground);
    let parser = Parser::new_ext(
        md,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    )
    .into_offset_iter();
    let mut depth = 0_usize;
    let mut start = 0;
    let mut runs = Vec::new();
    for (event, range) in parser {
        match event {
            Event::Start(tag) => {
                if depth == 0 {
                    start = range.start;
                    runs.clear();
                }
                depth = depth.saturating_add(1);
                runs.push(Event::Start(tag));
            }
            Event::End(tag) => {
                depth = depth.saturating_sub(1);
                runs.push(Event::End(tag));
                if depth == 0 {
                    let source = md.get(start..range.end).unwrap_or_default();
                    col = col.child(
                        block(&runs, links)
                            .unwrap_or_else(|| plain(source.trim()).into_element()),
                    );
                }
            }
            Event::Rule if depth == 0 => {
                col = col.child(separator(Orientation::Horizontal));
            }
            other if depth > 0 => runs.push(other),
            other => {
                let source = md.get(range).unwrap_or_default().trim();
                if !source.is_empty() && !matches!(other, Event::SoftBreak | Event::HardBreak) {
                    col = col.child(plain(source));
                }
            }
        }
    }
    col.into_element()
}

/// One block: `events` from its start to its end; `None` when it holds something only its source can show.
fn block(events: &[Event<'_>], links: &Links<'_>) -> Option<Element> {
    match events.first() {
        Some(Event::Start(Tag::CodeBlock(kind))) => {
            let language = match kind {
                CodeBlockKind::Fenced(lang) => lang.split_whitespace().next().unwrap_or(""),
                CodeBlockKind::Indented => "",
            };
            let code: String = events
                .iter()
                .filter_map(|e| match e {
                    Event::Text(t) => Some(t.as_ref()),
                    _ => None,
                })
                .collect();
            Some(
                crate::items::code(code.trim_end_matches('\n').to_owned(), language).into_element(),
            )
        }
        Some(Event::Start(Tag::Table(_))) => table(events, links),
        Some(Event::Start(Tag::Paragraph))
            if events
                .iter()
                .any(|e| matches!(e, Event::Start(Tag::Image { .. }))) =>
        {
            with_images(events, links)
        }
        _ => prose(events.split_last()?.1, links),
    }
}

/// What a list item or quote holds: inline text and nested blocks, top to bottom.
fn blocks(events: &[Event<'_>], links: &Links<'_>) -> Option<Element> {
    let mut col = crate::app::column(4.0).min_width(0.0);
    let mut rest = events;
    while let Some(first) = rest.first() {
        let nested = matches!(first, Event::Start(tag) if !is_inline(tag));
        let len = if nested {
            span_len(rest)?
        } else {
            rest.iter()
                .position(|e| matches!(e, Event::Start(tag) if !is_inline(tag)))
                .unwrap_or(rest.len())
        };
        let (part, tail) = rest.split_at_checked(len)?;
        rest = tail;
        col = col.child(if nested {
            block(part, links)?
        } else {
            inline(part, links)?
        });
    }
    Some(col.into_element())
}

/// Length of the element `events` opens with, through its matching end.
fn span_len(events: &[Event<'_>]) -> Option<usize> {
    let mut depth = 0_usize;
    for (i, e) in events.iter().enumerate() {
        match e {
            Event::Start(_) => depth = depth.saturating_add(1),
            Event::End(_) => depth = depth.checked_sub(1)?,
            _ => {}
        }
        if depth == 0 {
            return i.checked_add(1);
        }
    }
    None
}

fn is_inline(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::Strong | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. }
    )
}

/// A paragraph holding images: its text runs as text, each image on its own line below the text before it.
fn with_images(events: &[Event<'_>], links: &Links<'_>) -> Option<Element> {
    let [
        Event::Start(Tag::Paragraph),
        inner @ ..,
        Event::End(TagEnd::Paragraph),
    ] = events
    else {
        return None;
    };
    let mut col = crate::app::column(8.0).min_width(0.0);
    let mut run = Vec::new();
    // The image being read: its source and alt text.
    let mut image: Option<(String, String)> = None;
    for e in inner {
        match (e, &mut image) {
            (Event::Start(Tag::Image { dest_url, .. }), None) => {
                image = Some((dest_url.to_string(), String::new()));
            }
            (Event::End(TagEnd::Image), Some(_)) => {
                if let Some(text) = text_run(&std::mem::take(&mut run), links) {
                    col = col.child(text);
                }
                let (src, alt) = image.take()?;
                col = col.child((links.picture)(&src, &alt));
            }
            (Event::Text(t) | Event::Code(t), Some((_, alt))) => alt.push_str(t),
            (_, Some(_)) => {}
            (other, None) => run.push(other.clone()),
        }
    }
    if let Some(text) = text_run(&run, links) {
        col = col.child(text);
    }
    Some(col.into_element())
}

/// Inline `events` without the line breaks and blank text around them; `None` when nothing is left.
fn text_run(events: &[Event<'_>], links: &Links<'_>) -> Option<Element> {
    let blank = |e: &Event<'_>| match e {
        Event::SoftBreak | Event::HardBreak => true,
        Event::Text(t) => t.trim().is_empty(),
        _ => false,
    };
    let start = events.iter().position(|e| !blank(e))?;
    let end = events.iter().rposition(|e| !blank(e))?;
    let mut run = events.get(start..=end)?.to_vec();
    // The space between an image and the text beside it is not part of the text.
    if let Some(Event::Text(t)) = run.first_mut() {
        *t = t.trim_start().to_owned().into();
    }
    if let Some(Event::Text(t)) = run.last_mut() {
        *t = t.trim_end().to_owned().into();
    }
    inline(&run, links)
}

/// A table as a bordered grid, its head row bold; `None` when a cell holds more than inline text.
fn table(events: &[Event<'_>], links: &Links<'_>) -> Option<Element> {
    let t = theme();
    let mut rows: Vec<(bool, Vec<Element>)> = Vec::new();
    let mut cell: Vec<Event<'_>> = Vec::new();
    let (mut head, mut in_cell) = (false, false);
    for e in events {
        match e {
            Event::Start(Tag::TableHead) => {
                head = true;
                rows.push((true, Vec::new()));
            }
            Event::End(TagEnd::TableHead) => head = false,
            Event::Start(Tag::TableRow) if !head => rows.push((false, Vec::new())),
            Event::Start(Tag::TableCell) => {
                in_cell = true;
                cell.clear();
            }
            Event::End(TagEnd::TableCell) => {
                in_cell = false;
                let view = if cell.is_empty() {
                    Element::Empty
                } else {
                    inline(&cell, links)?
                };
                rows.last_mut()?.1.push(view);
            }
            other if in_cell => cell.push(other.clone()),
            _ => {}
        }
    }
    let mut grid = crate::app::column(0.0)
        .border(1.0)
        .border_color(t.border)
        .radius(8.0)
        .overflow(Overflow::Hidden)
        .text_size(14.0)
        .line_height(20.0);
    for (i, (is_head, cells)) in rows.into_iter().enumerate() {
        let mut r = crate::app::row(0.0)
            .align_items(Align::Stretch)
            .when(i > 0, |r| r.border_top(1.0).border_color(t.border))
            .when(is_head, |r| r.background(t.muted).font_weight(600));
        for c in cells {
            r = r.child(
                div()
                    .flex_grow(1.0)
                    .flex_basis(0.0)
                    .min_width(0.0)
                    .padding_x(10.0)
                    .padding_y(6.0)
                    .child(c),
            );
        }
        grid = grid.child(r);
    }
    Some(grid.into_element())
}

fn prose(events: &[Event<'_>], links: &Links<'_>) -> Option<Element> {
    let (first, events) = events.split_first()?;
    let mut block = div().min_width(0.0);
    match first {
        Event::Start(Tag::List(start)) => {
            let mut list = crate::app::column(4.0).role(gui::Role::List);
            let mut number = *start;
            let mut rest = events;
            while !rest.is_empty() {
                let (item, tail) = rest.split_at_checked(span_len(rest)?)?;
                rest = tail;
                let [
                    Event::Start(Tag::Item),
                    inner @ ..,
                    Event::End(TagEnd::Item),
                ] = item
                else {
                    return None;
                };
                let content = blocks(inner, links)?;
                let marker = number.map_or_else(|| "•".to_owned(), |n| format!("{n}."));
                number = number.map(|n| n.saturating_add(1));
                list = list.child(
                    crate::app::row(8.0)
                        .align_items(Align::Start)
                        .role(gui::Role::ListItem)
                        .child(gui::text(marker).flex_shrink(0.0))
                        .child(div().min_width(0.0).flex_grow(1.0).child(content)),
                );
            }
            return Some(list.into_element());
        }
        Event::Start(Tag::BlockQuote(_)) => {
            let t = theme();
            return Some(
                block
                    .border_left(2.0)
                    .border_color(t.border)
                    .padding_left(12.0)
                    .text_color(t.muted_foreground)
                    .child(blocks(events, links)?)
                    .into_element(),
            );
        }
        Event::Start(Tag::Paragraph) => {}
        Event::Start(Tag::Heading { level, .. }) => {
            let n = *level as usize;
            block = block
                .role(gui::Role::Heading)
                .aria_level(n)
                .text_size(match n {
                    1 => 22.0,
                    2 => 19.0,
                    3 => 17.0,
                    _ => 15.0,
                })
                .font_weight(600)
                .margin_top(if n <= 2 { 8.0 } else { 4.0 });
        }
        _ => return None,
    }
    Some(block.child(inline(events, links)?).into_element())
}

fn inline(events: &[Event<'_>], links: &Links<'_>) -> Option<Element> {
    let mut body = String::new();
    let mut spans = Vec::new();
    let (mut bold, mut italic, mut strike) = (false, false, false);
    let mut link: Option<String> = None;
    for event in events {
        match event {
            Event::Start(Tag::Strong) => bold = true,
            Event::End(TagEnd::Strong) => bold = false,
            Event::Start(Tag::Emphasis) => italic = true,
            Event::End(TagEnd::Emphasis) => italic = false,
            Event::Start(Tag::Strikethrough) => strike = true,
            Event::End(TagEnd::Strikethrough) => strike = false,
            Event::Start(Tag::Link { dest_url, .. }) => link = Some(dest_url.to_string()),
            Event::End(TagEnd::Link) => link = None,
            Event::Code(s) => {
                body.push_str(s);
                let code = span(s.to_string())
                    .font_family(FontFamily::GEIST_MONO)
                    .text_size(13.5)
                    .background(theme().muted)
                    .radius(4.0)
                    .padding_x(4.0);
                spans.push(match crate::file_view::cited_path(s) {
                    Some(path) => {
                        let (open, path) = (links.open.clone(), path.to_owned());
                        code.underline(true).on_click(move |_| open(path.clone()))
                    }
                    None => code,
                });
            }
            Event::Text(_) | Event::SoftBreak | Event::HardBreak => {
                let s = match event {
                    Event::Text(s) => s.as_ref(),
                    _ => "\n",
                };
                body.push_str(s);
                let run = span(s).italic(italic).line_through(strike);
                let run = if bold { run.font_weight(600) } else { run };
                spans.push(match &link {
                    Some(url) => {
                        let url = url.clone();
                        run.underline(true)
                            .text_color(theme().primary)
                            .on_click(move |_| crate::app::open_url(&url))
                    }
                    None => run,
                });
            }
            _ => return None,
        }
    }
    Some(formatted(body, spans))
}

// A paragraph selected through its shaped geometry, at grapheme boundaries: a mouse selects as it drags; a finger
// scrolls as it drags, and a long press selects the word under it, the drag after it extends that, and a Copy button
// copies it (iOS and Android text). A read-only field cannot style individual runs.
fn formatted(body: String, spans: Vec<gui::Span>) -> Element {
    let layout = TextRef::new();
    let focus = gui::FocusHandle::new();
    let selection = Signal::new((0usize, 0usize));
    // The word a long press selected: a finger's drag after it extends from that word.
    let word = Signal::new(0usize..0usize);
    let offer_copy = Signal::new(false);
    let copied = gui::port(|_: (gui::clipboard::Wrote, ())| {});
    let mut stops: Vec<_> = body.grapheme_indices(true).map(|(i, _)| i).collect();
    stops.push(body.len());
    let words: Vec<_> = body
        .split_word_bound_indices()
        .map(|(i, w)| i..i + w.len())
        .collect();
    let body = Rc::new(body);
    let copy = {
        let body = Rc::clone(&body);
        move || {
            let (a, b) = selection.get_untracked();
            match body.get(a.min(b)..a.max(b)) {
                Some(selected) if a != b => {
                    gui::clipboard::write(selected.to_owned(), (), copied);
                    true
                }
                _ => false,
            }
        }
    };
    let copy_button = {
        let copy = copy.clone();
        div()
            .position(Position::Absolute)
            .top(-36.0)
            .right(0.0)
            .child(
                shadcn::button(shadcn::ButtonVariant::Secondary, shadcn::ButtonSize::Sm)
                    .child(gui::text("Copy"))
                    .on_click(move |_| {
                        copy();
                        offer_copy.set(false);
                    }),
            )
    };
    let all = body.len();
    div()
        .position(Position::Relative)
        .track_focus(focus)
        .tab_stop(false)
        .cursor(gui::Cursor::Text)
        .drag_after_long_press()
        .on_drag(move |e| {
            let x = e.x - e.bounds.x;
            let y = e.y - e.bounds.y;
            let mut lo = 0;
            let mut hi = stops.len() - 1;
            while lo < hi {
                let mid = (lo + hi) / 2;
                let Some(&[start, end]) = stops.get(mid..=mid + 1) else {
                    return;
                };
                let range = TextRange::new(start..end);
                let before = layout.rects(range).first().is_some_and(|rect| {
                    let b = rect.bounds;
                    y >= b.y + b.height || (y >= b.y && x >= b.x + b.width / 2.0)
                });
                if before {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let Some(&at) = stops.get(lo) else { return };
            let finger = e.kind == gui::PointerKind::Touch;
            match e.phase {
                gui::DragPhase::Start if finger => {
                    focus.focus();
                    offer_copy.set(false);
                    let w = words
                        .iter()
                        .find(|w| w.contains(&at))
                        .or(words.last())
                        .cloned()
                        .unwrap_or(at..at);
                    selection.set((w.start, w.end));
                    word.set(w);
                }
                gui::DragPhase::Start => {
                    focus.focus();
                    selection.set((at, at));
                    word.set(at..at);
                }
                gui::DragPhase::Cancel => selection.set((0, 0)),
                gui::DragPhase::Move if finger => {
                    let w = word.get_untracked();
                    selection.set(if at < w.start {
                        (w.end, at)
                    } else {
                        (w.start, at.max(w.end))
                    });
                }
                gui::DragPhase::End if finger => {
                    let (a, b) = selection.get_untracked();
                    offer_copy.set(a != b);
                }
                _ => selection.update(|s| s.1 = at),
            }
        })
        .on_key_down(move |e| {
            if !e.modifiers.primary() {
                return false;
            }
            let gui::Key::Character(key) = &e.key else {
                return false;
            };
            if key.eq_ignore_ascii_case("a") {
                selection.set((0, all));
                return true;
            }
            key.eq_ignore_ascii_case("c") && copy()
        })
        .child(gui::text("").spans(spans).text_ref(&layout).marks(move || {
            let (a, b) = selection.get();
            if a == b || !focus.is_focused() {
                return vec![];
            }
            vec![TextMark::new(1, TextRange::new(a.min(b)..a.max(b))).fill(Color::hex(HIGHLIGHT))]
        }))
        .child(copy_button.display(move || {
            if offer_copy.get() && focus.is_focused() {
                Display::Block
            } else {
                Display::None
            }
        }))
        .into_element()
}
