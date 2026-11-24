//! The Compare view: capture summary, comparison table and the message
//! diff detail.

use cantilever_core::analysis::{self, SeriesSource};
use cantilever_core::compare::{CellStats, CompareRow, RowKey};
use cantilever_core::signal;
use cantilever_core::stats::BitMask;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::widgets::Widget;

use super::bits::{GRID_WIDTH, Grid};
use super::{BARS, block, draw_filter, paint, put, put_right, sparkline};
use crate::app::{App, Focus};
use crate::util::{fmt_count, fmt_period_range, fmt_rate, fmt_time, hex_bytes};

/// Column offsets inside one capture's group. Three sizes: with the bit map,
/// with a bit count instead, and without the jitter column.
#[derive(Clone, Copy)]
struct Group {
    width: u16,
    hz: u16,
    delta: u16,
    jitter: Option<u16>,
    dlc: u16,
    uniq: u16,
    bits: u16,
    bitmap: bool,
}

const GROUP_WIDE: Group =
    Group { width: 44, hz: 7, delta: 13, jitter: Some(19), dlc: 26, uniq: 30, bits: 35, bitmap: true };
const GROUP_NORMAL: Group =
    Group { width: 38, hz: 7, delta: 13, jitter: Some(19), dlc: 26, uniq: 30, bits: 35, bitmap: false };
const GROUP_COMPACT: Group =
    Group { width: 31, hz: 7, delta: 13, jitter: None, dlc: 19, uniq: 23, bits: 28, bitmap: false };

/// Width the table needs to show `captures` capture groups side by side.
pub fn min_width(captures: usize) -> u16 {
    let n = captures.max(1) as u16;
    2 + 8 + 1 + n + 1 + 6 + 12 + GROUP_COMPACT.width * n + 2
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    app.ensure_compare();
    if app.compare.detail.is_some() {
        draw_detail(frame, app, area);
        return;
    }
    let slots = app.compare.table_slots.clone();
    let summary_rows = slots.len().min(5) as u16;
    let [summary, line, table] =
        Layout::vertical([Constraint::Length(summary_rows), Constraint::Length(1), Constraint::Min(3)]).areas(area);
    draw_summary(frame.buffer_mut(), app, summary);
    draw_status_line(frame, app, line);
    draw_table(frame, app, table);
}

fn draw_summary(buf: &mut Buffer, app: &App, area: Rect) {
    let theme = app.theme;
    let Some(table) = &app.compare.table else { return };
    // A column for the mark of captures that are being recorded, when there are any.
    let live_w = if app.compare.table_slots.iter().any(|&s| app.is_recording(s)) { 5 } else { 0 };
    for (i, &slot) in app.compare.table_slots.iter().enumerate().take(area.height as usize) {
        let y = area.y + i as u16;
        let Some(cap) = app.capture(slot) else { continue };
        let mut x = put(buf, area.x + 1, y, 2, "●", theme.fg(app.colour(slot)));
        x = put(buf, x + 1, y, 14, &format!("{:<13}", app.label(slot)), theme.title());
        let is_ref = i == table.reference;
        x = put(buf, x, y, 4, if is_ref { "REF" } else { "" }, theme.accent());
        if app.is_recording(slot) {
            put(buf, area.x + 20, y, 4, "LIVE", theme.live());
        }
        let x = x.max(area.x + 20) + live_w;
        let load = match app.project.captures[slot].bitrate.and_then(|b| cap.bus_load_percent(b)) {
            Some(l) => format!("{l:.1}%"),
            None => "?".to_string(),
        };
        let unique = table.presence.unique.get(i).copied().unwrap_or(0);
        let text = format!(
            "{}  {} frames  {} IDs  load {}  errors {}  only here: {}",
            fmt_time(cap.live_edge_us()),
            fmt_count(cap.frames.len() as u64),
            cap.key_count(),
            load,
            cap.parse_error_count,
            unique
        );
        let x = put(buf, x, y, area.right().saturating_sub(x), &text, theme.text());
        // The file behind the label, as far as there is room for it.
        let cref = &app.project.captures[slot];
        let mut file = cref.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(iface) = &cref.iface {
            file.push_str(&format!(" ({iface})"));
        }
        let room = area.right().saturating_sub(x + 3);
        if !file.is_empty() && file.chars().count() as u16 <= room {
            put(buf, x + 2, y, room, &file, theme.dim());
        }
    }
}

fn draw_status_line(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme;
    let rows = app.compare_rows().len();
    let Some(table) = &app.compare.table else { return };
    let preset = app.presets()[app.compare.preset % 6].label();
    let text = format!(
        " in all: {} · in some: {} · showing {}/{} · {} · sort: {}{} · by {}",
        table.presence.in_all,
        table.presence.in_some,
        rows,
        table.rows.len(),
        preset,
        app.compare.sort.name(),
        if app.compare.reverse { " ↑" } else { "" },
        match table.by {
            cantilever_core::compare::CompareBy::Id => "ID",
            cantilever_core::compare::CompareBy::Pgn => "PGN",
        }
    );
    let x = put(frame.buffer_mut(), area.x, area.y, area.width, &text, theme.dim());
    draw_filter(frame, app, x + 3, area.y, area.right().saturating_sub(x + 3));
}

/// A compact picture of which bits change: one block per byte, taller the
/// more of its bits toggle.
fn bitmap(mask: &BitMask, bytes: usize) -> String {
    (0..bytes.clamp(1, 8))
        .map(|b| match mask.byte(b).count_ones() {
            0 => "·",
            n => BARS[n as usize],
        })
        .collect()
}

fn jitter_text(us: f64) -> String {
    if us >= 1e6 {
        format!("{:.1}s", us / 1e6)
    } else if us >= 100.0 {
        format!("{:.2}ms", us / 1e3)
    } else {
        format!("{us:.0}µs")
    }
}

fn row_id(row: &CompareRow) -> String {
    match row.key {
        RowKey::Message(k) => format!("{}{}", k.id_hex(), if k.fd { " FD" } else { "" }),
        RowKey::Pgn(p) => format!("PGN{p:>5X}"),
    }
}

fn draw_table(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme;
    let focused = matches!(app.focus, Focus::Main(_)) && app.popups.is_empty();
    let b = block(" Compare ".into(), focused, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    if inner.height < 3 || inner.width < 40 {
        app.layout.strips.push(Rect::default());
        return;
    }
    let body = Rect { y: inner.y + 2, height: inner.height - 2, ..inner };
    app.layout.strips.push(body);
    let rows = app.compare_rows();
    let n = app.compare.table_slots.len();
    if n == 0 {
        put(
            frame.buffer_mut(),
            body.x + 2,
            body.y,
            body.width.saturating_sub(2),
            "Open one or more captures to compare them (o).",
            theme.dim(),
        );
        return;
    }
    let Some(table) = app.compare.table.clone() else { return };

    // Column layout: ID, name, presence, capture groups, score.
    let any_fd = table.rows.iter().any(|r| r.keys.iter().any(|k| k.fd));
    let id_w: u16 = if any_fd { 11 } else { 8 };
    let fixed = 2 + id_w + 1 + n as u16 + 1 + 6;
    let room = inner.width.saturating_sub(fixed + 11);
    // The roomiest layout in which every capture fits; otherwise the most compact, scrolled.
    let group = [GROUP_WIDE, GROUP_NORMAL, GROUP_COMPACT]
        .into_iter()
        .find(|g| room >= g.width * n as u16)
        .unwrap_or(GROUP_COMPACT);
    let group_w = group.width;
    let visible = ((room / group_w) as usize).clamp(1, n);
    // Keep the cursor column in view.
    let mut offset = app.compare.col_offset.min(n - visible);
    if app.compare.col < offset {
        offset = app.compare.col;
    } else if app.compare.col >= offset + visible {
        offset = app.compare.col + 1 - visible;
    }
    app.compare.col_offset = offset;
    let name_w = inner.width.saturating_sub(fixed + group_w * visible as u16 + 1).clamp(6, 26);

    let id_x = inner.x + 2;
    let name_x = id_x + id_w + 1;
    let pres_x = name_x + name_w + 1;
    let groups_x = pres_x + n as u16 + 1;
    let score_x = groups_x + group_w * visible as u16;

    // Cursor row and scrolling.
    let cursor = app.compare.cursor.and_then(|k| rows.iter().position(|&i| table.rows[i].key == k));
    let height = body.height as usize;
    let mut scroll = app.compare.scroll.min(rows.len().saturating_sub(height));
    if let Some(c) = cursor {
        if c < scroll {
            scroll = c;
        } else if c >= scroll + height {
            scroll = c + 1 - height;
        }
    }
    app.compare.scroll = scroll;

    let buf = frame.buffer_mut();
    let header = theme.header();
    put(buf, id_x, inner.y + 1, id_w, "ID", header);
    put(buf, name_x, inner.y + 1, name_w, "Name", header);
    put(buf, pres_x, inner.y + 1, n as u16, "In", header);
    put_right(buf, score_x, inner.y + 1, 5, "Diff", header);
    for v in 0..visible {
        let ci = offset + v;
        let slot = app.compare.table_slots[ci];
        let gx = groups_x + group_w * v as u16;
        let mut label = format!("● {}", app.label(slot));
        if ci == table.reference {
            label.push_str(" (ref)");
        }
        if app.is_recording(slot) {
            label.push_str(" LIVE");
        }
        let style = if ci == app.compare.col {
            theme.selected().patch(theme.fg(app.colour(slot)))
        } else {
            theme.fg(app.colour(slot))
        };
        put(buf, gx, inner.y, group_w - 2, &format!("{label:<w$}", w = (group_w - 2) as usize), style);
        put_right(buf, gx, inner.y + 1, 6, "Count", header);
        put_right(buf, gx + group.hz, inner.y + 1, 5, "Hz", header);
        put_right(buf, gx + group.delta, inner.y + 1, 5, "ΔHz%", header);
        if let Some(j) = group.jitter {
            put_right(buf, gx + j, inner.y + 1, 6, "Jitter", header);
        }
        put_right(buf, gx + group.dlc, inner.y + 1, 3, "DLC", header);
        put_right(buf, gx + group.uniq, inner.y + 1, 4, "Uniq", header);
        put(
            buf,
            gx + group.bits,
            inner.y + 1,
            if group.bitmap { 8 } else { 2 },
            if group.bitmap { "Bits" } else { "Bt" },
            header,
        );
    }
    if offset > 0 {
        put(buf, groups_x.saturating_sub(1), inner.y, 1, "◂", theme.accent());
    }
    if offset + visible < n {
        put(buf, score_x.saturating_sub(1), inner.y, 1, "▸", theme.accent());
    }
    if rows.is_empty() {
        put(buf, body.x + 2, body.y, body.width.saturating_sub(2), "No rows match the preset and filter.", theme.dim());
        return;
    }

    let threshold = app.config.rate_change_percent;
    for (line, &ri) in rows.iter().enumerate().skip(scroll).take(height) {
        let y = body.y + (line - scroll) as u16;
        let row = &table.rows[ri];
        if cursor == Some(line) {
            paint(
                buf,
                Rect { y, height: 1, ..body },
                if focused { theme.selected() } else { theme.selected_inactive() },
            );
        }
        if row.keys.iter().all(|k| app.marked.contains(k)) {
            put(buf, inner.x, y, 2, "✓", theme.marked());
        }
        // Rows found in only one capture stand out.
        let unique = row.present_count() == 1 && n > 1;
        let id_style =
            if unique { theme.warn().add_modifier(Modifier::BOLD) } else { theme.text().add_modifier(Modifier::BOLD) };
        put(buf, id_x, y, id_w, &row_id(row), id_style);
        let name = app.row_name(row);
        let named = row.keys.iter().any(|k| app.project.name(*k).is_some());
        put(
            buf,
            name_x,
            y,
            name_w,
            if name.is_empty() { "?" } else { &name },
            if named { theme.text() } else { theme.dim() },
        );
        for (ci, cell) in row.cells.iter().enumerate() {
            let slot = app.compare.table_slots[ci];
            match cell {
                Some(_) => put(buf, pres_x + ci as u16, y, 1, "●", theme.fg(app.colour(slot))),
                None => put(buf, pres_x + ci as u16, y, 1, "·", theme.dim()),
            };
        }
        for v in 0..visible {
            let ci = offset + v;
            let gx = groups_x + group_w * v as u16;
            match &row.cells[ci] {
                None => {
                    put(buf, gx + 2, y, 10, "— absent", theme.dim());
                }
                Some(cell) => {
                    put_right(buf, gx, y, 6, &fmt_count(cell.count), theme.text());
                    put_right(buf, gx + group.hz, y, 5, &fmt_rate(cell.rate_hz), theme.text());
                    if ci == table.reference {
                        put_right(buf, gx + group.delta, y, 5, "ref", theme.dim());
                    } else if let Some(d) = row.rate_delta_percent(ci, table.reference) {
                        let text = if d.abs() >= 1000.0 {
                            format!("{:+.0}k", d / 1000.0)
                        } else if d.abs() < 0.5 {
                            "0".to_string()
                        } else {
                            format!("{d:+.0}")
                        };
                        put_right(
                            buf,
                            gx + group.delta,
                            y,
                            5,
                            &text,
                            if d.abs() > threshold { theme.warn() } else { theme.dim() },
                        );
                    }
                    if let Some(j) = group.jitter {
                        put_right(buf, gx + j, y, 6, &jitter_text(cell.jitter_us), theme.dim());
                    }
                    let dlcs: Vec<String> = cell.dlcs.iter().map(|d| d.to_string()).collect();
                    let dlc_style = if row.components.dlc > 0.0 { theme.warn() } else { theme.text() };
                    put_right(buf, gx + group.dlc, y, 3, &dlcs.join("/"), dlc_style);
                    put_right(buf, gx + group.uniq, y, 4, &fmt_count(cell.unique_payloads), theme.text());
                    let bits_style = if row.components.bits > 0.0 { theme.warn() } else { theme.accent() };
                    if group.bitmap {
                        put(
                            buf,
                            gx + group.bits,
                            y,
                            8,
                            &bitmap(&cell.changing_bits, cell.max_len as usize),
                            bits_style,
                        );
                    } else {
                        put_right(
                            buf,
                            gx + group.bits,
                            y,
                            2,
                            &cell.changing_bits.count().min(99).to_string(),
                            bits_style,
                        );
                    }
                }
            }
        }
        let score_style = match row.score {
            s if s >= 50.0 => theme.error(),
            s if s >= 20.0 => theme.warn(),
            s if s > 0.0 => theme.text(),
            _ => theme.dim(),
        };
        put_right(buf, score_x, y, 5, &format!("{:.0}", row.score), score_style);
    }
    if rows.len() > height && height > 0 {
        let pos = (scroll as f64 / (rows.len() - height) as f64 * (height - 1) as f64).round() as u16;
        put(buf, area.right() - 1, body.y + pos, 1, "┃", theme.border_focus());
    }
}

fn cell_summary(cell: &CellStats) -> String {
    format!(
        "{} frames · {} Hz · {} payloads",
        fmt_count(cell.count),
        fmt_rate(cell.rate_hz),
        fmt_count(cell.unique_payloads)
    )
}

fn draw_detail(frame: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.theme;
    let Some(detail) = app.compare.detail.as_ref() else { return };
    let key = detail.keys[detail.member.min(detail.keys.len() - 1)];
    let row = app.compare.table.as_ref().and_then(|t| t.rows.iter().find(|r| r.keys.contains(&key)).cloned());
    let (name, _) = app.display_name(key);
    let mut title = format!(" Message diff · {} ", crate::util::id_and_name(key, &name));
    if detail.keys.len() > 1 {
        title.push_str(&format!("· ID {}/{} (Tab) ", detail.member + 1, detail.keys.len()));
    }
    if let Some(r) = &row {
        title.push_str(&format!(
            "· score {:.0} (presence {:.0} · rate {:.2} · dlc {:.2} · bits {:.2}) ",
            r.score, r.components.presence, r.components.rate, r.components.dlc, r.components.bits
        ));
    }
    let b = block(title, true, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    if inner.height < 6 || inner.width < GRID_WIDTH + 4 {
        return;
    }

    let n = detail.details.len();
    let col_w = (GRID_WIDTH + 18).max(inner.width / n.max(1) as u16).min(inner.width);
    let visible = ((inner.width / col_w) as usize).clamp(1, n.max(1));
    let offset = detail.col_offset.min(n.saturating_sub(visible));
    let sel = detail.sel;
    let len = sel.len;

    // Bits that toggle in some captures but not in others.
    let masks: Vec<BitMask> = detail
        .details
        .iter()
        .filter(|(_, d)| d.is_some())
        .filter_map(|(slot, _)| app.capture(*slot).and_then(|c| c.stats(key)).map(|s| s.changing_bits))
        .collect();
    let differs = match masks.split_first() {
        Some((first, rest)) if !rest.is_empty() => {
            let union = rest.iter().fold(*first, |a, m| a.union(m));
            let common = rest.iter().fold(*first, |a, m| a.intersection(m));
            union.difference(&common)
        }
        _ => BitMask::EMPTY,
    };
    let ann = app.project.annotation(key);
    let signals: Vec<(BitMask, usize)> = ann
        .map(|m| {
            m.signals
                .iter()
                .enumerate()
                .filter_map(|(i, s)| signal::signal_mask(s.start_bit, s.length, s.byte_order).map(|mask| (mask, i)))
                .collect()
        })
        .unwrap_or_default();
    let notes = analysis::covered_bits(ann).difference(&signals.iter().fold(BitMask::EMPTY, |a, (m, _)| a.union(m)));

    let footer = 2u16;
    let content_h = inner.height - footer;
    let grid_h = (len as u16 + 1).min(content_h.saturating_sub(5).max(3));
    let spark_w = col_w.saturating_sub(12).min(60) as usize;
    let cursor_byte = sel.byte;
    let under_cursor = ann.and_then(|m| {
        m.signals.iter().find(|s| {
            signal::signal_mask(s.start_bit, s.length, s.byte_order)
                .is_some_and(|m| m.get(sel.byte * 8 + sel.bit as usize))
        })
    });

    for v in 0..visible {
        let Some((slot, d)) = detail.details.get(offset + v) else { break };
        let x = inner.x + col_w * v as u16 + 1;
        let w = col_w - 2;
        let buf = frame.buffer_mut();
        let mut y = inner.y;
        let lx = put(buf, x, y, 2, "●", theme.fg(app.colour(*slot)));
        let lx = put(buf, lx + 1, y, w.saturating_sub(3).min(14), app.label(*slot), theme.title());
        let Some(d) = d else {
            put(buf, lx + 2, y, w.saturating_sub(18), "not present", theme.dim());
            continue;
        };
        if let Some(cell) = row.as_ref().and_then(|r| r.cells.get(offset + v)).and_then(|c| c.as_ref()) {
            put(buf, lx + 2, y, (x + w).saturating_sub(lx + 2), &cell_summary(cell), theme.dim());
        }
        y += 1;
        let max_flips = d.flips.iter().copied().max().unwrap_or(0);
        let grid = Grid {
            len,
            payload: None,
            flips: &d.flips,
            max_flips,
            sel: Some(&sel),
            signals: &signals,
            notes: &notes,
            differs: &differs,
            heat: true,
        };
        let first = grid.draw(buf, Rect { x, y, width: w, height: grid_h }, &theme);
        // Value range of each byte next to its row.
        for line in 0..(grid_h - 1) as usize {
            let byte = first + line;
            if let Some(Some(r)) = d.byte_ranges.get(byte) {
                let text = if r.distinct == 1 {
                    format!("{:02X}", r.min)
                } else {
                    format!("{:02X}–{:02X} ×{}", r.min, r.max, r.distinct)
                };
                put(buf, x + GRID_WIDTH, y + 1 + line as u16, w.saturating_sub(GRID_WIDTH), &text, theme.dim());
            }
        }
        y += grid_h;
        if y < inner.y + content_h {
            let h = &d.periods;
            let total: u64 = h.bins.iter().sum();
            let text = if total == 0 {
                "periods  —".to_string()
            } else {
                let range = fmt_period_range(h.min_us as f64, h.max_us as f64);
                // The range is the exact part; the histogram narrows to make room for it.
                let room = (w as usize).saturating_sub(9 + 1 + range.chars().count());
                let mut values: Vec<f64> = h.bins.iter().map(|&b| b as f64).collect();
                while values.len() > room && values.len() > 1 {
                    values = values.chunks(2).map(|pair| pair.iter().sum()).collect();
                }
                if values.len() > room {
                    format!("periods  {range}")
                } else {
                    let max = values.iter().copied().fold(1.0, f64::max);
                    format!("periods  {} {range}", sparkline(&values, 0.0, max))
                }
            };
            put(buf, x, y, w, &text, theme.text());
            y += 1;
        }
        if y < inner.y + content_h
            && let Some(cap) = app.capture(*slot)
        {
            let (label, source) = match under_cursor {
                Some(sig) => (sig.name.clone(), SeriesSource::Signal(sig)),
                None => (format!("byte {cursor_byte}"), SeriesSource::Byte(cursor_byte)),
            };
            // Busy messages are sampled from their stored frames each draw; keep it cheap.
            let series = if cap.index(key).is_some_and(|i| i.len() <= 200_000) {
                analysis::series(cap, key, &source, spark_w)
            } else {
                Default::default()
            };
            let values: Vec<f64> = series.values.iter().map(|v| v.unwrap_or(f64::NAN)).collect();
            let lx = put(buf, x, y, 9, &format!("{label:<8}"), theme.dim());
            put(buf, lx + 1, y, w.saturating_sub(10), &sparkline(&values, series.min, series.max), theme.accent());
            y += 1;
        }
        if y < inner.y + content_h {
            put(buf, x, y, w, "top payloads", theme.header());
            y += 1;
        }
        for (payload, count) in &d.top_payloads {
            if y >= inner.y + content_h {
                break;
            }
            let cx = put(buf, x, y, 8, &format!("{:>6}×", fmt_count(*count)), theme.dim());
            put(buf, cx + 1, y, w.saturating_sub(9), &hex_bytes(payload), theme.text());
            y += 1;
        }
    }

    // Footer: what the cursor and selection mean.
    let buf = frame.buffer_mut();
    let fy = inner.bottom() - footer;
    let (start, length) = sel.range();
    let mut text = format!(" cursor: byte {} bit {}", sel.byte, sel.bit);
    if sel.is_selecting() {
        let dbc = signal::dbc_start_bit(start, length, sel.order).unwrap_or(start);
        text.push_str(&format!(
            " · selected {length} bits as {} {dbc}|{length} — S makes a signal, d a note, o flips byte order",
            sel.order.name()
        ));
    } else if let Some(sig) = under_cursor {
        text.push_str(&format!(" · in signal {}", sig.name));
    }
    put(buf, inner.x, fy, inner.width, &text, theme.text());
    let mut legend = String::from(" ░▒▓█ flip activity · underlined: differs between captures");
    if n > visible {
        legend.push_str(&format!(" · captures {}-{} of {n} ({{ }} scroll)", offset + 1, offset + visible));
    }
    put(buf, inner.x, fy + 1, inner.width, &legend, theme.dim());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmaps_and_jitter() {
        let mask = BitMask::from_bits([0, 1, 2, 3, 8, 63]);
        assert_eq!(bitmap(&mask, 8), "▄▁·····▁");
        assert_eq!(bitmap(&BitMask::EMPTY, 2), "··");
        assert_eq!(bitmap(&BitMask::EMPTY, 0), "·");
        assert_eq!(jitter_text(0.0), "0µs");
        assert_eq!(jitter_text(250.0), "0.25ms");
        assert_eq!(jitter_text(2_500_000.0), "2.5s");
    }
}
