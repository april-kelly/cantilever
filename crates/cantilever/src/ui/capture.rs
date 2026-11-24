//! The Capture view: the captures of the project, what is known about the
//! one under the cursor, and the CAN interfaces more can be recorded from.

use cantilever_core::project::{TimeAlign, project_dir};
use cantilever_socketcan::fmt_bitrate;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Widget;

use super::inspector::wrap;
use super::{block, paint, put, put_right, shown_captures};
use crate::app::{App, Focus, SlotState};
use crate::capture_view::{PANE_CAPTURES, PANE_INTERFACES};
use crate::keymap::{Action, Context};
use crate::util::{fmt_count, fmt_offset, fmt_rate, fmt_secs, fmt_size, fmt_time, fmt_utc, short_path};

/// Rows the details of a capture are given.
const DETAIL_ROWS: u16 = 6;
/// Timestamps from here on (1 January 2000) are taken for dates; a log that
/// counts from zero has no date to show.
const DATED_FROM_US: u64 = 946_684_800_000_000;

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    // The cursors stay on rows that exist, whatever was closed or unplugged.
    let captures = app.slots.len();
    let ui = &mut app.capture_ui;
    ui.cursor = ui.cursor.min(captures.saturating_sub(1));
    ui.iface = ui.iface.min(ui.interfaces.len().saturating_sub(1));
    let listed = ui.interfaces.len() as u16;

    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    draw_header(frame, app, header);
    // The interfaces get the rows they need, within limits; the details a
    // block of their own while there is room; the table the rest.
    let interfaces_h = if body.height >= 12 { listed.clamp(2, 6) + 2 } else { 0 };
    let roomy = body.height >= interfaces_h + DETAIL_ROWS + 2 + 6;
    let details_h = if roomy && captures > 0 { DETAIL_ROWS + 2 } else { 0 };
    let [table, details, interfaces] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(details_h), Constraint::Length(interfaces_h)])
            .areas(body);
    draw_table(frame, app, table);
    if details_h > 0 {
        draw_details(frame, app, details);
    }
    draw_interfaces(frame, app, interfaces);
}

/// The row under the tabs: what the other views show of all this.
fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme;
    let buf = frame.buffer_mut();
    let x = shown_captures(buf, app, area);
    let recording = app.live_slots().len();
    let mut right = match app.slots.len() {
        0 => String::new(),
        1 => "1 capture".to_string(),
        n => format!("{n} captures"),
    };
    if recording > 0 {
        right.push_str(&format!(" · {recording} being recorded"));
    }
    let right_w = right.chars().count() as u16 + 1;
    let timeline = match app.project.time_align {
        TimeAlign::FirstFrame => "every capture starts at 0",
        TimeAlign::Absolute => "real start times",
    };
    let x = put(buf, x + 3, area.y, area.right().saturating_sub(x + 3), "timeline: ", theme.dim());
    let x = put(buf, x, area.y, area.right().saturating_sub(x), timeline, theme.text());
    // The count, where the rest leaves room for it.
    if area.right().saturating_sub(x) > right_w + 1 {
        put(buf, area.right() - right_w, area.y, right_w, &right, theme.dim());
    }
}

/// What the State column says of the capture in `slot`.
fn state_of(app: &App, slot: usize) -> (String, Style) {
    let theme = app.theme;
    match &app.slots[slot].state {
        SlotState::Loading(progress) => (format!("loading {:.0}%", progress.fraction() * 100.0), theme.accent()),
        SlotState::Failed { missing: true, .. } => ("not found".to_string(), theme.warn()),
        SlotState::Failed { .. } => ("failed".to_string(), theme.error()),
        SlotState::Ready(_) => match app.recording(slot) {
            Some(live) if live.down => ("LIVE (down)".to_string(), theme.live()),
            Some(_) => ("LIVE".to_string(), theme.live()),
            None if slot == app.current => ("on display".to_string(), theme.ok()),
            None => ("ready".to_string(), theme.dim()),
        },
    }
}

fn draw_table(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme;
    let focused = app.focus == Focus::Main(PANE_CAPTURES) && app.popups.is_empty();
    let n = app.slots.len();
    let title = if n == 0 { " Captures ".to_string() } else { format!(" Captures · {n} ") };
    let b = block(title, focused, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    if inner.height < 2 || inner.width < 30 {
        app.layout.strips.push(Rect::default());
        return;
    }
    let body = Rect { y: inner.y + 1, height: inner.height - 1, ..inner };
    app.layout.strips.push(body);
    let buf = frame.buffer_mut();
    if n == 0 {
        let key = |action| app.keymap.hint(Context::Capture, action).unwrap_or_default();
        let width = inner.width.saturating_sub(2);
        put(buf, inner.x + 2, inner.y + 1, width, "No capture open.", theme.title());
        let lines = [
            format!("{}  open a candump log (also .gz / .zst), a project or a .dbc", key(Action::Open)),
            format!("{}  capture live from a CAN interface", key(Action::Live)),
            format!(
                "{}  go to the interfaces below; Enter captures from the one under the cursor",
                key(Action::FocusNext)
            ),
        ];
        // As many of them as the block has rows for.
        for (line, y) in lines.iter().zip(inner.y + 3..inner.bottom()) {
            put(buf, inner.x + 2, y, width, line, theme.text());
        }
        return;
    }

    // Columns. What is left after those every capture has is shared out:
    // the file first, then the bitrate, then the offset.
    let label_w = app.project.captures.iter().map(|c| c.label.chars().count()).max().unwrap_or(0).clamp(7, 20) as u16;
    let mut x = inner.x + 1;
    let take = |w: u16, x: &mut u16| {
        let at = *x;
        *x += w + 1;
        (at, w)
    };
    let number = take(2, &mut x);
    let mark = take(3, &mut x);
    // The dot, the label, and the mark of the reference capture.
    let label = take(2 + label_w + 2, &mut x);
    let state = take(11, &mut x);
    let frames = take(7, &mut x);
    let ids = take(4, &mut x);
    let length = take(11, &mut x);
    let (bitrate, offset) = match inner.right().saturating_sub(x) {
        room if room >= 14 + 11 + 12 => (Some(take(13, &mut x)), Some(take(10, &mut x))),
        room if room >= 14 + 12 => (Some(take(13, &mut x)), None),
        _ => (None, None),
    };
    let file = (x, inner.right().saturating_sub(x));

    let header = theme.header();
    put_right(buf, number.0, inner.y, number.1, "#", header);
    put(buf, label.0, inner.y, label.1, "Capture", header);
    put(buf, state.0, inner.y, state.1, "State", header);
    put_right(buf, frames.0, inner.y, frames.1, "Frames", header);
    put_right(buf, ids.0, inner.y, ids.1, "IDs", header);
    put(buf, length.0, inner.y, length.1, "Length", header);
    if let Some((x, w)) = bitrate {
        put(buf, x, inner.y, w, "Bitrate", header);
    }
    if let Some((x, w)) = offset {
        put(buf, x, inner.y, w, "Offset", header);
    }
    put(buf, file.0, inner.y, file.1, "File", header);

    // Keep the cursor row on screen.
    let height = body.height as usize;
    let cursor = app.capture_ui.cursor;
    let mut scroll = app.capture_ui.scroll.min(n.saturating_sub(height));
    if cursor < scroll {
        scroll = cursor;
    } else if cursor >= scroll + height {
        scroll = cursor + 1 - height;
    }
    app.capture_ui.scroll = scroll;

    let reference = app.effective_reference().filter(|_| app.ready_slots().len() > 1);
    for slot in (scroll..n).take(height) {
        let y = body.y + (slot - scroll) as u16;
        if slot == cursor {
            let style = if focused { theme.selected() } else { theme.selected_inactive() };
            paint(buf, Rect { y, height: 1, ..body }, style);
        }
        let cref = &app.project.captures[slot];
        put_right(buf, number.0, y, number.1, &(slot + 1).to_string(), theme.dim());
        put(buf, mark.0, y, mark.1, if app.slots[slot].selected { "[x]" } else { "[ ]" }, theme.accent());
        let lx = put(buf, label.0, y, 1, "●", theme.fg(cref.colour));
        let name = if slot == app.current { theme.title() } else { theme.text() };
        let lx = put(buf, lx + 1, y, label_w, &cref.label, name);
        if reference == Some(slot) {
            put(buf, lx + 1, y, 1, "*", theme.accent());
        }
        let (text, style) = state_of(app, slot);
        put(buf, state.0, y, state.1, &text, style);
        if let Some(cap) = app.capture(slot) {
            put_right(buf, frames.0, y, frames.1, &fmt_count(cap.frames.len() as u64), theme.text());
            put_right(buf, ids.0, y, ids.1, &cap.key_count().to_string(), theme.text());
            put(buf, length.0, y, length.1, &fmt_time(cap.live_edge_us()), theme.text());
        }
        if let Some((x, w)) = bitrate {
            match cref.bitrate {
                Some(rate) => put(buf, x, y, w, &fmt_bitrate(rate), theme.text()),
                None => put(buf, x, y, w, "—", theme.dim()),
            };
        }
        if let Some((x, w)) = offset
            && cref.offset_us != 0
        {
            put(buf, x, y, w, &fmt_offset(cref.offset_us), theme.text());
        }
        let mut name = cref.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(iface) = &cref.iface {
            name.push_str(&format!(" ({iface})"));
        }
        put(buf, file.0, y, file.1, &name, theme.dim());
    }
    if n > height && height > 0 {
        let pos = (scroll as f64 / (n - height) as f64 * (height - 1) as f64).round() as u16;
        put(buf, area.right() - 1, body.y + pos, 1, "┃", theme.border_focus());
    }
}

/// What is known about the capture under the cursor, as labelled rows.
fn details(app: &App, slot: usize) -> Vec<(&'static str, String, Style)> {
    let theme = app.theme;
    let cref = &app.project.captures[slot];
    let key = |action| app.keymap.hint(Context::Capture, action).unwrap_or_default();
    // Where the project is, or where cantilever was started: what relative paths start from.
    let base = match &app.project_path {
        Some(project) => project_dir(project),
        None => std::env::current_dir().unwrap_or_default(),
    };
    let mut file = short_path(&cref.path, &base);
    if let Some(iface) = &cref.iface {
        file.push_str(&format!(" · only {iface}"));
    }
    let mut rows = Vec::new();
    let cap = match &app.slots[slot].state {
        SlotState::Loading(progress) => {
            rows.push(("File", file, theme.text()));
            let frames = progress.frames.load(std::sync::atomic::Ordering::Relaxed);
            let read = format!("{:.0} % read · {} frames so far", progress.fraction() * 100.0, fmt_count(frames));
            rows.push(("Loading", read, theme.accent()));
            return rows;
        }
        SlotState::Failed { error, missing } => {
            rows.push(("File", file, theme.text()));
            let (problem, style) = match missing {
                true => (
                    format!("file not found: {} points the capture at where it is now", key(Action::CaptureRelocate)),
                    theme.warn(),
                ),
                false => (error.clone(), theme.error()),
            };
            rows.push(("Problem", problem, style));
            return rows;
        }
        SlotState::Ready(cap) => cap,
    };
    if cap.file_size > 0 {
        file.push_str(&format!(" · {}", fmt_size(cap.file_size)));
    }
    rows.push(("File", file, theme.text()));

    let dated = cap.start_abs_us >= DATED_FROM_US;
    let begun = match dated {
        true => fmt_utc(cap.start_abs_us),
        false => format!("no date: its timestamps start at {} s", fmt_secs(cap.start_abs_us)),
    };
    match app.recording(slot) {
        Some(live) => {
            let mut text = format!("from {}", live.iface);
            if !cap.frames.is_empty() && dated {
                text.push_str(&format!(" since {begun}"));
            }
            if live.dropped > 0 {
                text.push_str(&format!(" · {} frames lost", fmt_count(live.dropped)));
            }
            if live.down {
                text.push_str(" · the interface is down");
            }
            match &live.record_error {
                Some(why) => {
                    let export = key(Action::CaptureExport);
                    text.push_str(&format!(" · the file is no longer written ({why}): {export} saves what is here"));
                    rows.push(("Recording", text, theme.error()));
                }
                None => rows.push(("Recording", text, theme.live())),
            }
        }
        None => rows.push(("Recorded", begun, theme.text())),
    }

    let length = cap.live_edge_us();
    let mut frames = format!(
        "{} in {} · {} data, {} remote, {} error · {} {}",
        fmt_count(cap.frames.len() as u64),
        fmt_time(length),
        fmt_count(cap.data_frames),
        fmt_count(cap.remote_frames),
        fmt_count(cap.error_frames),
        cap.key_count(),
        if cap.key_count() == 1 { "ID" } else { "IDs" }
    );
    if length > 0 {
        frames.push_str(&format!(" · {} frames/s", fmt_rate(cap.frames.len() as f64 * 1e6 / length as f64)));
    }
    rows.push(("Frames", frames, theme.text()));

    let interfaces =
        if cap.interfaces.is_empty() { "no interface named".to_string() } else { cap.interfaces.join(", ") };
    let bus = match cref.bitrate {
        Some(rate) => match cap.bus_load_percent(rate) {
            Some(load) => format!("{interfaces} · {} · load {load:.1} %", fmt_bitrate(rate)),
            None => format!("{interfaces} · {}", fmt_bitrate(rate)),
        },
        None => format!("{interfaces} · bitrate not set ({} sets it, for the bus load)", key(Action::CaptureSettings)),
    };
    rows.push(("Bus", bus, theme.text()));

    let mut timeline = format!("starts at {}", fmt_time(app.shift(slot)));
    if cref.offset_us != 0 {
        timeline.push_str(&format!(" (offset {})", fmt_offset(cref.offset_us)));
    }
    timeline.push_str(match app.slots[slot].selected {
        true => " · takes part in Stacked and Merged",
        false => " · left out of Stacked and Merged",
    });
    if app.effective_reference() == Some(slot) && app.ready_slots().len() > 1 {
        timeline.push_str(" · the reference in Compare");
    }
    rows.push(("Timeline", timeline, theme.text()));

    let mut notes = Vec::new();
    if cap.parse_error_count > 0 {
        notes.push(format!("{} malformed lines ({} lists them)", cap.parse_error_count, key(Action::CaptureInfo)));
    }
    if cap.delta_timestamps {
        notes.push("delta timestamps, converted".to_string());
    }
    if cap.reordered {
        notes.push("frames were out of order, sorted".to_string());
    }
    if cap.truncated {
        notes.push("cut off at the size limit".to_string());
    }
    if cap.interfaces.len() > 1 {
        notes.push(format!("{} splits it by interface", key(Action::CaptureSplit)));
    }
    if !notes.is_empty() {
        rows.push(("Notes", notes.join(" · "), theme.warn()));
    } else if !cap.is_growing() {
        rows.push(("Notes", "every line of the file was a frame".to_string(), theme.dim()));
    }
    rows
}

fn draw_details(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme;
    let slot = Some(app.capture_ui.cursor).filter(|&slot| slot < app.slots.len());
    let title = match slot {
        Some(slot) => format!(" {} ", app.label(slot)),
        None => " Capture ".to_string(),
    };
    let b = block(title, false, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    let buf = frame.buffer_mut();
    let Some(slot) = slot else { return };
    const LABEL: u16 = 10;
    let text_x = inner.x + 1 + LABEL;
    let text_w = inner.right().saturating_sub(text_x + 1);
    let mut y = inner.y;
    for (label, text, style) in details(app, slot) {
        if y >= inner.bottom() {
            break;
        }
        put(buf, inner.x + 1, y, LABEL, label, theme.dim());
        // What does not fit on its row goes on, as long as there are rows.
        for line in wrap(&text, text_w.max(1) as usize) {
            if y >= inner.bottom() {
                break;
            }
            put(buf, text_x, y, text_w, &line, style);
            y += 1;
        }
    }
}

fn draw_interfaces(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme;
    if area.height < 3 {
        app.layout.strips.push(Rect::default());
        return;
    }
    let focused = app.focus == Focus::Main(PANE_INTERFACES) && app.popups.is_empty();
    let b = block(" CAN interfaces ".into(), focused, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    app.layout.strips.push(inner);
    let buf = frame.buffer_mut();
    let width = inner.width.saturating_sub(4);
    let ui = &app.capture_ui;
    if ui.interfaces.is_empty() {
        let (first, style) = match &ui.problem {
            Some(problem) => (problem.as_str(), theme.error()),
            None => ("`ip link` lists no CAN interface. Plug in an adapter and it appears here.", theme.text()),
        };
        put(buf, inner.x + 2, inner.y, width, first, style);
        let second = "A virtual one to try things with: sudo ip link add dev vcan0 type vcan";
        put(buf, inner.x + 2, inner.y + 1, width, second, theme.dim());
        return;
    }
    let name_w = ui.interfaces.iter().map(|i| i.name.chars().count()).max().unwrap_or(0).clamp(5, 15) as u16;
    let height = inner.height as usize;
    // Keep the cursor row on screen.
    let scroll = if ui.iface >= height { ui.iface + 1 - height } else { 0 };
    for (row, iface) in ui.interfaces.iter().enumerate().skip(scroll).take(height) {
        let y = inner.y + (row - scroll) as u16;
        if row == ui.iface {
            let style = if focused { theme.selected() } else { theme.selected_inactive() };
            paint(buf, Rect { y, height: 1, ..inner }, style);
        }
        let x = put(buf, inner.x + 2, y, name_w, &iface.name, theme.text().add_modifier(Modifier::BOLD));
        let x = x.max(inner.x + 2 + name_w) + 2;
        // What is being recorded from it is said at the end of its row.
        let live = app.recording_of(&iface.name).map(|slot| format!("● LIVE → {}", app.label(slot)));
        let live_w = live.as_ref().map_or(0, |text| text.chars().count() as u16 + 1);
        let room = inner.right().saturating_sub(x).saturating_sub(live_w + 1);
        put(buf, x, y, room, &iface.summary(), theme.dim());
        if let Some(text) = &live
            && inner.width > live_w
        {
            put(buf, inner.right() - live_w, y, live_w, text, theme.live());
        }
    }
}
