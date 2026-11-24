//! Drawing of dialogs.

use cantilever_core::analysis;
use cantilever_core::project::{ByteOrder, Confidence};
use cantilever_core::signal;
use cantilever_core::stats::BitMask;
use cantilever_dbc::Resolution;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::widgets::{Clear, Widget};

use super::bits::{GRID_WIDTH, Grid};
use super::inspector::{layout_text, wrap};
use super::{block, centered, paint, put};
use crate::app::App;
use crate::live::live_request;
use crate::popup::{
    Bits, Confirm, FieldValue, Form, FormKind, Info, LineKind, LiveSetup, Mark, Merge, Picker, Place, Popup, Prompt,
    SecretPrompt, TextEdit,
};
use crate::popup_keys::preview_signal;
use crate::theme::Theme;
use crate::util::hex_bytes;

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    // Dialogs are drawn bottom-up; only the topmost shows a text cursor.
    let popups = std::mem::take(&mut app.popups);
    let top = popups.len().saturating_sub(1);
    for (i, p) in popups.iter().enumerate() {
        let active = i == top;
        match p {
            Popup::Info(p) => draw_info(frame, app, area, p),
            Popup::Confirm(p) => draw_confirm(frame, app, area, p),
            Popup::Prompt(p) if p.place == Place::Center => draw_prompt(frame, app, area, p, active),
            Popup::Prompt(_) => {}
            Popup::Picker(p) => draw_picker(frame, app, area, p, active),
            Popup::Text(p) => draw_text(frame, app, area, p, active),
            Popup::Form(p) => draw_form(frame, app, area, p, active),
            Popup::Bits(p) => draw_bits(frame, app, area, p),
            Popup::Merge(p) => draw_merge(frame, app, area, p),
            Popup::Secret(p) => draw_secret(frame, app, area, p, active),
        }
    }
    app.popups = popups;
}

/// Clear a centred rectangle and draw a titled frame; returns the inside.
fn frame_box(frame: &mut Frame, theme: &Theme, area: Rect, w: u16, h: u16, title: &str) -> Rect {
    let rect = centered(area, w, h);
    Clear.render(rect, frame.buffer_mut());
    let b = block(format!(" {title} "), true, theme);
    let inner = b.inner(rect);
    b.render(rect, frame.buffer_mut());
    inner
}

fn line_style(theme: &Theme, kind: LineKind) -> ratatui::style::Style {
    match kind {
        LineKind::Normal | LineKind::Binding => theme.text(),
        LineKind::Heading => theme.header(),
        LineKind::Dim => theme.dim(),
        LineKind::Error => theme.error(),
        LineKind::Warn => theme.warn(),
    }
}

/// Lines wrapped to `width`, keeping their kind.
fn wrap_lines(lines: &[(LineKind, String)], width: usize) -> Vec<(LineKind, String)> {
    let mut out = Vec::new();
    for (kind, text) in lines {
        // Lines that fit are kept verbatim (their spacing may be deliberate).
        if *kind == LineKind::Binding || text.chars().count() <= width {
            out.push((*kind, text.clone()));
        } else {
            out.extend(wrap(text, width).into_iter().map(|l| (*kind, l)));
        }
    }
    out
}

fn draw_lines(frame: &mut Frame, theme: &Theme, inner: Rect, lines: &[(LineKind, String)], scroll: usize) {
    let buf = frame.buffer_mut();
    for (i, (kind, text)) in lines.iter().skip(scroll).take(inner.height as usize).enumerate() {
        let y = inner.y + i as u16;
        match kind {
            LineKind::Binding => {
                let (key, desc) = text.split_once('\t').unwrap_or((text.as_str(), ""));
                let kw = 26.min(inner.width / 2);
                put(buf, inner.x + 1, y, kw, key, theme.key());
                put(buf, inner.x + 2 + kw, y, inner.width.saturating_sub(kw + 3), desc, theme.text());
            }
            LineKind::Heading => {
                put(buf, inner.x + 1, y, inner.width.saturating_sub(2), text, line_style(theme, *kind));
            }
            _ => {
                put(buf, inner.x + 1, y, inner.width.saturating_sub(2), text, line_style(theme, *kind));
            }
        }
    }
}

fn draw_info(frame: &mut Frame, app: &App, area: Rect, p: &Info) {
    let theme = app.theme;
    let w = 96.min(area.width.saturating_sub(4));
    let lines = wrap_lines(&p.lines, w.saturating_sub(4) as usize);
    let h = (lines.len() as u16 + 3).min(area.height.saturating_sub(2));
    let inner = frame_box(frame, &theme, area, w, h, &p.title);
    let body = Rect { height: inner.height.saturating_sub(1), ..inner };
    let scroll = p.scroll.min(lines.len().saturating_sub(body.height as usize));
    draw_lines(frame, &theme, body, &lines, scroll);
    let more = lines.len() > scroll + body.height as usize;
    let hint = if more { "↑↓ PgUp PgDn scroll · Esc close" } else { "Esc close" };
    put(frame.buffer_mut(), inner.x + 1, inner.bottom() - 1, inner.width.saturating_sub(2), hint, theme.dim());
}

fn draw_confirm(frame: &mut Frame, app: &App, area: Rect, p: &Confirm) {
    let theme = app.theme;
    let w = 84.min(area.width.saturating_sub(4));
    let lines = wrap_lines(&p.lines, w.saturating_sub(4) as usize);
    let h = (lines.len() as u16 + 4).min(area.height.saturating_sub(2));
    let inner = frame_box(frame, &theme, area, w, h, &p.title);
    let body = Rect { height: inner.height.saturating_sub(2), ..inner };
    draw_lines(frame, &theme, body, &lines, p.scroll.min(lines.len().saturating_sub(body.height as usize)));
    let buf = frame.buffer_mut();
    let y = inner.bottom() - 1;
    let mut x = inner.x + 1;
    for (key, label, _) in &p.options {
        x = put(buf, x, y, 3, &format!("[{key}]"), theme.key());
        x = put(buf, x + 1, y, inner.right().saturating_sub(x + 1), label, theme.text()) + 3;
    }
    x = put(buf, x, y, 5, "[Esc]", theme.key());
    put(buf, x + 1, y, inner.right().saturating_sub(x + 1), "cancel", theme.text());
}

/// Most rows of Tab candidates a prompt shows before it ends the list with `…`.
const MAX_COMPLETION_ROWS: usize = 4;

/// Tab candidates laid out in rows of `width` columns; when the rows run
/// out, the last one says how many candidates are not shown.
fn completion_rows(candidates: &[String], width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for (i, c) in candidates.iter().enumerate() {
        let len = c.chars().count();
        if let Some(row) = rows.last_mut().filter(|r| r.chars().count() + 2 + len <= width) {
            row.push_str("  ");
            row.push_str(c);
        } else if rows.len() < MAX_COMPLETION_ROWS {
            rows.push(c.clone());
        } else if let Some(row) = rows.last_mut() {
            let more = format!(" … +{}", candidates.len() - i);
            let keep = width.saturating_sub(more.chars().count());
            *row = row.chars().take(keep).chain(more.chars()).collect();
            break;
        }
    }
    rows
}

fn draw_prompt(frame: &mut Frame, app: &App, area: Rect, p: &Prompt, active: bool) {
    let theme = app.theme;
    // Path prompts are wider: paths are long, and so is what there is to say about them.
    let w = if p.kind.is_path() { 104 } else { 72 }.min(area.width.saturating_sub(4));
    let text_w = w.saturating_sub(4) as usize;
    // The hint (or the error that replaces it) is shown in full, on as many rows as it takes.
    let (text, style) = match &p.error {
        Some(e) => (e.as_str(), theme.error()),
        None => (p.hint.as_str(), theme.dim()),
    };
    let mut lines = wrap(text, text_w);
    if lines.is_empty() {
        // A prompt without a hint keeps the row its errors appear on.
        lines.push(String::new());
    }
    let completions = completion_rows(&p.completions, text_w);
    let h = (3 + lines.len() + completions.len()).min(area.height.saturating_sub(2) as usize) as u16;
    let inner = frame_box(frame, &theme, area, w, h, &p.title);
    let buf = frame.buffer_mut();
    let input = Rect { x: inner.x + 1, y: inner.y, width: inner.width.saturating_sub(2), height: 1 };
    let cursor = p.input.render(buf, input, theme.selected());
    let rows = lines.iter().map(|l| (l, style)).chain(completions.iter().map(|c| (c, theme.accent())));
    for (y, (line, style)) in (inner.y + 1..inner.bottom()).zip(rows) {
        put(buf, inner.x + 1, y, inner.width.saturating_sub(2), line, style);
    }
    if active {
        frame.set_cursor_position(cursor);
    }
}

fn draw_picker(frame: &mut Frame, app: &App, area: Rect, p: &Picker, active: bool) {
    let theme = app.theme;
    let typing = p.kind.typing();
    let w = 86.min(area.width.saturating_sub(4));
    let hint_lines = wrap(&p.hint, w.saturating_sub(4) as usize);
    let list_h = (p.filtered.len().max(1) as u16).min(area.height.saturating_sub(8 + hint_lines.len() as u16)).max(1);
    let h = list_h + 2 + typing as u16 + hint_lines.len() as u16;
    let inner = frame_box(frame, &theme, area, w, h, &p.title);
    let mut y = inner.y;
    if typing {
        let buf = frame.buffer_mut();
        let x = put(buf, inner.x + 1, y, 2, "›", theme.accent());
        let cursor =
            p.input.render(buf, Rect { x: x + 1, y, width: inner.width.saturating_sub(4), height: 1 }, theme.text());
        if active {
            frame.set_cursor_position(cursor);
        }
        y += 1;
    }
    let buf = frame.buffer_mut();
    let rows = list_h as usize;
    let scroll = if p.cursor >= rows { p.cursor + 1 - rows } else { 0 };
    if p.filtered.is_empty() {
        let msg = if typing && !p.input.is_empty() { "No match — Enter creates it" } else { "Nothing here yet" };
        put(buf, inner.x + 2, y, inner.width.saturating_sub(3), msg, theme.dim());
    } else if let Some(new) = p.creates() {
        // Say what Enter will do while the text is not an existing tag.
        let msg = format!("Enter adds new tag `{new}`");
        let w = msg.chars().count() as u16;
        if inner.width > w + 8 {
            put(buf, inner.right() - w - 1, inner.y, w, &msg, theme.dim());
        }
    }
    for (line, &idx) in p.filtered.iter().enumerate().skip(scroll).take(rows) {
        let ly = y + (line - scroll) as u16;
        let item = &p.items[idx];
        if line == p.cursor {
            paint(buf, Rect { x: inner.x, y: ly, width: inner.width, height: 1 }, theme.selected());
        }
        let mut x = inner.x + 1;
        let mark = match item.mark {
            Mark::On => "[x]",
            Mark::Off => "[ ]",
            Mark::Partial => "[-]",
            Mark::None => "",
        };
        if !mark.is_empty() {
            x = put(buf, x, ly, 3, mark, theme.accent()) + 1;
        }
        if let Some(c) = item.colour {
            x = put(buf, x, ly, 1, "●", theme.fg(c)) + 1;
        }
        let label_w = (inner.width / 3).max(16).min(inner.right().saturating_sub(x));
        let after = put(buf, x, ly, label_w, &item.label, theme.text().add_modifier(Modifier::BOLD));
        let dx = (x + label_w.min(22)).max(after + 2);
        put(buf, dx, ly, inner.right().saturating_sub(dx + 1), &item.detail, theme.dim());
    }
    for (i, l) in hint_lines.iter().enumerate() {
        put(
            buf,
            inner.x + 1,
            inner.bottom() - hint_lines.len() as u16 + i as u16,
            inner.width.saturating_sub(2),
            l,
            theme.dim(),
        );
    }
}

fn confidence_row(frame: &mut Frame, theme: &Theme, x: u16, y: u16, width: u16, value: Confidence, focused: bool) {
    let buf = frame.buffer_mut();
    let mut cx = put(buf, x, y, width, "Confidence: ", if focused { theme.accent() } else { theme.dim() });
    for (i, c) in Confidence::ALL.iter().enumerate() {
        let style = if *c == value { theme.selected().patch(theme.accent()) } else { theme.dim() };
        cx = put(buf, cx, y, (x + width).saturating_sub(cx), &format!(" {} {} ", i + 1, c.name()), style) + 1;
    }
}

fn draw_text(frame: &mut Frame, app: &App, area: Rect, t: &TextEdit, active: bool) {
    let theme = app.theme;
    let w = 78.min(area.width.saturating_sub(4));
    let h = 16.min(area.height.saturating_sub(2));
    let inner = frame_box(frame, &theme, area, w, h, &t.title);
    let footer = if t.confidence.is_some() { 2 } else { 1 };
    let text_area = Rect {
        x: inner.x + 1,
        y: inner.y,
        width: inner.width.saturating_sub(2),
        height: inner.height.saturating_sub(footer),
    };
    let mut area_widget = t.area.clone();
    if !(active && !t.conf_focus) {
        // Hide the text cursor while the confidence row has the focus.
        area_widget.set_cursor_style(ratatui::style::Style::new());
    }
    area_widget.render(text_area, frame.buffer_mut());
    let mut y = inner.bottom() - footer;
    if let Some(c) = t.confidence {
        confidence_row(frame, &theme, inner.x + 1, y, inner.width.saturating_sub(2), c, t.conf_focus);
        y += 1;
    }
    let hint = if t.confidence.is_some() {
        "Ctrl-S save · Esc cancel · Tab: confidence (1-4) · Alt-1..4"
    } else {
        "Ctrl-S save · Esc cancel"
    };
    put(frame.buffer_mut(), inner.x + 1, y, inner.width.saturating_sub(2), hint, theme.dim());
}

/// What the live capture dialog says under its fields: how the interface
/// is set now, and what Enter will do about it. Always `LIVE_NOTES` lines,
/// so that the dialog keeps its size while it is typed in.
fn live_preview(theme: &Theme, f: &Form, setup: &LiveSetup, width: usize) -> Vec<(ratatui::style::Style, String)> {
    let mut lines: Vec<(ratatui::style::Style, String)> = Vec::new();
    let mut say = |style, text: &str| lines.extend(wrap(text, width).into_iter().map(|l| (style, l)));
    match setup.interfaces.get(f.choice("iface")) {
        None => {
            if let Some(problem) = &setup.problem {
                say(theme.error(), problem);
            } else {
                say(theme.text(), "`ip link` lists no CAN interface. Plug in an adapter and it appears here.");
            }
            say(theme.dim(), "A virtual one to try things with: sudo ip link add dev vcan0 type vcan");
        }
        Some(iface) => {
            say(theme.dim(), &format!("now: {}", iface.summary()));
            match (setup.busy, live_request(f)) {
                (Some(_), _) => say(theme.warn(), &format!("Setting up {}… (Esc stops waiting)", iface.name)),
                (None, Err(_)) => {}
                (None, Ok(request)) if request.steps.is_empty() => {
                    say(theme.ok(), "Enter starts capturing: it is up and set like this, nothing needs to change.");
                }
                (None, Ok(request)) => {
                    say(theme.text(), "Enter first runs these as root, through sudo where it takes that:");
                    for step in &request.steps {
                        say(theme.accent(), &format!("  {step}"));
                    }
                }
            }
        }
    }
    lines.truncate(LIVE_NOTES);
    lines.resize(LIVE_NOTES, (theme.text(), String::new()));
    lines
}

/// Lines the live capture dialog keeps for what it has to say: how the
/// interface is set, what Enter does, and up to three commands, one of which
/// may be longer than a line.
const LIVE_NOTES: usize = 6;

fn draw_form(frame: &mut Frame, app: &App, area: Rect, f: &Form, active: bool) {
    let theme = app.theme;
    let w = 84.min(area.width.saturating_sub(4));
    let preview: Vec<(ratatui::style::Style, String)> = match &f.kind {
        FormKind::Signal { key, .. } => signal_preview(app, f, *key).into_iter().map(|l| (theme.accent(), l)).collect(),
        FormKind::Live(setup) => live_preview(&theme, f, setup, w.saturating_sub(4) as usize),
        _ => Vec::new(),
    };
    // What went wrong with a CAN interface takes more words than fit on one line.
    let message_rows: u16 = if matches!(f.kind, FormKind::Live(_)) { 2 } else { 1 };
    let below = 1 + message_rows + preview.len() as u16;
    let h = (f.fields.len() as u16 + 2 + below).min(area.height.saturating_sub(1));
    let inner = frame_box(frame, &theme, area, w, h, &f.title);
    let label_w = 18u16;
    let rows = inner.height.saturating_sub(below) as usize;
    let scroll = if f.cursor >= rows { f.cursor + 1 - rows } else { 0 };
    let mut cursor_pos = None;
    {
        let buf = frame.buffer_mut();
        for (i, field) in f.fields.iter().enumerate().skip(scroll).take(rows) {
            let y = inner.y + (i - scroll) as u16;
            let focused = i == f.cursor;
            put(buf, inner.x + 1, y, label_w, field.label, if focused { theme.accent() } else { theme.dim() });
            let vx = inner.x + 1 + label_w;
            let vw = inner.width.saturating_sub(label_w + 2);
            match &field.value {
                FieldValue::Text(t) | FieldValue::Path(t) => {
                    let style = if focused { theme.selected() } else { theme.text() };
                    let pos = t.render(buf, Rect { x: vx, y, width: vw, height: 1 }, style);
                    if focused {
                        cursor_pos = Some(pos);
                    }
                }
                FieldValue::Choice(options, index) => {
                    let mut cx = vx;
                    for (o, name) in options.iter().enumerate() {
                        let style = if o == *index {
                            if focused { theme.selected().patch(theme.accent()) } else { theme.accent() }
                        } else {
                            theme.dim()
                        };
                        cx = put(buf, cx, y, (vx + vw).saturating_sub(cx), &format!(" {name} "), style);
                    }
                }
                FieldValue::Bool(b) => {
                    let style = if focused { theme.selected() } else { theme.text() };
                    put(buf, vx, y, vw, if *b { "[x] yes" } else { "[ ] no" }, style);
                }
            }
        }
        let mut y = inner.bottom().saturating_sub(below);
        for (style, line) in &preview {
            put(buf, inner.x + 1, y, inner.width.saturating_sub(2), line, *style);
            y += 1;
        }
        let (text, style) = match &f.error {
            Some(e) => (e.clone(), theme.error()),
            None => (f.fields.get(f.cursor).map(|x| x.hint.to_string()).unwrap_or_default(), theme.dim()),
        };
        let width = inner.width.saturating_sub(2);
        for (i, line) in wrap(&text, width as usize).iter().take(message_rows as usize).enumerate() {
            put(buf, inner.x + 1, y + i as u16, width, line, style);
        }
        let y = inner.bottom().saturating_sub(2);
        let keys = match &f.kind {
            FormKind::Live(setup) if setup.busy.is_some() => "Esc stops waiting",
            FormKind::Live(_) => "↑↓ fields · Enter start capturing · Ctrl-r look again · Esc cancel",
            _ => "↑↓ fields · Enter save · Esc cancel",
        };
        put(buf, inner.x + 1, y + 1, inner.width.saturating_sub(2), keys, theme.dim());
    }
    if active && let Some(pos) = cursor_pos {
        frame.set_cursor_position(pos);
    }
}

/// Where `sudo` talks to the user: what is about to be run, what `sudo`
/// said, and what it asks, with the answer as dots.
fn draw_secret(frame: &mut Frame, app: &App, area: Rect, p: &SecretPrompt, active: bool) {
    let theme = app.theme;
    let w = 84.min(area.width.saturating_sub(4));
    let mut lines = p.lines.clone();
    if !p.said.is_empty() {
        // Its own words, as it said them.
        lines.push((LineKind::Normal, String::new()));
        lines.extend(p.said.iter().map(|said| (LineKind::Warn, said.clone())));
    }
    let lines = wrap_lines(&lines, w.saturating_sub(4) as usize);
    let h = (lines.len() as u16 + 6).min(area.height.saturating_sub(2));
    let inner = frame_box(frame, &theme, area, w, h, &p.title);
    if inner.height < 3 {
        return;
    }
    let body = Rect { height: inner.height - 3, ..inner };
    draw_lines(frame, &theme, body, &lines, lines.len().saturating_sub(body.height as usize));
    let buf = frame.buffer_mut();
    let y = inner.bottom() - 3;
    let width = inner.width.saturating_sub(2);
    // The question is sudo's, once it has asked one. Until then a password is what it is likely to want.
    let question = p.question.as_deref().unwrap_or("Password:");
    let x = put(buf, inner.x + 1, y, width.saturating_sub(8), question, theme.accent()) + 1;
    // One dot per character: enough to see that keys arrive, and nothing more.
    let room = (inner.right().saturating_sub(x + 1)) as usize;
    let dots: String = "•".repeat(p.input.chars().min(room.saturating_sub(1)));
    let end = put(buf, x, y, room as u16, &dots, theme.text());
    let (text, style) = match &p.error {
        Some(e) => (e.as_str(), theme.error()),
        None if p.sent => ("sudo has it, and is making sure of it…", theme.warn()),
        None if p.ready.is_some() => ("sudo gets that as soon as it asks.", theme.warn()),
        None if p.asked => ("It goes to sudo and nowhere else: it is not kept, shown or written down.", theme.dim()),
        None => ("sudo has not asked yet. What is typed now waits until it does.", theme.dim()),
    };
    put(buf, inner.x + 1, y + 1, width, text, style);
    put(buf, inner.x + 1, y + 2, width, "Enter give it to sudo · Esc give up", theme.dim());
    if active {
        frame.set_cursor_position((end, y));
    }
}

/// Live preview lines for the signal editor: where the bits are and what
/// they decode to under both byte orders.
fn signal_preview(app: &App, f: &Form, key: cantilever_core::MessageKey) -> Vec<String> {
    let Some(sig) = preview_signal(f) else {
        return vec!["(fix the fields above to see a preview)".to_string(), String::new()];
    };
    let payload = app.sample_payload(key);
    let bits = signal::signal_bits(sig.start_bit, sig.length, sig.byte_order).unwrap_or_default();
    let (lsb, msb) = (bits.first().copied().unwrap_or(0), bits.last().copied().unwrap_or(0));
    let where_ = format!(
        "bits: byte {} bit {} (LSB) … byte {} bit {} (MSB) · {}",
        lsb / 8,
        lsb % 8,
        msb / 8,
        msb % 8,
        match &payload {
            Some(p) => format!("payload {}", hex_bytes(p)),
            None => "no payload to preview".to_string(),
        }
    );
    let decode_as = |order: ByteOrder| -> String {
        let mut alt = sig.clone();
        if order != sig.byte_order {
            // Same least significant bit, other byte order.
            alt.byte_order = order;
        }
        match payload.as_deref().and_then(|p| signal::decode(p, &alt)) {
            Some(d) => format!("{} = {} (raw {})", order.name(), signal::format_decoded(&d, &alt), d.raw),
            None => format!("{} = —", order.name()),
        }
    };
    let (this, other) = (sig.byte_order, sig.byte_order.toggled());
    vec![where_, format!("▸ {}    {}", decode_as(this), decode_as(other))]
}

fn draw_bits(frame: &mut Frame, app: &App, area: Rect, b: &Bits) {
    let theme = app.theme;
    let (name, _) = app.display_name(b.key);
    let title = format!("Bits · {} · {}", crate::util::id_and_name(b.key, &name), app.label(b.slot));
    let w = 100.min(area.width.saturating_sub(2));
    let h = (b.sel.len as u16 + 12).clamp(16, area.height.saturating_sub(2).max(16)).min(area.height);
    let inner = frame_box(frame, &theme, area, w, h, &title);
    if inner.height < 6 || inner.width < GRID_WIDTH + 10 {
        return;
    }
    let ann = app.project.annotation(b.key);
    let payload = app.payload_at_playhead(b.slot, b.key).map(|p| p.to_vec()).or_else(|| app.sample_payload(b.key));
    let stats = app.capture(b.slot).and_then(|c| c.stats(b.key));
    let flips: Vec<u32> = stats.map(|s| s.bit_flip_counts.clone()).unwrap_or_default();
    let max_flips = flips.iter().copied().max().unwrap_or(0);
    let signals: Vec<(BitMask, usize)> = ann
        .map(|m| {
            m.signals
                .iter()
                .enumerate()
                .filter_map(|(i, s)| signal::signal_mask(s.start_bit, s.length, s.byte_order).map(|mask| (mask, i)))
                .collect()
        })
        .unwrap_or_default();
    let signal_bits = signals.iter().fold(BitMask::EMPTY, |a, (m, _)| a.union(m));
    let notes = analysis::covered_bits(ann).difference(&signal_bits);
    let differs = b
        .suggestions
        .iter()
        .find_map(|s| match s {
            analysis::Suggestion::Differs { bits } => Some(*bits),
            _ => None,
        })
        .unwrap_or_default();

    let footer = 3u16;
    let grid_area = Rect { x: inner.x + 1, y: inner.y, width: GRID_WIDTH, height: inner.height - footer };
    let grid = Grid {
        len: b.sel.len,
        payload: payload.as_deref(),
        flips: &flips,
        max_flips,
        sel: Some(&b.sel),
        signals: &signals,
        notes: &notes,
        differs: &differs,
        heat: false,
    };
    grid.draw(frame.buffer_mut(), grid_area, &theme);

    // Right-hand side: signals, notes, suggestions.
    let buf = frame.buffer_mut();
    let x = inner.x + GRID_WIDTH + 3;
    let rw = inner.right().saturating_sub(x + 1);
    let max_y = inner.bottom() - footer;
    let mut y = inner.y;
    let cursor_bit = b.sel.byte * 8 + b.sel.bit as usize;
    if let Some(m) = ann {
        if !m.signals.is_empty() {
            put(buf, x, y, rw, "Signals", theme.header());
            y += 1;
        }
        for (i, sig) in m.signals.iter().enumerate() {
            if y >= max_y {
                break;
            }
            let here = signals.iter().any(|(mask, n)| *n == i && mask.get(cursor_bit));
            let value = payload
                .as_deref()
                .and_then(|p| signal::is_active(m, sig, p).then(|| signal::decode(p, sig)).flatten())
                .map_or("—".to_string(), |d| signal::format_decoded(&d, sig));
            let cx = put(buf, x, y, 2, if here { "▸" } else { " " }, theme.accent());
            let mut style = theme.signal(i);
            if !sig.export {
                style = style.add_modifier(Modifier::CROSSED_OUT);
            }
            let cx = put(buf, cx + 1, y, rw.saturating_sub(3).min(20), &sig.name, style);
            let cx = put(buf, cx + 1, y, 12, &layout_text(sig), theme.dim());
            put(buf, cx + 1, y, (x + rw).saturating_sub(cx + 1), &format!("= {value}"), theme.text());
            y += 1;
        }
        if !m.byte_notes.is_empty() && y < max_y {
            put(buf, x, y, rw, "Notes", theme.header());
            y += 1;
        }
        for (span, note) in &m.byte_notes {
            if y >= max_y {
                break;
            }
            let here = span.contains(cursor_bit as u16);
            let cx = put(buf, x, y, 2, if here { "▸" } else { " " }, theme.accent());
            put(buf, cx + 1, y, rw.saturating_sub(3), &format!("{}: {note}", span.describe()), theme.accent());
            y += 1;
        }
    }
    if y < max_y {
        y += (y > inner.y) as u16;
        if y < max_y {
            put(
                buf,
                x,
                y,
                rw,
                if b.suggestions.is_empty() { "No suggestions" } else { "Suggestions (Tab next · a accept)" },
                theme.header(),
            );
            y += 1;
        }
    }
    for (i, s) in b.suggestions.iter().enumerate() {
        if y >= max_y {
            break;
        }
        let selected = i == b.sug;
        let cx = put(buf, x, y, 2, if selected { "▸" } else { " " }, theme.accent());
        put(buf, cx + 1, y, rw.saturating_sub(3), &s.describe(), if selected { theme.text() } else { theme.dim() });
        y += 1;
    }

    // Footer: selection and keys.
    let fy = inner.bottom() - footer;
    let (start, length) = b.sel.range();
    let dbc = signal::dbc_start_bit(start, length, b.sel.order).unwrap_or(start);
    let sel_text = if b.sel.is_selecting() {
        let raw = payload.as_deref().and_then(|p| signal::extract_raw(p, start, length, b.sel.order));
        format!(
            " selection: {length} bits · {} {dbc}|{length}{}",
            b.sel.order.name(),
            raw.map_or(String::new(), |r| format!(" · raw {r} (0x{r:X})"))
        )
    } else {
        format!(
            " cursor: byte {} bit {} (bit {} overall){}",
            b.sel.byte,
            b.sel.bit,
            cursor_bit,
            flips.get(cursor_bit).map_or(String::new(), |f| format!(" · flipped {f}×"))
        )
    };
    put(buf, inner.x, fy, inner.width, &sel_text, theme.text());
    put(
        buf,
        inner.x,
        fy + 1,
        inner.width,
        " ←→↑↓ move · v bits · V bytes · o byte order · S signal · d note · x delete · c capture",
        theme.dim(),
    );
    put(
        buf,
        inner.x,
        fy + 2,
        inner.width,
        " dim bits never change · Space play · , . step · u undo · Esc close",
        theme.dim(),
    );
}

fn draw_merge(frame: &mut Frame, app: &App, area: Rect, m: &Merge) {
    let theme = app.theme;
    let w = 96.min(area.width.saturating_sub(2));
    let h = area.height.saturating_sub(2).min(30);
    let title = format!("Import {}", m.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let inner = frame_box(frame, &theme, area, w, h, &title);
    let buf = frame.buffer_mut();
    let summary = format!(
        "{} new messages · {} completed · {} unchanged · {} conflicts to resolve",
        m.plan.added.len(),
        m.plan.filled.len(),
        m.plan.unchanged,
        m.plan.conflicts.len()
    );
    put(buf, inner.x + 1, inner.y, inner.width.saturating_sub(2), &summary, theme.text());
    let list_h = (m.plan.conflicts.len() as u16).min(inner.height.saturating_sub(12)).max(1);
    let rows = list_h as usize;
    let scroll = if m.cursor >= rows { m.cursor + 1 - rows } else { 0 };
    for (line, c) in m.plan.conflicts.iter().enumerate().skip(scroll).take(rows) {
        let y = inner.y + 2 + (line - scroll) as u16;
        if line == m.cursor {
            paint(buf, Rect { x: inner.x, y, width: inner.width, height: 1 }, theme.selected());
        }
        let (tag, style) = match m.resolutions.get(line).copied().unwrap_or_default() {
            Resolution::KeepMine => ("keep mine  ", theme.ok()),
            Resolution::TakeTheirs => ("take theirs", theme.warn()),
            Resolution::KeepBoth => ("keep both  ", theme.accent()),
        };
        let x = put(buf, inner.x + 1, y, 12, tag, style);
        let x = put(buf, x + 1, y, 12, &format!("0x{}", c.key.id_hex()), theme.text().add_modifier(Modifier::BOLD));
        let names = format!("{} ⇄ {}", c.mine.name.as_deref().unwrap_or("?"), c.theirs.name.as_deref().unwrap_or("?"));
        put(buf, x + 1, y, inner.right().saturating_sub(x + 2), &names, theme.text());
    }
    // Details of the highlighted conflict.
    let mut y = inner.y + 3 + list_h;
    if let Some(c) = m.plan.conflicts.get(m.cursor) {
        for r in &c.reasons {
            if y >= inner.bottom() - 2 {
                break;
            }
            put(buf, inner.x + 1, y, inner.width.saturating_sub(2), r, theme.warn());
            y += 1;
        }
        let half = inner.width / 2;
        if y < inner.bottom() - 2 {
            put(buf, inner.x + 1, y, half, "here", theme.header());
            put(buf, inner.x + half, y, half.saturating_sub(1), "in the DBC", theme.header());
            y += 1;
        }
        let n = c.mine.signals.len().max(c.theirs.signals.len());
        for i in 0..n {
            if y >= inner.bottom() - 2 {
                break;
            }
            let text = |s: Option<&cantilever_core::SignalAnnotation>| {
                s.map_or(String::new(), |s| {
                    format!(
                        "{} {} ({},{}) {}",
                        s.name,
                        layout_text(s),
                        signal::format_number(s.factor),
                        signal::format_number(s.offset),
                        s.unit.as_deref().unwrap_or("")
                    )
                })
            };
            put(buf, inner.x + 1, y, half.saturating_sub(2), &text(c.mine.signals.get(i)), theme.text());
            put(buf, inner.x + half, y, half.saturating_sub(1), &text(c.theirs.signals.get(i)), theme.text());
            y += 1;
        }
    }
    put(
        buf,
        inner.x + 1,
        inner.bottom() - 1,
        inner.width.saturating_sub(2),
        "m keep mine · t take theirs · b keep both (M T B: all) · Enter import · Esc cancel",
        theme.dim(),
    );
}
