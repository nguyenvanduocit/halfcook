//! Selectable text in transcript rows.
use chatcn::content::{MarkdownProps, inline_code_span, markdown};
use gui::prelude::*;
use gui::{Color, Element, Signal, TextMark, TextRange, TextRef, div, span};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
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

// Keep chatcn's specialized widgets (links, tables, diagrams, etc.) intact.
// Only take over paragraphs whose full visible content we can reproduce.
pub(crate) fn reply(md: &str) -> Element {
    let theme = chatcn::theme::use_chatcn();
    let mut col = crate::app::column(12.0)
        .min_width(0.0)
        .text_size(15.0)
        .line_height(24.0)
        .text_color(theme.get().fg);
    let parser = Parser::new_ext(
        md,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    )
    .into_offset_iter();
    let mut depth = 0;
    let mut start = 0;
    let mut end = 0;
    let mut runs = Vec::new();
    for (event, range) in parser {
        match event {
            Event::Start(tag) => {
                if depth == 0 {
                    start = range.start;
                    runs.clear();
                }
                depth += 1;
                runs.push(Event::Start(tag));
            }
            Event::End(tag) => {
                depth -= 1;
                if depth == 0 {
                    if let Some(view) = prose(&runs) {
                        if !md[end..start].trim().is_empty() {
                            col = col.child(markdown(
                                MarkdownProps::default().text(md[end..start].trim().to_owned()),
                            ));
                        }
                        col = col.child(view);
                        end = range.end;
                    }
                } else {
                    runs.push(Event::End(tag));
                }
            }
            other if depth > 0 => runs.push(other),
            _ => {}
        }
    }
    if !md[end..].trim().is_empty() {
        col = col.child(markdown(
            MarkdownProps::default().text(md[end..].trim_end().to_owned()),
        ));
    }
    col.into_element()
}

fn prose(events: &[Event<'_>]) -> Option<Element> {
    let (first, events) = events.split_first()?;
    let mut block = div().min_width(0.0);
    match first {
        Event::Start(Tag::List(start)) => {
            let mut list = crate::app::column(4.0).role(gui::Role::List);
            let mut number = *start;
            for item in events.split_inclusive(|e| matches!(e, Event::End(TagEnd::Item))) {
                let [
                    Event::Start(Tag::Item),
                    inner @ ..,
                    Event::End(TagEnd::Item),
                ] = item
                else {
                    return None;
                };
                let content = match inner {
                    [
                        Event::Start(Tag::Paragraph),
                        ..,
                        Event::End(TagEnd::Paragraph),
                    ] => prose(inner.split_last()?.1)?,
                    _ => inline(inner)?,
                };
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
            let [inner @ .., Event::End(TagEnd::Paragraph)] = events else {
                return None;
            };
            let theme = chatcn::theme::use_chatcn().get();
            return Some(
                block
                    .border_left(2.0)
                    .border_color(theme.border_hover)
                    .padding_left(12.0)
                    .text_color(theme.fg_muted)
                    .child(prose(inner)?)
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
    Some(block.child(inline(events)?).into_element())
}

fn inline(events: &[Event<'_>]) -> Option<Element> {
    if let [Event::Text(s)] = events {
        return Some(plain(s).into_element());
    }
    let mut body = String::new();
    let mut spans = Vec::new();
    let (mut bold, mut italic, mut strike) = (false, false, false);
    let mut rich = false;
    for event in events {
        match event {
            Event::Start(Tag::Strong) => bold = true,
            Event::End(TagEnd::Strong) => bold = false,
            Event::Start(Tag::Emphasis) => italic = true,
            Event::End(TagEnd::Emphasis) => italic = false,
            Event::Start(Tag::Strikethrough) => strike = true,
            Event::End(TagEnd::Strikethrough) => strike = false,
            Event::Code(s) => {
                rich = true;
                body.push_str(s);
                spans.push(inline_code_span(chatcn::theme::use_chatcn(), s.to_string()));
            }
            Event::Text(_) | Event::SoftBreak | Event::HardBreak => {
                let s = match event {
                    Event::Text(s) => s.as_ref(),
                    _ => "\n",
                };
                body.push_str(s);
                rich |= bold || italic || strike;
                let run = span(s).italic(italic).line_through(strike);
                spans.push(if bold { run.font_weight(600) } else { run });
            }
            _ => return None,
        }
    }
    Some(if rich {
        formatted(body, spans)
    } else {
        plain(&body).into_element()
    })
}

// A read-only field cannot style individual runs. Use the actual shaped
// paragraph's geometry for rich text, keeping offsets at grapheme boundaries.
fn formatted(body: String, spans: Vec<gui::Span>) -> Element {
    let layout = TextRef::new();
    let focus = gui::FocusHandle::new();
    let selection = Signal::new((0usize, 0usize));
    let copier = chatcn::hooks::use_copy();
    let mut stops: Vec<_> = body.grapheme_indices(true).map(|(i, _)| i).collect();
    stops.push(body.len());
    div()
        .track_focus(focus)
        .tab_stop(false)
        .cursor(gui::Cursor::Text)
        .on_drag(move |e| {
            let x = e.x - e.bounds.x;
            let y = e.y - e.bounds.y;
            let mut lo = 0;
            let mut hi = stops.len() - 1;
            while lo < hi {
                let mid = (lo + hi) / 2;
                let Some(&[start, end]) = stops.get(mid..=mid + 1) else { return };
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
            match e.phase {
                gui::DragPhase::Start => {
                    focus.focus();
                    selection.set((at, at));
                }
                gui::DragPhase::Cancel => selection.set((0, 0)),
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
                selection.set((0, body.len()));
                return true;
            }
            let (a, b) = selection.get_untracked();
            if a != b && key.eq_ignore_ascii_case("c") {
                let Some(selected) = body.get(a.min(b)..a.max(b)) else { return false };
                copier.copy(selected.to_owned());
                return true;
            }
            false
        })
        .child(gui::text("").spans(spans).text_ref(&layout).marks(move || {
            let (a, b) = selection.get();
            if a == b || !focus.is_focused() {
                return vec![];
            }
            vec![TextMark::new(1, TextRange::new(a.min(b)..a.max(b))).fill(Color::hex(HIGHLIGHT))]
        }))
        .into_element()
}
