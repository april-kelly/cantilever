//! The examples in the README are real: they are parsed here.

use cantilever::config::Config;
use cantilever::keymap::{Action, Context, Keymap};
use cantilever_core::filter::Filter;
use cantilever_core::frame::MessageKey;
use cantilever_core::project::{Confidence, DtcId, Project};

const README: &str = include_str!("../../../README.md");

/// The fenced block of `language` that follows `heading`.
fn block(heading: &str, language: &str) -> &'static str {
    let section = README.split_once(heading).unwrap_or_else(|| panic!("no section {heading}")).1;
    let fence = format!("```{language}\n");
    let body = section.split_once(&fence).unwrap_or_else(|| panic!("no {language} block after {heading}")).1;
    body.split_once("```").expect("closed block").0
}

#[test]
fn configuration_example_is_valid() {
    let config = Config::parse(block("## Configuration", "toml")).expect("README config parses");
    // The example spells out the defaults, plus three key overrides.
    let overrides = config.key_overrides.clone();
    assert_eq!(Config { key_overrides: Vec::new(), ..config }, Config::default());
    assert_eq!(overrides.len(), 3);
    let keymap = Keymap::with_overrides(&overrides).unwrap();
    let key = |k: &str| cantilever::keymap::Chord::parse(k).unwrap();
    assert_eq!(keymap.lookup(Context::Playback, key("p")), Some(Action::TogglePlay));
    assert_eq!(keymap.lookup(Context::Playback, key("q")), None);
    assert_eq!(keymap.lookup(Context::Compare, key("ctrl-q")), Some(Action::Quit));
}

#[test]
fn project_example_is_valid() {
    let project = Project::from_toml_str(block("## Project file", "toml")).expect("README project parses");
    assert_eq!(project.captures.len(), 1);
    assert_eq!(project.captures[0].bitrate, Some(500_000));
    let brake = project.annotation(MessageKey::standard(0x1A0)).expect("message 0x1A0");
    assert_eq!(brake.name.as_deref(), Some("BrakeStatus"));
    assert_eq!(brake.confidence, Confidence::Likely);
    assert_eq!(brake.byte_notes.len(), 1);
    assert_eq!(brake.signals.len(), 1);
    assert_eq!((brake.signals[0].start_bit, brake.signals[0].length), (8, 8));
    assert_eq!(brake.signals[0].confidence, Confidence::Guess);
    // Trouble codes: the name of an SPN, and what is known of one code of it.
    assert_eq!(project.spn_name(100), Some("Engine oil pressure"));
    let low = project.dtc(DtcId::new(100, 1)).expect("SPN 100 FMI 1");
    assert_eq!(low.name.as_deref(), Some("Oil pressure critically low"));
    assert!(low.description.is_some());
    // What is written back is read back unchanged.
    let again = Project::from_toml_str(&project.to_toml_string().unwrap()).unwrap();
    assert_eq!(again, project);
}

#[test]
fn filter_examples_are_valid() {
    let examples = block("### Filters", "");
    let mut checked = 0;
    for line in examples.lines() {
        // The last line carries an explanation after the quoted example.
        let expr = line.split("      ").next().unwrap().trim();
        if expr.is_empty() {
            continue;
        }
        let filter = Filter::parse(expr).unwrap_or_else(|e| panic!("`{expr}`: {e}"));
        assert!(!filter.is_all(), "`{expr}`");
        checked += 1;
    }
    assert_eq!(checked, 6);
}

#[test]
fn documented_commands_exist() {
    let section = README.split_once("### Commands (`:`)").unwrap().1.split_once("###").unwrap().0;
    let known: Vec<&str> =
        cantilever::actions::commands().map(|(usage, _)| usage.split_whitespace().next().unwrap()).collect();
    let mut seen = 0;
    for part in section.split('`').skip(1).step_by(2) {
        let word = part.split_whitespace().next().unwrap_or_default();
        // `close|reload|split-iface [capture]` documents three commands at once.
        for name in word.split('|') {
            let name = name.trim_end_matches('!');
            if name.is_empty() || !name.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
                continue;
            }
            let ok =
                known.contains(&name) || ["wq", "undo", "redo", "first", "raw", "id", "save", "on"].contains(&name);
            assert!(ok, "README documents `:{name}`, which is not a command");
            seen += 1;
        }
    }
    assert!(seen >= 30, "{seen}");
}
