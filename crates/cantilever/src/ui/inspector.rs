//! The Inspector: everything known about the selected message.

use std::collections::BTreeSet;

use cantilever_core::j1939::J1939Id;
use cantilever_core::project::{ByteOrder, Confidence, SignalAnnotation};
use cantilever_core::signal;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use super::block;
use crate::app::{App, Focus};
use crate::util::{fmt_count, fmt_period, fmt_rate};

/// Greedy word wrap that keeps explicit line breaks.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        let mut len = 0;
        for word in para.split_whitespace() {
            let mut word = word.to_string();
            // Break words longer than a whole line.
            while word.chars().count() > width {
                if len > 0 {
                    out.push(std::mem::take(&mut line));
                    len = 0;
                }
                let head: String = word.chars().take(width).collect();
                word = word.chars().skip(width).collect();
                out.push(head);
            }
            let w = word.chars().count();
            if len > 0 && len + 1 + w > width {
                out.push(std::mem::take(&mut line));
                len = 0;
            }
            if len > 0 {
                line.push(' ');
                len += 1;
            }
            line.push_str(&word);
            len += w;
        }
        out.push(line);
    }
    out
}

/// Title and payload of the frame under the trace cursor, when the trace is
/// showing. The cursor is on a row and the selected message stays selected
/// wherever that is, so a frame of another message is named as such.
fn trace_frame(app: &mut App) -> Option<(String, Vec<u8>)> {
    if app.view != crate::app::View::Playback || !app.playback.trace {
        return None;
    }
    let strip = app.focus_strip();
    let slots = app.strips().get(strip)?.clone();
    let row = app.trace_cursor_row(strip, &slots)?;
    let cap = app.capture(row.slot)?.clone();
    let frame = cap.frames[row.frame as usize];
    if frame.kind != cantilever_core::FrameKind::Data {
        return None;
    }
    // A completed transport session shows the message it carried.
    let session = if app.is_j1939() && app.playback.collapse_tp {
        app.slots[row.slot].j1939.as_ref().and_then(|a| match a.role(row.frame) {
            cantilever_core::j1939::TpRole::Final(m) => a.messages.get(m as usize).cloned(),
            _ => None,
        })
    } else {
        None
    };
    let time = crate::util::fmt_secs(frame.ts_us);
    let shown = session.as_ref().map_or(frame.key, |m| m.virtual_key());
    let selected = app.sel_key.is_some_and(|key| key == frame.key || key == shown);
    let of = if selected { String::new() } else { format!(" 0x{}", shown.id_hex()) };
    Some(match session {
        Some(m) => (format!("Reassembled{of} at {time} · {} bytes", m.data.len()), m.data),
        None if selected => (format!("Frame at {time} · {} bytes", frame.len), cap.data(&frame).to_vec()),
        None => (format!("Frame of{of} at {time} · {} bytes", frame.len), cap.data(&frame).to_vec()),
    })
}

/// Signal layout in DBC notation, e.g. `8|8@1+`.
/// Join `items` with " · " into lines of at most `width` columns without
/// ever splitting an item.
pub fn flow(items: &[String], width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    let mut len = 0;
    for item in items {
        let w = item.chars().count();
        if len > 0 && len + 3 + w > width {
            out.push(std::mem::take(&mut line));
            len = 0;
        }
        if len > 0 {
            line.push_str(" · ");
            len += 3;
        }
        line.push_str(item);
        len += w;
    }
    if len > 0 {
        out.push(line);
    }
    out
}

pub fn layout_text(sig: &SignalAnnotation) -> String {
    let start = signal::dbc_start_bit(sig.start_bit, sig.length, sig.byte_order).unwrap_or(sig.start_bit);
    format!(
        "{start}|{}@{}{}",
        sig.length,
        if sig.byte_order == ByteOrder::Intel { 1 } else { 0 },
        // A float is written like a signed signal, as in a DBC file.
        if sig.signed || sig.float { '-' } else { '+' }
    )
}

/// The tags of a message as lines of chips in their colours, behind `label`:
/// as many lines as it takes to show them all in `width` columns, those
/// after the first indented.
fn tag_lines<'a>(app: &App, first: Vec<Span<'a>>, tags: &BTreeSet<String>, width: usize) -> Vec<Vec<Span<'a>>> {
    const INDENT: usize = 4;
    let mut used: usize = first.iter().map(|s| s.content.chars().count()).sum();
    let mut lines = vec![first];
    for (i, tag) in tags.iter().enumerate() {
        let len = tag.chars().count();
        if i > 0 && used + 1 + len > width && used > INDENT {
            lines.push(vec![Span::raw(" ".repeat(INDENT))]);
            used = INDENT;
        } else if i > 0 {
            lines.last_mut().expect("a first line").push(Span::raw(" "));
            used += 1;
        }
        let colour = app.project.tag(tag).map(|t| t.colour).unwrap_or_default();
        lines.last_mut().expect("a first line").push(Span::styled(tag.clone(), app.theme.fg(colour)));
        used += len;
    }
    lines
}

/// Add the rows of one selectable item to `lines`, in `highlight` when the
/// cursor is on it, and note where it begins.
fn push_field<'a>(
    lines: &mut Vec<Line<'a>>,
    item_lines: &mut Vec<usize>,
    rows: Vec<Vec<Span<'a>>>,
    highlight: Option<Style>,
) {
    item_lines.push(lines.len());
    for row in rows {
        let line = Line::from(row);
        lines.push(match highlight {
            Some(style) => line.style(style),
            None => line,
        });
    }
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    app.sync_inspector();
    let theme = app.theme;
    let focused = app.focus == Focus::Inspector && app.popups.is_empty();
    let b = block(" Inspector ".into(), focused, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    if inner.width < 10 || inner.height == 0 {
        return;
    }
    let width = inner.width as usize - 1;
    let Some(key) = app.sel_key else {
        let buf = frame.buffer_mut();
        for (i, l) in wrap("Select a message to see and edit what is known about it.", width).iter().enumerate() {
            super::put(buf, inner.x + 1, inner.y + i as u16, inner.width - 1, l, theme.dim());
        }
        return;
    };

    let frame_dump = trace_frame(app);
    let mut lines: Vec<Line> = Vec::new();
    // Line index of each selectable item, in the order of `App::inspector_items`.
    let mut item_lines: Vec<usize> = Vec::new();
    let ann = app.project.annotation(key);
    let dim = theme.dim();
    let cursor = focused.then_some(app.inspector.cursor);
    let gutter = |selected: bool| Span::styled(if selected { "▸ " } else { "  " }, theme.accent());

    // The ID and the name. The name is the first of the fields the cursor
    // goes to: it is there, saying `(unnamed)`, before the message has one.
    let (name, hint) = app.display_name(key);
    let mut head = vec![gutter(cursor == Some(0)), Span::styled(format!("0x{}", key.id_hex()), theme.title())];
    if key.fd {
        head.push(Span::styled(" FD", theme.accent()));
    }
    head.push(Span::raw(" "));
    head.push(if name.is_empty() {
        Span::styled("(unnamed)", dim)
    } else {
        Span::styled(name, if hint { dim } else { theme.text().add_modifier(Modifier::BOLD) })
    });
    push_field(&mut lines, &mut item_lines, vec![head], (cursor == Some(0)).then(|| theme.selected()));

    if key.extended && app.is_j1939() {
        let id = J1939Id::from_can_id(key.id);
        let text = format!(
            "PGN {:X} ({})  SA {:02X}  DA {}  prio {}",
            id.pgn,
            id.pgn,
            id.sa,
            id.da.map_or("--".into(), |d| format!("{d:02X}")),
            id.priority
        );
        lines.extend(wrap(&text, width).into_iter().map(|l| Line::styled(l, dim)));
    }

    // In the trace, show the whole payload of the frame under the cursor
    // (long CAN FD and reassembled transport payloads do not fit a table row).
    if let Some((title, payload)) = frame_dump {
        lines.push(Line::raw(""));
        lines.extend(wrap(&title, width).into_iter().map(|l| Line::styled(l, theme.header())));
        let per_line = ((width.saturating_sub(5)) / 3).clamp(4, 16);
        for (i, chunk) in payload.chunks(per_line).enumerate() {
            lines.push(Line::from(vec![
                Span::styled(format!("{:03X}: ", i * per_line), dim),
                Span::raw(crate::util::hex_bytes(chunk)),
            ]));
        }
        lines.push(Line::raw(""));
    }

    // The other fields of the message itself. They too are there whether or
    // not they say anything yet, so that the cursor can go to them and fill
    // them in.
    let tags_label = vec![gutter(cursor == Some(1)), Span::styled("tags: ", dim)];
    let tags = match ann.map(|m| &m.tags).filter(|tags| !tags.is_empty()) {
        Some(tags) => tag_lines(app, tags_label, tags, width),
        None => vec![tags_label.into_iter().chain([Span::styled("(none)", dim)]).collect()],
    };
    push_field(&mut lines, &mut item_lines, tags, (cursor == Some(1)).then(|| theme.selected()));
    const LABEL: &str = "description:";
    let described = match ann.and_then(|m| m.description.as_deref()) {
        Some(text) => wrap(&format!("{LABEL} {text}"), width.saturating_sub(4))
            .into_iter()
            .enumerate()
            .map(|(i, l)| match (i, l.strip_prefix(LABEL)) {
                (0, Some(rest)) => {
                    vec![gutter(cursor == Some(2)), Span::styled(LABEL, dim), Span::raw(rest.to_string())]
                }
                (0, None) => vec![gutter(cursor == Some(2)), Span::raw(l)],
                _ => vec![Span::raw(format!("    {l}"))],
            })
            .collect(),
        None => vec![vec![gutter(cursor == Some(2)), Span::styled(format!("{LABEL} (none)"), dim)]],
    };
    push_field(&mut lines, &mut item_lines, described, (cursor == Some(2)).then(|| theme.selected()));
    if let Some(m) = ann {
        let mut meta = Vec::new();
        if m.confidence != Confidence::Unknown {
            meta.push(format!("confidence: {}", m.confidence.name()));
        }
        if let Some(tx) = &m.transmitter {
            meta.push(format!("tx: {tx}"));
        }
        for line in flow(&meta, width.saturating_sub(2)) {
            lines.push(Line::styled(format!("  {line}"), dim));
        }
    }

    // What the captures say.
    lines.push(Line::raw(""));
    let mut seen_anywhere = false;
    for slot in app.ready_slots() {
        let Some(stats) = app.capture(slot).and_then(|c| c.stats(key)) else { continue };
        seen_anywhere = true;
        let dlcs: Vec<String> = stats.dlcs.iter().map(|d| d.to_string()).collect();
        lines.push(Line::from(vec![
            Span::styled("● ", theme.fg(app.colour(slot))),
            Span::styled(app.label(slot).to_string(), if slot == app.current { theme.text() } else { dim }),
        ]));
        // Three groups of figures; a narrow panel wraps them rather than clipping.
        let mut groups = vec![vec![
            format!("{} frames", fmt_count(stats.count)),
            format!("{} Hz", fmt_rate(stats.rate_hz())),
            format!("DLC {}", dlcs.join("/")),
        ]];
        if stats.count >= 2 {
            groups.push(vec![format!(
                "period {} ± {}",
                fmt_period(stats.period_mean_us),
                fmt_period(stats.period_stddev_us)
            )]);
            groups.push(vec![
                format!("{} payloads", fmt_count(stats.unique_payloads)),
                format!("{} bits change", stats.changing_bits.count()),
            ]);
        }
        for group in &groups {
            for line in flow(group, width.saturating_sub(2)) {
                lines.push(Line::styled(format!("  {line}"), dim));
            }
        }
    }
    if !seen_anywhere {
        lines.push(Line::styled("Not present in the loaded captures.", dim));
    }

    let payload = app.sample_payload(key);
    if let Some(m) = ann {
        if !m.signals.is_empty() {
            lines.push(Line::raw(""));
            lines.push(Line::styled(format!("Signals ({})", m.signals.len()), theme.header()));
        }
        for (i, sig) in m.signals.iter().enumerate() {
            let selected = cursor == Some(item_lines.len());
            item_lines.push(lines.len());
            let mut style = theme.signal(i);
            if !sig.export {
                style = style.add_modifier(Modifier::CROSSED_OUT);
            }
            let mut spans = vec![
                gutter(selected),
                Span::styled(sig.name.clone(), style),
                Span::styled(format!(" {}", layout_text(sig)), dim),
            ];
            if sig.float {
                // `e4`: a short float whose exponent is not the usual 5 bits.
                let exponent = sig.exponent_bits.map(|e| format!(" e{e}")).unwrap_or_default();
                spans.push(Span::styled(format!(" float{exponent}"), dim));
            }
            if sig.confidence == Confidence::Guess {
                spans.push(Span::styled(" ?", theme.warn()));
            }
            if let Some(mx) = sig.multiplex {
                spans.push(Span::styled(format!(" {mx}"), dim));
            }
            let mut line = Line::from(spans);
            if selected {
                line = line.style(theme.selected());
            }
            lines.push(line);
            let value =
                payload.as_deref().and_then(|p| signal::is_active(m, sig, p).then(|| signal::decode(p, sig)).flatten());
            let mut detail = match value {
                Some(d) => format!("    = {}", signal::format_decoded(&d, sig)),
                None => "    = —".to_string(),
            };
            if !sig.export {
                detail.push_str("  (not exported)");
            }
            lines.push(Line::styled(detail, theme.text()));
            if !sig.tags.is_empty() {
                let tags: Vec<&str> = sig.tags.iter().map(String::as_str).collect();
                lines.push(Line::styled(format!("    tags: {}", tags.join(" ")), dim));
            }
            if let Some(d) = &sig.description {
                lines.extend(
                    wrap(d, width.saturating_sub(4)).into_iter().map(|l| Line::styled(format!("    {l}"), dim)),
                );
            }
        }
        if !m.byte_notes.is_empty() {
            lines.push(Line::raw(""));
            lines.push(Line::styled("Notes", theme.header()));
        }
        for (span, note) in &m.byte_notes {
            let selected = cursor == Some(item_lines.len());
            item_lines.push(lines.len());
            let text = format!("{}: {note}", span.describe());
            for (i, l) in wrap(&text, width.saturating_sub(4)).into_iter().enumerate() {
                let prefix = match (i, selected) {
                    (0, true) => "▸ ",
                    (0, false) => "  ",
                    _ => "    ",
                };
                let mut line = Line::raw(format!("{prefix}{l}"));
                if selected {
                    line = line.style(theme.selected());
                }
                lines.push(line);
            }
        }
    }
    if ann.is_none() {
        lines.push(Line::raw(""));
        lines.extend(
            wrap("No annotations yet: t tags, n names, d describes, B opens the bit inspector.", width)
                .into_iter()
                .map(|l| Line::styled(l, dim)),
        );
    }

    // Scroll so the selected item stays visible.
    let height = inner.height as usize;
    let mut scroll = app.inspector.scroll.min(lines.len().saturating_sub(height));
    if let Some((item, &line)) = cursor.and_then(|c| item_lines.get(c).map(|line| (c, line))) {
        if item < 3 && line + 2 <= height {
            // The fields of the message are the top of the page: show it from the top.
            scroll = 0;
        } else if line < scroll {
            scroll = line;
        } else if line + 2 > scroll + height {
            scroll = line + 2 - height;
        }
    } else if !focused {
        scroll = 0;
    }
    app.inspector.scroll = scroll;
    let buf = frame.buffer_mut();
    for (i, line) in lines.iter().skip(scroll).take(height).enumerate() {
        buf.set_line(inner.x + 1, inner.y + i as u16, line, inner.width - 1);
    }
    if lines.len() > scroll + height {
        super::put(buf, area.right() - 1, area.bottom() - 2, 1, "↓", theme.border_focus());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping() {
        assert_eq!(wrap("one two three four", 9), vec!["one two", "three", "four"]);
        assert_eq!(wrap("a\n\nb", 10), vec!["a", "", "b"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("ab cdefghij k", 4), vec!["ab", "cdef", "ghij", "k"]);
        assert_eq!(wrap("", 5), Vec::<String>::new());
        assert_eq!(wrap("x", 0), vec!["x"]);
    }

    #[test]
    fn flowing_items() {
        let items: Vec<String> = ["250 frames", "50.0 Hz", "DLC 8"].iter().map(|s| s.to_string()).collect();
        assert_eq!(flow(&items, 40), vec!["250 frames · 50.0 Hz · DLC 8"]);
        assert_eq!(flow(&items, 28), vec!["250 frames · 50.0 Hz · DLC 8"]);
        assert_eq!(flow(&items, 27), vec!["250 frames · 50.0 Hz", "DLC 8"]);
        assert_eq!(flow(&items, 5), vec!["250 frames", "50.0 Hz", "DLC 8"]);
        assert_eq!(flow(&[], 10), Vec::<String>::new());
    }

    #[test]
    fn layout_notation() {
        let mut s = SignalAnnotation::new("S", 8, 8, ByteOrder::Intel);
        assert_eq!(layout_text(&s), "8|8@1+");
        s.signed = true;
        s.byte_order = ByteOrder::Motorola;
        s.start_bit = 24;
        s.length = 12;
        assert_eq!(layout_text(&s), "19|12@0-");
        let mut f = SignalAnnotation::new("F", 0, 32, ByteOrder::Intel);
        f.float = true;
        assert_eq!(layout_text(&f), "0|32@1-");
    }
}
