//! Turning terminal events into changes of the application state.

use cantilever_core::project::BitSpan;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::app::{App, Focus, View};
use crate::keymap::{Action, Chord};
use crate::rows::RowKind;

pub fn handle_event(app: &mut App, event: Event) {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => handle_key(app, key),
        Event::Mouse(m) => handle_mouse(app, m),
        Event::Paste(text) => {
            app.popup_paste(&text);
        }
        _ => {}
    }
}

pub fn handle_key(app: &mut App, key: KeyEvent) {
    // Ctrl-C always asks to leave, whatever is open.
    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        app.popups.clear();
        // A merge review that is thrown away takes the imports behind it along.
        app.pending_imports.clear();
        app.request_quit();
        return;
    }
    if app.popup_key(key) {
        return;
    }
    if app.view == View::Compare && app.compare.detail.is_some() && detail_key(app, key) {
        return;
    }
    if app.focus == Focus::Inspector {
        match key.code {
            KeyCode::Char('x') | KeyCode::Delete => return app.delete_inspector_item(),
            KeyCode::Char('e') => return app.toggle_signal_export(),
            _ => {}
        }
    }
    if let Some(action) = app.keymap.lookup(app.context(), Chord::from_event(&key)) {
        app.dispatch(action);
    }
}

/// Keys of the message diff view. Returns true when the key was consumed.
fn detail_key(app: &mut App, key: KeyEvent) -> bool {
    let Some(mut detail) = app.compare.detail.take() else { return false };
    let mut keep = true;
    let mut consumed = true;
    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => keep = false,
        KeyCode::Left | KeyCode::Char('h') => detail.sel.move_by(-1, 0),
        KeyCode::Right | KeyCode::Char('l') => detail.sel.move_by(1, 0),
        KeyCode::Up | KeyCode::Char('k') => detail.sel.move_by(0, -1),
        KeyCode::Down | KeyCode::Char('j') => detail.sel.move_by(0, 1),
        KeyCode::Char('v') => detail.sel.toggle_select(false),
        KeyCode::Char('V') => detail.sel.toggle_select(true),
        KeyCode::Char('o') => detail.sel.order = detail.sel.order.toggled(),
        KeyCode::Char('{') => detail.col_offset = detail.col_offset.saturating_sub(1),
        KeyCode::Char('}') => detail.col_offset = (detail.col_offset + 1).min(detail.details.len().saturating_sub(1)),
        KeyCode::Tab => {
            detail.member = (detail.member + 1) % detail.keys.len();
            app.select_key(detail.keys[detail.member]);
            app.load_detail(&mut detail);
        }
        KeyCode::Char('d') => {
            let member = detail.keys[detail.member.min(detail.keys.len() - 1)];
            let span = if detail.sel.is_selecting() { detail.sel.span() } else { BitSpan::byte(detail.sel.byte as u8) };
            app.open_note(member, span);
            detail.sel.clear();
        }
        KeyCode::Char('S') => {
            let member = detail.keys[detail.member.min(detail.keys.len() - 1)];
            let (start, length) = detail.sel.range();
            app.new_signal(member, start, length, detail.sel.order);
            detail.sel.clear();
        }
        KeyCode::Char('B') => {
            app.select_key(detail.keys[detail.member.min(detail.keys.len() - 1)]);
            app.open_bits();
        }
        KeyCode::Enter | KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End => {}
        _ => {
            // A few global actions stay available; table keys do not leak through.
            let allowed = matches!(
                app.keymap.lookup(app.context(), Chord::from_event(&key)),
                Some(
                    Action::Help
                        | Action::Command
                        | Action::Filter
                        | Action::Tag
                        | Action::Rename
                        | Action::SetTransmitter
                        | Action::Undo
                        | Action::Redo
                        | Action::Save
                        | Action::Quit
                        | Action::ViewCapture
                        | Action::ViewPlayback
                        | Action::ViewSignals
                        | Action::ViewDtc
                        | Action::TogglePlay
                        | Action::Export
                )
            );
            consumed = !allowed;
        }
    }
    if keep {
        app.compare.detail = Some(detail);
    }
    consumed
}

fn contains(r: ratatui::layout::Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}

fn seek_to_column(app: &mut App, x: u16) {
    let r = app.layout.scrubber;
    if r.width < 2 {
        return;
    }
    let frac = (x.saturating_sub(r.x)).min(r.width - 1) as f64 / (r.width - 1) as f64;
    let end = app.engine.extent().end_us;
    app.engine.seek((frac * end as f64).round() as u64);
}

/// Seek to the time under column `x` of the Signals view's graph. Returns
/// false when the graph has no time axis there.
fn seek_in_plot(app: &mut App, x: u16, y: u16) -> bool {
    let Some((r, start, end)) = app.layout.plot.filter(|(r, _, _)| contains(*r, x, y)) else { return false };
    // The middle of the column, so that a click lands on what it shows.
    let frac = ((x - r.x) as f64 + 0.5) / r.width.max(1) as f64;
    app.engine.seek(start + (frac * (end - start) as f64) as u64);
    true
}

fn handle_mouse(app: &mut App, m: MouseEvent) {
    if !app.popups.is_empty() {
        return;
    }
    let (x, y) = (m.column, m.row);
    let strip_at = |app: &App| app.layout.strips.iter().position(|r| contains(*r, x, y));
    match m.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if let Some((_, view)) = app.layout.tabs.iter().find(|(r, _)| contains(*r, x, y)).copied() {
                app.dispatch(match view {
                    View::Capture => Action::ViewCapture,
                    View::Playback => Action::ViewPlayback,
                    View::Compare => Action::ViewCompare,
                    View::Signals => Action::ViewSignals,
                    View::Dtc => Action::ViewDtc,
                });
            } else if contains(app.layout.scrubber, x, y) && app.view != View::Compare {
                seek_to_column(app, x);
            } else if app.view == View::Signals {
                if let Some((_, row)) = app.layout.lanes.iter().find(|(r, _)| contains(*r, x, y)).copied() {
                    app.signals.cursor = row;
                    app.sync_signals();
                }
                seek_in_plot(app, x, y);
            } else if contains(app.layout.inspector, x, y) {
                // Going to the Inspector is going to the selected message: it is the user's choice now.
                app.focus = Focus::Inspector;
                app.auto_sel = None;
            } else if let Some(strip) = strip_at(app) {
                click_row(app, strip, (y - app.layout.strips[strip].y) as usize);
            }
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            let r = app.layout.scrubber;
            if app.view != View::Compare && y == r.y && r.width > 0 {
                seek_to_column(app, x);
            } else if app.view == View::Signals {
                seek_in_plot(app, x, y);
            }
        }
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            if contains(app.layout.inspector, x, y) {
                app.focus = Focus::Inspector;
            } else if let Some(strip) = strip_at(app) {
                app.focus = Focus::Main(strip);
            }
            app.move_rows(if m.kind == MouseEventKind::ScrollUp { -3 } else { 3 });
        }
        _ => {}
    }
}

fn click_row(app: &mut App, strip: usize, line: usize) {
    app.focus = Focus::Main(strip);
    match app.view {
        // Lanes are found through `layout.lanes`.
        View::Signals => {}
        View::Dtc => {
            let rows = app.dtc_rows();
            if let Some(row) = rows.get(app.dtc_ui.scroll + line) {
                app.dtc_ui.cursor = Some(row.key);
            }
        }
        View::Capture => {
            let ui = &mut app.capture_ui;
            if strip == crate::capture_view::PANE_INTERFACES {
                // The list scrolls only to keep its cursor on screen.
                let height = app.layout.strips[strip].height as usize;
                let row = ui.iface.saturating_sub(height.saturating_sub(1)) + line;
                if row < ui.interfaces.len() {
                    ui.iface = row;
                }
            } else if ui.scroll + line < app.slots.len() {
                ui.cursor = ui.scroll + line;
            }
        }
        View::Compare => {
            if app.compare.detail.is_some() {
                return;
            }
            let rows = app.compare_rows();
            let Some(table) = &app.compare.table else { return };
            if let Some(key) = rows.get(app.compare.scroll + line).map(|&i| table.rows[i].first_key()) {
                app.select_key(key);
            }
        }
        View::Playback => {
            let Some(slots) = app.strips().get(strip).cloned() else { return };
            let height = app.layout.strips[strip].height as usize;
            if app.playback.trace {
                let ends = app.sync_trace(strip, &slots);
                let rows = app.trace_window(&ends, height);
                let offset = height - rows.len();
                if line >= offset && line - offset < rows.len() {
                    let from_bottom = rows.len() - 1 - (line - offset);
                    let row = rows[line - offset];
                    if let Some(v) = app.playback.traces.get_mut(strip) {
                        v.cursor = from_bottom;
                        v.follow = false;
                    }
                    app.select_trace_row(row);
                }
            } else {
                let rows = app.monitor_rows(&slots);
                let scroll = app.playback.scroll.get(strip).copied().unwrap_or(0);
                if let Some(row) = rows.get(scroll + line).copied() {
                    app.select_monitor_row(&row);
                    // Clicking a group header folds or unfolds it.
                    if matches!(row.kind, RowKind::Group { .. }) {
                        app.dispatch(Action::ToggleFold);
                    }
                }
            }
        }
    }
}
