//! Undo/redo for annotation edits.
//!
//! Every change to the annotation side of a project is expressed as an
//! [`Edit`] holding the state before and after, so it can be replayed in
//! either direction.

use std::collections::VecDeque;

use crate::frame::MessageKey;
use crate::project::{Bookmark, DtcDef, DtcId, MessageAnnotation, NodeDef, Project, SavedFilter, TagDef};

/// Default number of undo levels kept.
pub const DEFAULT_UNDO_LEVELS: usize = 1000;

/// A reversible change to a project.
// Nearly every edit is the large `Message` variant, so boxing it would add an
// allocation per edit without making the history any smaller.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// Replace (or create / remove) one message annotation.
    Message { key: MessageKey, before: Option<MessageAnnotation>, after: Option<MessageAnnotation> },
    /// Replace the tag vocabulary.
    Tags { before: Vec<TagDef>, after: Vec<TagDef> },
    /// Replace the node list.
    Nodes { before: Vec<NodeDef>, after: Vec<NodeDef> },
    /// Replace the bookmark list.
    Bookmarks { before: Vec<Bookmark>, after: Vec<Bookmark> },
    /// Replace the saved filters (they change when a tag is renamed).
    Filters { before: Vec<SavedFilter>, after: Vec<SavedFilter> },
    /// Name (or with `None`, no longer name) a J1939 SPN.
    SpnName { spn: u32, before: Option<String>, after: Option<String> },
    /// Replace (or create / remove) what is known about one trouble code.
    Dtc { id: DtcId, before: Option<DtcDef>, after: Option<DtcDef> },
    /// Several edits applied as one step.
    Group(Vec<Edit>),
}

impl Edit {
    /// Build a message edit by mutating a copy of the current annotation.
    /// Returns `None` when `change` leaves it untouched.
    pub fn message(project: &Project, key: MessageKey, change: impl FnOnce(&mut MessageAnnotation)) -> Option<Edit> {
        let before = project.messages.get(&key).cloned();
        let mut work = before.clone().unwrap_or_default();
        change(&mut work);
        let after = if work.is_empty() { None } else { Some(work) };
        (before != after).then_some(Edit::Message { key, before, after })
    }

    /// Build an edit from a whole-project transformation by diffing the
    /// annotation state before and after. Returns `None` when nothing changed.
    pub fn diff(project: &Project, change: impl FnOnce(&mut Project)) -> Option<Edit> {
        let mut work = project.clone();
        change(&mut work);
        work.messages.retain(|_, m| !m.is_empty());
        work.spn_names.retain(|_, name| !name.trim().is_empty());
        work.dtcs.retain(|_, def| !def.is_empty());
        let mut edits = Vec::new();
        if work.tags != project.tags {
            edits.push(Edit::Tags { before: project.tags.clone(), after: work.tags.clone() });
        }
        if work.nodes != project.nodes {
            edits.push(Edit::Nodes { before: project.nodes.clone(), after: work.nodes.clone() });
        }
        if work.bookmarks != project.bookmarks {
            edits.push(Edit::Bookmarks { before: project.bookmarks.clone(), after: work.bookmarks.clone() });
        }
        if work.saved_filters != project.saved_filters {
            edits.push(Edit::Filters { before: project.saved_filters.clone(), after: work.saved_filters.clone() });
        }
        let spns: std::collections::BTreeSet<u32> =
            project.spn_names.keys().chain(work.spn_names.keys()).copied().collect();
        for spn in spns {
            let (before, after) = (project.spn_names.get(&spn), work.spn_names.get(&spn));
            if before != after {
                edits.push(Edit::SpnName { spn, before: before.cloned(), after: after.cloned() });
            }
        }
        let codes: std::collections::BTreeSet<DtcId> = project.dtcs.keys().chain(work.dtcs.keys()).copied().collect();
        for id in codes {
            let (before, after) = (project.dtcs.get(&id), work.dtcs.get(&id));
            if before != after {
                edits.push(Edit::Dtc { id, before: before.cloned(), after: after.cloned() });
            }
        }
        let keys: std::collections::BTreeSet<MessageKey> =
            project.messages.keys().chain(work.messages.keys()).copied().collect();
        for key in keys {
            let before = project.messages.get(&key);
            let after = work.messages.get(&key);
            if before != after {
                edits.push(Edit::Message { key, before: before.cloned(), after: after.cloned() });
            }
        }
        match edits.len() {
            0 => None,
            1 => edits.pop(),
            _ => Some(Edit::Group(edits)),
        }
    }

    /// Apply the edit forwards (`true`) or backwards (`false`).
    pub fn apply(&self, project: &mut Project, forward: bool) {
        match self {
            Edit::Message { key, before, after } => match if forward { after } else { before } {
                Some(m) => {
                    project.messages.insert(*key, m.clone());
                }
                None => {
                    project.messages.remove(key);
                }
            },
            Edit::Tags { before, after } => project.tags = if forward { after } else { before }.clone(),
            Edit::Nodes { before, after } => project.nodes = if forward { after } else { before }.clone(),
            Edit::Bookmarks { before, after } => project.bookmarks = if forward { after } else { before }.clone(),
            Edit::Filters { before, after } => project.saved_filters = if forward { after } else { before }.clone(),
            Edit::SpnName { spn, before, after } => match if forward { after } else { before } {
                Some(name) => {
                    project.spn_names.insert(*spn, name.clone());
                }
                None => {
                    project.spn_names.remove(spn);
                }
            },
            Edit::Dtc { id, before, after } => match if forward { after } else { before } {
                Some(def) => {
                    project.dtcs.insert(*id, def.clone());
                }
                None => {
                    project.dtcs.remove(id);
                }
            },
            Edit::Group(edits) => {
                if forward {
                    edits.iter().for_each(|e| e.apply(project, true));
                } else {
                    edits.iter().rev().for_each(|e| e.apply(project, false));
                }
            }
        }
    }

    /// Message keys touched by this edit.
    pub fn keys(&self) -> Vec<MessageKey> {
        match self {
            Edit::Message { key, .. } => vec![*key],
            Edit::Group(edits) => edits.iter().flat_map(|e| e.keys()).collect(),
            _ => Vec::new(),
        }
    }
}

/// Bounded undo/redo stack.
#[derive(Debug)]
pub struct History {
    undo: VecDeque<(String, Edit)>,
    redo: Vec<(String, Edit)>,
    limit: usize,
}

impl Default for History {
    fn default() -> Self {
        Self::new(DEFAULT_UNDO_LEVELS)
    }
}

impl History {
    pub fn new(limit: usize) -> Self {
        Self { undo: VecDeque::new(), redo: Vec::new(), limit: limit.max(1) }
    }

    /// Apply `edit` to the project and remember it. Clears the redo stack.
    pub fn commit(&mut self, project: &mut Project, label: impl Into<String>, edit: Edit) {
        edit.apply(project, true);
        self.redo.clear();
        self.undo.push_back((label.into(), edit));
        while self.undo.len() > self.limit {
            self.undo.pop_front();
        }
    }

    /// Undo the most recent edit; returns its label.
    pub fn undo(&mut self, project: &mut Project) -> Option<String> {
        let (label, edit) = self.undo.pop_back()?;
        edit.apply(project, false);
        self.redo.push((label.clone(), edit));
        Some(label)
    }

    /// Redo the most recently undone edit; returns its label.
    pub fn redo(&mut self, project: &mut Project) -> Option<String> {
        let (label, edit) = self.redo.pop()?;
        edit.apply(project, true);
        self.undo.push_back((label.clone(), edit));
        Some(label)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{ByteOrder, SignalAnnotation};

    const K: MessageKey = MessageKey::standard(0x100);

    #[test]
    fn commit_undo_redo() {
        let mut p = Project::new();
        let mut h = History::default();
        let e = Edit::message(&p, K, |m| m.name = Some("Engine".into())).unwrap();
        h.commit(&mut p, "rename", e);
        assert_eq!(p.name(K), Some("Engine"));
        let e =
            Edit::message(&p, K, |m| m.signals.push(SignalAnnotation::new("Rpm", 0, 16, ByteOrder::Intel))).unwrap();
        h.commit(&mut p, "add signal", e);
        assert_eq!(p.annotation(K).unwrap().signals.len(), 1);

        assert_eq!(h.undo(&mut p).as_deref(), Some("add signal"));
        assert!(p.annotation(K).unwrap().signals.is_empty());
        assert_eq!(h.undo(&mut p).as_deref(), Some("rename"));
        assert!(p.annotation(K).is_none());
        assert_eq!(h.undo(&mut p), None);

        assert_eq!(h.redo(&mut p).as_deref(), Some("rename"));
        assert_eq!(h.redo(&mut p).as_deref(), Some("add signal"));
        assert_eq!(p.annotation(K).unwrap().signals[0].name, "Rpm");
        assert_eq!(h.redo(&mut p), None);
    }

    #[test]
    fn new_commit_clears_redo() {
        let mut p = Project::new();
        let mut h = History::default();
        let e = Edit::message(&p, K, |m| m.name = Some("A".into())).unwrap();
        h.commit(&mut p, "a", e);
        h.undo(&mut p);
        assert!(h.can_redo());
        let e = Edit::message(&p, K, |m| m.name = Some("B".into())).unwrap();
        h.commit(&mut p, "b", e);
        assert!(!h.can_redo());
        assert_eq!(p.name(K), Some("B"));
    }

    #[test]
    fn no_op_edits_are_not_created() {
        let p = Project::new();
        assert!(Edit::message(&p, K, |_| {}).is_none());
        assert!(Edit::message(&p, K, |m| m.name = None).is_none());
        assert!(Edit::diff(&p, |_| {}).is_none());
    }

    #[test]
    fn clearing_everything_removes_the_entry() {
        let mut p = Project::new();
        let mut h = History::default();
        let e = Edit::message(&p, K, |m| m.name = Some("A".into())).unwrap();
        h.commit(&mut p, "name", e);
        let e = Edit::message(&p, K, |m| m.name = None).unwrap();
        h.commit(&mut p, "clear", e);
        assert!(p.messages.is_empty());
        h.undo(&mut p);
        assert_eq!(p.name(K), Some("A"));
    }

    #[test]
    fn diff_groups_tag_and_message_changes() {
        let mut p = Project::new();
        let mut h = History::default();
        let e = Edit::diff(&p, |w| {
            w.ensure_tag("brake");
            w.messages.entry(K).or_default().tags.insert("brake".into());
            w.messages.entry(MessageKey::standard(0x200)).or_default().tags.insert("brake".into());
        })
        .unwrap();
        assert!(matches!(&e, Edit::Group(g) if g.len() == 3));
        assert_eq!(e.keys().len(), 2);
        h.commit(&mut p, "tag", e);
        assert_eq!(p.tag_usage("brake"), 2);
        p.saved_filters.push(SavedFilter { name: "b".into(), expr: "tag:brake changing".into() });
        let e = Edit::diff(&p, |w| w.rename_tag("brake", "stop")).unwrap();
        h.commit(&mut p, "rename tag", e);
        assert_eq!(p.tag_usage("stop"), 2);
        assert_eq!(p.saved_filters[0].expr, "tag:stop changing");
        h.undo(&mut p);
        assert_eq!(p.tag_usage("brake"), 2);
        assert!(p.tag("stop").is_none());
        assert_eq!(p.saved_filters[0].expr, "tag:brake changing");
        p.saved_filters.clear();
        h.undo(&mut p);
        assert!(p.tags.is_empty() && p.messages.is_empty());
    }

    #[test]
    fn trouble_codes_are_edited_one_by_one() {
        use crate::project::DtcId;
        let mut p = Project::new();
        let mut h = History::default();
        let low = DtcId::new(100, 1);
        let e = Edit::diff(&p, |w| {
            w.set_spn_name(100, "Engine oil pressure");
            w.edit_dtc(low, |d| d.name = Some("Low oil".into()));
        })
        .unwrap();
        assert!(matches!(&e, Edit::Group(g) if g.len() == 2));
        assert!(e.keys().is_empty(), "no message is touched");
        h.commit(&mut p, "define", e);
        // An edit holds what changed, not the tables: another code is another entry.
        let e = Edit::diff(&p, |w| w.edit_dtc(DtcId::new(110, 0), |d| d.description = Some("hot".into()))).unwrap();
        assert!(matches!(&e, Edit::Dtc { id, before: None, after: Some(_) } if *id == DtcId::new(110, 0)));
        h.commit(&mut p, "describe", e);
        let e = Edit::diff(&p, |w| w.set_spn_name(100, "")).unwrap();
        assert!(matches!(&e, Edit::SpnName { spn: 100, before: Some(_), after: None }));
        h.commit(&mut p, "forget", e);
        assert_eq!((p.spn_names.len(), p.dtcs.len()), (0, 2));
        // A definition emptied by an edit is gone, and so is no change.
        assert!(Edit::diff(&p, |w| w.edit_dtc(low, |d| d.name = Some("Low oil".into()))).is_none());
        let e = Edit::diff(&p, |w| w.dtcs.get_mut(&low).unwrap().name = None).unwrap();
        assert!(matches!(&e, Edit::Dtc { after: None, .. }));

        assert_eq!(h.undo(&mut p).as_deref(), Some("forget"));
        assert_eq!(p.spn_name(100), Some("Engine oil pressure"));
        h.undo(&mut p);
        h.undo(&mut p);
        assert_eq!(p, Project::new());
        h.redo(&mut p);
        assert_eq!(p.dtc(low).unwrap().name.as_deref(), Some("Low oil"));
    }

    #[test]
    fn history_is_bounded() {
        let mut p = Project::new();
        let mut h = History::new(3);
        for i in 0..10 {
            let e = Edit::message(&p, K, |m| m.name = Some(format!("N{i}"))).unwrap();
            h.commit(&mut p, format!("e{i}"), e);
        }
        assert_eq!(h.undo_len(), 3);
        for _ in 0..3 {
            assert!(h.undo(&mut p).is_some());
        }
        assert_eq!(h.undo(&mut p), None);
        assert_eq!(p.name(K), Some("N6"));
    }
}
