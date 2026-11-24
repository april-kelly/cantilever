//! Rendering. Everything here reads [`App`] and draws; the only state it
//! writes back is layout information (for mouse hit-testing and paging).

pub mod bits;
pub mod capture;
pub mod compare;
pub mod dtc;
pub mod help;
pub mod inspector;
pub mod playback;
pub mod popups;
pub mod signals;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Borders};

use crate::actions::InspectorItem;
use crate::app::{App, DisplayMode, Focus, StatusKind, View};
use crate::keymap::{Action, Context};
use crate::popup::{Place, Popup, PromptKind};
use crate::theme::Theme;

/// Width of the Inspector panel on a roomy screen.
pub const INSPECTOR_WIDTH: u16 = 38;
/// Narrowest the Inspector gets before it is hidden instead.
pub const INSPECTOR_MIN_WIDTH: u16 = 30;
/// Columns the main view keeps before the Inspector may grow to its full width:
/// enough for a Monitor row with an 8-byte payload.
const MAIN_WIDTH: u16 = 68;

/// Width of the Inspector on a screen `total` columns wide.
pub fn inspector_width(total: u16) -> u16 {
    total.saturating_sub(MAIN_WIDTH).clamp(INSPECTOR_MIN_WIDTH, INSPECTOR_WIDTH)
}
/// Below this width the Inspector only shows while it has the focus.
pub const WIDE: u16 = 100;

/// Whether the view on display has the room to keep the Inspector pinned
/// beside it on a screen `width` columns wide. In Compare the capture
/// columns come first: the Inspector only stays when every capture still
/// fits beside it.
pub fn inspector_fits(app: &App, width: u16) -> bool {
    match app.view {
        View::Playback => width >= WIDE,
        View::Compare => width >= INSPECTOR_MIN_WIDTH + compare::min_width(app.ready_slots().len()),
        // The graph wants every column, and says itself what the Inspector would.
        View::Signals => false,
        // Captures and trouble codes, not messages: there is nothing for the Inspector to show.
        View::Capture | View::Dtc => false,
    }
}

/// Whether a screen `width` columns wide can show the Inspector at all,
/// beside something of the view it belongs to.
pub fn inspector_has_room(width: u16) -> bool {
    width > INSPECTOR_MIN_WIDTH + 30
}

/// Write `text` at (`x`, `y`), clipped to `width` columns and to the buffer.
/// Returns the column after the text.
pub fn put(buf: &mut Buffer, x: u16, y: u16, width: u16, text: &str, style: Style) -> u16 {
    let area = buf.area;
    if width == 0 || x >= area.right() || y >= area.bottom() || y < area.y || x < area.x {
        return x;
    }
    let width = width.min(area.right() - x);
    buf.set_stringn(x, y, text, width as usize, style).0
}

/// Write `text` right-aligned within `width` columns starting at `x`.
pub fn put_right(buf: &mut Buffer, x: u16, y: u16, width: u16, text: &str, style: Style) {
    let len = text.chars().count() as u16;
    let pad = width.saturating_sub(len);
    put(buf, x + pad, y, width - pad, text, style);
}

/// Apply a style to a whole row segment.
pub fn paint(buf: &mut Buffer, area: Rect, style: Style) {
    let area = area.intersection(buf.area);
    if !area.is_empty() {
        buf.set_style(area, style);
    }
}

/// A bordered block with a title; the border lights up when focused.
pub fn block<'a>(title: String, focused: bool, theme: &Theme) -> Block<'a> {
    Block::new()
        .borders(Borders::ALL)
        .border_type(if focused { BorderType::Thick } else { BorderType::Plain })
        .border_style(if focused { theme.border_focus() } else { theme.border() })
        .title(title)
        .title_style(if focused { theme.title() } else { theme.dim() })
}

/// Name the capture in `slot` the way every view does: a dot in its colour,
/// its label, and `LIVE` while it is being recorded. Returns the column
/// after it.
pub fn capture_label(buf: &mut Buffer, app: &App, x: u16, y: u16, width: u16, slot: usize, style: Style) -> u16 {
    let theme = app.theme;
    let end = x.saturating_add(width);
    let mut x = put(buf, x, y, width, "●", theme.fg(app.colour(slot)));
    x = put(buf, x + 1, y, end.saturating_sub(x + 1).min(16), app.label(slot), style);
    if let Some(live) = app.recording(slot) {
        let mark = if live.down { "LIVE (down)" } else { "LIVE" };
        x = put(buf, x + 1, y, end.saturating_sub(x + 1), mark, theme.live());
    }
    x
}

/// Name the captures on display at the start of the row under the tabs, the
/// way every view with such a row does: `Capture: ● brake ▾ Single`.
/// Returns the column after it.
pub fn shown_captures(buf: &mut Buffer, app: &App, area: Rect) -> u16 {
    let theme = app.theme;
    let mut x = put(buf, area.x + 1, area.y, area.width, "Capture: ", theme.dim());
    let active = app.active_slots();
    if active.is_empty() {
        x = put(buf, x, area.y, area.right().saturating_sub(x), "(none)", theme.dim());
    }
    for (i, &slot) in active.iter().enumerate() {
        if i > 0 {
            x = put(buf, x, area.y, 3, " + ", theme.dim());
        }
        let style = if slot == app.current { theme.title() } else { theme.text() };
        x = capture_label(buf, app, x, area.y, area.right().saturating_sub(x), slot, style);
    }
    let ready = app.ready_slots().len();
    if ready > 1 || app.playback.mode != DisplayMode::Single {
        x = put(buf, x + 1, area.y, 16, &format!("▾ {}", app.playback.mode.name()), theme.dim());
    }
    x
}

/// A rectangle of at most `w` x `h` centred in `area`.
pub fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

/// Draw the whole screen.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    app.layout = crate::app::Layout { screen: area, ..Default::default() };
    if area.width < 40 || area.height < 10 {
        let msg = "cantilever needs at least 40x10";
        put(frame.buffer_mut(), area.x, area.y, area.width, msg, app.theme.warn());
        return;
    }
    let [tabs, body, status] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(area);
    draw_tabs(frame, app, tabs);

    // Shown when asked for and there is room, and whenever it has the focus.
    let (main, side) = if app.inspector_shown() && inspector_has_room(body.width) {
        let width = match app.view {
            View::Playback | View::Signals | View::Capture | View::Dtc => inspector_width(body.width),
            // The comparison table takes what it needs first.
            View::Compare => body
                .width
                .saturating_sub(compare::min_width(app.ready_slots().len()))
                .clamp(INSPECTOR_MIN_WIDTH, INSPECTOR_WIDTH),
        };
        let [m, s] = Layout::horizontal([Constraint::Min(0), Constraint::Length(width)]).areas(body);
        (m, Some(s))
    } else {
        (body, None)
    };
    match app.view {
        View::Capture => capture::draw(frame, app, main),
        View::Playback => playback::draw(frame, app, main),
        View::Compare => compare::draw(frame, app, main),
        View::Signals => signals::draw(frame, app, main),
        View::Dtc => dtc::draw(frame, app, main),
    }
    if let Some(side) = side {
        app.layout.inspector = side;
        inspector::draw(frame, app, side);
    }
    draw_status(frame, app, status);
    popups::draw(frame, app, area);
}

fn draw_tabs(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme;
    let buf = frame.buffer_mut();
    let mut x = put(buf, area.x, area.y, area.width, " cantilever ", theme.title());
    for (view, label) in [
        (View::Capture, " 0 Capture "),
        (View::Playback, " 1 Playback "),
        (View::Compare, " 2 Compare "),
        (View::Signals, " 3 Signals "),
        (View::Dtc, " 4 DTC "),
    ] {
        let style = if app.view == view { theme.selected().patch(theme.accent()) } else { theme.dim() };
        let start = x;
        x = put(buf, x, area.y, area.right().saturating_sub(x), label, style);
        app.layout.tabs.push((Rect { x: start, y: area.y, width: x - start, height: 1 }, view));
        x = put(buf, x, area.y, 1, " ", theme.text());
    }
    // Right side: project name, protocol, undo depth.
    let name = match &app.project_path {
        Some(p) => p.file_name().map(|n| n.to_string_lossy().replace(".cantilever.toml", "")).unwrap_or_default(),
        None => "untitled".to_string(),
    };
    let star = if app.dirty { "*" } else { "" };
    let protocol = if app.is_j1939() { "  J1939" } else { "" };
    let marked = if app.marked.is_empty() { String::new() } else { format!("{} marked  ", app.marked.len()) };
    // As much of it as there is room for beside the tabs: in full, without
    // the word, or with the name cut short. That it is unsaved stays in sight.
    let room = area.right().saturating_sub(x + 1) as usize;
    let fits = |text: &str| text.chars().count() <= room;
    let full = format!("{marked}project: {name}{star}{protocol}");
    let bare = format!("{marked}{name}{star}{protocol}");
    let right = if fits(&full) {
        full
    } else if fits(&bare) {
        bare
    } else {
        let keep = room.saturating_sub(bare.chars().count() - name.chars().count() + 1);
        let cut: String = name.chars().take(keep).collect();
        if keep >= 3 { format!("{marked}{cut}…{star}{protocol}") } else { String::new() }
    };
    let w = if right.is_empty() { 0 } else { right.chars().count() as u16 + 1 };
    if w > 0 {
        put(buf, area.right() - w, area.y, w, &right, theme.dim());
    }
    // Whatever is on display: that something is being recorded is said on every screen.
    let recording: Vec<String> = app
        .live_slots()
        .into_iter()
        .filter_map(|slot| app.recording(slot))
        .map(|live| if live.down { format!("{} (down)", live.iface) } else { live.iface.clone() })
        .collect();
    if !recording.is_empty() {
        let text = format!("● LIVE {}", recording.join(" "));
        let lw = text.chars().count() as u16 + 2;
        if area.width > x - area.x + w + lw {
            put(buf, area.right() - w - lw, area.y, lw, &text, theme.live());
        }
    }
}

/// `key label` pairs for the hint line, using the current key bindings.
fn hints(app: &App, ctx: Context, items: &[(Action, &str)]) -> Vec<(String, String)> {
    items.iter().filter_map(|(a, label)| app.keymap.hint(ctx, *a).map(|k| (k, label.to_string()))).collect()
}

fn draw_status(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme;
    // The command line takes over the status row while it is open.
    if let Some(Popup::Prompt(p)) = app.popups.last()
        && p.place == Place::Bottom
    {
        let buf = frame.buffer_mut();
        let x = put(buf, area.x, area.y, 1, ":", theme.accent());
        let input_width = (area.width / 2).max(20).min(area.width - 1);
        let cursor = p.input.render(buf, Rect { x, y: area.y, width: input_width, height: 1 }, theme.text());
        let rest_x = x + input_width + 1;
        if rest_x < area.right() {
            let text = match &p.error {
                Some(e) => e.clone(),
                None => p.completions.join("  "),
            };
            let style = if p.error.is_some() { theme.error() } else { theme.dim() };
            put(buf, rest_x, area.y, area.right() - rest_x, &text, style);
        }
        frame.set_cursor_position(cursor);
        return;
    }
    let buf = frame.buffer_mut();
    if let Some(Popup::Prompt(p)) = app.popups.last()
        && p.kind == PromptKind::Filter
    {
        // While the filter is typed: its problem, or a reminder of the syntax.
        let (text, style) = match &p.error {
            Some(e) => (format!("filter: {e}"), theme.error()),
            None => (
                "Enter apply · Esc cancel · e.g. id:0x100-0x1FF tag:brake changing rate>10 data[1]&0x80 (? lists all)"
                    .to_string(),
                theme.dim(),
            ),
        };
        put(buf, area.x + 1, area.y, area.width.saturating_sub(1), &text, style);
        return;
    }
    if let Some(status) = &app.status {
        let style = match status.kind {
            StatusKind::Info => theme.ok(),
            StatusKind::Warn => theme.warn(),
            StatusKind::Error => theme.error(),
        };
        put(buf, area.x + 1, area.y, area.width.saturating_sub(1), &status.text, style);
        return;
    }
    let ctx = app.context();
    use Action::*;
    let items: Vec<(String, String)> = if app.focus == Focus::Inspector {
        // What the keys do depends on what the cursor is on.
        let pairs: &[(&str, &str)] = match app.inspector_item() {
            Some(InspectorItem::Name) => &[
                ("↑↓", "select"),
                ("Enter", "name the message"),
                ("x", "clear the name"),
                ("t", "tag"),
                ("d", "describe"),
                ("Esc", "back"),
            ],
            Some(InspectorItem::Tags) => &[
                ("↑↓", "select"),
                ("Enter", "choose tags"),
                ("x", "remove them"),
                ("d", "describe"),
                ("n", "name"),
                ("Esc", "back"),
            ],
            Some(InspectorItem::Description) => &[
                ("↑↓", "select"),
                ("Enter", "edit the description"),
                ("x", "remove it"),
                ("t", "tag"),
                ("n", "name"),
                ("Esc", "back"),
            ],
            Some(InspectorItem::Note(_)) => {
                &[("↑↓", "select"), ("Enter", "edit the note"), ("x", "delete"), ("Esc", "back")]
            }
            Some(InspectorItem::Signal(_)) | None => &[
                ("↑↓", "select"),
                ("Enter", "edit"),
                ("d", "describe"),
                ("t", "tag"),
                ("e", "export on/off"),
                ("x", "delete"),
                ("Esc", "back"),
            ],
        };
        pairs.iter().map(|(key, label)| (key.to_string(), label.to_string())).collect()
    } else if app.view == View::Compare && app.compare.detail.is_some() {
        vec![
            ("←→↑↓".into(), "bit".into()),
            ("v/V".into(), "select".into()),
            ("o".into(), "byte order".into()),
            ("S".into(), "signal".into()),
            ("d".into(), "note".into()),
            ("Esc".into(), "back".into()),
        ]
    } else {
        match app.view {
            // On an interface: capture from it, or end the capture that is being recorded from it.
            View::Capture if app.on_interfaces() => {
                let recorded = app.interface_under_cursor().is_some_and(|i| app.recording_of(&i.name).is_some());
                hints(
                    app,
                    ctx,
                    &[
                        (Activate, if recorded { "stop capturing it" } else { "capture from it" }),
                        (FocusNext, "captures"),
                        (Open, "open files"),
                        (ViewPlayback, "playback"),
                        (Help, "help"),
                    ],
                )
            }
            View::Capture => hints(
                app,
                ctx,
                &[
                    (Open, "open"),
                    (Live, if app.live_slots().is_empty() { "capture live" } else { "stop capturing" }),
                    (Activate, "show"),
                    (FocusNext, "interfaces"),
                    (CaptureToggle, "in/out"),
                    (CaptureSettings, "settings"),
                    (CaptureRemove, "remove"),
                    (Help, "help"),
                    (CaptureReload, "reload"),
                    (CaptureExport, "write log"),
                ],
            ),
            // While something is being recorded: how to look back, catch up and stop.
            View::Playback if app.engine.has_live_source() => hints(
                app,
                ctx,
                &[
                    (TogglePlay, "pause/play"),
                    (SeekBack, "look back"),
                    (SeekEnd, "back to live"),
                    (Live, "stop capturing"),
                    (ToggleTrace, "trace"),
                    (Tag, "tag"),
                    (Rename, "name"),
                    (BitInspector, "bits"),
                    (Filter, "filter"),
                    (Help, "help"),
                ],
            ),
            View::Playback => hints(
                app,
                ctx,
                &[
                    (TogglePlay, "play/pause"),
                    (SpeedUp, "faster"),
                    (SeekFwd, "seek"),
                    (StepFwd, "step"),
                    (ToggleTrace, "trace"),
                    (Tag, "tag"),
                    (Rename, "name"),
                    (Describe, "describe"),
                    (BitInspector, "bits"),
                    (Filter, "filter"),
                    (Help, "help"),
                ],
            ),
            View::Compare => hints(
                app,
                ctx,
                &[
                    (Activate, "diff"),
                    (CyclePreset, "preset"),
                    (CycleSort, "sort"),
                    (SetReference, "reference"),
                    (JumpToPlayback, "playback"),
                    (CopyCsv, "copy CSV"),
                    (Tag, "tag"),
                    (Filter, "filter"),
                    (Help, "help"),
                ],
            ),
            View::Dtc => hints(
                app,
                ctx,
                &[
                    (Activate, "edit"),
                    (Rename, "name the SPN"),
                    (Describe, "describe"),
                    (DtcAdd, "add"),
                    (DtcDelete, "delete"),
                    (StepKeyFwd, "next change"),
                    (DtcImport, "import"),
                    (DtcExport, "export"),
                    (Filter, "find"),
                    (TogglePlay, "play"),
                    (Help, "help"),
                ],
            ),
            View::Signals => hints(
                app,
                ctx,
                &[
                    (SignalAdd, "add"),
                    (SignalDelete, "delete"),
                    (SignalWiden, "wider"),
                    (SignalRight, "move"),
                    (SignalOrder, "byte order"),
                    (SignalType, "type"),
                    (SignalScale, "scale"),
                    (SignalUnit, "unit"),
                    (GraphType, "graph"),
                    (TogglePlay, "play"),
                    (Help, "help"),
                ],
            ),
        }
    };
    let mut x = area.x + 1;
    for (key, label) in items {
        if x + (key.chars().count() + label.chars().count()) as u16 + 3 > area.right() {
            break;
        }
        x = put(buf, x, area.y, area.right() - x, &key, theme.key());
        x = put(buf, x + 1, area.y, area.right().saturating_sub(x + 1), &label, theme.dim());
        x += 2;
    }
}

/// Draw the header row shared by both views: what is shown and the filter.
/// Returns the screen position of the text cursor when the filter is being edited.
pub fn draw_filter(frame: &mut Frame, app: &App, x: u16, y: u16, width: u16) {
    let theme = app.theme;
    if width < 10 {
        return;
    }
    let editing = match app.popups.last() {
        Some(Popup::Prompt(p)) if p.kind == PromptKind::Filter => Some(p),
        _ => None,
    };
    let buf = frame.buffer_mut();
    let label_end = put(buf, x, y, width, "filter: ", if editing.is_some() { theme.accent() } else { theme.dim() });
    let room = (x + width).saturating_sub(label_end);
    match editing {
        Some(p) => {
            // Errors are shown on the status line, which has the room for them.
            let style = if p.error.is_some() { theme.selected().patch(theme.error()) } else { theme.selected() };
            let cursor = p.input.render(buf, Rect { x: label_end, y, width: room.min(60), height: 1 }, style);
            frame.set_cursor_position(cursor);
        }
        None => {
            let text = if app.filter.is_all() { "(none)" } else { app.filter.source() };
            let style = if app.filter.is_all() { theme.dim() } else { theme.accent() };
            put(buf, label_end, y, room, text, style);
        }
    }
}

/// Unicode block characters from empty to full, for small bar charts.
pub const BARS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

/// A one-line bar chart of `values` scaled to their maximum.
pub fn sparkline(values: &[f64], min: f64, max: f64) -> String {
    let span = max - min;
    values
        .iter()
        .map(|v| {
            if !v.is_finite() {
                " "
            } else if span <= 0.0 {
                BARS[4]
            } else {
                BARS[1 + (((v - min) / span) * 7.0).round().clamp(0.0, 7.0) as usize]
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_clips_and_reports_position() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 2));
        assert_eq!(put(&mut buf, 0, 0, 4, "abcdef", Style::new()), 4);
        assert_eq!(buf[(3, 0)].symbol(), "d");
        assert_eq!(buf[(4, 0)].symbol(), " ");
        // Outside the buffer: nothing happens, nothing panics.
        assert_eq!(put(&mut buf, 20, 0, 4, "x", Style::new()), 20);
        assert_eq!(put(&mut buf, 0, 9, 4, "x", Style::new()), 0);
        assert_eq!(put(&mut buf, 8, 1, 10, "wxyz", Style::new()), 10);
        put_right(&mut buf, 0, 1, 6, "42", Style::new());
        assert_eq!(buf[(4, 1)].symbol(), "4");
        assert_eq!(buf[(5, 1)].symbol(), "2");
        put_right(&mut buf, 0, 1, 2, "12345", Style::new());
    }

    #[test]
    fn centred_rectangles_fit() {
        let area = Rect::new(0, 0, 80, 24);
        assert_eq!(centered(area, 40, 10), Rect::new(20, 7, 40, 10));
        assert_eq!(centered(area, 200, 100), area);
    }

    #[test]
    fn sparklines() {
        assert_eq!(sparkline(&[0.0, 5.0, 10.0], 0.0, 10.0), "▁▅█");
        assert_eq!(sparkline(&[3.0, 3.0], 3.0, 3.0), "▄▄");
        assert_eq!(sparkline(&[f64::NAN, 1.0], 0.0, 1.0), " █");
        assert_eq!(sparkline(&[], 0.0, 1.0), "");
    }
}
