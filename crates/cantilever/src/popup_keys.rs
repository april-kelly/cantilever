//! Key handling for dialogs.

use std::collections::BTreeMap;
use std::path::PathBuf;

use cantilever_core::frame::MessageKey;
use cantilever_core::project::{
    ByteOrder, Colour, Confidence, DbcEncoding, ExportScope, FLOAT_LENGTHS_TEXT, FloatFormat, Multiplex, SavedFilter,
    SignalAnnotation, is_valid_identifier, sanitize_identifier,
};
use cantilever_core::signal;
use cantilever_core::stats::BitMask;
use cantilever_core::undo::Edit;
use cantilever_dbc::Resolution;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::actions::validate_tag;
use crate::app::App;
use crate::help::Help;
use crate::popup::{
    Bits, ColourTarget, Confirm, ConfirmAction, FieldValue, Form, FormKind, Info, LineKind, Mark, Merge, PickItem,
    Picker, PickerKind, Popup, Prompt, PromptKind, SecretPrompt, TextEdit, TextTarget,
};
use crate::util::{absolute_clean, complete_path, expand_home, parse_bitrate, parse_offset};

/// Whether a dialog stays open after a key press.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    Keep,
    Close,
}

impl App {
    /// Give a key press to the topmost dialog. Returns false when no dialog is open.
    pub fn popup_key(&mut self, key: KeyEvent) -> bool {
        let Some(index) = self.popups.len().checked_sub(1) else { return false };
        let mut popup = self.popups.remove(index);
        let after = match &mut popup {
            Popup::Help(p) => self.help_key(p, key),
            Popup::Info(p) => self.info_key(p, key),
            Popup::Confirm(p) => self.confirm_key(p, key),
            Popup::Prompt(p) => self.prompt_key(p, key),
            Popup::Picker(p) => self.picker_key(p, key),
            Popup::Text(p) => self.text_key(p, key),
            Popup::Form(p) => self.form_key(p, key),
            Popup::Bits(p) => self.bits_key(p, key),
            Popup::Merge(p) => self.merge_key(p, key),
            Popup::Secret(p) => self.secret_key(p, key),
        };
        if after == After::Keep {
            // Dialogs opened by the handler stay on top of this one.
            self.popups.insert(index.min(self.popups.len()), popup);
        }
        // The dialog that just closed may be what queued imports waited for.
        self.advance_imports();
        self.refresh_popups();
        true
    }

    /// Paste text into the topmost dialog's text field.
    pub fn popup_paste(&mut self, text: &str) -> bool {
        match self.popups.last_mut() {
            Some(Popup::Help(h)) if h.typing => {
                h.query.insert_str(text);
                h.scroll = 0;
            }
            Some(Popup::Prompt(p)) => p.input.insert_str(text),
            Some(Popup::Picker(p)) if p.kind.typing() => {
                p.input.insert_str(text);
                p.refilter();
            }
            Some(Popup::Text(t)) => {
                t.area.insert_str(text);
            }
            Some(Popup::Form(f)) => {
                if let Some(FieldValue::Text(t) | FieldValue::Path(t)) =
                    f.fields.get_mut(f.cursor).map(|f| &mut f.value)
                {
                    t.insert_str(text);
                }
            }
            Some(Popup::Secret(p)) => {
                for c in text.chars().filter(|c| !c.is_control()) {
                    p.input.push(c);
                }
                p.error = None;
            }
            Some(_) => {}
            None => return false,
        }
        true
    }

    /// Rebuild list dialogs whose contents may have changed underneath them.
    fn refresh_popups(&mut self) {
        let Some(Popup::Picker(p)) = self.popups.last() else {
            if let Some(Popup::Bits(_)) = self.popups.last()
                && let Some(Popup::Bits(mut bits)) = self.popups.pop()
            {
                self.refresh_suggestions(&mut bits);
                self.popups.push(Popup::Bits(bits));
            }
            return;
        };
        let (kind, cursor) = (p.kind.clone(), p.cursor);
        let reopen: fn(&mut App) = match kind {
            PickerKind::Captures => App::open_captures,
            PickerKind::Bookmarks => App::open_bookmarks,
            PickerKind::TagManager => App::open_tag_manager,
            PickerKind::Nodes => App::open_nodes,
            _ => return,
        };
        self.popups.pop();
        reopen(self);
        if let Some(Popup::Picker(p)) = self.popups.last_mut() {
            p.cursor = cursor.min(p.filtered.len().saturating_sub(1));
        }
    }

    // ------------------------------------------------------------------ help

    fn help_key(&mut self, h: &mut Help, key: KeyEvent) -> After {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = h.page.max(2) - 1;
        if h.typing {
            // Everything that can be typed is searched for; what was found is scrolled with the arrows.
            match key.code {
                KeyCode::Esc => h.turn(0),
                KeyCode::Enter => h.typing = false,
                KeyCode::Up => h.scroll = h.scroll.saturating_sub(1),
                KeyCode::Down => h.scroll += 1,
                KeyCode::PageUp => h.scroll = h.scroll.saturating_sub(page),
                KeyCode::PageDown => h.scroll += page,
                _ => {
                    if h.query.handle_key(&key) {
                        h.scroll = 0;
                    }
                }
            }
            return After::Keep;
        }
        match key.code {
            KeyCode::Char('/') => h.typing = true,
            KeyCode::Char('f') if ctrl => h.typing = true,
            // What a search found is left first, the help after that.
            KeyCode::Esc if h.searching() => h.turn(0),
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('?') => return After::Close,
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => h.turn(-1),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => h.turn(1),
            KeyCode::Up | KeyCode::Char('k') => h.scroll = h.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => h.scroll += 1,
            KeyCode::PageUp => h.scroll = h.scroll.saturating_sub(page),
            KeyCode::PageDown | KeyCode::Char(' ') => h.scroll += page,
            KeyCode::Home | KeyCode::Char('g') => h.scroll = 0,
            // As far down as there is anything: the page keeps it to what there is.
            KeyCode::End | KeyCode::Char('G') => h.scroll = usize::MAX / 2,
            _ => {}
        }
        After::Keep
    }

    // ------------------------------------------------------------------ info

    fn info_key(&mut self, p: &mut Info, key: KeyEvent) -> After {
        let max = p.lines.len().saturating_sub(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => p.scroll = p.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => p.scroll = (p.scroll + 1).min(max),
            KeyCode::PageUp => p.scroll = p.scroll.saturating_sub(15),
            KeyCode::PageDown | KeyCode::Char(' ') => p.scroll = (p.scroll + 15).min(max),
            KeyCode::Home | KeyCode::Char('g') => p.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => p.scroll = max,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('?') => return After::Close,
            _ => {}
        }
        After::Keep
    }

    fn confirm_key(&mut self, p: &mut Confirm, key: KeyEvent) -> After {
        match key.code {
            KeyCode::Esc => After::Close,
            KeyCode::Up => {
                p.scroll = p.scroll.saturating_sub(1);
                After::Keep
            }
            KeyCode::Down => {
                p.scroll = (p.scroll + 1).min(p.lines.len().saturating_sub(1));
                After::Keep
            }
            KeyCode::Char(c) => match p.options.iter().position(|(k, _, _)| k.eq_ignore_ascii_case(&c)) {
                Some(i) => {
                    let action = std::mem::replace(&mut p.options[i].2, ConfirmAction::Nothing);
                    self.confirm(action);
                    After::Close
                }
                None => After::Keep,
            },
            _ => After::Keep,
        }
    }

    // ---------------------------------------------------------------- prompt

    fn prompt_key(&mut self, p: &mut Prompt, key: KeyEvent) -> After {
        match key.code {
            KeyCode::Esc => return After::Close,
            KeyCode::Enter => {
                let text = p.input.value();
                return match self.accept_prompt(p, text.trim()) {
                    Ok(()) => After::Close,
                    Err(e) => {
                        if p.kind == PromptKind::Command {
                            // Like an editor: the command line closes, the error stays.
                            self.error(e);
                            After::Close
                        } else {
                            p.error = Some(e);
                            After::Keep
                        }
                    }
                };
            }
            KeyCode::Tab => {
                self.prompt_complete(p);
                return After::Keep;
            }
            _ => {}
        }
        if p.input.handle_key(&key) {
            p.completions.clear();
            p.error = match p.kind {
                PromptKind::Filter => cantilever_core::Filter::parse(&p.input.value()).err().map(|e| e.to_string()),
                _ => None,
            };
        }
        After::Keep
    }

    fn prompt_complete(&mut self, p: &mut Prompt) {
        let text = p.input.value();
        if p.kind == PromptKind::Command && !text.contains(char::is_whitespace) {
            let options = self.complete_command(&text);
            if let [only] = options.as_slice() {
                p.input.set(&format!("{only} "));
                p.completions.clear();
            } else {
                p.completions = options;
            }
            return;
        }
        if !(p.kind.is_path() || p.kind == PromptKind::Command) {
            return;
        }
        // Complete the last whitespace-separated word as a path.
        let split = text.rfind(char::is_whitespace).map_or(0, |i| i + 1);
        let multi = matches!(p.kind, PromptKind::OpenCapture | PromptKind::Command);
        let (head, word) = if multi { text.split_at(split) } else { ("", text.as_str()) };
        let (candidates, common) = complete_path(word);
        if !candidates.is_empty() {
            p.input.set(&format!("{head}{common}"));
        }
        p.completions = if candidates.len() > 1 {
            candidates
                .iter()
                .map(|c| {
                    let trimmed = c.trim_end_matches('/');
                    let name = trimmed.rsplit('/').next().unwrap_or(trimmed);
                    format!("{name}{}", if c.ends_with('/') { "/" } else { "" })
                })
                .collect()
        } else {
            Vec::new()
        };
    }

    fn accept_prompt(&mut self, p: &mut Prompt, text: &str) -> Result<(), String> {
        let need_path = || -> Result<PathBuf, String> {
            if text.is_empty() { Err("enter a file name".to_string()) } else { Ok(expand_home(text)) }
        };
        match p.kind.clone() {
            PromptKind::Command => self.run_command(text),
            PromptKind::Filter => self.set_filter(text),
            PromptKind::Rename(key) => {
                let result = self.rename_message(key, text);
                if result.is_err() {
                    // Offer the sanitised form for a second Enter.
                    p.input.set(&sanitize_identifier(text));
                }
                result
            }
            PromptKind::GotoTime => self.goto(text),
            PromptKind::BookmarkNote => {
                self.add_bookmark(text);
                Ok(())
            }
            PromptKind::EditBookmark(i) => {
                let note = text.to_string();
                let edit = Edit::diff(&self.project, |p| {
                    if let Some(b) = p.bookmarks.get_mut(i) {
                        b.note = note;
                    }
                });
                self.commit("edit bookmark", edit);
                Ok(())
            }
            PromptKind::OpenCapture => {
                let files: Vec<PathBuf> = text.split_whitespace().map(expand_home).collect();
                self.open_files(&files)
            }
            PromptKind::OpenProject => self.open_project(&need_path()?).map_err(|e| e.to_string()),
            PromptKind::SaveProjectAs { then_quit } => {
                let mut path = need_path()?;
                if path.extension().is_none() {
                    path.set_extension("cantilever.toml");
                }
                self.save_project(&path).map_err(|e| e.to_string())?;
                self.info(format!("Saved {}", path.display()));
                if then_quit {
                    self.quit = true;
                }
                Ok(())
            }
            PromptKind::ImportDbc => self.import_dbc(&need_path()?),
            PromptKind::NamesCsv => self.load_names(&need_path()?),
            PromptKind::Relocate(uid) => {
                let path = need_path()?;
                if !path.is_file() {
                    return Err(format!("no such file: {}", path.display()));
                }
                let slot = self.slot_by_uid(uid).ok_or("the capture is gone")?;
                self.project.captures[slot].path = absolute_clean(&path);
                self.dirty = true;
                self.reload_capture(slot);
                Ok(())
            }
            PromptKind::ExportCsv => {
                let path = need_path()?;
                let csv = self.compare_csv();
                std::fs::write(&path, csv).map_err(|e| format!("{}: {e}", path.display()))?;
                self.info(format!("Wrote {}", path.display()));
                Ok(())
            }
            PromptKind::ExportLog(uid) => {
                let mut path = need_path()?;
                if path.extension().is_none() {
                    path.set_extension("log");
                }
                if path.exists() {
                    return Err(format!("{} already exists: name a file that is not there yet", path.display()));
                }
                let slot = self.slot_by_uid(uid).ok_or("the capture is gone")?;
                self.export_log(slot, &path)
            }
            PromptKind::SaveFilter => {
                if text.is_empty() || text.contains(char::is_whitespace) {
                    return Err("enter a name without spaces".into());
                }
                let expr = self.filter.source().to_string();
                self.project.saved_filters.retain(|f| f.name != text);
                self.project.saved_filters.push(SavedFilter { name: text.to_string(), expr });
                self.dirty = true;
                Ok(())
            }
            PromptKind::NewTag => {
                validate_tag(text)?;
                if self.project.tag(text).is_some() {
                    return Err(format!("the tag `{text}` already exists"));
                }
                let edit = Edit::diff(&self.project, |p| {
                    p.ensure_tag(text);
                });
                self.commit("new tag", edit);
                Ok(())
            }
            PromptKind::RenameTag(old) => {
                validate_tag(text)?;
                let merged = self.project.tag(text).is_some() && text != old;
                let edit = Edit::diff(&self.project, |p| p.rename_tag(&old, text));
                self.commit("rename tag", edit);
                // The filter in use follows the rename too.
                let active = cantilever_core::project::rename_tag_in_filter(self.filter.source(), &old, text);
                if active != self.filter.source() {
                    let _ = self.set_filter(&active);
                }
                if merged {
                    self.info(format!("Merged `{old}` into `{text}`"));
                }
                Ok(())
            }
            PromptKind::Note { key, span } => {
                let note = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let edit = Edit::message(&self.project, key, |m| {
                    if note.is_empty() {
                        m.byte_notes.remove(&span);
                    } else {
                        m.byte_notes.insert(span, note);
                    }
                });
                self.commit("note", edit);
                Ok(())
            }
            PromptKind::Signal { key, row, field } => {
                let result = self.set_signal_field(key, row, field, text);
                if result.is_err() && field == crate::signals::SignalField::Name {
                    // Offer the sanitised form for a second Enter.
                    p.input.set(&sanitize_identifier(text));
                }
                result
            }
            PromptKind::SpnName(spn) => {
                self.name_spn(spn, text);
                Ok(())
            }
            PromptKind::ImportDtc => self.import_dtcs(&need_path()?),
            PromptKind::ExportDtc => self.export_dtcs(&need_path()?),
            PromptKind::DtcFind => {
                self.set_dtc_query(text);
                Ok(())
            }
        }
    }

    // ---------------------------------------------------------------- picker

    fn picker_key(&mut self, p: &mut Picker, key: KeyEvent) -> After {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return After::Close,
            KeyCode::Up => p.move_cursor(-1),
            KeyCode::Down => p.move_cursor(1),
            KeyCode::Char('p') if ctrl => p.move_cursor(-1),
            KeyCode::Char('n') if ctrl => p.move_cursor(1),
            KeyCode::PageUp => p.move_cursor(-10),
            KeyCode::PageDown => p.move_cursor(10),
            _ => return self.picker_kind_key(p, key),
        }
        After::Keep
    }

    fn picker_kind_key(&mut self, p: &mut Picker, key: KeyEvent) -> After {
        let current = p.current();
        match p.kind.clone() {
            PickerKind::Tags { keys, signal } => match key.code {
                KeyCode::Char(' ') => {
                    if let Some(i) = current {
                        p.items[i].mark = if p.items[i].mark == Mark::On { Mark::Off } else { Mark::On };
                        p.touched = true;
                    }
                    After::Keep
                }
                KeyCode::Enter => {
                    // Typed text names a tag to add, unless tags were toggled by hand.
                    if let Some(query) = p.creates() {
                        if let Err(e) = validate_tag(&query) {
                            self.error(e);
                            return After::Keep;
                        }
                        p.items.push(PickItem { label: query, detail: "new".into(), colour: None, mark: Mark::On });
                    } else if !p.touched
                        && let Some(i) = p.exact()
                    {
                        p.items[i].mark = Mark::On;
                    }
                    self.apply_tags(&keys, signal, &p.items);
                    After::Close
                }
                KeyCode::Delete => {
                    // The tag itself, wherever it is in use: this list is where a name is seen to be wrong.
                    if let Some(name) = current.map(|i| p.items[i].label.clone()) {
                        self.ask_delete_tag(&name);
                    }
                    After::Keep
                }
                _ => {
                    if p.input.handle_key(&key) {
                        p.refilter();
                    }
                    After::Keep
                }
            },
            PickerKind::Transmitter { keys } => match key.code {
                KeyCode::Enter => {
                    let query = p.input.value().trim().to_string();
                    let choice: Option<String> = match current {
                        Some(0) if query.is_empty() => None,
                        Some(i) => Some(p.items[i].label.clone()).filter(|l| l != "(none)"),
                        None if query.is_empty() => return After::Keep,
                        None => {
                            if !is_valid_identifier(&query) {
                                p.input.set(&sanitize_identifier(&query));
                                p.refilter();
                                self.error("Node names must be DBC identifiers; a suggestion was filled in");
                                return After::Keep;
                            }
                            Some(query)
                        }
                    };
                    let edit = Edit::diff(&self.project, |pr| {
                        if let Some(name) = &choice {
                            pr.ensure_node(name);
                        }
                        for k in &keys {
                            pr.messages.entry(*k).or_default().transmitter = choice.clone();
                        }
                    });
                    self.commit("set transmitter", edit);
                    After::Close
                }
                _ => {
                    if p.input.handle_key(&key) {
                        p.refilter();
                    }
                    After::Keep
                }
            },
            PickerKind::Captures => self.captures_key(current, key),
            PickerKind::Bookmarks => match key.code {
                KeyCode::Enter => {
                    if let Some(t) =
                        current.and_then(|i| self.project.bookmarks.get(i)).and_then(|b| self.bookmark_time(b))
                    {
                        self.engine.seek(t);
                    }
                    After::Close
                }
                KeyCode::Char('d') | KeyCode::Delete => {
                    if let Some(i) = current {
                        let edit = Edit::diff(&self.project, |p| {
                            if i < p.bookmarks.len() {
                                p.bookmarks.remove(i);
                            }
                        });
                        self.commit("delete bookmark", edit);
                    }
                    After::Keep
                }
                KeyCode::Char('e') => {
                    if let Some(i) = current {
                        let note = self.project.bookmarks.get(i).map(|b| b.note.clone()).unwrap_or_default();
                        self.popups.push(Popup::prompt("Bookmark note", "", &note, PromptKind::EditBookmark(i)));
                    }
                    After::Keep
                }
                _ => After::Keep,
            },
            PickerKind::Filters => match key.code {
                KeyCode::Enter => {
                    if let Some(expr) = current.and_then(|i| self.project.saved_filters.get(i)).map(|f| f.expr.clone())
                        && let Err(e) = self.set_filter(&expr)
                    {
                        self.error(e);
                    }
                    After::Close
                }
                KeyCode::Delete => {
                    if let Some(i) = current.filter(|&i| i < self.project.saved_filters.len()) {
                        self.project.saved_filters.remove(i);
                        self.dirty = true;
                        p.items.remove(i);
                        p.refilter();
                    }
                    After::Keep
                }
                _ => {
                    if p.input.handle_key(&key) {
                        p.refilter();
                    }
                    After::Keep
                }
            },
            PickerKind::TagManager => {
                let name = current.and_then(|i| self.project.tags.get(i)).map(|t| t.name.clone());
                match (key.code, name) {
                    (KeyCode::Enter, _) => After::Close,
                    (KeyCode::Char('n'), _) => {
                        self.popups.push(Popup::prompt("New tag", "no spaces or commas", "", PromptKind::NewTag));
                        After::Keep
                    }
                    (KeyCode::Char('r'), Some(name)) => {
                        self.popups.push(Popup::prompt(
                            &format!("Rename tag `{name}`"),
                            "renaming onto an existing tag merges them",
                            &name,
                            PromptKind::RenameTag(name.clone()),
                        ));
                        After::Keep
                    }
                    (KeyCode::Char('c'), Some(name)) => {
                        self.open_colour_picker(ColourTarget::Tag(name));
                        After::Keep
                    }
                    (KeyCode::Char('e'), Some(name)) => {
                        let text = self.project.tag(&name).and_then(|t| t.description.clone()).unwrap_or_default();
                        self.open_text(format!("Describe tag `{name}`"), &text, None, TextTarget::Tag(name));
                        After::Keep
                    }
                    (KeyCode::Char('d') | KeyCode::Delete, Some(name)) => {
                        self.ask_delete_tag(&name);
                        After::Keep
                    }
                    _ => After::Keep,
                }
            }
            PickerKind::Nodes => {
                let name = current.and_then(|i| self.project.nodes.get(i)).map(|n| n.name.clone());
                match (key.code, name) {
                    (KeyCode::Enter, _) => After::Close,
                    (KeyCode::Char('e'), Some(name)) => {
                        let text = self.project.node(&name).and_then(|n| n.description.clone()).unwrap_or_default();
                        self.open_text(format!("Describe node `{name}`"), &text, None, TextTarget::Node(name));
                        After::Keep
                    }
                    (KeyCode::Char('d') | KeyCode::Delete, Some(name)) => {
                        self.popups.push(Popup::Confirm(Confirm {
                            title: "Delete node".into(),
                            lines: vec![(
                                LineKind::Normal,
                                format!("Delete node `{name}` and clear it from messages?"),
                            )],
                            options: vec![('y', "delete".into(), ConfirmAction::DeleteNode(name))],
                            scroll: 0,
                        }));
                        After::Keep
                    }
                    _ => After::Keep,
                }
            }
            PickerKind::Colour(target) => match key.code {
                KeyCode::Enter => {
                    let Some(colour) = current.and_then(|i| Colour::NAMED.get(i)).map(|(_, c)| *c) else {
                        return After::Close;
                    };
                    match target {
                        ColourTarget::Tag(name) => {
                            let edit = Edit::diff(&self.project, |p| {
                                if let Some(t) = p.tags.iter_mut().find(|t| t.name == name) {
                                    t.colour = colour;
                                }
                            });
                            self.commit("tag colour", edit);
                        }
                        ColourTarget::Capture(uid) => {
                            if let Some(slot) = self.slot_by_uid(uid) {
                                self.project.captures[slot].colour = colour;
                                self.dirty = true;
                            }
                        }
                    }
                    After::Close
                }
                _ => After::Keep,
            },
        }
    }

    fn captures_key(&mut self, current: Option<usize>, key: KeyEvent) -> After {
        let slot = current.filter(|&i| i < self.slots.len());
        match (key.code, slot) {
            (KeyCode::Char('a'), _) => {
                self.dispatch(crate::keymap::Action::Open);
                After::Keep
            }
            (KeyCode::Char('l'), _) => {
                self.live_key();
                After::Keep
            }
            (KeyCode::Enter, Some(slot)) => match self.show_capture(slot) {
                true => After::Close,
                false => After::Keep,
            },
            (KeyCode::Char(' '), Some(slot)) => {
                // The mark in the list says it: no need for a word on the status line.
                self.slots[slot].selected = !self.slots[slot].selected;
                self.apply_mode();
                After::Keep
            }
            (KeyCode::Char('e'), Some(slot)) => {
                self.open_capture_settings(slot);
                After::Keep
            }
            (KeyCode::Char('c'), Some(slot)) => {
                self.open_colour_picker(ColourTarget::Capture(self.slots[slot].uid));
                After::Keep
            }
            (KeyCode::Char('r'), Some(slot)) => {
                self.reload_capture(slot);
                After::Keep
            }
            (KeyCode::Char('R'), Some(slot)) => {
                self.ask_relocate(slot);
                After::Keep
            }
            (KeyCode::Char('s'), Some(slot)) => {
                if let Err(e) = self.split_interfaces(slot) {
                    self.error(e);
                }
                After::Keep
            }
            (KeyCode::Char('*'), Some(slot)) => {
                self.set_reference(slot);
                After::Keep
            }
            (KeyCode::Char('i'), Some(slot)) => {
                self.capture_info(slot);
                After::Keep
            }
            (KeyCode::Char('w'), Some(slot)) => {
                self.ask_export_log(slot);
                After::Keep
            }
            (KeyCode::Char('d') | KeyCode::Delete, Some(slot)) => {
                self.ask_remove_capture(slot);
                After::Keep
            }
            _ => After::Keep,
        }
    }

    /// Apply the marks of a tag picker as one edit.
    fn apply_tags(&mut self, keys: &[MessageKey], signal: Option<usize>, items: &[PickItem]) {
        let edit = Edit::diff(&self.project, |p| {
            for it in items {
                if it.mark == Mark::On {
                    p.ensure_tag(&it.label);
                }
            }
            for key in keys {
                let m = p.messages.entry(*key).or_default();
                let set = match signal {
                    Some(i) => match m.signals.get_mut(i) {
                        Some(s) => &mut s.tags,
                        None => continue,
                    },
                    None => &mut m.tags,
                };
                for it in items {
                    match it.mark {
                        Mark::On => {
                            set.insert(it.label.clone());
                        }
                        Mark::Off => {
                            set.remove(&it.label);
                        }
                        Mark::Partial | Mark::None => {}
                    }
                }
            }
        });
        if self.commit("tag", edit) {
            self.marked.clear();
        }
    }

    // ------------------------------------------------------------------ text

    fn text_key(&mut self, t: &mut TextEdit, key: KeyEvent) -> After {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let digit = |c: char| c.to_digit(10).and_then(|d| Confidence::from_index((d as usize).wrapping_sub(1)));
        match key.code {
            KeyCode::Esc => return After::Close,
            KeyCode::Char('s') if ctrl => {
                self.save_text(t);
                return After::Close;
            }
            KeyCode::Tab if t.confidence.is_some() => {
                t.conf_focus = !t.conf_focus;
                return After::Keep;
            }
            KeyCode::Char(c) if alt && t.confidence.is_some() && digit(c).is_some() => {
                t.confidence = digit(c);
                return After::Keep;
            }
            _ => {}
        }
        if t.conf_focus {
            let cur = t.confidence.unwrap_or_default().index();
            match key.code {
                KeyCode::Char(c) if digit(c).is_some() => t.confidence = digit(c),
                KeyCode::Left | KeyCode::Char('h') => t.confidence = Confidence::from_index(cur.saturating_sub(1)),
                KeyCode::Right | KeyCode::Char('l') => t.confidence = Confidence::from_index((cur + 1).min(3)),
                KeyCode::Enter => {
                    self.save_text(t);
                    return After::Close;
                }
                _ => {}
            }
        } else {
            t.area.input(key);
        }
        After::Keep
    }

    fn save_text(&mut self, t: &TextEdit) {
        let text = t.area.lines().join("\n");
        let text = text.trim_end().to_string();
        let value = (!text.is_empty()).then_some(text);
        let confidence = t.confidence.unwrap_or_default();
        let edit = match &t.target {
            TextTarget::Message(key) => Edit::message(&self.project, *key, |m| {
                m.description = value.clone();
                m.confidence = confidence;
            }),
            TextTarget::Signal { key, index } => Edit::message(&self.project, *key, |m| {
                if let Some(s) = m.signals.get_mut(*index) {
                    s.description = value.clone();
                    s.confidence = confidence;
                }
            }),
            TextTarget::Tag(name) => Edit::diff(&self.project, |p| {
                if let Some(tag) = p.tags.iter_mut().find(|x| &x.name == name) {
                    tag.description = value.clone();
                }
            }),
            TextTarget::Node(name) => Edit::diff(&self.project, |p| {
                if let Some(node) = p.nodes.iter_mut().find(|x| &x.name == name) {
                    node.description = value.clone();
                }
            }),
            TextTarget::Dtc(id) => {
                Edit::diff(&self.project, |p| p.edit_dtc(*id, |def| def.description = value.clone()))
            }
        };
        self.commit("describe", edit);
    }

    // ------------------------------------------------------------------ form

    fn form_key(&mut self, f: &mut Form, key: KeyEvent) -> After {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let n = f.fields.len();
        if let FormKind::Live(setup) = &f.kind {
            // While the interface is being set up there is nothing to edit, only to give up on.
            if setup.busy.is_some() {
                if key.code == KeyCode::Esc {
                    self.cancel_live_setup(f);
                }
                return After::Keep;
            }
            if (ctrl && key.code == KeyCode::Char('r')) || key.code == KeyCode::F(5) {
                self.rescan_live(f);
                return After::Keep;
            }
        }
        let interface = f.choice("iface");
        match key.code {
            KeyCode::Esc => return After::Close,
            KeyCode::Enter => return self.form_accept(f),
            KeyCode::Char('s') if ctrl => return self.form_accept(f),
            KeyCode::Up | KeyCode::BackTab => {
                f.cursor = (f.cursor + n - 1) % n;
                return After::Keep;
            }
            KeyCode::Down => {
                f.cursor = (f.cursor + 1) % n;
                return After::Keep;
            }
            KeyCode::Char('o') if alt && matches!(f.kind, FormKind::Signal { .. }) => {
                toggle_order(f);
                return After::Keep;
            }
            _ => {}
        }
        let is_order = f.fields[f.cursor].id == "order";
        let mut order_toggled = false;
        match &mut f.fields[f.cursor].value {
            FieldValue::Path(t) if key.code == KeyCode::Tab => {
                let (candidates, common) = complete_path(&t.value());
                if candidates.is_empty() || common == t.value() {
                    f.cursor = (f.cursor + 1) % n;
                } else {
                    t.set(&common);
                }
            }
            _ if key.code == KeyCode::Tab => f.cursor = (f.cursor + 1) % n,
            FieldValue::Text(t) | FieldValue::Path(t) => {
                if t.handle_key(&key) {
                    f.error = None;
                }
            }
            FieldValue::Choice(options, i) => match key.code {
                KeyCode::Left => *i = (*i + options.len() - 1) % options.len(),
                KeyCode::Right | KeyCode::Char(' ') => *i = (*i + 1) % options.len(),
                KeyCode::Char('o') if is_order => order_toggled = true,
                _ => {}
            },
            FieldValue::Bool(b) => match key.code {
                KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => *b = !*b,
                KeyCode::Char('y') => *b = true,
                KeyCode::Char('n') => *b = false,
                _ => {}
            },
        }
        if is_order && (order_toggled || matches!(key.code, KeyCode::Left | KeyCode::Right | KeyCode::Char(' '))) {
            if order_toggled {
                toggle_order(f);
            } else {
                // The choice already changed; fix up the start bit for the new order.
                f.toggle_choice("order");
                toggle_order(f);
            }
        }
        if matches!(f.kind, FormKind::Live(_)) && f.choice("iface") != interface {
            // Another interface: show how that one is set.
            f.error = None;
            self.fill_live_form(f, f.choice("iface"));
        }
        After::Keep
    }

    fn form_accept(&mut self, f: &mut Form) -> After {
        let close = |()| true;
        let result = match &f.kind {
            FormKind::Signal { key, index } => {
                let (key, index) = (*key, *index);
                self.accept_signal(f, key, index).map(close)
            }
            FormKind::Capture { uid } => {
                let uid = *uid;
                self.accept_capture(f, uid).map(close)
            }
            FormKind::Export => self.accept_export(f).map(close),
            FormKind::Live(_) => self.accept_live(f),
            FormKind::Dtc { id } => {
                let id = *id;
                self.accept_dtc(f, id).map(close)
            }
        };
        match result {
            Ok(true) => After::Close,
            Ok(false) => After::Keep,
            Err(e) => {
                f.error = Some(e);
                After::Keep
            }
        }
    }

    // ---------------------------------------------------------------- secret

    fn secret_key(&mut self, p: &mut SecretPrompt, key: KeyEvent) -> After {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => {
                // What was typed is wiped with the dialog.
                self.sudo_declined(p.ticket);
                return After::Close;
            }
            KeyCode::Enter if p.input.is_empty() => p.error = Some("Nothing was typed. Esc gives up.".into()),
            KeyCode::Enter => {
                // The dialog keeps nothing: what was typed goes on to sudo and is wiped there.
                let answer = std::mem::take(&mut p.input);
                p.error = None;
                if p.asked {
                    // This dialog is out of the list while it handles a key: its own state is set here.
                    p.asked = false;
                    p.sent = self
                        .live_job
                        .as_ref()
                        .is_some_and(|job| job.ticket == p.ticket && job.answers.send(answer).is_ok());
                } else {
                    p.ready = Some(answer);
                }
            }
            KeyCode::Backspace => p.input.pop(),
            KeyCode::Char('u') if ctrl => p.input.clear(),
            KeyCode::Char(c) if !ctrl && !alt => {
                if p.input.push(c) {
                    p.error = None;
                } else {
                    p.error = Some("That is as long as it can be.".into());
                }
            }
            _ => {}
        }
        After::Keep
    }

    fn accept_signal(&mut self, f: &mut Form, key: MessageKey, index: Option<usize>) -> Result<(), String> {
        let existing = index.and_then(|i| self.project.annotation(key).and_then(|m| m.signals.get(i)).cloned());
        let sig = match signal_from_form(f, existing.as_ref()) {
            Ok(s) => s,
            Err((field, msg)) => {
                f.focus(field);
                if field == "name" {
                    let fixed = sanitize_identifier(&f.text("name"));
                    f.set_text("name", &fixed);
                }
                return Err(msg);
            }
        };
        if let Some(len) = self.max_len(key)
            && !signal::fits(sig.start_bit, sig.length, sig.byte_order, len as usize)
        {
            f.focus("start");
            return Err(format!("these bits do not fit in the {len}-byte payload of this message"));
        }
        let clash = self
            .project
            .annotation(key)
            .is_some_and(|m| m.signals.iter().enumerate().any(|(i, s)| Some(i) != index && s.name == sig.name));
        if clash {
            f.focus("name");
            return Err(format!("this message already has a signal named `{}`", sig.name));
        }
        let name = sig.name.clone();
        let edit = Edit::message(&self.project, key, |m| match index {
            Some(i) if i < m.signals.len() => m.signals[i] = sig,
            _ => m.signals.push(sig),
        });
        if self.commit(if index.is_some() { "edit signal" } else { "add signal" }, edit) {
            self.info(format!("Signal `{name}` saved"));
        }
        self.warn_overlaps(key);
        Ok(())
    }

    fn accept_capture(&mut self, f: &Form, uid: u64) -> Result<(), String> {
        let slot = self.slot_by_uid(uid).ok_or("the capture is gone")?;
        let offset = parse_offset(&f.text("offset")).ok_or("offset: enter a time such as -1.25s or +250ms")?;
        let bitrate = match f.text("bitrate").as_str() {
            "" => None,
            t => Some(parse_bitrate(t).ok_or("bitrate: enter bit/s such as 500000 or 500k")?),
        };
        self.rename_capture(slot, &f.text("label"))?;
        let cref = &mut self.project.captures[slot];
        cref.colour = Colour::NAMED[f.choice("colour").min(Colour::NAMED.len() - 1)].1;
        cref.bitrate = bitrate;
        let moved = cref.offset_us != offset;
        cref.offset_us = offset;
        self.dirty = true;
        if moved {
            self.update_shifts();
        }
        Ok(())
    }

    fn accept_export(&mut self, f: &Form) -> Result<(), String> {
        let output = f.text("output");
        if output.is_empty() {
            return Err("enter an output file".into());
        }
        let scope = match f.choice("scope") {
            0 => ExportScope::Annotated,
            1 => {
                let tag = f.text("tag");
                if self.project.tag(&tag).is_none() {
                    return Err(format!("there is no tag `{tag}`"));
                }
                ExportScope::Tagged(tag)
            }
            _ => {
                if self.filter.is_all() {
                    return Err("there is no filter set; choose another scope or set one with /".into());
                }
                ExportScope::Filter(self.filter.source().to_string())
            }
        };
        let mut path = expand_home(&output);
        if path.extension().is_none() {
            path.set_extension("dbc");
        }
        let mut settings = self.project.dbc_settings.clone();
        settings.scope = scope;
        settings.include_guesses = f.flag("guesses");
        settings.include_stubs = f.flag("stubs");
        settings.emit_cycle_time = f.flag("cycle");
        settings.encoding = [DbcEncoding::Auto, DbcEncoding::Utf8, DbcEncoding::Cp1252][f.choice("encoding").min(2)];
        settings.output = Some(std::path::absolute(&path).unwrap_or_else(|_| path.clone()));
        if settings != self.project.dbc_settings {
            self.project.dbc_settings = settings;
            self.dirty = true;
        }
        self.export_dbc(&path);
        Ok(())
    }

    // ------------------------------------------------------------------ bits

    /// Signal of `key` covering `bit`, as an index.
    fn signal_at(&self, key: MessageKey, bit: usize) -> Option<usize> {
        self.project
            .annotation(key)?
            .signals
            .iter()
            .position(|s| signal::signal_mask(s.start_bit, s.length, s.byte_order).is_some_and(|m: BitMask| m.get(bit)))
    }

    fn bits_key(&mut self, b: &mut Bits, key: KeyEvent) -> After {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let cursor_bit = b.sel.byte * 8 + b.sel.bit as usize;
        match key.code {
            KeyCode::Esc => {
                if b.sel.is_selecting() {
                    b.sel.clear();
                } else {
                    return After::Close;
                }
            }
            KeyCode::Char('q') | KeyCode::Char('B') => return After::Close,
            KeyCode::Left | KeyCode::Char('h') => b.sel.move_by(-1, 0),
            KeyCode::Right | KeyCode::Char('l') => b.sel.move_by(1, 0),
            KeyCode::Up | KeyCode::Char('k') => b.sel.move_by(0, -1),
            KeyCode::Down | KeyCode::Char('j') => b.sel.move_by(0, 1),
            KeyCode::Char('v') => b.sel.toggle_select(false),
            KeyCode::Char('V') => b.sel.toggle_select(true),
            KeyCode::Char('o') => b.sel.order = b.sel.order.toggled(),
            KeyCode::Char('S') | KeyCode::Enter => {
                if !b.sel.is_selecting()
                    && let Some(i) = self.signal_at(b.key, cursor_bit)
                {
                    self.open_signal_form(b.key, Some(i), None);
                } else {
                    let (start, length) = b.sel.range();
                    self.new_signal(b.key, start, length, b.sel.order);
                    b.sel.clear();
                }
            }
            KeyCode::Char('d') => {
                let existing = (!b.sel.is_selecting())
                    .then(|| {
                        self.project
                            .annotation(b.key)
                            .and_then(|m| m.byte_notes.keys().find(|s| s.contains(cursor_bit as u16)).copied())
                    })
                    .flatten();
                let span = existing.unwrap_or_else(|| {
                    if b.sel.is_selecting() {
                        b.sel.span()
                    } else {
                        cantilever_core::project::BitSpan::byte(b.sel.byte as u8)
                    }
                });
                self.open_note(b.key, span);
                b.sel.clear();
            }
            KeyCode::Char('x') | KeyCode::Delete => {
                let signal = self.signal_at(b.key, cursor_bit);
                let edit = Edit::message(&self.project, b.key, |m| match signal {
                    Some(i) => {
                        m.signals.remove(i);
                    }
                    None => {
                        let span = m.byte_notes.keys().find(|s| s.contains(cursor_bit as u16)).copied();
                        if let Some(span) = span {
                            m.byte_notes.remove(&span);
                        }
                    }
                });
                if !self.commit("delete", edit) {
                    self.info("Nothing under the cursor to delete");
                }
            }
            KeyCode::Tab => {
                if !b.suggestions.is_empty() {
                    b.sug = (b.sug + 1) % b.suggestions.len();
                    b.sel.select_span(b.suggestions[b.sug].span());
                }
            }
            KeyCode::BackTab => {
                if !b.suggestions.is_empty() {
                    b.sug = (b.sug + b.suggestions.len() - 1) % b.suggestions.len();
                    b.sel.select_span(b.suggestions[b.sug].span());
                }
            }
            KeyCode::Char('a') => match b.suggestions.get(b.sug).cloned() {
                Some(s) => {
                    let edit = Edit::message(&self.project, b.key, |m| {
                        s.apply(m);
                    });
                    if self.commit("accept suggestion", edit) {
                        self.info(format!("Accepted: {}", s.describe()));
                        b.sel.clear();
                    } else {
                        b.sel.select_span(s.span());
                        self.info("Selected the bits that differ — S makes a signal, d a note");
                    }
                }
                None => self.info("No suggestions for this message"),
            },
            KeyCode::Char('c') => {
                let with_key: Vec<usize> =
                    self.ready_slots().into_iter().filter(|&s| self.capture(s).unwrap().contains(b.key)).collect();
                if let Some(pos) = with_key.iter().position(|&s| s == b.slot) {
                    b.slot = with_key[(pos + 1) % with_key.len()];
                }
            }
            KeyCode::Char(' ') => self.engine.toggle_play(),
            KeyCode::Char(',') => {
                self.engine.step_frame(false);
            }
            KeyCode::Char('.') => {
                self.engine.step_frame(true);
            }
            KeyCode::Char('<') | KeyCode::Char('>') => {
                if let Some(src) = self.source(b.slot) {
                    self.engine.step_key(src, b.key, key.code == KeyCode::Char('>'));
                }
            }
            KeyCode::Char('u') => self.undo(),
            KeyCode::Char('r') if ctrl => self.redo(),
            KeyCode::Char('?') => self.open_help_on(crate::help::ANNOTATE, ""),
            _ => {}
        }
        After::Keep
    }

    // ----------------------------------------------------------------- merge

    fn merge_key(&mut self, m: &mut Merge, key: KeyEvent) -> After {
        let n = m.plan.conflicts.len();
        let set = |m: &mut Merge, r: Resolution, all: bool| {
            if all {
                m.resolutions.iter_mut().for_each(|x| *x = r);
            } else if let Some(x) = m.resolutions.get_mut(m.cursor) {
                *x = r;
            }
        };
        match key.code {
            KeyCode::Esc => {
                self.info("Import cancelled");
                return After::Close;
            }
            KeyCode::Enter => {
                self.finish_import(&m.path.clone(), &m.imported, &m.plan, &m.resolutions);
                return After::Close;
            }
            KeyCode::Up | KeyCode::Char('k') => m.cursor = m.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => m.cursor = (m.cursor + 1).min(n.saturating_sub(1)),
            KeyCode::Char('m') => set(m, Resolution::KeepMine, false),
            KeyCode::Char('t') => set(m, Resolution::TakeTheirs, false),
            KeyCode::Char('b') => set(m, Resolution::KeepBoth, false),
            KeyCode::Char('M') => set(m, Resolution::KeepMine, true),
            KeyCode::Char('T') => set(m, Resolution::TakeTheirs, true),
            KeyCode::Char('B') => set(m, Resolution::KeepBoth, true),
            _ => {}
        }
        After::Keep
    }
}

/// Flip the byte order of a signal form, keeping the same bytes when the
/// signal covers whole bytes and the same least significant bit otherwise.
fn toggle_order(f: &mut Form) {
    let old = if f.choice("order") == 0 { ByteOrder::Intel } else { ByteOrder::Motorola };
    let new = old.toggled();
    let layout = (|| {
        let dbc: u16 = f.text("start").parse().ok()?;
        let length: u16 = f.text("length").parse().ok().filter(|l| (1..=64).contains(l))?;
        let start = signal::from_dbc_start_bit(dbc, length, old)?;
        signal::dbc_start_bit(signal::reordered(start, length, old)?, length, new)
    })();
    f.toggle_choice("order");
    if let Some(dbc) = layout {
        f.set_text("start", &dbc.to_string());
    }
}

/// Parse `0=Off, 1=On` into a value table.
pub fn parse_value_table(text: &str) -> Result<BTreeMap<i64, String>, String> {
    let mut out = BTreeMap::new();
    for part in text.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').ok_or_else(|| format!("`{part}` should look like 1=On"))?;
        let k = k.trim();
        let value = match k.strip_prefix("0x").or_else(|| k.strip_prefix("0X")) {
            Some(h) => i64::from_str_radix(h, 16).ok(),
            None => k.parse().ok(),
        }
        .ok_or_else(|| format!("`{k}` is not an integer"))?;
        let label = v.trim();
        if label.is_empty() {
            return Err(format!("value {value} has no label"));
        }
        out.insert(value, label.to_string());
    }
    Ok(out)
}

/// Build a signal from the editor's fields. Errors name the offending field.
pub fn signal_from_form(
    f: &Form,
    existing: Option<&SignalAnnotation>,
) -> Result<SignalAnnotation, (&'static str, String)> {
    let name = f.text("name");
    if !is_valid_identifier(&name) {
        return Err((
            "name",
            "names use letters, digits and _ and cannot start with a digit; a suggestion was filled in".into(),
        ));
    }
    let order = if f.choice("order") == 0 { ByteOrder::Intel } else { ByteOrder::Motorola };
    let length: u16 = f
        .text("length")
        .parse()
        .ok()
        .filter(|l| (1..=64).contains(l))
        .ok_or(("length", "length must be between 1 and 64 bits".to_string()))?;
    let dbc_start: u16 = f
        .text("start")
        .parse()
        .ok()
        .filter(|s| *s < 512)
        .ok_or(("start", "start bit must be a number below 512".to_string()))?;
    let start = signal::from_dbc_start_bit(dbc_start, length, order)
        .filter(|s| signal::signal_bits(*s, length, order).is_some())
        .ok_or(("start", "a Motorola signal of this length cannot start at this bit".to_string()))?;
    let number = |id: &'static str| -> Result<f64, (&'static str, String)> {
        f.text(id).parse::<f64>().ok().filter(|v| v.is_finite()).ok_or((id, format!("{id} must be a number")))
    };
    let optional = |id: &'static str| -> Result<Option<f64>, (&'static str, String)> {
        if f.text(id).is_empty() { Ok(None) } else { number(id).map(Some) }
    };
    let multiplex = match f.text("mux").as_str() {
        "" => None,
        t => Some(t.parse::<Multiplex>().map_err(|e| ("mux", e))?),
    };
    let spn = match f.text("spn").as_str() {
        "" => None,
        t => Some(
            t.parse::<u32>()
                .ok()
                .filter(|s| *s > 0 && *s < 1 << 19)
                .ok_or(("spn", "SPN must be 1-524287".to_string()))?,
        ),
    };
    let receivers: Vec<String> =
        f.text("receivers").split([',', ' ']).map(str::trim).filter(|r| !r.is_empty()).map(str::to_string).collect();
    if let Some(bad) = receivers.iter().find(|r| !is_valid_identifier(r)) {
        return Err(("receivers", format!("`{bad}` is not a valid node name")));
    }
    let mut sig = existing.cloned().unwrap_or_else(|| SignalAnnotation::new("", 0, 1, order));
    sig.name = name;
    sig.start_bit = start;
    sig.length = length;
    sig.byte_order = order;
    sig.signed = f.choice("type") == 1;
    sig.float = f.choice("type") == 2;
    if !sig.has_valid_width() {
        return Err(("length", format!("a float is {FLOAT_LENGTHS_TEXT} bits long")));
    }
    // Only a float shorter than 32 bits has an exponent to choose; for anything else the field says nothing.
    let exponents = FloatFormat::exponents(length).filter(|range| sig.float && range.start() != range.end());
    sig.exponent_bits = match (f.text("exponent").as_str(), exponents) {
        ("", _) | (_, None) => None,
        (text, Some(range)) => Some(text.parse::<u8>().ok().filter(|e| range.contains(e)).ok_or_else(|| {
            ("exponent", format!("the exponent of a {length}-bit float has {} to {} bits", range.start(), range.end()))
        })?),
    };
    sig.tidy();
    sig.factor = number("factor")?;
    sig.offset = number("offset")?;
    sig.min = optional("min")?;
    sig.max = optional("max")?;
    let unit = f.text("unit");
    sig.unit = (!unit.is_empty()).then_some(unit);
    sig.value_table = parse_value_table(&f.text("values")).map_err(|e| ("values", e))?;
    sig.multiplex = multiplex;
    sig.receivers = receivers;
    sig.spn = spn;
    sig.confidence = Confidence::from_index(f.choice("confidence")).unwrap_or_default();
    sig.export = f.flag("export");
    // A one-line edit keeps a multi-line description unless the text changed.
    let description = f.text("description");
    let unchanged = existing.and_then(|e| e.description.as_ref()).is_some_and(|d| d.replace('\n', " ") == description);
    if !unchanged {
        sig.description = (!description.is_empty()).then_some(description);
    }
    Ok(sig)
}

/// Used by the UI to preview a signal while it is being edited.
pub fn preview_signal(f: &Form) -> Option<SignalAnnotation> {
    signal_from_form(f, None).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::popup::Field;

    fn form(start: &str, length: &str, motorola: bool) -> Form {
        Form {
            title: String::new(),
            kind: FormKind::Signal { key: MessageKey::standard(1), index: None },
            fields: vec![
                Field::text("name", "", "Sig", ""),
                Field::text("start", "", start, ""),
                Field::text("length", "", length, ""),
                Field::choice("order", "", &["Intel", "Motorola"], motorola as usize, ""),
                Field::choice("type", "", &["unsigned", "signed", "float"], 0, ""),
                Field::text("exponent", "", "", ""),
                Field::text("factor", "", "1", ""),
                Field::text("offset", "", "0", ""),
                Field::text("min", "", "", ""),
                Field::text("max", "", "", ""),
                Field::text("unit", "", "", ""),
                Field::text("values", "", "", ""),
                Field::text("mux", "", "", ""),
                Field::text("receivers", "", "", ""),
                Field::text("spn", "", "", ""),
                Field::choice("confidence", "", &["Unknown", "Guess", "Likely", "Confirmed"], 0, ""),
                Field::flag("export", "", true, ""),
                Field::text("description", "", "", ""),
            ],
            cursor: 0,
            error: None,
        }
    }

    #[test]
    fn form_round_trips_through_dbc_start_bits() {
        // Motorola 7|16 in DBC terms = bytes 0-1, internal LSB at bit 8.
        let sig = signal_from_form(&form("7", "16", true), None).unwrap();
        assert_eq!((sig.start_bit, sig.length, sig.byte_order), (8, 16, ByteOrder::Motorola));
        let sig = signal_from_form(&form("8", "16", false), None).unwrap();
        assert_eq!((sig.start_bit, sig.length, sig.byte_order), (8, 16, ByteOrder::Intel));
        // Motorola 3|16: low nibble of byte 0, byte 1, high nibble of byte 2.
        let sig = signal_from_form(&form("3", "16", true), None).unwrap();
        assert_eq!(sig.start_bit, 20);
    }

    #[test]
    fn toggling_order_keeps_whole_bytes_in_place() {
        let mut f = form("8", "16", false); // Intel, bytes 1-2
        toggle_order(&mut f);
        assert_eq!(f.choice("order"), 1);
        assert_eq!(f.text("start"), "15", "Motorola start bit of bytes 1-2");
        let sig = signal_from_form(&f, None).unwrap();
        let mask = signal::signal_mask(sig.start_bit, sig.length, sig.byte_order).unwrap();
        assert_eq!((mask.byte(1), mask.byte(2), mask.count()), (0xFF, 0xFF, 16));
        toggle_order(&mut f);
        assert_eq!((f.choice("order"), f.text("start").as_str()), (0, "8"));
    }

    #[test]
    fn toggling_order_keeps_the_lsb_of_partial_fields() {
        let mut f = form("20", "4", false); // Intel bits 20..=23, inside byte 2
        toggle_order(&mut f);
        let sig = signal_from_form(&f, None).unwrap();
        assert_eq!((sig.start_bit, sig.length), (20, 4));
        assert_eq!(f.text("start"), "23", "same four bits, named by their MSB");
        // Garbage in the fields: the order still flips, the text is left alone.
        let mut bad = form("x", "4", false);
        toggle_order(&mut bad);
        assert_eq!((bad.choice("order"), bad.text("start").as_str()), (1, "x"));
    }

    #[test]
    fn field_validation_names_the_field() {
        let check = |edit: &dyn Fn(&mut Form), field: &str| {
            let mut f = form("0", "8", false);
            edit(&mut f);
            assert_eq!(signal_from_form(&f, None).unwrap_err().0, field);
        };
        check(&|f| f.set_text("name", "2 fast"), "name");
        check(&|f| f.set_text("length", "0"), "length");
        check(&|f| f.set_text("length", "65"), "length");
        // A 9-bit float: two presses on the type take it from unsigned to float.
        check(
            &|f| {
                f.set_text("length", "9");
                f.toggle_choice("type");
                f.toggle_choice("type");
            },
            "length",
        );
        // The 8 bits the form starts with can be a float, with an exponent of 2 to 6 bits.
        for (exponent, ok) in [("", true), ("2", true), ("6", true), ("7", false), ("1", false), ("four", false)] {
            let mut f = form("0", "8", false);
            f.toggle_choice("type");
            f.toggle_choice("type");
            f.set_text("exponent", exponent);
            let result = signal_from_form(&f, None);
            assert_eq!(result.is_ok(), ok, "exponent `{exponent}`");
            if let Err((field, message)) = result {
                assert_eq!((field, message.as_str()), ("exponent", "the exponent of a 8-bit float has 2 to 6 bits"));
            }
        }
        check(&|f| f.set_text("start", "-1"), "start");
        check(&|f| f.set_text("factor", "abc"), "factor");
        check(&|f| f.set_text("offset", "inf"), "offset");
        check(&|f| f.set_text("min", "low"), "min");
        check(&|f| f.set_text("mux", "x3"), "mux");
        check(&|f| f.set_text("spn", "0"), "spn");
        check(&|f| f.set_text("receivers", "ECM, bad node!"), "receivers");
        check(&|f| f.set_text("values", "1:On"), "values");
    }

    #[test]
    fn full_form() {
        let mut f = form("8", "8", false);
        f.set_text("factor", "0.4");
        f.set_text("offset", "-40");
        f.set_text("min", "0");
        f.set_text("max", "100");
        f.set_text("unit", "%");
        f.set_text("values", "0=Off, 1 = On; 0x10=Sixteen");
        f.set_text("mux", "m3");
        f.set_text("receivers", "ECM, Dash");
        f.set_text("spn", "84");
        f.set_text("description", "pedal");
        f.toggle_choice("confidence");
        let s = signal_from_form(&f, None).unwrap();
        assert_eq!((s.factor, s.offset, s.min, s.max), (0.4, -40.0, Some(0.0), Some(100.0)));
        assert_eq!(s.unit.as_deref(), Some("%"));
        assert_eq!(s.value_table.len(), 3);
        assert_eq!(s.value_table[&16], "Sixteen");
        assert_eq!(s.multiplex, Some(Multiplex::Multiplexed(3)));
        assert_eq!(s.receivers, vec!["ECM", "Dash"]);
        assert_eq!(s.spn, Some(84));
        assert_eq!(s.confidence, Confidence::Guess);
        assert_eq!(s.description.as_deref(), Some("pedal"));
        assert!(s.export);
        assert!(!s.signed && !s.float);
        // The type: signed, then a float of the same eight bits.
        f.toggle_choice("type");
        assert!(signal_from_form(&f, None).unwrap().signed);
        f.toggle_choice("type");
        let s = signal_from_form(&f, None).unwrap();
        assert!(s.float && !s.signed);
        assert_eq!((s.length, s.exponent_bits), (8, None));
        // A short float can have its exponent chosen; the usual 5 bits are not written down.
        f.set_text("length", "12");
        f.set_text("exponent", "4");
        let s = signal_from_form(&f, None).unwrap();
        assert_eq!(s.float_format().map(|x| (x.exponent(), x.fraction())), Some((4, 7)));
        assert_eq!(s.exponent_bits, Some(4));
        f.set_text("exponent", "5");
        assert_eq!(signal_from_form(&f, None).unwrap().exponent_bits, None);
        // Single precision has no choice, and neither has an integer: what the field says is dropped.
        f.set_text("exponent", "4");
        f.set_text("length", "32");
        let s = signal_from_form(&f, None).unwrap();
        assert_eq!((s.float, s.exponent_bits), (true, None));
        f.set_text("length", "12");
        f.toggle_choice("type");
        let s = signal_from_form(&f, None).unwrap();
        assert_eq!((s.kind(), s.exponent_bits), (cantilever_core::project::SignalKind::Unsigned, None));
    }

    #[test]
    fn editing_keeps_what_the_form_does_not_show() {
        let mut existing = SignalAnnotation::new("Old", 0, 8, ByteOrder::Intel);
        existing.tags.insert("keep".into());
        existing.description = Some("line one\nline two".into());
        let mut f = form("0", "8", false);
        f.set_text("description", "line one line two");
        let s = signal_from_form(&f, Some(&existing)).unwrap();
        assert!(s.tags.contains("keep"));
        assert_eq!(s.description.as_deref(), Some("line one\nline two"), "untouched multi-line text survives");
        f.set_text("description", "changed");
        assert_eq!(signal_from_form(&f, Some(&existing)).unwrap().description.as_deref(), Some("changed"));
    }

    #[test]
    fn value_tables() {
        assert!(parse_value_table("").unwrap().is_empty());
        assert_eq!(parse_value_table("-1=Err").unwrap()[&-1], "Err");
        assert!(parse_value_table("1=").is_err());
        assert!(parse_value_table("one=1").is_err());
    }
}
