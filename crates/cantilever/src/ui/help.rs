//! Drawing of the help dialog: a row of tabs, the search, and the tab on
//! display (or what the search found) in one or two columns.

use ratatui::Frame;
use ratatui::layout::Rect;

use super::popups::frame_box;
use super::put;
use crate::app::App;
use crate::help::{GUTTER, Help, Row};

/// Widest the dialog gets: two columns in which nearly every line fits on one row.
const MAX_WIDTH: u16 = 140;
/// Tallest it gets.
const MAX_HEIGHT: u16 = 44;

/// The tab titles as they stand in the row of tabs: those that fit in
/// `width` columns, beginning with tab `first`, as `(tab, column, label)`.
fn tab_row(titles: &[&str], first: usize, width: usize) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    // A mark says that there are tabs before the first one shown.
    let mut x = if first > 0 { 2 } else { 0 };
    for (i, title) in titles.iter().enumerate().skip(first) {
        let label = format!(" {title} ");
        let len = label.chars().count();
        // And room is kept for the mark that says there are more after the last.
        let more = if i + 1 < titles.len() { 2 } else { 0 };
        if x + len + more > width && !out.is_empty() {
            break;
        }
        out.push((i, x, label));
        x += len;
    }
    out
}

/// The first tab to show so that tab `active` is among those that fit.
fn first_tab(titles: &[&str], active: usize, width: usize) -> usize {
    (0..=active).find(|&first| tab_row(titles, first, width).iter().any(|(tab, ..)| *tab == active)).unwrap_or(active)
}

pub fn draw(frame: &mut Frame, app: &App, area: Rect, help: &mut Help, active: bool) {
    let theme = app.theme;
    let w = area.width.saturating_sub(4).min(MAX_WIDTH);
    let h = area.height.saturating_sub(2).min(MAX_HEIGHT);
    let inner = frame_box(frame, &theme, area, w, h, "Help");
    if inner.height < 4 || inner.width < 16 {
        return;
    }
    let x = inner.x + 1;
    let width = inner.width.saturating_sub(2);
    let searching = help.searching();
    let buf = frame.buffer_mut();

    // The tabs. While a search is showing none of them is the one on display.
    let titles: Vec<&str> = help.tabs.iter().map(|t| t.title).collect();
    let first = first_tab(&titles, help.tab, width as usize);
    let shown = tab_row(&titles, first, width as usize);
    if first > 0 {
        put(buf, x, inner.y, 1, "‹", theme.accent());
    }
    for (tab, at, label) in &shown {
        let style = if *tab == help.tab && !searching { theme.selected().patch(theme.accent()) } else { theme.dim() };
        put(buf, x + *at as u16, inner.y, width.saturating_sub(*at as u16), label, style);
    }
    if shown.last().is_some_and(|(tab, ..)| tab + 1 < titles.len()) {
        put(buf, x + width - 1, inner.y, 1, "›", theme.accent());
    }

    // The search.
    let y = inner.y + 1;
    let found = if searching { help.found().len() } else { 0 };
    let counted = match found {
        1 => "1 line".to_string(),
        n => format!("{n} lines"),
    };
    let mut cursor = None;
    if help.typing {
        let sx = put(buf, x, y, 2, "/", theme.accent()) + 1;
        let field = width.saturating_sub(2).min(40);
        cursor = Some(help.query.render(buf, Rect { x: sx, y, width: field, height: 1 }, theme.selected()));
        if searching {
            let after = sx + field + 2;
            put(buf, after, y, (x + width).saturating_sub(after), &counted, theme.dim());
        }
    } else if searching {
        let sx = put(buf, x, y, width, &format!("/ {}", help.query.value().trim()), theme.accent());
        put(buf, sx + 2, y, (x + width).saturating_sub(sx + 2), &counted, theme.dim());
    } else {
        put(buf, x, y, width, "/ search all tabs", theme.dim());
    }

    // The page: with a row of air above it where there are rows to spare.
    let top = if inner.height >= 12 { inner.y + 3 } else { inner.y + 2 };
    let body = Rect { x, y: top, width, height: inner.bottom().saturating_sub(top + 1) };
    let page = help.layout(body.width as usize);
    let rows = page.height();
    let height = body.height as usize;
    help.scroll = help.scroll.min(rows.saturating_sub(height));
    help.page = height;
    for line in 0..height {
        let y = body.y + line as u16;
        for (c, column) in page.columns.iter().enumerate() {
            let cx = body.x + (c * (page.column_w + GUTTER)) as u16;
            let room = (page.column_w as u16).min(body.right().saturating_sub(cx));
            match column.rows.get(help.scroll + line) {
                Some(Row::Heading(title)) => {
                    put(buf, cx, y, room, title, theme.header());
                }
                Some(Row::Entry { keys, text, off }) => {
                    let key_w = (column.key_w as u16).min(room);
                    put(buf, cx, y, key_w, keys, if *off { theme.dim() } else { theme.key() });
                    let tx = cx + key_w + 2;
                    put(
                        buf,
                        tx,
                        y,
                        (cx + room).saturating_sub(tx),
                        text,
                        if *off { theme.dim() } else { theme.text() },
                    );
                }
                Some(Row::Text(text)) => {
                    put(buf, cx, y, room, text, theme.dim());
                }
                Some(Row::Blank) | None => {}
            }
        }
    }

    // What the keys do here, and where in the page this is when it is longer than the dialog.
    let y = inner.bottom() - 1;
    let hint = if help.typing {
        "type to search · ↑↓ scroll · Enter keep what was found · Esc back to the tabs"
    } else if searching {
        "/ search again · ↑↓ PgUp PgDn scroll · ← → or Esc back to the tabs"
    } else {
        "← → tabs · ↑↓ PgUp PgDn scroll · / search · Esc close"
    };
    let place = if rows > height {
        format!("{}–{} of {rows}", help.scroll + 1, (help.scroll + height).min(rows))
    } else {
        String::new()
    };
    let place_w = place.chars().count() as u16;
    put(buf, x, y, width.saturating_sub(place_w + 2), hint, theme.dim());
    if place_w > 0 && width > place_w {
        put(buf, x + width - place_w, y, place_w, &place, theme.accent());
    }
    if active && let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_that_do_not_fit_scroll_with_the_one_on_display() {
        let titles = ["General", "Capture", "Playback", "Annotate", "Compare", "Signals", "Filter", "Commands"];
        // All of them, each a column apart.
        let all = tab_row(&titles, 0, 120);
        assert_eq!(all.len(), 8);
        assert_eq!((all[0].1, all[0].2.as_str()), (0, " General "));
        assert_eq!(all[1].1, 9);
        // 74 columns, which a screen of 80 leaves the dialog, hold exactly all eight.
        assert_eq!(tab_row(&titles, 0, 74).len(), 8);
        assert_eq!(tab_row(&titles, 0, 73).len(), 7);
        assert_eq!(first_tab(&titles, 7, 120), 0);
        // In a narrow dialog as many as fit, beginning where the one on display is among them.
        let some = tab_row(&titles, 0, 40);
        assert_eq!(some.iter().map(|(tab, ..)| *tab).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!(first_tab(&titles, 3, 40), 0);
        let first = first_tab(&titles, 5, 40);
        let shown: Vec<usize> = tab_row(&titles, first, 40).iter().map(|(tab, ..)| *tab).collect();
        assert!(first > 0 && shown.contains(&5), "{first} {shown:?}");
        // The marks for more on either side have their columns.
        assert!(tab_row(&titles, first, 40).iter().all(|(_, at, label)| *at >= 2 && at + label.chars().count() <= 38));
        // The last one is reached, and a single tab always shows, however narrow.
        assert!(tab_row(&titles, first_tab(&titles, 7, 40), 40).iter().any(|(tab, ..)| *tab == 7));
        assert_eq!(tab_row(&titles, 3, 4).len(), 1);
    }
}
