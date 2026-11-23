//! Merging imported DBC annotations into a project.
//!
//! Messages that only exist in the import are added. Messages that exist on
//! both sides are combined field by field; when the name or the signals
//! genuinely disagree the message becomes a [`Conflict`] the user resolves.

use cantilever_core::frame::MessageKey;
use cantilever_core::project::{MessageAnnotation, Project, SignalAnnotation, unique_name};
use cantilever_core::signal;
use cantilever_core::undo::Edit;

use crate::import::Imported;

/// How to settle one conflicting message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Resolution {
    /// Keep the project's name and signals; only fill gaps from the import.
    #[default]
    KeepMine,
    /// Take the import's name and signals; keep project data the import lacks.
    TakeTheirs,
    /// Keep the project's signals and add the import's as alternatives.
    KeepBoth,
}

/// A message whose project and imported annotations disagree.
#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    pub key: MessageKey,
    pub mine: MessageAnnotation,
    pub theirs: MessageAnnotation,
    /// Human-readable differences.
    pub reasons: Vec<String>,
}

/// What a merge would do.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MergePlan {
    /// Messages only the import has.
    pub added: Vec<MessageKey>,
    /// Messages on both sides that combine without disagreement.
    pub filled: Vec<MessageKey>,
    /// Messages on both sides where the import adds nothing.
    pub unchanged: usize,
    pub conflicts: Vec<Conflict>,
    /// Node names the import introduces.
    pub new_nodes: Vec<String>,
}

/// The parts of a signal that define what it decodes to: name, start bit,
/// length, whether Motorola, signed and float (and then how wide the
/// exponent is), factor, offset, multiplexing.
type Core = (String, u16, u16, ([bool; 3], Option<u8>), u64, u64, Option<String>);

fn core(s: &SignalAnnotation) -> Core {
    (
        s.name.clone(),
        s.start_bit,
        s.length,
        (
            [s.byte_order == cantilever_core::project::ByteOrder::Motorola, s.signed, s.float],
            s.float_format().map(|f| f.exponent()),
        ),
        s.factor.to_bits(),
        s.offset.to_bits(),
        s.multiplex.map(|m| m.to_string()),
    )
}

fn same_layout(a: &SignalAnnotation, b: &SignalAnnotation) -> bool {
    let (ca, cb) = (core(a), core(b));
    (ca.1, ca.2, ca.3, ca.4, ca.5, &ca.6) == (cb.1, cb.2, cb.3, cb.4, cb.5, &cb.6)
}

/// Combine two annotations, preferring `a` wherever both have a value.
fn prefer(a: &MessageAnnotation, b: &MessageAnnotation) -> MessageAnnotation {
    let mut byte_notes = b.byte_notes.clone();
    byte_notes.extend(a.byte_notes.clone());
    MessageAnnotation {
        name: a.name.clone().or_else(|| b.name.clone()),
        description: a.description.clone().or_else(|| b.description.clone()),
        tags: a.tags.union(&b.tags).cloned().collect(),
        transmitter: a.transmitter.clone().or_else(|| b.transmitter.clone()),
        confidence: if a.confidence.is_default() { b.confidence } else { a.confidence },
        dlc: a.dlc.or(b.dlc),
        cycle_time_ms: a.cycle_time_ms.or(b.cycle_time_ms),
        byte_notes,
        signals: if a.signals.is_empty() { b.signals.clone() } else { a.signals.clone() },
    }
}

fn disagreements(mine: &MessageAnnotation, theirs: &MessageAnnotation) -> Vec<String> {
    let mut reasons = Vec::new();
    if let (Some(a), Some(b)) = (&mine.name, &theirs.name)
        && a != b
    {
        reasons.push(format!("name: `{a}` here, `{b}` in the DBC"));
    }
    if !mine.signals.is_empty() && !theirs.signals.is_empty() {
        let mut a: Vec<_> = mine.signals.iter().map(core).collect();
        let mut b: Vec<_> = theirs.signals.iter().map(core).collect();
        a.sort();
        b.sort();
        if a != b {
            let only_mine = a.iter().filter(|s| !b.contains(s)).count();
            let only_theirs = b.iter().filter(|s| !a.contains(s)).count();
            reasons.push(format!(
                "signals: {} here, {} in the DBC ({} only here, {} only in the DBC)",
                a.len(),
                b.len(),
                only_mine,
                only_theirs
            ));
        }
    }
    reasons
}

/// Project signals plus the import's, the latter as non-exported
/// alternatives where they overlap.
fn both(mine: &MessageAnnotation, theirs: &MessageAnnotation) -> MessageAnnotation {
    let mut out = prefer(mine, theirs);
    out.signals = mine.signals.clone();
    for sig in &theirs.signals {
        if mine.signals.iter().any(|m| m.name == sig.name && same_layout(m, sig)) {
            continue;
        }
        let mut add = sig.clone();
        if out.signals.iter().any(|s| s.name == add.name) {
            add.name = unique_name(&format!("{}_dbc", sig.name), |c| out.signals.iter().any(|s| s.name == c));
        }
        out.signals.push(add);
        let last = out.signals.len() - 1;
        let exported: Vec<SignalAnnotation> = out.signals.iter().filter(|s| s.export).cloned().collect();
        let name = out.signals[last].name.clone();
        if signal::overlapping_pairs(&exported)
            .iter()
            .any(|&(a, b)| exported[a].name == name || exported[b].name == name)
        {
            out.signals[last].export = false;
        }
    }
    out
}

/// Work out what merging `imported` into `project` involves.
pub fn plan(project: &Project, imported: &Imported) -> MergePlan {
    let mut plan = MergePlan::default();
    for (key, theirs) in &imported.messages {
        match project.messages.get(key) {
            None => plan.added.push(*key),
            Some(mine) => {
                let reasons = disagreements(mine, theirs);
                if !reasons.is_empty() {
                    plan.conflicts.push(Conflict { key: *key, mine: mine.clone(), theirs: theirs.clone(), reasons });
                } else if prefer(mine, theirs) != *mine {
                    plan.filled.push(*key);
                } else {
                    plan.unchanged += 1;
                }
            }
        }
    }
    plan.new_nodes =
        imported.nodes.iter().filter(|n| project.node(&n.name).is_none()).map(|n| n.name.clone()).collect();
    plan
}

/// Build the edit that performs the merge. `resolutions` pairs up with
/// `plan.conflicts`; missing entries default to [`Resolution::KeepMine`].
pub fn apply(project: &Project, imported: &Imported, plan: &MergePlan, resolutions: &[Resolution]) -> Option<Edit> {
    Edit::diff(project, |p| {
        for key in plan.added.iter() {
            if let Some(theirs) = imported.messages.get(key) {
                p.messages.insert(*key, theirs.clone());
            }
        }
        for key in &plan.filled {
            if let (Some(mine), Some(theirs)) = (project.messages.get(key), imported.messages.get(key)) {
                p.messages.insert(*key, prefer(mine, theirs));
            }
        }
        for (i, c) in plan.conflicts.iter().enumerate() {
            let merged = match resolutions.get(i).copied().unwrap_or_default() {
                Resolution::KeepMine => {
                    let mut m = prefer(&c.mine, &c.theirs);
                    m.signals = c.mine.signals.clone();
                    m
                }
                Resolution::TakeTheirs => prefer(&c.theirs, &c.mine),
                Resolution::KeepBoth => both(&c.mine, &c.theirs),
            };
            p.messages.insert(c.key, merged);
        }
        for node in &imported.nodes {
            match p.nodes.iter_mut().find(|n| n.name == node.name) {
                Some(existing) => {
                    existing.address = existing.address.or(node.address);
                    existing.j1939_name = existing.j1939_name.or(node.j1939_name);
                    if existing.description.is_none() {
                        existing.description = node.description.clone();
                    }
                }
                None => p.nodes.push(node.clone()),
            }
        }
        for tag in imported.tags() {
            p.ensure_tag(&tag);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cantilever_core::project::{BitSpan, ByteOrder, Confidence, NodeDef};

    const A: MessageKey = MessageKey::standard(0x100);
    const B: MessageKey = MessageKey::standard(0x200);
    const C: MessageKey = MessageKey::standard(0x300);
    const D: MessageKey = MessageKey::standard(0x400);

    fn sig(name: &str, start: u16, len: u16) -> SignalAnnotation {
        SignalAnnotation::new(name, start, len, ByteOrder::Intel)
    }

    fn setup() -> (Project, Imported) {
        let mut p = Project::new();
        // A: named, with signals and a note.
        let mut a = MessageAnnotation { name: Some("Engine".into()), ..Default::default() };
        a.signals = vec![sig("Rpm", 0, 16), sig("Load", 16, 8)];
        a.byte_notes.insert(BitSpan::byte(7), "mine".into());
        a.tags.insert("engine".into());
        p.messages.insert(A, a);
        // B: only tagged.
        let mut b = MessageAnnotation::default();
        b.tags.insert("todo".into());
        p.messages.insert(B, b);
        // C: identical to the import.
        let c = MessageAnnotation { name: Some("Same".into()), dlc: Some(8), ..Default::default() };
        p.messages.insert(C, c.clone());
        p.ensure_tag("engine");
        p.ensure_tag("todo");
        p.nodes.push(NodeDef { name: "ECM".into(), ..Default::default() });

        let mut imp = Imported::default();
        let mut a2 = MessageAnnotation {
            name: Some("EngineData".into()),
            description: Some("from dbc".into()),
            dlc: Some(8),
            confidence: Confidence::Confirmed,
            ..Default::default()
        };
        // Rpm identical, Load differs in length, Temp is new and overlaps nothing.
        a2.signals = vec![sig("Rpm", 0, 16), sig("Load", 16, 4), sig("Temp", 24, 8)];
        a2.tags.insert("powertrain".into());
        imp.messages.insert(A, a2);
        let mut b2 = MessageAnnotation { name: Some("Brake".into()), dlc: Some(4), ..Default::default() };
        b2.signals = vec![sig("Pedal", 0, 8)];
        imp.messages.insert(B, b2);
        imp.messages.insert(C, c);
        imp.messages.insert(D, MessageAnnotation { name: Some("New".into()), ..Default::default() });
        imp.nodes = vec![
            NodeDef { name: "ECM".into(), address: Some(0), ..Default::default() },
            NodeDef { name: "ABS".into(), ..Default::default() },
        ];
        (p, imp)
    }

    #[test]
    fn a_float_is_the_same_only_with_the_same_exponent() {
        let mut a = sig("F", 0, 12);
        a.float = true;
        let mut b = a.clone();
        assert!(same_layout(&a, &b));
        b.exponent_bits = Some(4);
        assert!(!same_layout(&a, &b));
        // The usual width, spelled out.
        b.exponent_bits = Some(5);
        assert!(same_layout(&a, &b));
        b.float = false;
        assert!(!same_layout(&a, &b));
    }

    #[test]
    fn plan_classifies_messages() {
        let (p, imp) = setup();
        let plan = plan(&p, &imp);
        assert_eq!(plan.added, vec![D]);
        assert_eq!(plan.filled, vec![B]);
        assert_eq!(plan.unchanged, 1);
        assert_eq!(plan.conflicts.len(), 1);
        assert_eq!(plan.conflicts[0].key, A);
        assert_eq!(plan.conflicts[0].reasons.len(), 2);
        assert!(plan.conflicts[0].reasons[0].contains("`Engine` here, `EngineData` in the DBC"));
        assert!(plan.conflicts[0].reasons[1].contains("2 here, 3 in the DBC (1 only here, 2 only in the DBC)"));
        assert_eq!(plan.new_nodes, vec!["ABS"]);
    }

    #[test]
    fn keep_mine() {
        let (mut p, imp) = setup();
        let plan = plan(&p, &imp);
        apply(&p, &imp, &plan, &[Resolution::KeepMine]).unwrap().apply(&mut p, true);
        let a = &p.messages[&A];
        assert_eq!(a.name.as_deref(), Some("Engine"));
        assert_eq!(a.signals.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["Rpm", "Load"]);
        assert_eq!(a.signal("Load").unwrap().length, 8);
        // Gaps are filled from the DBC.
        assert_eq!(a.description.as_deref(), Some("from dbc"));
        assert_eq!(a.confidence, Confidence::Confirmed);
        assert!(a.tags.contains("engine") && a.tags.contains("powertrain"));
        // Non-conflicting messages merge regardless of the resolution.
        let b = &p.messages[&B];
        assert_eq!(b.name.as_deref(), Some("Brake"));
        assert!(b.tags.contains("todo"));
        assert_eq!(b.signals.len(), 1);
        assert_eq!(p.messages[&D].name.as_deref(), Some("New"));
        assert_eq!(p.node("ECM").unwrap().address, Some(0));
        assert!(p.node("ABS").is_some());
        assert!(p.tag("powertrain").is_some());
    }

    #[test]
    fn take_theirs() {
        let (mut p, imp) = setup();
        let plan = plan(&p, &imp);
        apply(&p, &imp, &plan, &[Resolution::TakeTheirs]).unwrap().apply(&mut p, true);
        let a = &p.messages[&A];
        assert_eq!(a.name.as_deref(), Some("EngineData"));
        assert_eq!(a.signals.len(), 3);
        assert_eq!(a.signal("Load").unwrap().length, 4);
        // Project-only data survives.
        assert_eq!(a.byte_notes[&BitSpan::byte(7)], "mine");
        assert!(a.tags.contains("engine"));
    }

    #[test]
    fn keep_both_adds_alternatives() {
        let (mut p, imp) = setup();
        let plan = plan(&p, &imp);
        apply(&p, &imp, &plan, &[Resolution::KeepBoth]).unwrap().apply(&mut p, true);
        let a = &p.messages[&A];
        assert_eq!(a.name.as_deref(), Some("Engine"));
        let names: Vec<&str> = a.signals.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["Rpm", "Load", "Load_dbc", "Temp"]);
        // The clashing alternative overlaps mine, so only one stays exported.
        assert!(a.signal("Load").unwrap().export);
        assert!(!a.signal("Load_dbc").unwrap().export);
        assert_eq!(a.signal("Load_dbc").unwrap().length, 4);
        // The new, non-overlapping signal is a normal exported signal.
        assert!(a.signal("Temp").unwrap().export);
        let exported: Vec<SignalAnnotation> = a.signals.iter().filter(|s| s.export).cloned().collect();
        assert!(signal::overlapping_pairs(&exported).is_empty());
    }

    #[test]
    fn merge_is_one_undo_step_and_idempotent() {
        let (mut p, imp) = setup();
        let before = p.clone();
        let first = plan(&p, &imp);
        let edit = apply(&p, &imp, &first, &[Resolution::TakeTheirs]).unwrap();
        edit.apply(&mut p, true);
        // Merging the same file again changes nothing.
        let again = plan(&p, &imp);
        assert!(again.added.is_empty() && again.filled.is_empty() && again.conflicts.is_empty());
        assert_eq!(again.unchanged, 4);
        assert!(apply(&p, &imp, &again, &[]).is_none());
        edit.apply(&mut p, false);
        assert_eq!(p, before);
    }

    #[test]
    fn missing_resolutions_default_to_keep_mine() {
        let (mut p, imp) = setup();
        let plan = plan(&p, &imp);
        apply(&p, &imp, &plan, &[]).unwrap().apply(&mut p, true);
        assert_eq!(p.messages[&A].name.as_deref(), Some("Engine"));
    }
}
