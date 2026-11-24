//! The DTC view: the trouble codes as a table, what is known of the one
//! under the cursor, and the transport that says where the playhead is.

use std::collections::BTreeSet;

use cantilever_core::dtc::{self, Lamp, Lamps};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Widget;

use super::inspector::wrap;
use super::{block, paint, put, put_right, shown_captures};
use crate::app::{App, Focus};
use crate::dtc_view::{DtcRow, DtcState, SpnNames, SpnSource};
use crate::keymap::{Action, Context};
use crate::theme::Theme;
use crate::util::{fmt_count, fmt_time};

/// Rows the details of a code are given, at least and on a tall screen.
const DETAIL_ROWS: u16 = 7;
const DETAIL_ROWS_TALL: u16 = 12;
/// Narrowest the Name column gets before other columns make way, and widest it gets.
const NAME_MIN: u16 = 16;
const NAME_MAX: u16 = 48;
/// Narrowest the column that spells the failure mode out is shown at.
const FAILURE_MIN: u16 = 20;

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let rows = app.dtc_rows();
    let cursor = app.sync_dtc(&rows);
    let names = app.spn_names();
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    draw_header(frame, app, header, &rows);
    // The transport where there is room for it, the details where there is
    // a code to say something of, and the table the rest.
    let transport = if body.height >= 16 { 3 } else { 0 };
    let detail_rows = match body.height {
        0..28 => DETAIL_ROWS,
        28..40 => DETAIL_ROWS + 2,
        _ => DETAIL_ROWS_TALL,
    };
    let details_h =
        if !rows.is_empty() && body.height >= transport + detail_rows + 2 + 6 { detail_rows + 2 } else { 0 };
    let [table, details, bar] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(details_h), Constraint::Length(transport)])
            .areas(body);
    draw_table(frame, app, table, &rows, cursor, &names);
    if let Some(row) = cursor.map(|at| &rows[at]).filter(|_| details_h > 0) {
        draw_details(frame, app, details, row, &names);
    }
    if transport > 0 {
        super::playback::draw_transport(frame, app, bar, 0);
    }
}

/// The row under the tabs: whose codes these are, and how many of what kind.
fn draw_header(frame: &mut Frame, app: &App, area: Rect, rows: &[DtcRow]) {
    let theme = app.theme;
    let buf = frame.buffer_mut();
    let x = shown_captures(buf, app, area);
    let reported = rows.iter().filter(|row| row.slot.is_some()).count();
    let active = rows.iter().filter(|row| row.state == DtcState::Active).count();
    let defined = rows.len() - reported;
    let ecus: BTreeSet<(usize, u8)> = app
        .active_slots()
        .into_iter()
        .filter_map(|slot| app.slots[slot].dtc.as_ref().map(|found| (slot, found)))
        .flat_map(|(slot, found)| found.senders.keys().map(move |(sa, _)| (slot, *sa)))
        .collect();
    let mut facts = Vec::new();
    if !app.is_j1939() {
        facts.push("raw CAN: no codes are read from the captures".to_string());
    } else if !ecus.is_empty() {
        let ecu = if ecus.len() == 1 { "ECU reports" } else { "ECUs report" };
        facts.push(format!("{} {ecu}", ecus.len()));
        facts.push(format!("{reported} {}", if reported == 1 { "code" } else { "codes" }));
        facts.push(format!("{active} active at {}", fmt_time(app.engine.playhead_us())));
    }
    if defined > 0 {
        facts.push(format!("{defined} defined only"));
    }
    let mut notes = vec![format!("sort: {}{}", app.dtc_ui.sort.name(), if app.dtc_ui.reverse { " ↑" } else { "" })];
    if app.dtc_ui.reported_only {
        notes.push("reported only".to_string());
    }
    let find = (!app.dtc_ui.query.is_empty()).then(|| format!("find: {}", app.dtc_ui.query));
    let notes = notes.join(" · ");
    let right_w = notes.chars().count() as u16 + 1;
    let room = area.right().saturating_sub(x + 3).saturating_sub(right_w + 1);
    let mut x = put(buf, x + 3, area.y, room, &facts.join(" · "), theme.text());
    if let Some(find) = &find {
        let room = area.right().saturating_sub(x + 3).saturating_sub(right_w + 1);
        x = put(buf, x + 3, area.y, room, find, theme.accent());
    }
    if area.right().saturating_sub(x) > right_w + 1 {
        put(buf, area.right() - right_w, area.y, right_w, &notes, theme.dim());
    }
}

/// Where the columns of the table are: start and width of each.
struct Cols {
    state: (u16, u16),
    capture: Option<(u16, u16)>,
    ecu: (u16, u16),
    spn: (u16, u16),
    fmi: (u16, u16),
    name: (u16, u16),
    failure: Option<(u16, u16)>,
    count: (u16, u16),
    lamps: (u16, u16),
    first: Option<(u16, u16)>,
    last: Option<(u16, u16)>,
    reports: Option<(u16, u16)>,
}

impl Cols {
    /// Lay the columns out in `inner`. `ecu_w` and `time_w` are what the
    /// longest ECU and the longest time take, `name_need` and `failure_need`
    /// what the longest name and the longest failure mode among the rows
    /// would; `merged` adds a column that says which capture a row is from.
    fn new(inner: Rect, ecu_w: u16, time_w: u16, name_need: u16, failure_need: u16, merged: bool) -> Cols {
        let capture_w = if merged { 9 } else { 0 };
        // What every row has, with a column between each two.
        let core = 11 + 1 + capture_w + ecu_w + 1 + 6 + 1 + 3 + 1 + 5 + 1 + 5 + 1;
        let mut spare = inner.width.saturating_sub(2 + core + NAME_MIN);
        // When the code was first and last reported comes before long names.
        let mut fits = |w: u16| {
            let fits = spare > w;
            if fits {
                spare -= w + 1;
            }
            fits
        };
        let (first, last) = (fits(time_w), fits(time_w));
        // The words share what is left. The names get what they need first.
        // The failure mode is spelled out in a column of its own where that
        // leaves enough of it to read, and otherwise after the name; the
        // count of reports comes only where no word is cut short for it.
        let mut words = NAME_MIN + spare;
        let name_need = name_need.clamp(NAME_MIN, NAME_MAX);
        let failure = words > name_need + FAILURE_MIN;
        let failure_need = if failure { failure_need.max(FAILURE_MIN) } else { 0 };
        let reports = match failure {
            true => words >= name_need + failure_need + 1 + 8,
            // The failure modes follow the names then, and want the room more.
            false => words >= NAME_MAX + 8,
        };
        if reports {
            words -= 8;
        }
        let (name_w, failure_w) = match failure {
            true => {
                let failure_w = (words - name_need - 1).min(failure_need);
                ((words - failure_w - 1).min(NAME_MAX), failure_w)
            }
            false => (words.min(NAME_MAX), 0),
        };

        let mut x = inner.x + 2;
        let mut take = |w: u16| {
            let at = x;
            x += w + 1;
            (at, w)
        };
        let state = take(11);
        let capture = merged.then(|| take(8));
        let ecu = take(ecu_w);
        let (spn, fmi) = (take(6), take(3));
        let name = take(name_w);
        let failure = failure.then(|| take(failure_w));
        let (count, lamps) = (take(5), take(5));
        let first = first.then(|| take(time_w));
        let last = last.then(|| take(time_w));
        let reports = reports.then(|| take(7));
        Cols { state, capture, ecu, spn, fmi, name, failure, count, lamps, first, last, reports }
    }

    fn header(&self, buf: &mut Buffer, y: u16, style: Style) {
        let mut h = |col: Option<(u16, u16)>, text: &str, right: bool| {
            if let Some((x, w)) = col {
                match right {
                    true => put_right(buf, x, y, w, text, style),
                    false => {
                        put(buf, x, y, w, text, style);
                    }
                }
            }
        };
        h(Some(self.state), "State", false);
        h(self.capture, "Capture", false);
        h(Some(self.ecu), "ECU", false);
        h(Some(self.spn), "SPN", true);
        h(Some(self.fmi), "FMI", true);
        h(Some(self.name), "Name", false);
        h(self.failure, "Failure mode", false);
        h(Some(self.count), "Count", true);
        h(Some(self.lamps), "Lamps", false);
        h(self.first, "First", true);
        h(self.last, "Last", true);
        h(self.reports, "Reports", true);
    }
}

fn state_style(theme: &Theme, state: DtcState) -> Style {
    match state {
        DtcState::Active => theme.error(),
        DtcState::Pending => theme.warn(),
        DtcState::Permanent => theme.accent(),
        DtcState::Inactive => theme.text(),
        DtcState::NotYet | DtcState::Defined => theme.dim(),
    }
}

/// The four lamps as letters: `M`, `R`, `A` and `P` where one is lit (in
/// lower case while it flashes), a dot where it is off.
fn draw_lamps(buf: &mut Buffer, theme: &Theme, x: u16, y: u16, lamps: &Lamps) {
    for (i, (letter, _, lamp)) in lamps.all().into_iter().enumerate() {
        let lit = match letter {
            'R' => theme.error(),
            'P' => theme.accent(),
            _ => theme.warn(),
        };
        let (text, style) = match lamp {
            Lamp::On => (letter.to_string(), lit),
            Lamp::SlowFlash | Lamp::FastFlash => (letter.to_ascii_lowercase().to_string(), lit),
            Lamp::Off => ("·".to_string(), theme.dim()),
            Lamp::Unknown => (" ".to_string(), theme.dim()),
        };
        put(buf, x + i as u16, y, 1, &text, style);
    }
}

/// The ECU that reports the code of a row: its source address, and the name
/// of the node that has that address.
fn ecu(app: &App, row: &DtcRow) -> (String, String) {
    match row.sa() {
        Some(sa) => (format!("{sa:02X}"), app.ecu_name(sa).unwrap_or_default().to_string()),
        None => ("—".to_string(), String::new()),
    }
}

/// What the table says when it has no rows.
fn nothing(app: &App) -> Vec<(String, Style)> {
    let theme = app.theme;
    let key = |action| app.keymap.hint(Context::Dtc, action).unwrap_or_default();
    let mut lines = Vec::new();
    if !app.dtc_ui.query.is_empty() {
        let back = key(Action::Cancel);
        lines.push((format!("No trouble code has `{}`. ({back} shows all again.)", app.dtc_ui.query), theme.text()));
        return lines;
    }
    let senders: usize =
        app.active_slots().into_iter().filter_map(|s| app.slots[s].dtc.as_ref()).map(|found| found.senders.len()).sum();
    if app.ready_slots().is_empty() {
        lines.push(("No trouble codes: no capture is open, and none is defined.".to_string(), theme.title()));
    } else if !app.is_j1939() {
        lines.push((
            "No trouble codes are read: the project takes its captures for raw CAN.".to_string(),
            theme.title(),
        ));
        lines.push((
            ":protocol j1939 reads 29-bit IDs as J1939, and the diagnostic messages among them.".into(),
            theme.text(),
        ));
    } else if senders == 0 {
        lines
            .push(("No trouble codes: no ECU in what is on display sends a diagnostic message.".into(), theme.title()));
        lines.push((
            "They are read from DM1 (active codes) and from DM2, DM6, DM12, DM23, DM27 and DM28.".into(),
            theme.dim(),
        ));
    } else {
        lines.push(("No trouble codes: the ECUs that report list none.".to_string(), theme.title()));
    }
    lines.push((String::new(), theme.text()));
    lines.push((format!("{}  add a code, or the name of an SPN, by hand", key(Action::DtcAdd)), theme.text()));
    lines.push((
        format!("{}  import a table of codes (CSV: spn, fmi, name, description)", key(Action::DtcImport)),
        theme.text(),
    ));
    lines
}

fn draw_table(frame: &mut Frame, app: &mut App, area: Rect, rows: &[DtcRow], cursor: Option<usize>, names: &SpnNames) {
    let theme = app.theme;
    let focused = matches!(app.focus, Focus::Main(_)) && app.popups.is_empty();
    let title = match rows.len() {
        0 => " Trouble codes ".to_string(),
        n => format!(" Trouble codes · {n} "),
    };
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
    if rows.is_empty() {
        let width = inner.width.saturating_sub(2);
        for ((text, style), y) in nothing(app).iter().zip(inner.y + 1..inner.bottom()) {
            put(buf, inner.x + 2, y, width, text, *style);
        }
        return;
    }

    let named = rows.iter().map(|row| ecu(app, row).1.chars().count()).max().unwrap_or(0).min(12) as u16;
    let ecu_w = if named > 0 { 2 + 1 + named } else { 3 };
    // Times are those of the timeline, as the transport says them, and as
    // wide as its end, so that the columns do not move during playback.
    let time_w = (fmt_time(app.engine.extent().end_us).len() as u16).clamp(9, 14);
    let name_need = rows
        .iter()
        .filter_map(|row| app.dtc_name(row.key.id, names))
        .map(|(name, _)| name.chars().count())
        .max()
        .unwrap_or(0) as u16;
    let failure_need = rows.iter().map(|row| dtc::fmi_text(row.key.id.fmi).len()).max().unwrap_or(0) as u16;
    let merged = app.active_slots().len() > 1;
    let cols = Cols::new(inner, ecu_w, time_w, name_need, failure_need, merged);
    cols.header(buf, inner.y, theme.header());

    // Keep the cursor row on screen.
    let height = body.height as usize;
    let mut scroll = app.dtc_ui.scroll.min(rows.len().saturating_sub(height));
    if let Some(c) = cursor {
        if c < scroll {
            scroll = c;
        } else if c >= scroll + height {
            scroll = c + 1 - height;
        }
    }
    app.dtc_ui.scroll = scroll;

    for (line, row) in rows.iter().enumerate().skip(scroll).take(height) {
        let y = body.y + (line - scroll) as u16;
        if cursor == Some(line) {
            let style = if focused { theme.selected() } else { theme.selected_inactive() };
            paint(buf, Rect { y, height: 1, ..body }, style);
        }
        // What the playhead has not come to, or no capture has at all, is there in grey.
        let seen = !matches!(row.state, DtcState::NotYet | DtcState::Defined);
        let base = if seen { theme.text() } else { theme.dim() };
        let id = row.key.id;
        let state = format!("{} {}", row.state.mark(), row.state.label());
        put(buf, cols.state.0, y, cols.state.1, &state, state_style(&theme, row.state));
        if let (Some((x, w)), Some(slot)) = (cols.capture, row.slot) {
            let x = put(buf, x, y, w, "●", theme.fg(app.colour(slot)));
            put(buf, x + 1, y, w.saturating_sub(2), app.label(slot), base);
        }
        let (address, node) = ecu(app, row);
        let x = put(buf, cols.ecu.0, y, cols.ecu.1, &address, base.add_modifier(Modifier::BOLD));
        put(buf, x + 1, y, (cols.ecu.0 + cols.ecu.1).saturating_sub(x + 1), &node, theme.dim());
        put_right(buf, cols.spn.0, y, cols.spn.1, &id.spn.to_string(), base.add_modifier(Modifier::BOLD));
        put_right(buf, cols.fmi.0, y, cols.fmi.1, &id.fmi.to_string(), base);

        let (nx, nw) = cols.name;
        let failure = dtc::fmi_text(id.fmi);
        match (app.dtc_name(id, names), cols.failure) {
            (Some((name, _)), Some(_)) => {
                put(buf, nx, y, nw, &name, base);
            }
            (None, Some(_)) => {
                put(buf, nx, y, nw, "?", theme.dim());
            }
            // Without a column for it, the failure mode follows a name that
            // does not say it, and stands in for a name there is not.
            (Some((name, own)), None) => {
                let x = put(buf, nx, y, nw, &name, base);
                if !own {
                    put(buf, x, y, (nx + nw).saturating_sub(x), &format!(": {failure}"), theme.dim());
                }
            }
            (None, None) => {
                put(buf, nx, y, nw, failure, theme.dim());
            }
        }
        if let Some((x, w)) = cols.failure {
            put(buf, x, y, w, failure, theme.dim());
        }
        let Some(slot) = row.slot else { continue };
        let shift = app.shift(slot);
        match row.count {
            Some(count) => put_right(buf, cols.count.0, y, cols.count.1, &count.to_string(), base),
            None => put_right(buf, cols.count.0, y, cols.count.1, "—", theme.dim()),
        }
        if let Some(lamps) = &row.lamps {
            draw_lamps(buf, &theme, cols.lamps.0, y, lamps);
        }
        if let Some((x, w)) = cols.first {
            put_right(buf, x, y, w, &fmt_time(row.first_ts_us + shift), base);
        }
        if let Some((x, w)) = cols.last {
            put_right(buf, x, y, w, &fmt_time(row.last_ts_us + shift), base);
        }
        if let Some((x, w)) = cols.reports {
            put_right(buf, x, y, w, &fmt_count(row.reports as u64), base);
        }
    }
    if rows.len() > height && height > 0 {
        let pos = (scroll as f64 / (rows.len() - height) as f64 * (height - 1) as f64).round() as u16;
        put(buf, area.right() - 1, body.y + pos, 1, "┃", theme.border_focus());
    }
}

/// What there is to say about the code of a row, as labelled rows: the
/// label, the text, its style, and how many lines of it are shown at most.
fn details(app: &App, row: &DtcRow, names: &SpnNames) -> Vec<(&'static str, String, Style, usize)> {
    let theme = app.theme;
    let key = |action| app.keymap.hint(Context::Dtc, action).unwrap_or_default();
    let id = row.key.id;
    let def = app.project.dtc(id);
    let mut out = Vec::new();

    out.push(("Failure", format!("FMI {}: {}", id.fmi, dtc::fmi_text(id.fmi)), theme.text(), 1));
    let spn = match names.get(&id.spn) {
        Some((name, SpnSource::Project)) => (name.clone(), theme.text()),
        Some((name, SpnSource::Signal(message))) => {
            (format!("{name} (the name of a signal of 0x{})", message.id_hex()), theme.text())
        }
        Some((name, SpnSource::NameTable)) => (format!("{name} (from the name table)"), theme.text()),
        None => (format!("not named: {} says what SPN {} stands for", key(Action::Rename), id.spn), theme.dim()),
    };
    out.push(("SPN", spn.0, spn.1, 1));
    match def.and_then(|d| d.name.as_deref()) {
        Some(name) => out.push(("Name", name.to_string(), theme.text(), 1)),
        None => {
            let text = format!("none of its own: {} gives the code one", key(Action::Activate));
            out.push(("Name", text, theme.dim(), 1));
        }
    }
    match def.and_then(|d| d.description.as_deref()) {
        Some(text) => out.push(("About", text.to_string(), theme.text(), 3)),
        None => out.push(("About", format!("no description: {} writes one", key(Action::Describe)), theme.dim(), 1)),
    }

    let (Some(slot), Some(sa)) = (row.slot, row.sa()) else {
        out.push(("Reports", "no capture on display reports this code".to_string(), theme.dim(), 1));
        return out;
    };
    let mut ecu = format!("{sa:02X}");
    if let Some(node) = app.ecu_name(sa) {
        ecu.push_str(&format!(" {node}"));
    }
    if let Some(lamps) = row.lamps {
        ecu.push_str(match lamps.any_lit() {
            true => " · its lamps now: ",
            false => " · its lamps are off now",
        });
        ecu.push_str(&lamps.describe());
    }
    out.push(("ECU", ecu, theme.text(), 1));
    if row.cm {
        let [first, second] = row
            .episodes
            .first()
            .map_or([0, 0], |e| dtc::Dtc { spn: e.spn, fmi: e.fmi, count: None, cm: true }.older_spns());
        let text = format!(
            "the ECU sets the conversion method bit: laid out the way older ECUs do, the SPN is {first} or {second}"
        );
        out.push(("Layout", text, theme.warn(), 2));
    }
    // The list that has the code now first, then the others as they came.
    // Times are those of the timeline, as in the table.
    let (now, shift) = (app.local_playhead(slot), app.shift(slot));
    let time = |ts: u64| fmt_time(ts + shift);
    let mut episodes: Vec<_> = row.episodes.iter().collect();
    episodes.sort_by_key(|e| (!e.listed_at(now), e.first_ts_us));
    for (i, e) in episodes.iter().enumerate() {
        let span = match (e.first_ts_us == e.last_ts_us, e.ended) {
            (true, _) => format!("at {}", time(e.first_ts_us)),
            (false, Some(_)) => format!("{} – {}", time(e.first_ts_us), time(e.last_ts_us)),
            (false, None) => format!("from {} to the end", time(e.first_ts_us)),
        };
        let mut text = format!(
            "{} {} · {span} · {} {}",
            e.dm.name(),
            e.dm.listing_text(),
            fmt_count(e.reports as u64),
            if e.reports == 1 { "message" } else { "messages" }
        );
        match (e.count_first, e.count_last) {
            (Some(a), Some(b)) if a != b => text.push_str(&format!(" · count {a} to {b}")),
            (_, Some(count)) => text.push_str(&format!(" · count {count}")),
            _ => {}
        }
        if e.lamps.any_lit() {
            text.push_str(&format!(" · {}", e.lamps.describe()));
        }
        let style = if e.listed_at(now) { theme.text() } else { theme.dim() };
        out.push((if i == 0 { "Reports" } else { "" }, text, style, 1));
    }
    out
}

fn draw_details(frame: &mut Frame, app: &App, area: Rect, row: &DtcRow, names: &SpnNames) {
    let theme = app.theme;
    let id = row.key.id;
    let mut title = format!(" {id}");
    if let Some(sa) = row.sa() {
        title.push_str(&format!(" · ECU {sa:02X}"));
    }
    if let Some(slot) = row.slot.filter(|_| app.active_slots().len() > 1) {
        title.push_str(&format!(" · {}", app.label(slot)));
    }
    title.push(' ');
    let b = block(title, false, &theme);
    let inner = b.inner(area);
    b.render(area, frame.buffer_mut());
    let buf = frame.buffer_mut();
    const LABEL: u16 = 9;
    let text_x = inner.x + 1 + LABEL;
    let text_w = inner.right().saturating_sub(text_x + 1);
    // The rows as they come to stand: each text on as many lines as it is
    // given, and a mark where it is longer than that.
    let mut lines: Vec<(&str, String, Style, bool)> = Vec::new();
    for (label, text, style, most) in details(app, row, names) {
        let wrapped = wrap(&text, text_w.max(1) as usize);
        let cut = wrapped.len() > most;
        for (n, line) in wrapped.into_iter().take(most).enumerate() {
            lines.push((if n == 0 { label } else { "" }, line, style, cut && n + 1 == most));
        }
    }
    // What does not fit is the end of the reports: the last row says how many more there are.
    let height = inner.height as usize;
    let hidden = lines.len().saturating_sub(height);
    for (i, (label, text, style, cut)) in lines.iter().take(height).enumerate() {
        let y = inner.y + i as u16;
        put(buf, inner.x + 1, y, LABEL, label, theme.dim());
        let more = match (hidden, i + 1 == height) {
            (0, _) | (_, false) => String::new(),
            (n, true) => format!(" · and {n} more"),
        };
        let mark = if *cut || !more.is_empty() { " …" } else { "" };
        let room = text_w.saturating_sub((mark.chars().count() + more.chars().count()) as u16);
        let fits = text.chars().count() as u16 <= text_w.saturating_sub(more.chars().count() as u16);
        let x = match (fits, cut) {
            // All of it is there: nothing is marked as cut.
            (true, false) => put(buf, text_x, y, text_w, text, *style),
            _ => {
                let x = put(buf, text_x, y, room, text, *style);
                put(buf, x, y, 2, " …", theme.dim())
            }
        };
        put(buf, x, y, (text_x + text_w).saturating_sub(x), &more, theme.dim());
    }
}
