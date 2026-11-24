//! The Signals view: the payload of the selected message with its signals
//! marked, and one graph lane per signal (or byte without one).

use std::collections::BTreeSet;

use cantilever_core::analysis::{Histogram, Trace};
use cantilever_core::frame::{FrameKind, MessageKey};
use cantilever_core::project::{MessageAnnotation, SignalAnnotation};
use cantilever_core::signal;
use cantilever_core::stats::BitMask;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::widgets::Widget;

use super::inspector::layout_text;
use super::{BARS, block, capture_label, paint, put, put_right};
use crate::app::App;
use crate::keymap::{Action, Context};
use crate::signals::{GraphKind, LaneData, LaneSource, SigRow, payload_at};
use crate::util::{fmt_count, fmt_rate, fmt_time, id_and_name};

/// Rows a lane gets in the line and histogram graphs, at least and at most.
const LANE_ROWS: std::ops::RangeInclusive<u16> = 3..=8;
/// Columns kept for the two axis labels of a tall lane.
const AXIS: u16 = 10;

/// What both halves of the view are drawn from.
struct Shown {
    key: MessageKey,
    rows: Vec<SigRow>,
    /// Capture that provides the frames.
    slot: Option<usize>,
    /// Payload length in bytes.
    len: usize,
    /// The payload on display, and whether it is the one in force at the playhead.
    payload: Option<Vec<u8>>,
    at_playhead: bool,
}

/// A number in at most nine characters, for axis labels.
pub fn compact(v: f64) -> String {
    let a = v.abs();
    if v == 0.0 {
        return "0".to_string();
    }
    if !v.is_finite() {
        return v.to_string();
    }
    if !(1e-3..1e7).contains(&a) {
        return format!("{v:.2e}");
    }
    let whole = (a.log10().floor() as i32 + 1).max(1);
    let decimals = (6 - whole).clamp(0, 6) as usize;
    let text = format!("{v:.decimals$}");
    if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text }
}

/// A trace as a line of braille dots, `width` by `height` cells: each cell
/// is two columns of four dots. The value holds between frames, so a change
/// is a vertical stroke in the column it happens in.
pub fn braille(trace: &Trace, width: usize, height: usize) -> Vec<String> {
    let (cols, dots) = (width * 2, height * 4);
    if cols == 0 || dots == 0 {
        return vec![String::new(); height];
    }
    let mut grid = vec![false; cols * dots];
    let row_of = |v: f64| -> usize {
        if trace.max > trace.min {
            (((trace.max - v) / (trace.max - trace.min)) * (dots - 1) as f64).round().clamp(0.0, (dots - 1) as f64)
                as usize
        } else {
            // Nothing to scale against: a flat line through the middle.
            (dots - 1) / 2
        }
    };
    let mut held = trace.before;
    for x in 0..cols {
        let (top, bottom) = match trace.columns.get(x).copied().flatten() {
            Some(span) => {
                let (mut top, mut bottom) = (row_of(span.max), row_of(span.min));
                if let Some(h) = held {
                    top = top.min(row_of(h));
                    bottom = bottom.max(row_of(h));
                }
                held = Some(span.last);
                (top, bottom)
            }
            None => match held {
                Some(h) => (row_of(h), row_of(h)),
                None => continue,
            },
        };
        for y in top..=bottom {
            grid[y * cols + x] = true;
        }
    }
    // Dot numbering of a braille cell: 1 2 3 7 down the left column, 4 5 6 8 down the right.
    const BITS: [[u32; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
    (0..height)
        .map(|cy| {
            (0..width)
                .map(|cx| {
                    let mut cell = 0u32;
                    for (dy, bits) in BITS.iter().enumerate() {
                        for (dx, bit) in bits.iter().enumerate() {
                            if grid[(cy * 4 + dy) * cols + cx * 2 + dx] {
                                cell |= bit;
                            }
                        }
                    }
                    if cell == 0 { ' ' } else { char::from_u32(0x2800 + cell).unwrap_or(' ') }
                })
                .collect()
        })
        .collect()
}

/// One waterfall cell per column: `(glyph, lit)`. A flag is a full block
/// while set and a low line while clear; anything else is a bar as tall as
/// the value is high in its range. `None` where nothing is known yet.
pub fn waterfall(trace: &Trace, flag: bool) -> Vec<Option<(&'static str, bool)>> {
    let level = |v: f64| if trace.max > trace.min { (v - trace.min) / (trace.max - trace.min) } else { 0.5 };
    let glyph = |v: f64, mixed: bool| -> (&'static str, bool) {
        if flag {
            match (mixed, v != 0.0) {
                (true, _) => ("▒", true),
                (false, true) => ("█", true),
                (false, false) => ("▁", false),
            }
        } else if trace.max == trace.min {
            // A value that never moves: on the floor when it is zero, mid-height otherwise.
            if v == 0.0 { ("▁", false) } else { ("▄", true) }
        } else {
            (BARS[1 + (level(v) * 7.0).round().clamp(0.0, 7.0) as usize], true)
        }
    };
    let mut held = trace.before;
    trace
        .columns
        .iter()
        .map(|c| match c {
            Some(span) => {
                held = Some(span.last);
                Some(glyph(span.last, span.min != span.max))
            }
            None => held.map(|h| glyph(h, false)),
        })
        .collect()
}

/// A histogram as rows of bars, `width` by `height` cells, top row first.
/// Returns the rows and how many columns a bin takes (with the gap after it).
pub fn bars(hist: &Histogram, width: usize, height: usize) -> (Vec<String>, usize) {
    let bins = hist.bins.len();
    if bins == 0 || width == 0 || height == 0 {
        return (vec![String::new(); height], 1);
    }
    // Few bins get wide bars with a gap between them.
    let pitch = (width / bins).clamp(1, 9);
    let bar = if pitch >= 3 { pitch - 1 } else { pitch };
    let peak = hist.bins.iter().copied().max().unwrap_or(0).max(1) as f64;
    let eighths: Vec<usize> = hist
        .bins
        .iter()
        .map(|&n| if n == 0 { 0 } else { ((n as f64 / peak) * (height * 8) as f64).round().max(1.0) as usize })
        .collect();
    let rows = (0..height)
        .map(|row| {
            // Eighths below this row, counted from the bottom of the lane.
            let base = (height - 1 - row) * 8;
            let mut line = String::new();
            for &e in eighths.iter().take(width / pitch) {
                let cell = BARS[e.saturating_sub(base).min(8)];
                for i in 0..pitch {
                    line.push_str(if i < bar { cell } else { " " });
                }
            }
            line.trim_end().to_string()
        })
        .collect();
    (rows, pitch)
}

/// The row the view begins with, as Playback does: whose frames these are.
fn draw_header(frame: &mut Frame, app: &App, area: Rect, slot: Option<usize>) {
    let theme = app.theme;
    let buf = frame.buffer_mut();
    let room = |x: u16| area.right().saturating_sub(x);
    let mut x = put(buf, area.x + 1, area.y, area.width, "Capture: ", theme.dim());
    let Some(slot) = slot else {
        let none = if app.ready_slots().is_empty() { "(none)" } else { "(none has this message)" };
        put(buf, x, area.y, room(x), none, theme.dim());
        return;
    };
    x = capture_label(buf, app, x, area.y, room(x), slot, theme.title());
    // Which of the captures that have the message this is, and how to see the others.
    let Some(key) = app.sel_key else { return };
    let having: Vec<usize> =
        app.ready_slots().into_iter().filter(|&s| app.capture(s).is_some_and(|c| c.contains(key))).collect();
    if having.len() > 1
        && let Some(at) = having.iter().position(|&s| s == slot)
    {
        let key = |action| app.keymap.hint(Context::Signals, action).unwrap_or_default();
        let (prev, next) = (key(Action::PrevCapture), key(Action::NextCapture));
        let text = format!("▾ {} of {} with this message ({prev} {next} switch)", at + 1, having.len());
        put(buf, x + 1, area.y, room(x + 1), &text, theme.dim());
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    app.sync_signals();
    let theme = app.theme;
    let [header, area] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    // Without a message there is nothing plotted; the capture on display elsewhere is the one in use.
    let in_use = match app.sel_key {
        Some(_) => app.signals_slot(),
        None => Some(app.current).filter(|&s| app.capture(s).is_some()),
    };
    draw_header(frame, app, header, in_use);
    let Some(key) = app.sel_key else {
        let b = block(" Signals ".into(), true, &theme);
        let inner = b.inner(area);
        b.render(area, frame.buffer_mut());
        let buf = frame.buffer_mut();
        let width = inner.width.saturating_sub(2);
        put(buf, inner.x + 2, inner.y + 1, width, "No message selected.", theme.title());
        put(
            buf,
            inner.x + 2,
            inner.y + 3,
            width,
            "Select one in Playback (1) or Compare (2), then come back with 3.",
            theme.text(),
        );
        return;
    };
    let slot = app.signals_slot();
    let cap = slot.and_then(|s| app.capture(s)).cloned();
    let at = cap.as_ref().zip(slot).and_then(|(c, s)| payload_at(c, key, app.local_playhead(s)).map(<[u8]>::to_vec));
    let first = || {
        let cap = cap.as_ref()?;
        let frame = cap.index(key)?.iter().map(|&i| &cap.frames[i as usize]).find(|f| f.kind == FrameKind::Data)?;
        Some(cap.data(frame).to_vec())
    };
    let shown = Shown {
        key,
        rows: app.signal_rows(),
        slot,
        len: app.payload_len(key),
        at_playhead: at.is_some(),
        payload: at.or_else(first),
    };
    let transport = if area.height >= 17 { 3 } else { 0 };
    let [ribbon, lanes, bar] =
        Layout::vertical([Constraint::Length(5), Constraint::Min(3), Constraint::Length(transport)]).areas(area);
    draw_payload(frame, app, ribbon, &shown);
    draw_lanes(frame, app, lanes, &shown);
    if transport > 0 {
        super::playback::draw_transport(frame, app, bar, 0);
    }
}

/// Bits of a row: those of the signal, or all eight of a raw byte.
fn row_mask(m: Option<&MessageAnnotation>, row: SigRow) -> BitMask {
    match row {
        SigRow::Signal(i) => m
            .and_then(|m| m.signals.get(i))
            .and_then(|s| signal::signal_mask(s.start_bit, s.length, s.byte_order))
            .unwrap_or_default(),
        SigRow::Byte(b) => BitMask::from_bits(b * 8..b * 8 + 8),
    }
}

/// What a row reads from the payload on display.
fn row_value(m: Option<&MessageAnnotation>, row: SigRow, payload: Option<&[u8]>) -> String {
    let value = payload.and_then(|p| match row {
        SigRow::Signal(i) => {
            let m = m?;
            let sig = m.signals.get(i)?;
            let d = signal::is_active(m, sig, p).then(|| signal::decode(p, sig)).flatten()?;
            Some(signal::format_decoded(&d, sig))
        }
        SigRow::Byte(b) => p.get(b).map(|v| format!("0x{v:02X}")),
    });
    value.unwrap_or_else(|| "—".to_string())
}

/// Scale and offset the way they are said: `×0.4`, `×0.5 −40`, or nothing for neither.
fn scaling(sig: &SignalAnnotation) -> String {
    let mut out = String::new();
    if sig.factor != 1.0 {
        out.push_str(&format!("×{}", signal::format_exact(sig.factor)));
    }
    if sig.offset != 0.0 {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&format!("{}{}", if sig.offset > 0.0 { "+" } else { "" }, signal::format_exact(sig.offset)));
    }
    out
}

/// The payload as a ribbon of bits with every signal in its colour and the
/// row under the cursor highlighted, and that row's properties spelled out.
fn draw_payload(frame: &mut Frame, app: &App, area: Rect, shown: &Shown) {
    let theme = app.theme;
    let (name, _) = app.display_name(shown.key);
    let when = match shown.slot {
        Some(slot) if shown.at_playhead => format!("payload at {}", fmt_time(app.local_playhead(slot))),
        Some(_) if shown.payload.is_some() => "first payload".to_string(),
        Some(_) => "no data frames".to_string(),
        None => "not in a loaded capture".to_string(),
    };
    let mut title = format!(" {} · {} bytes · {when} ", id_and_name(shown.key, &name), shown.len);
    if let Some(stats) = shown.slot.and_then(|s| app.capture(s)).and_then(|c| c.stats(shown.key)) {
        title.push_str(&format!("· {} frames · {} Hz ", fmt_count(stats.count), fmt_rate(stats.rate_hz())));
    }
    let b = block(title, false, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    if inner.height < 2 || inner.width < 16 {
        return;
    }
    let buf = frame.buffer_mut();
    let ann = app.project.annotation(shown.key);
    let cursor = shown.rows.get(app.signals.cursor).copied();
    let selected = cursor.map(|r| row_mask(ann, r)).unwrap_or_default();
    let covering: Vec<(BitMask, usize)> = ann
        .into_iter()
        .flat_map(|m| m.signals.iter().enumerate())
        .filter_map(|(i, s)| signal::signal_mask(s.start_bit, s.length, s.byte_order).map(|m| (m, i)))
        .collect();
    let changing = shown
        .slot
        .and_then(|s| app.capture(s))
        .and_then(|c| c.stats(shown.key))
        .map(|s| s.changing_bits)
        .unwrap_or_default();

    // Nine columns per byte; a long payload scrolls to the row under the cursor.
    const LABEL: u16 = 6;
    let fit = (inner.width.saturating_sub(LABEL + 1) / 9).max(1) as usize;
    let focus = selected.iter().next().map_or(0, |bit| bit / 8);
    let first = if shown.len <= fit { 0 } else { focus.saturating_sub(fit / 2).min(shown.len - fit) };
    let last = shown.len.min(first + fit);
    put(buf, inner.x + 1, inner.y, LABEL, "byte", theme.dim());
    put(buf, inner.x + 1, inner.y + 1, LABEL, "bits", theme.dim());
    for (cell, byte) in (first..last).enumerate() {
        let x = inner.x + 1 + LABEL + cell as u16 * 9;
        let value = shown.payload.as_deref().and_then(|p| p.get(byte)).copied();
        put(buf, x, inner.y, 3, &byte.to_string(), theme.dim());
        put(buf, x + 3, inner.y, 2, &value.map_or("--".to_string(), |v| format!("{v:02X}")), theme.text());
        for column in 0..8u16 {
            let bit = byte * 8 + (7 - column as usize);
            let symbol = match value {
                Some(v) if v >> (7 - column) & 1 != 0 => "1",
                Some(_) => "0",
                None => "·",
            };
            let mut style = match covering.iter().find(|(m, _)| m.get(bit)) {
                Some((_, i)) => theme.signal(*i),
                None if changing.get(bit) => theme.text(),
                None => theme.dim(),
            };
            if selected.get(bit) {
                style = style.patch(theme.selection());
            }
            put(buf, x + column, inner.y + 1, 1, symbol, style);
        }
    }
    if first > 0 {
        put(buf, inner.x + LABEL, inner.y + 1, 1, "‹", theme.accent());
    }
    if last < shown.len {
        put(buf, inner.right() - 1, inner.y + 1, 1, "›", theme.accent());
    }
    if inner.height < 3 {
        return;
    }

    // The row under the cursor, in full.
    let y = inner.y + 2;
    let width = inner.width.saturating_sub(2);
    let value = row_value(ann, cursor.unwrap_or(SigRow::Byte(usize::MAX)), shown.payload.as_deref());
    match cursor {
        Some(SigRow::Signal(i)) => {
            let Some(sig) = ann.and_then(|m| m.signals.get(i)) else { return };
            let start = signal::dbc_start_bit(sig.start_bit, sig.length, sig.byte_order).unwrap_or(sig.start_bit);
            let mut parts = vec![
                format!("start {start}"),
                format!("{} bit{}", sig.length, if sig.length == 1 { "" } else { "s" }),
                sig.byte_order.name().to_string(),
                sig.kind().name().to_string(),
            ];
            // Below 32 bits no standard says how a float is split, so the line does.
            if let Some(format) = sig.float_format().filter(|f| f.is_short()) {
                parts.push(format!("{}-bit exponent", format.exponent()));
            }
            parts.extend([
                format!("scale {}", signal::format_exact(sig.factor)),
                format!("offset {}", signal::format_exact(sig.offset)),
                format!("unit {}", sig.unit.as_deref().unwrap_or("—")),
                format!("= {value}"),
            ]);
            if let Some(mux) = sig.multiplex {
                parts.push(format!("multiplex {mux}"));
            }
            if !sig.export {
                parts.push("not exported".to_string());
            } else if let Some(other) = overlapping(ann).iter().find(|(a, _)| *a == i).map(|(_, b)| *b) {
                parts.push(format!("overlaps {}", ann.map_or("", |m| m.signals[other].name.as_str())));
            }
            let x = put(buf, inner.x + 1, y, width, &sig.name, theme.plot(i).add_modifier(Modifier::BOLD));
            put(buf, x, y, (inner.x + 1 + width).saturating_sub(x), &format!(" · {}", parts.join(" · ")), theme.text());
        }
        Some(SigRow::Byte(b)) => {
            let x = put(buf, inner.x + 1, y, width, &format!("byte {b}"), theme.title());
            let text = format!(
                " · no signal yet · = {value} · any change here makes it one (- + width, t type, o byte order)"
            );
            put(buf, x, y, (inner.x + 1 + width).saturating_sub(x), &text, theme.dim());
        }
        None => {
            put(buf, inner.x + 1, y, width, "No signals yet: a adds one, B opens the bit inspector.", theme.dim());
        }
    }
}

/// Pairs `(signal, other)` of exported signals that overlap, both ways round.
fn overlapping(m: Option<&MessageAnnotation>) -> Vec<(usize, usize)> {
    let Some(m) = m else { return Vec::new() };
    let exported: Vec<usize> = (0..m.signals.len()).filter(|&i| m.signals[i].export).collect();
    let signals: Vec<SignalAnnotation> = exported.iter().map(|&i| m.signals[i].clone()).collect();
    signal::overlapping_pairs(&signals)
        .into_iter()
        .flat_map(|(a, b)| [(exported[a], exported[b]), (exported[b], exported[a])])
        .collect()
}

/// Columns of the text beside each lane.
struct Gutter {
    width: u16,
    name: u16,
    layout: bool,
    kind: bool,
}

impl Gutter {
    fn for_width(width: u16) -> Gutter {
        match width {
            w if w >= 96 => Gutter { width: 40, name: 12, layout: true, kind: true },
            w if w >= 64 => Gutter { width: 30, name: 12, layout: false, kind: true },
            _ => Gutter { width: 22, name: 10, layout: false, kind: false },
        }
    }
}

fn draw_lanes(frame: &mut Frame, app: &mut App, area: Rect, shown: &Shown) {
    let theme = app.theme;
    let kind = app.graph_kind();
    let signals = shown.rows.iter().filter(|r| matches!(r, SigRow::Signal(_))).count();
    let raw = shown.rows.len() - signals;
    let mut title = format!(
        " {}{} · {signals} signal{} ",
        match kind {
            GraphKind::Line => "Line",
            GraphKind::Histogram => "Histogram",
            GraphKind::Waterfall => "Waterfall",
        },
        if app.graph_is_chosen() { "" } else { " (auto)" },
        if signals == 1 { "" } else { "s" }
    );
    if raw > 0 {
        title.push_str(&format!("+ {raw} byte{} without one ", if raw == 1 { "" } else { "s" }));
    }
    let title_width = title.chars().count() as u16;
    let b = block(title, app.popups.is_empty(), &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    let gutter = Gutter::for_width(inner.width);
    if inner.height < 2 || inner.width < gutter.width + 8 {
        app.layout.strips.push(Rect::default());
        return;
    }
    let ann = app.project.annotation(shown.key).cloned();
    let ann = ann.as_ref();
    let Some(slot) = shown.slot.filter(|_| !shown.rows.is_empty()) else {
        app.layout.strips.push(Rect::default());
        let text = match (shown.slot, signals) {
            (None, 0) => "Not in any loaded capture, and no signals: a adds one to edit.",
            (None, _) => "",
            (Some(_), _) if shown.len == 0 => "This message carries no data.",
            (Some(_), _) if app.signals.hide_raw => "No signals yet: a adds one, r shows the bytes that change.",
            (Some(_), _) => "No signals yet, and no byte of the payload changes: a adds a signal anyway.",
        };
        put(frame.buffer_mut(), inner.x + 2, inner.y + 1, inner.width.saturating_sub(3), text, theme.dim());
        if shown.slot.is_none() && signals > 0 {
            // Signals can still be edited without frames to plot.
            draw_gutters_only(frame, app, inner, &gutter, shown, ann);
        }
        return;
    };

    // Lanes above, one row for the axis below.
    let lanes_h = inner.height - 1;
    let lane_h = match kind {
        GraphKind::Waterfall => 1,
        _ => (lanes_h / shown.rows.len().max(1) as u16).clamp(*LANE_ROWS.start(), *LANE_ROWS.end()).min(lanes_h),
    };
    let visible = ((lanes_h / lane_h.max(1)) as usize).clamp(1, shown.rows.len());
    let cursor = app.signals.cursor.min(shown.rows.len() - 1);
    let mut scroll = app.signals.scroll.min(shown.rows.len() - visible);
    if cursor < scroll {
        scroll = cursor;
    } else if cursor >= scroll + visible {
        scroll = cursor + 1 - visible;
    }
    app.signals.scroll = scroll;
    app.layout.strips.push(Rect { height: visible as u16 + 1, ..inner });

    let plot_x = inner.x + gutter.width + 1;
    let plot_w = inner.width - gutter.width - 1;
    let columns = plot_w as usize * if kind == GraphKind::Line { 2 } else { 1 };
    let window = app.signals_window(slot, plot_w as usize);
    let rows = &shown.rows[scroll..scroll + visible];
    let sources = app.lane_sources(shown.key, rows);
    let Some(plot) = app.signals_plot(slot, shown.key, kind, columns, window, sources.clone()) else { return };
    let playhead = app.local_playhead(slot);
    let span = window.1.saturating_sub(window.0).max(1) as f64;
    // Cell of the playhead, the same way frames are assigned to columns.
    let playhead_x = (window.0..=window.1)
        .contains(&playhead)
        .then(|| plot_x + ((((playhead - window.0) as f64 / span) * plot_w as f64) as u16).min(plot_w - 1));
    let overlaps: BTreeSet<usize> = overlapping(ann).into_iter().map(|(a, _)| a).collect();
    let payload = shown.payload.as_deref();
    let buf = frame.buffer_mut();
    let mut selected_lane = None;

    for (n, ((row, source), data)) in rows.iter().zip(&sources).zip(&plot.lanes).enumerate() {
        let y = inner.y + n as u16 * lane_h;
        let is_cursor = scroll + n == cursor;
        if is_cursor {
            selected_lane = Some((source, data));
        }
        app.layout.lanes.push((Rect { x: inner.x, y, width: inner.width, height: lane_h }, scroll + n));
        let (index, sig) = match *row {
            SigRow::Signal(i) => (Some(i), ann.and_then(|m| m.signals.get(i))),
            SigRow::Byte(_) => (None, None),
        };
        let colour = index.map_or(theme.dim(), |i| theme.plot(i));

        // The text beside the lane.
        if is_cursor {
            paint(buf, Rect { x: inner.x, y, width: gutter.width, height: lane_h }, theme.selected());
            put(buf, inner.x, y, 1, "▸", theme.accent());
        }
        if index.is_some_and(|i| overlaps.contains(&i)) {
            put(buf, inner.x + 1, y, 1, "!", theme.warn());
        }
        let name = match *row {
            SigRow::Byte(b) => format!("byte {b}"),
            SigRow::Signal(_) => sig.map_or(String::new(), |s| s.name.clone()),
        };
        let mut name_style = colour.add_modifier(Modifier::BOLD);
        if sig.is_some_and(|s| !s.export) {
            name_style = name_style.add_modifier(Modifier::CROSSED_OUT);
        }
        let value = row_value(ann, *row, payload);
        let kind_name = sig.map_or("raw", |s| s.kind().name());
        let layout = sig.map(layout_text).unwrap_or_default();
        let text_x = inner.x + 2;
        // A lane of fewer than three rows has room for one line of text.
        if lane_h < *LANE_ROWS.start() {
            let mut x = text_x;
            put(buf, x, y, gutter.name, &name, name_style);
            x += gutter.name + 1;
            if gutter.layout {
                put(buf, x, y, 9, &layout, theme.dim());
                x += 10;
            }
            if gutter.kind {
                put(buf, x, y, 5, kind_name, theme.dim());
                x += 6;
            }
            put_right(buf, x, y, (inner.x + gutter.width).saturating_sub(x), &value, theme.text());
        } else {
            let text_w = gutter.width - 2 - AXIS;
            put(buf, text_x, y, text_w, &name, name_style);
            let detail = match sig {
                Some(s) => [layout.as_str(), kind_name, &scaling(s)].join(" ").trim_end().to_string(),
                None => "no signal yet".to_string(),
            };
            put(buf, text_x, y + 1, text_w, &detail, theme.dim());
            put(buf, text_x, y + 2, text_w, &format!("= {value}"), theme.text());
            // What the top and the bottom of the lane stand for.
            let axis_x = inner.x + gutter.width - AXIS;
            let (top, bottom) = match data {
                LaneData::Trace(t) if t.columns.iter().any(Option::is_some) || t.before.is_some() => {
                    (compact(t.max), compact(t.min))
                }
                LaneData::Histogram(h) if h.total > 0 => {
                    (format!("{}×", fmt_count(h.bins.iter().copied().max().unwrap_or(0))), String::new())
                }
                _ => (String::new(), String::new()),
            };
            put_right(buf, axis_x, y, AXIS, &top, theme.dim());
            put_right(buf, axis_x, y + lane_h - 1, AXIS, &bottom, theme.dim());
        }

        // The lane itself.
        let lane = Rect { x: plot_x, y, width: plot_w, height: lane_h };
        match (kind, data) {
            (GraphKind::Line, LaneData::Trace(t)) => {
                for (i, line) in braille(t, plot_w as usize, lane_h as usize).iter().enumerate() {
                    put(buf, plot_x, y + i as u16, plot_w, line, colour);
                }
            }
            (GraphKind::Waterfall, LaneData::Trace(t)) => {
                let flag = sig.is_some_and(SignalAnnotation::is_flag);
                for (i, cell) in waterfall(t, flag).into_iter().enumerate().take(plot_w as usize) {
                    if let Some((glyph, lit)) = cell {
                        put(buf, plot_x + i as u16, y, 1, glyph, if lit { colour } else { theme.dim() });
                    }
                }
            }
            (GraphKind::Histogram, LaneData::Histogram(h)) => {
                let (lines, _) = bars(h, plot_w as usize, lane_h as usize);
                for (i, line) in lines.iter().enumerate() {
                    put(buf, plot_x, y + i as u16, plot_w, line, colour);
                }
            }
            _ => {}
        }
        let empty = match data {
            LaneData::Trace(t) => t.frames == 0 && t.before.is_none(),
            LaneData::Histogram(h) => h.total == 0,
        };
        if empty {
            put(buf, plot_x + 1, y + lane_h / 2, plot_w.saturating_sub(1), "no values here", theme.dim());
        }
        // The playhead runs through every lane of a graph over time.
        if let (true, Some(x)) = (kind.over_time(), playhead_x) {
            paint(buf, Rect { x, width: 1, ..lane }, theme.selected_inactive());
        }
    }

    // The axis: time with the playhead, or the values of the lane under the cursor.
    let y = inner.bottom() - 1;
    let note = |frames: u64, what: &str, sampled: bool, odd: u64| {
        let mut text = format!("{} {what}", fmt_count(frames));
        if sampled {
            text.push_str(" · sampled");
        }
        if odd > 0 {
            text.push_str(&format!(" · {} not numbers", fmt_count(odd)));
        }
        text
    };
    match selected_lane {
        Some((_, LaneData::Trace(t))) => {
            put(
                buf,
                inner.x + 2,
                y,
                gutter.width - 2,
                &note(t.frames as u64, "frames", t.sampled, t.non_finite),
                theme.dim(),
            );
        }
        Some((_, LaneData::Histogram(h))) => {
            put(buf, inner.x + 2, y, gutter.width - 2, &note(h.total, "values", h.sampled, h.non_finite), theme.dim());
        }
        None => {}
    }
    if kind.over_time() {
        // The span of time is on the frame above; down here is where in it the playhead stands.
        for x in plot_x..plot_x + plot_w {
            put(buf, x, y, 1, "─", theme.border());
        }
        if let Some(x) = playhead_x {
            put(buf, x, y, 1, "▲", theme.accent());
        }
        let shift = app.shift(slot);
        app.layout.plot = Some((
            Rect { x: plot_x, y: inner.y, width: plot_w, height: inner.height },
            window.0 + shift,
            window.1 + shift,
        ));
    } else if let Some((source, LaneData::Histogram(h))) =
        selected_lane.filter(|(_, d)| matches!(d, LaneData::Histogram(h) if h.total > 0))
    {
        let (_, pitch) = bars(h, plot_w as usize, 1);
        let unit = match source {
            LaneSource::Signal { signal, .. } => signal.unit.clone().unwrap_or_default(),
            LaneSource::Byte(_) => String::new(),
        };
        let used = ((h.bins.len() * pitch) as u16).min(plot_w);
        for x in plot_x..plot_x + used {
            put(buf, x, y, 1, "─", theme.border());
        }
        let low = format!("{} ", compact(source.scale(h.min)));
        let high = format!(" {} {unit}", compact(source.scale(h.max)));
        let high = high.trim_end();
        if used as usize >= low.chars().count() + high.chars().count() + 2 {
            put(buf, plot_x, y, used, &low, theme.dim());
            put_right(buf, plot_x, y, used, high, theme.dim());
        }
        // Where the value on display falls.
        if let Some(bin) = payload.and_then(|p| source.unscaled(p)).and_then(|v| h.bin_of(v)) {
            let x = plot_x + (bin * pitch + pitch.saturating_sub(1) / 2) as u16;
            if x < plot_x + plot_w {
                put(buf, x, y, 1, "▲", theme.accent());
            }
        }
    }

    // On the frame: what stretch of the capture this is, as far as the title leaves room.
    let mut parts = Vec::new();
    if app.signals.zoom > 0 {
        parts.push(format!("x{}", 1u32 << app.signals.zoom));
    }
    if shown.rows.len() > visible {
        parts.push(format!("rows {}-{} of {}", scroll + 1, scroll + visible, shown.rows.len()));
    }
    let mut with_span = parts.clone();
    if kind.over_time() || app.signals.zoom > 0 {
        with_span.insert(0, format!("{} – {}", fmt_time(window.0), fmt_time(window.1)));
    }
    let room = area.width.saturating_sub(title_width + 4) as usize;
    let fitting = [with_span, parts]
        .into_iter()
        .filter(|parts| !parts.is_empty())
        .map(|parts| format!(" {} ", parts.join(" · ")))
        .find(|text| text.chars().count() <= room);
    if let Some(text) = fitting {
        let w = text.chars().count() as u16;
        put(buf, area.right() - 1 - w, area.y, w, &text, theme.dim());
    }
}

/// The lanes' text without graphs, for a message that is annotated but not
/// in any capture: its signals can still be shaped.
fn draw_gutters_only(
    frame: &mut Frame,
    app: &mut App,
    inner: Rect,
    gutter: &Gutter,
    shown: &Shown,
    ann: Option<&MessageAnnotation>,
) {
    let theme = app.theme;
    let visible = (inner.height as usize).min(shown.rows.len());
    let cursor = app.signals.cursor.min(shown.rows.len().saturating_sub(1));
    let scroll = if cursor >= visible { cursor + 1 - visible } else { 0 };
    app.signals.scroll = scroll;
    let buf = frame.buffer_mut();
    for (n, row) in shown.rows.iter().enumerate().skip(scroll).take(visible) {
        let y = inner.y + (n - scroll) as u16;
        let SigRow::Signal(i) = *row else { continue };
        let Some(sig) = ann.and_then(|m| m.signals.get(i)) else { continue };
        app.layout.lanes.push((Rect { x: inner.x, y, width: inner.width, height: 1 }, n));
        if n == cursor {
            paint(buf, Rect { x: inner.x, y, width: gutter.width, height: 1 }, theme.selected());
            put(buf, inner.x, y, 1, "▸", theme.accent());
        }
        let x = put(buf, inner.x + 2, y, gutter.name, &sig.name, theme.plot(i).add_modifier(Modifier::BOLD));
        let detail = format!(" {} {} {}", layout_text(sig), sig.kind().name(), scaling(sig));
        put(buf, x.max(inner.x + 2 + gutter.name), y, 30, &detail, theme.dim());
        if n == scroll {
            put(
                buf,
                inner.x + gutter.width + 2,
                y,
                inner.width.saturating_sub(gutter.width + 3),
                "not in any loaded capture: nothing to plot",
                theme.dim(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cantilever_core::analysis::Span;

    fn span(first: f64, last: f64, min: f64, max: f64) -> Option<Span> {
        Some(Span { first, last, min, max })
    }

    fn level(v: f64) -> Option<Span> {
        span(v, v, v, v)
    }

    fn trace(columns: Vec<Option<Span>>, before: Option<f64>) -> Trace {
        let values = columns.iter().flatten().flat_map(|s| [s.min, s.max]).chain(before);
        let (min, max) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
        let (min, max) = if min.is_finite() { (min, max) } else { (0.0, 0.0) };
        Trace { frames: columns.iter().flatten().count(), columns, before, min, max, ..Default::default() }
    }

    #[test]
    fn compact_numbers() {
        for (v, text) in [
            (0.0, "0"),
            (72.0, "72"),
            (0.4, "0.4"),
            (-12.5, "-12.5"),
            (1234.5678, "1234.57"),
            (0.00390625, "0.00391"),
            (8031.875, "8031.88"),
            (1_000_000.0, "1000000"),
            (12_345_678.0, "1.23e7"),
            (0.000_012, "1.20e-5"),
            (-3.4e38, "-3.40e38"),
        ] {
            assert_eq!(compact(v), text);
            assert!(compact(v).chars().count() <= 9, "{v}");
        }
    }

    #[test]
    fn braille_lines() {
        // One cell wide, one high: low on the left, high on the right, joined by a riser.
        let t = trace(vec![level(0.0), level(1.0)], None);
        assert_eq!(braille(&t, 1, 1), vec!["\u{28F8}"]);
        // A flat value sits in the middle; nothing is drawn before the first frame.
        let t = trace(vec![None, None, level(5.0), level(5.0)], None);
        assert_eq!(braille(&t, 2, 1), vec![" \u{2812}"]);
        // The value in force before the window is drawn from its left edge, and held through gaps.
        let t = trace(vec![None, None, None, None], Some(3.0));
        assert_eq!(braille(&t, 2, 1), vec!["\u{2812}\u{2812}"]);
        // A spike inside one column is a stroke from its lowest to its highest value.
        let t = trace(vec![level(0.0), span(0.0, 0.0, 0.0, 9.0), level(0.0), level(0.0)], None);
        assert_eq!(braille(&t, 2, 2), vec!["\u{28B8} ", "\u{28F8}\u{28C0}"]);
        // Degenerate sizes do not panic.
        assert_eq!(braille(&t, 0, 2), vec!["", ""]);
        assert!(braille(&t, 2, 0).is_empty());
    }

    #[test]
    fn waterfall_cells() {
        let cells = |t: &Trace, flag: bool| -> String {
            waterfall(t, flag).into_iter().map(|c| c.map_or(" ", |(g, _)| g)).collect()
        };
        // A flag: off, on, a column in which it toggles, held through a gap.
        let t = trace(vec![None, level(0.0), level(1.0), span(1.0, 0.0, 0.0, 1.0), None, level(1.0)], None);
        assert_eq!(cells(&t, true), " ▁█▒▁█");
        let lit: Vec<bool> = waterfall(&t, true).into_iter().flatten().map(|(_, lit)| lit).collect();
        assert_eq!(lit, vec![false, true, true, false, true]);
        // A value: as tall as it is high in its range.
        let t = trace(vec![level(0.0), level(5.0), level(10.0), None], None);
        assert_eq!(cells(&t, false), "▁▅██");
        // Known from before the window; constant values.
        assert_eq!(cells(&trace(vec![None, None], Some(0.0)), true), "▁▁");
        assert_eq!(cells(&trace(vec![level(7.0), None], None), false), "▄▄");
        assert_eq!(cells(&trace(vec![level(0.0)], None), false), "▁");
    }

    #[test]
    fn histogram_bars() {
        let hist = |bins: Vec<u64>| Histogram {
            min: 0.0,
            max: bins.len() as f64 - 1.0,
            total: bins.iter().sum(),
            discrete: true,
            bins,
            ..Default::default()
        };
        // Two bins in twelve columns: bars of five with a gap, the taller one full height.
        let (rows, pitch) = bars(&hist(vec![3, 1]), 12, 2);
        assert_eq!(pitch, 6);
        assert_eq!(rows, vec!["█████", "█████ ▅▅▅▅▅"]);
        // More bins than there is room for wide bars: one column each.
        let (rows, pitch) = bars(&hist(vec![8, 4, 0, 1]), 5, 1);
        assert_eq!((rows, pitch), (vec!["█▄ ▁".to_string()], 1));
        // A rare value still shows.
        let (rows, _) = bars(&hist(vec![1000, 1]), 2, 1);
        assert_eq!(rows, vec!["█▁"]);
        assert_eq!(bars(&Histogram::default(), 10, 2).0, vec!["", ""]);
    }

    #[test]
    fn scale_wording() {
        let mut s = SignalAnnotation::new("S", 0, 8, cantilever_core::project::ByteOrder::Intel);
        assert_eq!(scaling(&s), "");
        s.factor = 0.4;
        assert_eq!(scaling(&s), "×0.4");
        s.offset = -40.0;
        assert_eq!(scaling(&s), "×0.4 -40");
        s.factor = 1.0;
        s.offset = 2.5;
        assert_eq!(scaling(&s), "+2.5");
    }
}
