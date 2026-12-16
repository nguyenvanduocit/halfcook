//! The panes area: every pane in the box the layout gives it, with its header (title, split, zoom, float,
//! close), the dividers between tiled panes, a pane dragged by its header onto another, floating panes over
//! the tiled ones, the focus highlight, and the corner where minimized floating panes wait. Each pane is one
//! keyed node whose box eases to its new place on any layout change, so panes glide instead of jumping.
use std::cell::Cell;
use std::rc::Rc;

use cove_layout::{Axis, DropZone, PaneId, Rect, Side, Workspace};
use gui::component::{dynamic_view, each, show};
use gui::prelude::*;
use gui::{
    Color, Computed, Div, DragEvent, DragPhase, Easing, Element, Icon, Placed, Properties, Signal,
    SvgIcon, div, icon, text, text_bound,
};
use serde::{Deserialize, Serialize};
use shadcn::{ButtonSize, ButtonVariant, button, theme, tooltip};

use crate::app::{
    App, BLUE, Pane, State, change_layout, close_pane, column, dot, reopen_pane, row, split_pane,
    status_color,
};
use crate::conversation::{conversation, home, open_session_info, status_of};

// ── settings ─────────────────────────────────────────────────────────────────

/// How panes move to a new place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneMotion {
    /// Settles quickly without bouncing.
    #[default]
    Snappy,
    /// Overshoots a little before it settles.
    Natural,
    /// Jumps at once.
    Off,
}

/// How the focused pane is marked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusHighlight {
    /// The focused pane's border turns blue at once.
    #[default]
    #[serde(alias = "move")]
    Snap,
    /// The old pane's highlight fades out as the new one's fades in.
    Fade,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanePrefs {
    pub motion: PaneMotion,
    pub highlight: FocusHighlight,
    /// Even out the panes when one opens or closes; dividers the user dragged stay put.
    pub autobalance: bool,
    /// Draw the panes without focus faded.
    pub dim_inactive: bool,
    /// Focus a pane when the pointer moves over it.
    pub focus_follows_mouse: bool,
}

impl Default for PanePrefs {
    fn default() -> Self {
        PanePrefs {
            motion: PaneMotion::Snappy,
            highlight: FocusHighlight::Snap,
            autobalance: true,
            dim_inactive: true,
            focus_follows_mouse: false,
        }
    }
}

impl PaneMotion {
    /// How long a move takes (ms) and its curve; `None` when panes jump.
    fn timing(self) -> Option<(f32, Easing)> {
        match self {
            PaneMotion::Snappy => Some((220.0, Easing::CubicBezier(0.2, 0.9, 0.3, 1.0))),
            PaneMotion::Natural => Some((420.0, Easing::CubicBezier(0.34, 1.32, 0.64, 1.0))),
            PaneMotion::Off => None,
        }
    }
}

// ── where each pane goes ─────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    Tiled(Rect),
    /// Over the whole area, above the other tiled panes.
    Zoomed,
    Floating(Rect),
    /// Shrunk into the corner, out of sight, waiting in the taskbar.
    Minimized,
}

impl Place {
    fn rect(self) -> Rect {
        match self {
            Place::Tiled(r) | Place::Floating(r) => r,
            Place::Zoomed => Rect::UNIT,
            Place::Minimized => Rect {
                x: 0.8,
                y: 0.95,
                w: 0.18,
                h: 0.04,
            },
        }
    }
}

/// Every open pane in paint order (each over the ones before it) and its place.
fn placements(w: &Workspace) -> Vec<(PaneId, Place)> {
    let zoom = w.zoom();
    let mut out: Vec<(PaneId, Place)> = w
        .tree()
        .map(|t| {
            t.geometry()
                .panes
                .into_iter()
                .filter(|(id, _)| Some(*id) != zoom)
                .map(|(id, r)| (id, Place::Tiled(r)))
                .collect()
        })
        .unwrap_or_default();
    out.extend(zoom.map(|z| (z, Place::Zoomed)));
    out.extend(w.floating().iter().map(|f| {
        (
            f.id,
            if f.minimized {
                Place::Minimized
            } else {
                Place::Floating(f.rect)
            },
        )
    }));
    out
}

/// What the pointer is doing to the layout.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Gesture {
    Idle,
    /// Resizing a split or moving a floating pane: boxes follow the pointer with no easing.
    Direct,
    /// Carrying tiled pane `src` by its header; it lands on `target` in `zone` when let go.
    Carry {
        src: PaneId,
        at: (f32, f32),
        target: Option<(PaneId, DropZone)>,
    },
}

/// What the panes area keeps while it is shown.
#[derive(Clone, Copy)]
struct Area {
    /// The area's box, to map the pointer into fractions of it.
    placed: Signal<Option<Placed>>,
    gesture: Signal<Gesture>,
    places: Computed<Vec<(PaneId, Place)>>,
}

impl Area {
    /// A window point as fractions of the area.
    fn fraction(self, e: &DragEvent) -> Option<(f32, f32)> {
        let placed = self.placed.get_untracked()?;
        let [x, y] = placed.window_to_local(e.window_position)?;
        let b = placed.bounds;
        (b.width > 0.0 && b.height > 0.0).then(|| ((x - b.x) / b.width, (y - b.y) / b.height))
    }

    fn place_of(self, id: PaneId) -> Option<Place> {
        self.places
            .with(|v| v.iter().find(|(p, _)| *p == id).map(|(_, pl)| *pl))
    }
}

/// Where a drag began (fractions of the area) and, for a floating pane, its box then.
#[derive(Clone, Copy)]
struct Grab {
    at: (f32, f32),
    from: Option<Rect>,
}

fn pct_of(f: f32) -> gui::Length {
    pct(f * 100.0)
}

/// Eases a node's box by the user's pane motion, except while the pointer moves it directly.
fn glide(d: Div, app: &App, area: Area, also: Properties) -> Div {
    let s = app.s;
    let timing = move || s.remembered.with(|r| r.panes.motion).timing();
    d.transition(move || match (timing(), area.gesture.get()) {
        (Some(_), Gesture::Idle | Gesture::Carry { .. }) => {
            Properties::INSET | Properties::WIDTH | Properties::HEIGHT | also
        }
        _ => also,
    })
    .duration_ms(move || timing().map_or(0.0, |(ms, _)| ms))
    .ease(move || timing().map_or(Easing::STANDARD, |(_, e)| e))
}

// ── the area ─────────────────────────────────────────────────────────────────

pub(crate) fn stage(app: App) -> Element {
    let s = app.s;
    let area = Area {
        placed: Signal::new(None),
        gesture: Signal::new(Gesture::Idle),
        places: Computed::new(move || s.layout.with(placements)),
    };
    let (a, d, r, e) = (app.clone(), app.clone(), app.clone(), app.clone());
    div()
        .named("panes")
        .position(Position::Relative)
        .size(pct(100.0))
        .overflow(Overflow::Hidden)
        .padding(3.0)
        .child(
            // The box pane rects are fractions of: drag points map into it.
            div()
                .position(Position::Relative)
                .size(pct(100.0))
                .on_measured(move |p| area.placed.set(Some(*p)))
                .child(each(
                    move || area.places.with(|v| v.iter().map(|(id, _)| *id).collect()),
                    |id: &PaneId| id.0,
                    move |row| {
                        let id = row.key();
                        match a.s.panes.with_untracked(|m| m.get(&PaneId(id)).copied()) {
                            Some(pane) => frame(&a, pane, area),
                            None => div().into_element(),
                        }
                    },
                ))
                .child(dividers(&d, area))
                .child(drop_preview(area))
                .child(taskbar(&r))
                .child(show(
                    move || s.layout.with(|w| w.panes().is_empty()),
                    move || empty(&e),
                )),
        )
        .into_element()
}

/// No pane open: a button that opens one, and one that brings back the pane closed last.
fn empty(app: &App) -> Div {
    let (a, b) = (app.clone(), app.clone());
    let s = app.s;
    column(12.0)
        .position(Position::Absolute)
        .size(pct(100.0))
        .align_items(Align::Center)
        .justify_content(Justify::Center)
        .child(text("No panes open").font_weight(500))
        .child(
            row(8.0)
                .child(
                    button(ButtonVariant::Outline, ButtonSize::Sm)
                        .child("New pane")
                        .on_click(move |_| split_pane(&a, None, Side::Right)),
                )
                .child(show(
                    move || s.layout.with(|w| !w.closed().is_empty()),
                    move || {
                        let b = b.clone();
                        button(ButtonVariant::Ghost, ButtonSize::Sm)
                            .child("Reopen closed pane")
                            .on_click(move |_| reopen_pane(&b))
                    },
                )),
        )
}

// ── a pane ───────────────────────────────────────────────────────────────────

fn frame(app: &App, pane: Pane, area: Area) -> Element {
    let s = app.s;
    let t = theme();
    let id = pane.id;
    let place = move || area.place_of(id).unwrap_or(Place::Minimized);
    let is_focused = move || s.layout.with(|w| w.focus() == Some(id));
    let prefs = move || s.remembered.with(|r| r.panes);
    let a = app.clone();
    let hover_app = app.clone();
    let body_app = app.clone();
    let card = column(0.0)
        .size(pct(100.0))
        .radius(10.0)
        .border(1.0)
        .overflow(Overflow::Hidden)
        .background(t.background)
        .border_color({
            let (ring, line) = (Color::hex(BLUE), t.border);
            move || {
                if prefs().highlight != FocusHighlight::Off && is_focused() {
                    ring
                } else {
                    line
                }
            }
        })
        .transition(Properties::BORDER_COLOR)
        .duration_ms(move || {
            if prefs().highlight == FocusHighlight::Fade {
                180.0
            } else {
                0.0
            }
        })
        .child(header(app, pane, area))
        .child(
            div()
                .flex_grow(1.0)
                .min_height(0.0)
                .opacity(move || {
                    if prefs().dim_inactive && !is_focused() {
                        0.55
                    } else {
                        1.0
                    }
                })
                .transition(Properties::OPACITY)
                .duration_ms(160.0)
                .child(dynamic_view(
                    move || pane.open.with(Option::is_some),
                    move |open| {
                        if *open {
                            conversation(body_app.clone(), pane)
                        } else {
                            home(body_app.clone())
                        }
                    },
                )),
        );
    glide(
        div()
            .named("pane")
            .position(Position::Absolute)
            .left(move || pct_of(place().rect().x))
            .top(move || pct_of(place().rect().y))
            .width(move || pct_of(place().rect().w))
            .height(move || pct_of(place().rect().h))
            .padding(3.0)
            .opacity(move || {
                if place() == Place::Minimized {
                    0.0
                } else {
                    1.0
                }
            })
            .inert(move || place() == Place::Minimized),
        app,
        area,
        Properties::OPACITY,
    )
    .on_mouse_down(move |_| {
        if s.layout.with_untracked(|w| w.focus() != Some(id)) {
            change_layout(&a, |w, _| w.set_focus(id));
        }
    })
    .on_hover(move |on| {
        let s = hover_app.s;
        let follow = s.remembered.with_untracked(|r| r.panes.focus_follows_mouse);
        if on
            && follow
            && area.gesture.get_untracked() == Gesture::Idle
            && s.layout.with_untracked(|w| w.focus() != Some(id))
        {
            change_layout(&hover_app, |w, _| w.set_focus(id));
        }
    })
    .child(card)
    .child(show(
        move || matches!(place(), Place::Floating(_)),
        move || resize_corner(id, area, s),
    ))
    .into_element()
}

/// The pane's title row: its session's status and title, and its controls. Dragging it carries a tiled pane
/// onto another, or moves a floating one.
fn header(app: &App, pane: Pane, area: Area) -> Div {
    let s = app.s;
    let t = theme();
    let id = pane.id;
    let title = move || match open_session_info(s, pane) {
        Some((x, p)) if x.title.is_empty() => format!("New session · {}", p.name),
        Some((x, p)) => format!("{} · {}", x.title, p.name),
        None if pane.open.with(Option::is_some) => "Session".to_owned(),
        None => "New pane".to_owned(),
    };
    let status = move || status_of(s, pane).map_or(theme().muted_foreground, status_color);
    let kind = move || match area.place_of(id) {
        Some(Place::Floating(_) | Place::Minimized) => 2_u8,
        Some(Place::Zoomed) => 1,
        _ => 0,
    };
    let controls = app.clone();
    let dragger = app.clone();
    let start: Rc<Cell<Option<Grab>>> = Rc::new(Cell::new(None));
    row(6.0)
        .named("pane-header")
        .height(32.0)
        .flex_shrink(0.0)
        .padding_left(10.0)
        .padding_right(4.0)
        .border_bottom(1.0)
        .border_color(t.border)
        .cursor(Cursor::Grab)
        .child(
            div()
                .background(status)
                .width(7.0)
                .height(7.0)
                .radius(3.5)
                .flex_shrink(0.0),
        )
        .child(
            text_bound(title)
                .text_size(12.0)
                .font_weight(600)
                .truncate(true)
                .flex_grow(1.0)
                .min_width(0.0),
        )
        .child(dynamic_view(kind, move |k| {
            pane_controls(&controls, pane, *k)
        }))
        .on_drag(move |e| carry(&dragger, id, area, &start, e))
}

/// The header's drag: carry a tiled pane to a drop zone, or move a floating pane's box.
fn carry(app: &App, id: PaneId, area: Area, start: &Cell<Option<Grab>>, e: &DragEvent) {
    let s = app.s;
    if e.on_control {
        return;
    }
    match e.phase {
        DragPhase::Start => {
            let float = s
                .layout
                .with_untracked(|w| w.floating().iter().find(|f| f.id == id).map(|f| f.rect));
            start.set(area.fraction(e).map(|at| Grab { at, from: float }));
        }
        DragPhase::Move => {
            let (Some(Grab { at: (sx, sy), from }), Some((x, y))) = (start.get(), area.fraction(e))
            else {
                return;
            };
            match from {
                Some(r) => {
                    area.gesture.set(Gesture::Direct);
                    change_layout(app, |w, _| {
                        w.place(
                            id,
                            Rect {
                                x: r.x + x - sx,
                                y: r.y + y - sy,
                                ..r
                            },
                        )
                    });
                }
                None if area.gesture.get_untracked() != Gesture::Idle
                    || (x - sx).hypot(y - sy) > 0.01 =>
                {
                    let target = s.layout.with_untracked(|w| {
                        if w.zoom().is_some() {
                            return None;
                        }
                        w.tree().and_then(|t| t.geometry().drop_target(x, y, id))
                    });
                    area.gesture.set(Gesture::Carry {
                        src: id,
                        at: (x, y),
                        target,
                    });
                }
                None => {}
            }
        }
        DragPhase::End => {
            if let Gesture::Carry {
                src,
                target: Some((target, zone)),
                ..
            } = area.gesture.get_untracked()
            {
                change_layout(app, |w, o| w.move_pane(src, target, zone, o));
            }
            area.gesture.set(Gesture::Idle);
            start.set(None);
        }
        DragPhase::Cancel => {
            area.gesture.set(Gesture::Idle);
            start.set(None);
        }
    }
}

/// A floating pane's bottom-right corner, dragged to size it.
fn resize_corner(id: PaneId, area: Area, s: State) -> Div {
    let start: Rc<Cell<Option<Grab>>> = Rc::new(Cell::new(None));
    let layout = s.layout;
    div()
        .named("pane-resize")
        .position(Position::Absolute)
        .right(0.0)
        .bottom(0.0)
        .width(16.0)
        .height(16.0)
        .cursor(Cursor::ResizeSouthEast)
        .on_drag(move |e| match e.phase {
            DragPhase::Start => {
                let rect = layout
                    .with_untracked(|w| w.floating().iter().find(|f| f.id == id).map(|f| f.rect));
                start.set(
                    area.fraction(e)
                        .zip(rect)
                        .map(|(at, r)| Grab { at, from: Some(r) }),
                );
                area.gesture.set(Gesture::Direct);
            }
            DragPhase::Move => {
                if let (
                    Some(Grab {
                        at: (sx, sy),
                        from: Some(r),
                    }),
                    Some((x, y)),
                ) = (start.get(), area.fraction(e))
                {
                    layout.update(|w| {
                        w.place(
                            id,
                            Rect {
                                w: r.w + x - sx,
                                h: r.h + y - sy,
                                ..r
                            },
                        )
                    });
                }
            }
            DragPhase::End | DragPhase::Cancel => {
                start.set(None);
                area.gesture.set(Gesture::Idle);
            }
        })
}

/// `kind`: 0 tiled, 1 zoomed, 2 floating.
fn pane_controls(app: &App, pane: Pane, kind: u8) -> Element {
    let id = pane.id;
    let mut bar = row(0.0).cursor(Cursor::Pointer);
    let a = app.clone();
    bar = bar.child(show(
        move || pane.open.with(Option::is_some),
        move || {
            control(&PANEL_RIGHT, "pane-details", "Details", move || {
                pane.details.update(|d| *d = !*d)
            })
        },
    ));
    let (r, d) = (app.clone(), app.clone());
    bar = bar
        .child(control(
            &COLUMNS,
            "pane-split-right",
            "Split right",
            move || split_pane(&r, Some(id), Side::Right),
        ))
        .child(control(&ROWS, "pane-split-down", "Split down", move || {
            split_pane(&d, Some(id), Side::Bottom)
        }));
    let (z, f, m) = (app.clone(), app.clone(), app.clone());
    bar = match kind {
        2 => bar
            .child(control(
                &DOCK,
                "pane-dock",
                "Put back in the layout",
                move || change_layout(&f, |w, o| w.dock(id, o)),
            ))
            .child(control_icon(
                Icon::Minus,
                "pane-minimize",
                "Minimize",
                move || change_layout(&m, |w, _| w.minimize(id)),
            )),
        zoomed => bar
            .child(if zoomed == 1 {
                control(&MINIMIZE, "pane-zoom", "Restore", move || {
                    change_layout(&z, |w, _| w.toggle_zoom(id))
                })
            } else {
                control(&MAXIMIZE, "pane-zoom", "Zoom", move || {
                    change_layout(&z, |w, _| w.toggle_zoom(id))
                })
            })
            .child(control(&FLOAT, "pane-float", "Float", move || {
                change_layout(&f, |w, o| w.float(id, o))
            })),
    };
    bar.child(control_icon(
        Icon::X,
        "pane-close",
        "Close pane",
        move || close_pane(&a, id),
    ))
    .into_element()
}

fn control(
    glyph: &'static SvgIcon,
    name: &'static str,
    label: &'static str,
    act: impl Fn() + 'static,
) -> Element {
    control_icon(Icon::Svg(glyph), name, label, act)
}

fn control_icon(
    glyph: Icon,
    name: &'static str,
    label: &'static str,
    act: impl Fn() + 'static,
) -> Element {
    tooltip(
        button(ButtonVariant::Ghost, ButtonSize::IconXs)
            .named(name)
            .aria_label(label)
            .child(icon(glyph).size(13.0))
            .on_click(move |_| act()),
        text(label),
    )
    .into_element()
}

// ── over the panes ───────────────────────────────────────────────────────────

/// A handle on each split's divider: dragging it resizes the split; it shows while hovered or dragged.
fn dividers(app: &App, area: Area) -> Element {
    let s = app.s;
    let splits = move || {
        s.layout.with(|w| {
            if w.zoom().is_some() {
                Vec::new()
            } else {
                w.tree()
                    .map(|t| t.geometry().dividers.iter().map(|d| d.split).collect())
                    .unwrap_or_default()
            }
        })
    };
    let app = app.clone();
    each(
        splits,
        |id: &u64| *id,
        move |row| divider(&app, row.key(), area),
    )
    .into_element()
}

fn divider(app: &App, split: u64, area: Area) -> Element {
    let s = app.s;
    let geo = move || {
        s.layout.with(|w| {
            w.tree()
                .and_then(|t| t.geometry().dividers.into_iter().find(|d| d.split == split))
        })
    };
    let hovered = Signal::new(false);
    let dragging = Signal::new(false);
    let a = app.clone();
    let row_axis = move || geo().is_none_or(|d| d.axis == Axis::Row);
    // A strip 8 px across, centred on the line between the halves.
    let handle = div()
        .named("pane-divider")
        .position(Position::Absolute)
        .left(move || {
            geo().map_or(pct(0.0), |d| {
                if d.axis == Axis::Row {
                    pct_of(d.parent.x + d.parent.w * d.ratio)
                } else {
                    pct_of(d.parent.x)
                }
            })
        })
        .top(move || {
            geo().map_or(pct(0.0), |d| {
                if d.axis == Axis::Row {
                    pct_of(d.parent.y)
                } else {
                    pct_of(d.parent.y + d.parent.h * d.ratio)
                }
            })
        })
        .width(move || {
            geo().map_or(pct(0.0), |d| {
                if d.axis == Axis::Row {
                    gui::Length::Px(8.0)
                } else {
                    pct_of(d.parent.w)
                }
            })
        })
        .height(move || {
            geo().map_or(pct(0.0), |d| {
                if d.axis == Axis::Row {
                    pct_of(d.parent.h)
                } else {
                    gui::Length::Px(8.0)
                }
            })
        })
        .margin_left(move || if row_axis() { -4.0 } else { 0.0 })
        .margin_top(move || if row_axis() { 0.0 } else { -4.0 })
        .display(Display::Flex)
        .align_items(Align::Center)
        .justify_content(Justify::Center)
        .cursor(move || {
            Some(if row_axis() {
                Cursor::ResizeColumn
            } else {
                Cursor::ResizeRow
            })
        })
        .on_hover(move |on| hovered.set(on))
        .on_drag(move |e| match e.phase {
            DragPhase::Start => {
                dragging.set(true);
                area.gesture.set(Gesture::Direct);
            }
            DragPhase::Move => {
                if let (Some((x, y)), Some(d)) = (area.fraction(e), gui::untrack(geo)) {
                    change_layout(&a, |w, _| w.resize(split, d.ratio_at(x, y)));
                }
            }
            DragPhase::End | DragPhase::Cancel => {
                dragging.set(false);
                area.gesture.set(Gesture::Idle);
            }
        })
        .child(
            div()
                .radius(1.0)
                .background(move || (hovered.get() || dragging.get()).then(|| Color::hex(BLUE)))
                .width(move || {
                    if row_axis() {
                        gui::Length::Px(2.0)
                    } else {
                        pct(100.0)
                    }
                })
                .height(move || {
                    if row_axis() {
                        pct(100.0)
                    } else {
                        gui::Length::Px(2.0)
                    }
                }),
        );
    glide(handle, app, area, Properties::NONE).into_element()
}

/// Where the carried pane lands: the half of the target it will take, or all of it for a swap.
fn drop_preview(area: Area) -> Element {
    let shown = move || match area.gesture.get() {
        Gesture::Carry {
            target: Some((id, zone)),
            ..
        } => area.place_of(id).map(|p| (p.rect().zone(zone), zone)),
        _ => None,
    };
    let rect = move || shown().map(|(r, _)| r).unwrap_or_default();
    div()
        .position(Position::Absolute)
        .inert(true)
        .left(move || pct_of(rect().x))
        .top(move || pct_of(rect().y))
        .width(move || pct_of(rect().w))
        .height(move || pct_of(rect().h))
        .padding(3.0)
        .opacity(move || if shown().is_some() { 1.0 } else { 0.0 })
        .transition(
            Properties::INSET | Properties::WIDTH | Properties::HEIGHT | Properties::OPACITY,
        )
        .duration_ms(140.0)
        .ease(Easing::DECELERATE)
        .child(
            div()
                .size(pct(100.0))
                .radius(10.0)
                .border(2.0)
                .border_color(Color::hex(BLUE).opacity(0.8))
                .background(Color::hex(BLUE).opacity(0.12))
                .display(Display::Flex)
                .align_items(Align::Center)
                .justify_content(Justify::Center)
                .child(
                    text_bound(move || match shown().map(|(_, z)| z) {
                        Some(DropZone::Swap) => "Swap".to_owned(),
                        Some(DropZone::Edge(Side::Left)) => "Split left".to_owned(),
                        Some(DropZone::Edge(Side::Right)) => "Split right".to_owned(),
                        Some(DropZone::Edge(Side::Top)) => "Split up".to_owned(),
                        Some(DropZone::Edge(Side::Bottom)) => "Split down".to_owned(),
                        None => String::new(),
                    })
                    .text_size(12.0)
                    .font_weight(600)
                    .text_color(Color::hex(BLUE)),
                ),
        )
        .into_element()
}

/// The minimized floating panes, as capsules in the bottom-right corner; a click brings one back.
fn taskbar(app: &App) -> Element {
    let s = app.s;
    let app = app.clone();
    row(6.0)
        .position(Position::Absolute)
        .right(8.0)
        .bottom(8.0)
        .child(each(
            move || {
                s.layout.with(|w| {
                    w.floating()
                        .iter()
                        .filter(|f| f.minimized)
                        .map(|f| f.id)
                        .collect()
                })
            },
            |id: &PaneId| id.0,
            move |row| capsule(&app, PaneId(row.key())),
        ))
        .into_element()
}

fn capsule(app: &App, id: PaneId) -> Element {
    let s = app.s;
    let a = app.clone();
    let pane = s.panes.with_untracked(|m| m.get(&id).copied());
    let title = move || {
        pane.and_then(|p| open_session_info(s, p))
            .map(|(x, p)| if x.title.is_empty() { p.name } else { x.title })
            .unwrap_or_else(|| "New pane".to_owned())
    };
    let t = theme();
    row(8.0)
        .named("pane-capsule")
        .height(30.0)
        .max_width(200.0)
        .padding_x(12.0)
        .radius(15.0)
        .border(1.0)
        .border_color(t.border)
        .background(t.muted)
        .cursor(Cursor::Pointer)
        .on_click(move |_| change_layout(&a, |w, _| w.set_focus(id)))
        .child(dot(Color::hex(BLUE), 6.0))
        .child(
            text_bound(title)
                .text_size(12.0)
                .truncate(true)
                .min_width(0.0),
        )
        .into_element()
}

// ── Lucide glyphs the embedded set lacks (ISC licence) ───────────────────────

macro_rules! lucide {
    ($name:ident, $file:literal, $body:literal) => {
        static $name: SvgIcon = SvgIcon::new(
            $file,
            concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">"#,
                $body,
                "</svg>"
            ),
        );
    };
}

lucide!(
    COLUMNS,
    "columns-2",
    r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M12 3v18"/>"#
);
lucide!(
    ROWS,
    "rows-2",
    r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M3 12h18"/>"#
);
lucide!(
    PANEL_RIGHT,
    "panel-right",
    r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M15 3v18"/>"#
);
lucide!(
    MAXIMIZE,
    "maximize-2",
    r#"<path d="M15 3h6v6"/><path d="M9 21H3v-6"/><path d="M21 3l-7 7"/><path d="M3 21l7-7"/>"#
);
lucide!(
    MINIMIZE,
    "minimize-2",
    r#"<path d="M4 14h6v6"/><path d="M20 10h-6V4"/><path d="M14 10l7-7"/><path d="M3 21l7-7"/>"#
);
lucide!(
    FLOAT,
    "picture-in-picture-2",
    r#"<path d="M21 9V6a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2v10c0 1.1.9 2 2 2h4"/><rect width="10" height="7" x="12" y="13" rx="2"/>"#
);
lucide!(
    DOCK,
    "layout-panel-left",
    r#"<rect width="7" height="18" x="3" y="3" rx="1"/><rect width="7" height="7" x="14" y="3" rx="1"/><rect width="7" height="7" x="14" y="14" rx="1"/>"#
);
