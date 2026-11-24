//! The Playback view: Monitor / Trace strips and the transport bar.

use std::collections::BTreeSet;

use cantilever_core::Capture;
use cantilever_core::frame::{FrameKind, MessageKey, flags};
use cantilever_core::j1939::{self, J1939Id, TpRole};
use cantilever_core::playback::PlayState;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Widget;

use super::{block, draw_filter, paint, put, put_right, shown_captures};
use crate::app::{App, DisplayMode, Focus, SlotState};
use crate::keymap::{Action, Context};
use crate::rows::{MonRow, RowKind, TraceRow, byte_ages, decode_summary};
use crate::util::{fmt_count, fmt_period, fmt_rate, fmt_secs, fmt_time};

impl App {
    /// Name to show for a message and whether it is only a hint (a PGN name
    /// rather than a user annotation).
    pub fn display_name(&self, key: MessageKey) -> (String, bool) {
        if let Some(n) = self.project.name(key) {
            return (n.to_string(), false);
        }
        if self.is_j1939()
            && let Some(pgn) = j1939::pgn_of(key)
        {
            if let Some(n) = self.names.as_ref().and_then(|t| t.pgn_name(pgn)) {
                return (n.to_string(), true);
            }
            if let Some(n) = j1939::protocol_pgn_name(pgn) {
                return (n.to_string(), true);
            }
        }
        (String::new(), true)
    }
}

/// Narrowest the Tags column of the Monitor is shown at.
const TAGS_MIN: u16 = 12;
/// How wide it gets when nothing else wants the room, whatever the tags are.
const TAGS_ROOMY: u16 = 24;
/// Widest it grows for rows that carry many tags.
const TAGS_MAX: u16 = 40;
/// Columns of decoded values beside which the Tags column can be roomy too.
const DECODED_PLENTY: u16 = 40;

/// Columns the tags of a row take when all of them are drawn.
pub fn tags_width(tags: &BTreeSet<String>) -> u16 {
    let chars: usize = tags.iter().map(|t| t.chars().count()).sum();
    (chars + tags.len().saturating_sub(1)).min(u16::MAX as usize) as u16
}

/// Draw tag chips in their colours; overflow is shown as `+n`.
pub fn draw_tags(buf: &mut Buffer, app: &App, x: u16, y: u16, width: u16, tags: &BTreeSet<String>) {
    let mut cx = x;
    let end = x + width;
    for (i, tag) in tags.iter().enumerate() {
        let len = tag.chars().count() as u16;
        let rest = tags.len() - i;
        // Keep room for the overflow marker unless this is the last tag.
        let reserve = if rest > 1 { 3 } else { 0 };
        if cx + len + reserve > end {
            put(buf, cx, y, end.saturating_sub(cx), &format!("+{rest}"), app.theme.dim());
            return;
        }
        let colour = app.project.tag(tag).map(|t| t.colour).unwrap_or_default();
        cx = put(buf, cx, y, end - cx, tag, app.theme.fg(colour)) + 1;
    }
}

/// Most strips shown at once in Stacked mode; further strips scroll.
pub const MAX_STRIPS: usize = 4;

/// Text for the classes set in a SocketCAN error frame.
fn error_classes(class: u32) -> String {
    let names = [
        (0x001, "TX timeout"),
        (0x002, "lost arbitration"),
        (0x004, "controller problem"),
        (0x008, "protocol violation"),
        (0x010, "transceiver"),
        (0x020, "no ACK"),
        (0x040, "bus off"),
        (0x080, "bus error"),
        (0x100, "restarted"),
        (0x200, "error counters"),
    ];
    let parts: Vec<&str> = names.iter().filter(|(bit, _)| class & bit != 0).map(|(_, n)| *n).collect();
    if parts.is_empty() { format!("error class 0x{class:X}") } else { parts.join(", ") }
}

/// Column positions of the Monitor and Trace tables.
struct Cols {
    time: Option<(u16, u16)>,
    delta: Option<(u16, u16)>,
    cap: Option<(u16, u16)>,
    iface: Option<(u16, u16)>,
    id: (u16, u16),
    j1939: Option<u16>,
    name: (u16, u16),
    tags: Option<(u16, u16)>,
    count: Option<(u16, u16)>,
    hz: Option<(u16, u16)>,
    dlc: (u16, u16),
    data: (u16, u16),
    decoded: Option<(u16, u16)>,
}

struct ColSpec {
    trace: bool,
    merged: bool,
    wide_id: bool,
    fd: bool,
    j1939: bool,
    /// Desired width of the data column.
    data: u16,
    /// Width of the longest timestamp (Trace only).
    time: u16,
    /// Some row has signals to decode.
    decodes: bool,
    /// Columns the longest set of tags among the rows would take (Monitor only).
    tags: u16,
    /// The interface column carries information (several interfaces, or
    /// transmitted frames); otherwise it is the first thing to go when
    /// payloads would not fit.
    need_iface: bool,
}

impl Cols {
    fn new(area: Rect, s: &ColSpec) -> Cols {
        let cols = Self::layout(area, s, true);
        if s.trace && !s.need_iface && cols.data.1 < s.data {
            return Self::layout(area, s, false);
        }
        cols
    }

    fn layout(area: Rect, s: &ColSpec, with_iface: bool) -> Cols {
        let mut x = area.x + 2;
        let end = area.right();
        let take = |w: u16, x: &mut u16| -> (u16, u16) {
            let start = *x;
            let w = w.min(end.saturating_sub(start));
            *x = (start + w + 1).min(end);
            (start, w)
        };
        let (mut time, mut delta, mut iface) = (None, None, None);
        if s.trace {
            time = Some(take(s.time.clamp(8, 16), &mut x));
            delta = Some(take(9, &mut x));
        }
        let cap = s.merged.then(|| take(8, &mut x));
        if s.trace && with_iface {
            iface = Some(take(5, &mut x));
        }
        let id = take(if s.wide_id { 8 } else { 3 } + if s.fd { 3 } else { 0 }, &mut x);
        let j1939 = s.j1939.then(|| take(13, &mut x).0);
        // Fixed numeric columns sit between tags and data.
        let numeric = if s.trace { 4 } else { 7 + 1 + 6 + 1 + 3 + 1 };
        let mut avail = end.saturating_sub(x).saturating_sub(numeric);
        // The payload is what a trace is read for: the name column shrinks
        // further there before bytes are cut off.
        let name_min = if s.trace { 6 } else { 10 };
        let data_w = s.data.min(avail.saturating_sub(name_min + 1));
        avail = avail.saturating_sub(data_w + 1);
        // Name always; then decoded values (when there are signals) before tags.
        let decoded_min = if s.decodes { 13 } else { u16::MAX / 2 };
        let tags_fit = |avail: u16, rest: u16| !s.trace && avail >= rest + 1 + TAGS_MIN;
        let (name_w, tags_w, decoded_w);
        if avail >= 20 + 1 + decoded_min && tags_fit(avail, 20 + 1 + decoded_min) {
            // The tags get the room the longest set of them asks for, up to
            // half of what they share with the decoded values, which get the
            // rest. Where that rest is plenty, the tags are a roomy column
            // whatever they are.
            name_w = 20;
            let shared = avail - 20 - 1 - 1;
            let most = (shared / 2).max(TAGS_MIN);
            let plenty = shared >= TAGS_ROOMY + DECODED_PLENTY;
            tags_w = s.tags.clamp(if plenty { TAGS_ROOMY } else { TAGS_MIN }, TAGS_MAX).min(most);
            decoded_w = shared - tags_w;
        } else if avail >= 12 + 1 + decoded_min {
            name_w = (avail - 1 - decoded_min).min(20);
            tags_w = 0;
            decoded_w = avail - name_w - 1;
        } else if tags_fit(avail, 10) {
            // Nothing is decoded, so nothing else wants the room: the name is
            // brought to 20 columns, then the tags to what the longest set of
            // them takes, then the name to its full width, and what is still
            // left makes the tags a roomy column whatever they are.
            let mut spare = avail - 10 - 1 - TAGS_MIN;
            let mut grow = |width: &mut u16, to: u16| {
                let by = spare.min(to.saturating_sub(*width));
                *width += by;
                spare -= by;
            };
            let (mut name, mut tags) = (10, TAGS_MIN);
            grow(&mut name, 20);
            grow(&mut tags, s.tags.min(TAGS_MAX));
            grow(&mut name, 26);
            grow(&mut tags, TAGS_ROOMY);
            (name_w, tags_w, decoded_w) = (name, tags, 0);
        } else {
            (name_w, tags_w, decoded_w) = (avail, 0, 0);
        }
        let name_w = name_w.min(26);
        let name = take(name_w, &mut x);
        let tags = (tags_w > 0).then(|| take(tags_w, &mut x));
        let (mut count, mut hz) = (None, None);
        if !s.trace {
            count = Some(take(7, &mut x));
            hz = Some(take(6, &mut x));
        }
        let dlc = take(3, &mut x);
        let data = take(data_w, &mut x);
        let decoded = (decoded_w >= 8).then(|| take(decoded_w, &mut x));
        Cols { time, delta, cap, iface, id, j1939, name, tags, count, hz, dlc, data, decoded }
    }

    fn header(&self, buf: &mut Buffer, y: u16, style: Style) {
        let mut h = |col: Option<(u16, u16)>, text: &str, right: bool| {
            if let Some((x, w)) = col {
                if right {
                    put_right(buf, x, y, w, text, style)
                } else {
                    put(buf, x, y, w, text, style);
                }
            }
        };
        h(self.time, "Time", false);
        h(self.delta, "Δ same ID", false);
        h(self.cap, "Capture", false);
        h(self.iface, "Iface", false);
        h(Some(self.id), "ID", false);
        h(self.j1939.map(|x| (x, 13)), "PGN   SA DA P", false);
        h(Some(self.name), "Name", false);
        h(self.tags, "Tags", false);
        h(self.count, "Count", true);
        h(self.hz, "Hz", true);
        h(Some(self.dlc), "DLC", true);
        h(Some(self.data), "Data", false);
        h(self.decoded, "Decoded", false);
    }
}

fn id_text(key: MessageKey) -> String {
    format!("{}{}", key.id_hex(), if key.fd { " FD" } else { "" })
}

fn j1939_text(key: MessageKey) -> String {
    if !key.extended {
        return String::new();
    }
    let id = J1939Id::from_can_id(key.id);
    let da = id.da.map_or("--".to_string(), |d| format!("{d:02X}"));
    format!("{:05X} {:02X} {} {}", id.pgn, id.sa, da, id.priority)
}

/// Width the data column would like for payloads of `len` bytes.
fn data_width(len: usize, binary: bool) -> u16 {
    let len = len.max(1);
    (if binary { len * 9 - 1 } else { len * 3 - 1 }) as u16
}

/// Draw payload bytes with a style per byte; `…` marks bytes that did not fit.
fn draw_data(buf: &mut Buffer, x: u16, y: u16, width: u16, data: &[u8], binary: bool, style: impl Fn(usize) -> Style) {
    let step: u16 = if binary { 9 } else { 3 };
    // How many whole bytes fit; when not all do, the last cell becomes the ellipsis.
    let fit = ((width + 1) / step) as usize;
    let shown = if data.len() > fit { fit.saturating_sub(1) } else { data.len() };
    for (i, b) in data.iter().take(shown).enumerate() {
        let text = if binary { format!("{b:08b}") } else { format!("{b:02X}") };
        put(buf, x + i as u16 * step, y, step - 1, &text, style(i));
    }
    if shown < data.len() && width > 0 {
        put(buf, x + shown as u16 * step, y, 1, "…", Style::new());
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme;
    let strips = app.strips();
    let loading: Vec<usize> =
        (0..app.slots.len()).filter(|&i| matches!(app.slots[i].state, SlotState::Loading(_))).collect();
    let extents =
        if strips.iter().map(Vec::len).sum::<usize>() > 1 { app.active_slots().len().min(4) as u16 } else { 0 };
    let [header, loading_area, body, transport] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(loading.len().min(3) as u16),
        Constraint::Min(3),
        Constraint::Length(3 + extents),
    ])
    .areas(area);

    draw_header(frame, app, header);
    for (i, &slot) in loading.iter().take(3).enumerate() {
        draw_loading(frame.buffer_mut(), app, slot, Rect { y: loading_area.y + i as u16, height: 1, ..loading_area });
    }

    if strips.is_empty() {
        let b = block(" Messages ".into(), true, &theme);
        let inner = b.inner(body);
        b.render(body, frame.buffer_mut());
        let buf = frame.buffer_mut();
        let mut y = inner.y + 1;
        if app.slots.is_empty() {
            // The keys as they are bound, should the config file have moved them.
            let key = |action| app.keymap.hint(Context::Playback, action).unwrap_or_default();
            let lines = [
                ("No capture open.".to_string(), theme.title()),
                (String::new(), theme.text()),
                (
                    format!("{}  open a candump log (also .gz / .zst), a project or a .dbc", key(Action::Open)),
                    theme.text(),
                ),
                (format!("{}  capture live from a CAN interface", key(Action::Live)), theme.text()),
                (
                    format!(
                        "{}  the Capture view: the captures and the CAN interfaces there are",
                        key(Action::ViewCapture)
                    ),
                    theme.text(),
                ),
                (":project <file>  open a saved project".to_string(), theme.text()),
                (format!("{}  all keys, by subject and to search", key(Action::Help)), theme.text()),
            ];
            // As many of them as the block has rows for.
            for ((text, style), y) in lines.iter().zip(y..inner.bottom()) {
                put(buf, inner.x + 2, y, inner.width.saturating_sub(2), text, *style);
            }
        } else {
            for (i, slot) in app.slots.iter().enumerate().take(inner.height.saturating_sub(1) as usize) {
                let (text, style) = match &slot.state {
                    SlotState::Loading(_) => (format!("{}: loading…", app.label(i)), theme.dim()),
                    SlotState::Failed { missing: true, .. } => {
                        (format!("{}: file not found — C then R to relocate", app.label(i)), theme.warn())
                    }
                    SlotState::Failed { error, .. } => (format!("{}: {error}", app.label(i)), theme.error()),
                    SlotState::Ready(_) => (format!("{}: ready", app.label(i)), theme.ok()),
                };
                put(buf, inner.x + 2, y, inner.width.saturating_sub(2), &text, style);
                y += 1;
            }
        }
    } else {
        // At most MAX_STRIPS strips are on screen; the window follows the focus.
        let total = strips.len();
        let shown = total.min(MAX_STRIPS);
        let focus = app.focus_strip().min(total - 1);
        let mut first = app.playback.strip_offset.min(total - shown);
        if focus < first {
            first = focus;
        } else if focus >= first + shown {
            first = focus + 1 - shown;
        }
        app.playback.strip_offset = first;
        let n = shown as u32;
        let areas = Layout::vertical((0..n).map(|_| Constraint::Ratio(1, n))).split(body);
        for (i, slots) in strips.iter().enumerate() {
            if i < first || i >= first + shown {
                // Off screen: keep the index space of the layout intact.
                app.layout.strips.push(Rect::default());
            } else if app.playback.trace {
                draw_trace(frame, app, areas[i - first], i, slots);
            } else {
                draw_monitor(frame, app, areas[i - first], i, slots);
            }
        }
        if total > shown {
            let note = format!(" strips {}-{} of {total} (Tab) ", first + 1, first + shown);
            let w = note.chars().count() as u16;
            put(frame.buffer_mut(), body.right().saturating_sub(w + 2), body.bottom() - 1, w, &note, theme.accent());
        }
    }
    draw_transport(frame, app, transport, extents);
}

fn draw_loading(buf: &mut Buffer, app: &App, slot: usize, area: Rect) {
    let SlotState::Loading(progress) = &app.slots[slot].state else { return };
    let theme = app.theme;
    let fraction = progress.fraction();
    let frames = progress.frames.load(std::sync::atomic::Ordering::Relaxed);
    let label = format!(" Loading {} ", app.label(slot));
    let x = put(buf, area.x, area.y, area.width, &label, theme.accent());
    let tail = format!(" {:3.0}%  {} frames", fraction * 100.0, fmt_count(frames));
    let bar_w = area.right().saturating_sub(x).saturating_sub(tail.chars().count() as u16).min(40);
    let filled = (bar_w as f64 * fraction).round() as u16;
    let bar: String = (0..bar_w).map(|i| if i < filled { '█' } else { '░' }).collect();
    let x = put(buf, x, area.y, bar_w, &bar, theme.accent());
    put(buf, x, area.y, area.right().saturating_sub(x), &tail, theme.dim());
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let theme = app.theme;
    let buf = frame.buffer_mut();
    let mut x = shown_captures(buf, app, area);
    if let Some(cap) = app.capture(app.current)
        && cap.interfaces.len() > 1
    {
        let text = format!("iface: {}", cap.interfaces.join(","));
        x = put(buf, x + 2, area.y, area.right().saturating_sub(x + 2).min(24), &text, theme.dim());
    }
    let mut notes: Vec<String> = Vec::new();
    if !app.playback.trace {
        notes.push(format!("sort: {}{}", app.playback.sort.name(), if app.playback.reverse { " ↑" } else { "" }));
    }
    if app.playback.hide_static {
        notes.push("static hidden".into());
    }
    if app.playback.group_pgn {
        notes.push("by PGN".into());
    }
    if !app.playback.align_marks.is_empty() {
        notes.push(format!("{} align mark", app.playback.align_marks.len()));
    }
    // While the filter is being typed it gets the whole row (errors need the space).
    let editing =
        matches!(app.popups.last(), Some(crate::popup::Popup::Prompt(p)) if p.kind == crate::popup::PromptKind::Filter);
    let notes = if editing { String::new() } else { notes.join(" · ") };
    let notes_w = notes.chars().count() as u16 + 1;
    let filter_x = x + 3;
    let filter_w = area.right().saturating_sub(filter_x).saturating_sub(notes_w + 1);
    draw_filter(frame, app, filter_x, area.y, filter_w);
    if area.width > notes_w {
        put(frame.buffer_mut(), area.right() - notes_w, area.y, notes_w, &notes, theme.dim());
    }
}

fn strip_title(app: &App, slots: &[usize], what: &str) -> String {
    let labels: Vec<&str> = slots.iter().map(|&s| app.label(s)).collect();
    if app.playback.mode == DisplayMode::Single && app.ready_slots().len() <= 1 {
        format!(" {what} ")
    } else {
        format!(" {what} · {} ", labels.join(" + "))
    }
}

fn draw_monitor(frame: &mut Frame, app: &mut App, area: Rect, strip: usize, slots: &[usize]) {
    let theme = app.theme;
    let focused = app.focus == Focus::Main(strip) && app.popups.is_empty();
    let rows = app.monitor_rows(slots);
    let cursor = app.monitor_cursor(&rows);
    let total: usize = slots.iter().filter_map(|&s| app.capture(s)).map(|c| c.key_count()).sum();
    let shown = rows.iter().filter(|r| matches!(r.kind, RowKind::Message { .. })).count();
    let mut title = strip_title(app, slots, "Messages (live state)");
    if shown != total || app.playback.group_pgn {
        title = format!("{}· {shown}/{total} ", title);
    }
    let b = block(title, focused, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    if inner.height < 2 || inner.width < 20 {
        app.layout.strips.push(Rect::default());
        return;
    }
    let body = Rect { y: inner.y + 1, height: inner.height - 1, ..inner };
    app.layout.strips.push(body);

    // Keep the cursor row on screen.
    let height = body.height as usize;
    let mut scroll = app.playback.scroll.get(strip).copied().unwrap_or(0).min(rows.len().saturating_sub(height));
    if let Some(c) = cursor {
        if c < scroll {
            scroll = c;
        } else if c >= scroll + height {
            scroll = c + 1 - height;
        }
    }
    if let Some(s) = app.playback.scroll.get_mut(strip) {
        *s = scroll;
    }

    let max_len = rows
        .iter()
        .filter_map(|r| app.capture(r.slot).and_then(|c| c.stats(r.key)).map(|s| s.max_len as usize))
        .max()
        .unwrap_or(8);
    let spec = ColSpec {
        trace: false,
        merged: slots.len() > 1,
        wide_id: rows.iter().any(|r| r.key.extended),
        fd: rows.iter().any(|r| r.key.fd),
        j1939: app.playback.j1939_columns,
        data: data_width(max_len.min(if app.playback.binary { 8 } else { 16 }), app.playback.binary),
        time: 0,
        decodes: rows.iter().any(|r| app.project.annotation(r.key).is_some_and(|m| !m.signals.is_empty())),
        tags: rows.iter().filter_map(|r| app.project.annotation(r.key)).map(|m| tags_width(&m.tags)).max().unwrap_or(0),
        need_iface: false,
    };
    let cols = Cols::new(inner, &spec);
    let buf = frame.buffer_mut();
    cols.header(buf, inner.y, theme.header());
    if rows.is_empty() {
        let silent = slots.iter().find(|&&s| app.is_recording(s) && total == 0).and_then(|&s| app.recording(s));
        let msg = match silent {
            Some(live) => format!("Listening on {}: nothing heard yet. (Is the bitrate that of the bus?)", live.iface),
            None if app.filter.is_all() && !app.playback.hide_static => "No messages.".to_string(),
            None => "No messages match the filter.".to_string(),
        };
        put(buf, body.x + 2, body.y, body.width.saturating_sub(2), &msg, theme.dim());
        return;
    }
    let window = app.fade_window_us();
    for (line, row) in rows.iter().enumerate().skip(scroll).take(height) {
        let y = body.y + (line - scroll) as u16;
        let selected = cursor == Some(line);
        if selected {
            paint(
                buf,
                Rect { y, height: 1, ..body },
                if focused { theme.selected() } else { theme.selected_inactive() },
            );
        }
        draw_monitor_row(buf, app, &cols, y, row, slots.len() > 1, window);
    }
    // Scroll position hint on the right border.
    if rows.len() > height && area.height > 2 {
        let pos = (scroll as f64 / (rows.len() - height) as f64 * (height.saturating_sub(1)) as f64).round() as u16;
        put(buf, area.right() - 1, body.y + pos, 1, "┃", theme.border_focus());
    }
}

fn draw_monitor_row(buf: &mut Buffer, app: &App, cols: &Cols, y: u16, row: &MonRow, merged: bool, window: u64) {
    let theme = app.theme;
    let Some(cap) = app.capture(row.slot) else { return };
    let seen = row.live.count > 0;
    let base = if seen { theme.text() } else { theme.dim() };

    if let RowKind::Group { pgn, members, folded } = row.kind {
        let x0 = cols.time.or(cols.cap).map_or(cols.id.0, |c| c.0) - 2;
        put(buf, x0, y, 2, if folded { "▸" } else { "▾" }, theme.accent());
        put(buf, cols.id.0, y, cols.id.1, &format!("PGN{pgn:>5X}"), theme.accent().add_modifier(Modifier::BOLD));
        let name = app
            .names
            .as_ref()
            .and_then(|t| t.pgn_name(pgn))
            .or(j1939::protocol_pgn_name(pgn))
            .map(str::to_string)
            .unwrap_or_default();
        let text = match (name.is_empty(), members) {
            (true, 1) => "1 source".to_string(),
            (true, n) => format!("{n} sources"),
            (false, n) => format!("{name} ({n})"),
        };
        put(buf, cols.name.0, y, cols.name.1, &text, theme.accent());
        if let Some((x, w)) = cols.count {
            put_right(buf, x, y, w, &fmt_count(row.live.count as u64), base);
        }
        if let Some((x, w)) = cols.hz {
            put_right(buf, x, y, w, &fmt_rate(row.live.rate), base);
        }
        return;
    }

    let x0 = cols.cap.map_or(cols.id.0, |c| c.0) - 2;
    if app.marked.contains(&row.key) {
        put(buf, x0, y, 2, "✓", theme.marked());
    } else if matches!(row.kind, RowKind::Message { child: true }) {
        put(buf, x0, y, 2, "·", theme.dim());
    }
    if let (Some((x, w)), true) = (cols.cap, merged) {
        let x = put(buf, x, y, w, "●", theme.fg(app.colour(row.slot)));
        put(buf, x + 1, y, w.saturating_sub(2), app.label(row.slot), base);
    }
    put(buf, cols.id.0, y, cols.id.1, &id_text(row.key), base.add_modifier(Modifier::BOLD));
    if let Some(x) = cols.j1939 {
        put(buf, x, y, 13, &j1939_text(row.key), theme.dim());
    }
    let (name, hint) = app.display_name(row.key);
    if name.is_empty() {
        put(buf, cols.name.0, y, cols.name.1, "?", theme.dim());
    } else {
        put(buf, cols.name.0, y, cols.name.1, &name, if hint || !seen { theme.dim() } else { theme.text() });
    }
    let ann = app.project.annotation(row.key);
    if let (Some((x, w)), Some(m)) = (cols.tags, ann) {
        draw_tags(buf, app, x, y, w, &m.tags);
    }
    if let Some((x, w)) = cols.count {
        put_right(buf, x, y, w, &fmt_count(row.live.count as u64), base);
    }
    if let Some((x, w)) = cols.hz {
        put_right(buf, x, y, w, &fmt_rate(row.live.rate), base);
    }
    let last_frame = row.live.last.map(|i| cap.frames[i as usize]);
    if let Some(f) = last_frame {
        put_right(buf, cols.dlc.0, y, cols.dlc.1, &f.len.to_string(), base);
    }
    match row.live.last_data {
        Some(i) => {
            let data = cap.data_at(i);
            let now = app.source(row.slot).and_then(|s| app.engine.local_time(s)).unwrap_or(0);
            let ages = byte_ages(cap, row.key, row.live.count, now, window);
            draw_data(buf, cols.data.0, y, cols.data.1, data, app.playback.binary, |b| match ages[b.min(63)] {
                Some(age) => theme.changed(age as f32 / window as f32),
                None => theme.text(),
            });
            if let (Some((x, w)), Some(m)) = (cols.decoded, ann) {
                put(buf, x, y, w, &decode_summary(m, data), theme.accent());
            }
        }
        None if last_frame.is_some_and(|f| f.kind == FrameKind::Remote) => {
            put(buf, cols.data.0, y, cols.data.1, "RTR", theme.dim());
        }
        None => {
            put(buf, cols.data.0, y, cols.data.1, "—", theme.dim());
        }
    }
}

fn draw_trace(frame: &mut Frame, app: &mut App, area: Rect, strip: usize, slots: &[usize]) {
    let theme = app.theme;
    let focused = app.focus == Focus::Main(strip) && app.popups.is_empty();
    let ends = app.sync_trace(strip, slots);
    let total: usize = slots.iter().filter_map(|&s| app.capture(s).map(|c| app.slots[s].trace.len(c))).sum();
    let position: usize = ends.iter().map(|e| e.1).sum();
    let view = app.playback.traces.get(strip).cloned().unwrap_or_default();
    // A large capture is being re-filtered in the background; until that
    // finishes the rows are those of the previous filter.
    let filtering = slots.iter().any(|&s| app.slots[s].trace.is_pending());
    let title = format!(
        "{}· {}/{} {}{}",
        strip_title(app, slots, "Trace"),
        fmt_count(position as u64),
        fmt_count(total as u64),
        if view.follow { "· following " } else { "· f follows " },
        if filtering { "· filtering… " } else { "" }
    );
    let b = block(title, focused, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    if inner.height < 2 || inner.width < 20 {
        app.layout.strips.push(Rect::default());
        return;
    }
    let body = Rect { y: inner.y + 1, height: inner.height - 1, ..inner };
    app.layout.strips.push(body);
    let height = body.height as usize;
    let rows = app.trace_window(&ends, height);
    // Keep the cursor inside the window after a resize.
    if let Some(v) = app.playback.traces.get_mut(strip) {
        v.cursor = v.cursor.min(rows.len().saturating_sub(1));
    }
    let cursor_from_bottom = app.playback.traces.get(strip).map_or(0, |v| v.cursor);

    let j1939 = app.is_j1939();
    let any =
        |f: &dyn Fn(&Capture, &TraceRow) -> bool| rows.iter().any(|r| app.capture(r.slot).is_some_and(|c| f(c, r)));
    let tp: Vec<_> = if j1939 && app.playback.collapse_tp {
        slots.iter().map(|&s| (s, app.slots[s].j1939.clone())).collect()
    } else {
        Vec::new()
    };
    // A completed transport session is shown as the message it carried.
    let session_of = |row: &TraceRow| {
        tp.iter().find(|(s, _)| *s == row.slot).and_then(|(_, a)| a.as_ref()).and_then(|a| match a.role(row.frame) {
            TpRole::Final(m) => a.messages.get(m as usize),
            _ => None,
        })
    };
    let max_len = rows
        .iter()
        .filter_map(|r| match session_of(r) {
            Some(m) => Some(m.data.len()),
            None => app.capture(r.slot).map(|c| c.frames[r.frame as usize].payload_len()),
        })
        .max()
        .unwrap_or(8);
    let spec = ColSpec {
        trace: true,
        merged: slots.len() > 1,
        wide_id: any(&|c, r| c.frames[r.frame as usize].key.extended),
        fd: any(&|c, r| c.frames[r.frame as usize].key.fd),
        j1939: app.playback.j1939_columns,
        data: data_width(max_len.clamp(8, 24), false),
        // Sized for the whole capture, so the column does not move during playback.
        time: slots
            .iter()
            .filter_map(|&s| app.capture(s))
            .map(|c| fmt_secs(c.duration_us).len() as u16)
            .max()
            .unwrap_or(8),
        decodes: true,
        tags: 0,
        need_iface: slots.iter().any(|&s| app.capture(s).is_some_and(|c| c.interfaces.len() > 1))
            || any(&|c, r| c.frames[r.frame as usize].flags & flags::TX != 0),
    };
    let cols = Cols::new(inner, &spec);
    let buf = frame.buffer_mut();
    cols.header(buf, inner.y, theme.header());
    if rows.is_empty() {
        put(buf, body.x + 2, body.y, body.width.saturating_sub(2), "No frames yet at this position.", theme.dim());
        return;
    }
    // Rows are bottom-aligned so the newest frame sits on the last line.
    let offset = height - rows.len();
    for (i, row) in rows.iter().enumerate() {
        let y = body.y + (offset + i) as u16;
        let from_bottom = rows.len() - 1 - i;
        if from_bottom == cursor_from_bottom {
            paint(
                buf,
                Rect { y, height: 1, ..body },
                if focused { theme.selected() } else { theme.selected_inactive() },
            );
        }
        let Some(cap) = app.capture(row.slot) else { continue };
        let f = cap.frames[row.frame as usize];
        let (tx, tw) = cols.time.unwrap();
        put(buf, tx, y, tw, &fmt_secs(f.ts_us), theme.dim());
        if let Some((x, w)) = cols.cap {
            let x = put(buf, x, y, w, "●", theme.fg(app.colour(row.slot)));
            put(buf, x + 1, y, w.saturating_sub(2), app.label(row.slot), theme.text());
        }
        if let Some((x, w)) = cols.iface {
            let dir = if f.flags & flags::TX != 0 { "›" } else { "" };
            put(buf, x, y, w, &format!("{}{dir}", cap.iface_name(&f)), theme.dim());
        }
        if f.kind == FrameKind::Error {
            put(buf, cols.id.0, y, cols.id.1, "ERR", theme.error());
            put(buf, cols.name.0, y, cols.name.1 + 30, &error_classes(f.key.id), theme.error());
            continue;
        }
        let session = session_of(row);
        let (key, data): (MessageKey, &[u8]) = match session {
            Some(m) => (m.virtual_key(), &m.data),
            None => (f.key, cap.data(&f)),
        };
        // Previous frame of the same ID: for the period and to mark changed bytes.
        let prev = match session {
            Some(_) => None,
            None => cap.index(key).and_then(|index| {
                let pos = index.binary_search(&row.frame).ok()?;
                pos.checked_sub(1).map(|p| cap.frames[index[p] as usize])
            }),
        };
        if let Some((x, w)) = cols.delta {
            let text = match (session, prev) {
                (Some(m), _) => format!("TP ×{}", m.frame_count),
                (None, Some(p)) => fmt_period((f.ts_us - p.ts_us) as f64),
                (None, None) => "first".to_string(),
            };
            put(buf, x, y, w, &text, theme.dim());
        }
        // The frames of the selected message are marked: the cursor is on
        // a row, and the message stays selected wherever the cursor is.
        if app.sel_key.is_some_and(|selected| selected == key || selected == f.key) {
            put(buf, inner.x, y, 1, "▸", theme.accent());
        }
        put(buf, cols.id.0, y, cols.id.1, &id_text(key), theme.text().add_modifier(Modifier::BOLD));
        if let Some(x) = cols.j1939 {
            put(buf, x, y, 13, &j1939_text(key), theme.dim());
        }
        let (name, hint) = app.display_name(key);
        put(
            buf,
            cols.name.0,
            y,
            cols.name.1,
            if name.is_empty() { "?" } else { &name },
            if hint { theme.dim() } else { theme.text() },
        );
        let len = if session.is_some() { data.len() } else { f.len as usize };
        put_right(buf, cols.dlc.0, y, cols.dlc.1, &len.to_string(), theme.text());
        if f.kind == FrameKind::Remote {
            put(buf, cols.data.0, y, cols.data.1, "RTR", theme.dim());
            continue;
        }
        let prev_data = prev.filter(|p| p.kind == FrameKind::Data).map(|p| cap.data(&p));
        draw_data(buf, cols.data.0, y, cols.data.1, data, false, |b| match prev_data {
            Some(p) if p.get(b) != data.get(b) => theme.changed(0.4),
            _ => theme.text(),
        });
        if let (Some((x, w)), Some(m)) = (cols.decoded, app.project.annotation(key)) {
            put(buf, x, y, w, &decode_summary(m, data), theme.accent());
        }
    }
}

/// The transport bar: play state, speed, time and the scrubber, with one
/// extent bar for each of the first `extents` active captures.
pub fn draw_transport(frame: &mut Frame, app: &mut App, area: Rect, extents: u16) {
    let theme = app.theme;
    let b = block(" Transport ".into(), false, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    if inner.height == 0 || inner.width < 30 {
        return;
    }
    let buf = frame.buffer_mut();
    let (icon, word, style) = match app.engine.state() {
        // At the end of a recording in progress: what is on display is what is on the bus.
        PlayState::Playing if app.engine.is_following() => ("●", "LIVE   ", theme.live()),
        PlayState::Playing => ("▶", "PLAYING", theme.ok()),
        PlayState::Paused => ("⏸", "PAUSED ", theme.warn()),
        PlayState::Stopped => ("■", "STOPPED", theme.dim()),
    };
    let range = app.engine.extent();
    let now = app.engine.playhead_us();
    let mut x = put(buf, inner.x + 1, inner.y, 2, icon, style);
    x = put(buf, x + 1, inner.y, 8, word, style);
    x = put(buf, x + 1, inner.y, 7, &format!("{:<6}", app.engine.speed_label()), theme.accent());
    x = put(buf, x, inner.y, 28, &format!("{} / {}", fmt_time(now), fmt_time(range.end_us)), theme.text());
    let mut tail = String::new();
    if app.engine.looping() {
        tail.push_str(" loop");
    }
    let tail_w = tail.chars().count() as u16;
    let bar_x = x + 2;
    let bar_w = inner.right().saturating_sub(bar_x).saturating_sub(tail_w + 1);
    if bar_w >= 4 {
        let scrub = Rect { x: bar_x, y: inner.y, width: bar_w, height: 1 };
        app.layout.scrubber = scrub;
        let col = |ts: u64| -> u16 {
            if range.end_us == 0 {
                0
            } else {
                ((ts.min(range.end_us) as f64 / range.end_us as f64) * (bar_w - 1) as f64).round() as u16
            }
        };
        let head = col(now);
        for i in 0..bar_w {
            let (symbol, st) = if i < head { ("━", theme.accent()) } else { ("─", theme.border()) };
            put(buf, bar_x + i, inner.y, 1, symbol, st);
        }
        for bm in &app.project.bookmarks {
            if let Some(t) = app.bookmark_time(bm) {
                put(buf, bar_x + col(t), inner.y, 1, "┿", theme.warn());
            }
        }
        put(buf, bar_x + head, inner.y, 1, "●", theme.title());
        put(buf, bar_x + bar_w, inner.y, tail_w, &tail, theme.dim());
        // One bar per capture showing where it lies on the shared timeline.
        for (i, slot) in app.active_slots().into_iter().take(extents as usize).enumerate() {
            let y = inner.y + 1 + i as u16;
            if y >= inner.bottom() {
                break;
            }
            put(buf, inner.x + 1, y, bar_x.saturating_sub(inner.x + 2), app.label(slot), theme.fg(app.colour(slot)));
            let Some(src) = app.source(slot) else { continue };
            let e = app.engine.source(src).extent();
            let (a, z) = (col(e.start_us), col(e.end_us));
            for cx in a..=z.max(a) {
                put(buf, bar_x + cx, y, 1, "▬", theme.fg(app.colour(slot)));
            }
        }
    }
}
