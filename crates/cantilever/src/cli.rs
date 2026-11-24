//! Command line: the interactive UI plus headless `summary`, `compare`
//! and `export` commands.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;

use cantilever_core::capture::{CaptureId, LoadOptions, load_capture};
use cantilever_core::compare::{CompareBy, DiffWeights, RowKey, compare, to_csv};
use cantilever_core::project::{DbcEncoding, ExportScope, Project, Protocol};
use cantilever_core::{Capture, MessageKey};
use clap::{Args, Parser, Subcommand, ValueEnum};
use ratatui::crossterm::event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture};
use ratatui::crossterm::execute;
use rayon::prelude::*;

use crate::app::App;
use crate::config::Config;
use crate::theme::{ColourMode, Theme};
use crate::util::{fmt_period, fmt_rate, fmt_time, is_dbc, is_project, parse_bitrate};

#[derive(Parser, Debug)]
#[command(
    name = "cantilever",
    version,
    about = "Reverse-engineer CAN traffic from candump logs: replay, compare, annotate, export DBC",
    args_conflicts_with_subcommands = true
)]
pub struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// candump logs to open (plain, .gz or .zst); a .toml file is opened as the
    /// project and .dbc files are imported into it
    files: Vec<PathBuf>,

    /// DBC file to import into the project, whatever its extension (repeatable)
    #[arg(long, value_name = "FILE")]
    dbc: Vec<PathBuf>,

    /// Project file (*.cantilever.toml) to open
    #[arg(short, long, value_name = "FILE")]
    project: Option<PathBuf>,

    /// Open multi-interface logs as one capture per interface
    #[arg(long)]
    split_iface: bool,

    /// Only load frames from this interface
    #[arg(long, value_name = "NAME")]
    iface: Option<String>,

    /// Bus bitrate for load estimates: `500k`, or `can0.log=250k` per capture
    #[arg(long, value_name = "[CAPTURE=]RATE")]
    bitrate: Vec<String>,

    /// Treat 29-bit IDs as J1939
    #[arg(long)]
    j1939: bool,

    /// CSV of J1939 PGN/SPN names
    #[arg(long, value_name = "CSV")]
    names: Option<PathBuf>,

    /// CSV table of J1939 trouble codes to import into the project (repeatable)
    #[arg(long, value_name = "CSV")]
    dtc: Vec<PathBuf>,

    /// Initial filter expression
    #[arg(long, value_name = "EXPR")]
    filter: Option<String>,

    /// Capture live: start with the dialog that sets up a CAN interface
    /// (this one, if one is named) and records from it
    #[arg(long, value_name = "INTERFACE", num_args = 0..=1, default_missing_value = "")]
    live: Option<String>,

    #[command(flatten)]
    common: Common,
}

#[derive(Args, Debug, Clone)]
struct Common {
    /// Config file (default: ~/.config/cantilever/config.toml)
    #[arg(long, value_name = "FILE", global = true)]
    config: Option<PathBuf>,

    /// Ignore the config file
    #[arg(long, global = true)]
    no_config: bool,

    /// Write a debug log to this file
    #[arg(long, value_name = "FILE", global = true)]
    log_file: Option<PathBuf>,

    /// Cache parsed captures in .cantilever-cache/
    #[arg(long, global = true)]
    cache: bool,

    /// Colours: auto, truecolor, 256 or mono
    #[arg(long, value_name = "MODE", global = true)]
    theme: Option<String>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ByArg {
    Id,
    Pgn,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum EncodingArg {
    Auto,
    Utf8,
    Cp1252,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Print per-ID statistics of one or more logs
    Summary {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Project whose message names should be shown
        #[arg(short, long, value_name = "FILE")]
        project: Option<PathBuf>,
        /// Only frames from this interface
        #[arg(long, value_name = "NAME")]
        iface: Option<String>,
    },
    /// Compare logs: which IDs exist where and how they differ
    Compare {
        #[arg(required = true, num_args = 2..)]
        files: Vec<PathBuf>,
        /// Reference capture (1-based position)
        #[arg(long, default_value_t = 1)]
        reference: usize,
        /// Match rows by full ID or by J1939 PGN
        #[arg(long, value_enum, default_value_t = ByArg::Id)]
        by: ByArg,
        /// Write CSV instead of a table
        #[arg(long)]
        csv: bool,
        /// Include rows that do not differ
        #[arg(long)]
        all: bool,
        /// Project whose message names should be shown
        #[arg(short, long, value_name = "FILE")]
        project: Option<PathBuf>,
    },
    /// Export a project's annotations as DBC
    Export {
        #[arg(short, long, value_name = "FILE")]
        project: PathBuf,
        /// Output file (default: the project's export setting)
        #[arg(short, long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// Include messages and signals marked as guesses
        #[arg(long)]
        include_guesses: bool,
        /// Include observed but unannotated messages as stubs
        #[arg(long)]
        include_stubs: bool,
        /// Emit GenMsgCycleTime from observed periods
        #[arg(long)]
        cycle_times: bool,
        /// Only messages with this tag
        #[arg(long, value_name = "TAG")]
        tag: Option<String>,
        #[arg(long, value_enum)]
        encoding: Option<EncodingArg>,
        /// Do not read the capture files (lengths come from the project)
        #[arg(long)]
        no_captures: bool,
    },
}

fn load_config(common: &Common) -> Result<Config, String> {
    let mut config = if common.no_config { Config::default() } else { Config::load(common.config.as_deref())? };
    if common.cache {
        config.cache = true;
    }
    if let Some(t) = &common.theme {
        config.theme = match t.as_str() {
            "auto" => None,
            "truecolor" | "truecolour" => Some(ColourMode::TrueColour),
            "256" => Some(ColourMode::Indexed),
            "mono" => Some(ColourMode::Mono),
            other => return Err(format!("unknown theme `{other}` (auto, truecolor, 256, mono)")),
        };
    }
    Ok(config)
}

fn init_logging(path: Option<&Path>) -> Result<(), String> {
    let Some(path) = path else { return Ok(()) };
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    tracing_subscriber::fmt()
        .with_writer(Mutex::new(file))
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .try_init()
        .map_err(|e| e.to_string())
}

/// Entry point of the binary.
pub fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match &cli.command {
        Some(Command::Summary { files, project, iface }) => summary(files, project.as_deref(), iface.clone()),
        Some(Command::Compare { files, reference, by, csv, all, project }) => {
            compare_cmd(files, *reference, *by, *csv, *all, project.as_deref())
        }
        Some(Command::Export { .. }) => export_cmd(&cli),
        None => run_tui(&cli),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("cantilever: {e}");
            ExitCode::from(2)
        }
    }
}

fn load_all(files: &[PathBuf], iface: Option<String>) -> Result<Vec<Capture>, String> {
    let opts = LoadOptions { iface_filter: iface, ..Default::default() };
    files
        .par_iter()
        .enumerate()
        .map(|(i, f)| load_capture(f, CaptureId(i as u32), &opts, None).map_err(|e| e.to_string()))
        .collect()
}

fn load_names(project: Option<&Path>) -> Result<Option<Project>, String> {
    project.map(|p| Project::load(p).map_err(|e| e.to_string())).transpose()
}

fn id_column(key: MessageKey) -> String {
    format!("{}{}", key.id_hex(), if key.fd { " FD" } else { "" })
}

fn summary(files: &[PathBuf], project: Option<&Path>, iface: Option<String>) -> Result<ExitCode, String> {
    let project = load_names(project)?;
    let captures = load_all(files, iface)?;
    let mut out = std::io::stdout().lock();
    let mut w = |s: String| writeln!(out, "{s}").map_err(|e| e.to_string());
    for (i, cap) in captures.iter().enumerate() {
        if i > 0 {
            w(String::new())?;
        }
        w(format!(
            "{}: {} frames ({} data, {} remote, {} error), {} IDs, {}, interfaces {}, {} malformed lines",
            cap.path.display(),
            cap.frames.len(),
            cap.data_frames,
            cap.remote_frames,
            cap.error_frames,
            cap.key_count(),
            fmt_time(cap.duration_us),
            cap.interfaces.join(","),
            cap.parse_error_count
        ))?;
        for e in cap.parse_errors.iter().take(5) {
            w(format!("  {e}"))?;
        }
        w(format!(
            "  {:<11} {:<24} {:>9} {:>8} {:>11} {:>11} {:>5} {:>8} {:>5}",
            "ID", "Name", "Count", "Hz", "Period", "Jitter", "DLC", "Payloads", "Bits"
        ))?;
        for &key in cap.keys() {
            let Some(s) = cap.stats(key) else { continue };
            let name = project.as_ref().and_then(|p| p.name(key)).unwrap_or("");
            let dlcs: Vec<String> = s.dlcs.iter().map(|d| d.to_string()).collect();
            w(format!(
                "  {:<11} {:<24} {:>9} {:>8} {:>11} {:>11} {:>5} {:>8} {:>5}",
                id_column(key),
                name,
                s.count,
                fmt_rate(s.rate_hz()),
                if s.count > 1 { fmt_period(s.period_mean_us) } else { "-".into() },
                if s.count > 1 { fmt_period(s.period_stddev_us) } else { "-".into() },
                dlcs.join("/"),
                s.unique_payloads,
                s.changing_bits.count()
            ))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn compare_cmd(
    files: &[PathBuf],
    reference: usize,
    by: ByArg,
    csv: bool,
    all: bool,
    project: Option<&Path>,
) -> Result<ExitCode, String> {
    if reference == 0 || reference > files.len() {
        return Err(format!("--reference must be between 1 and {}", files.len()));
    }
    let project = load_names(project)?;
    let captures = load_all(files, None)?;
    let refs: Vec<&Capture> = captures.iter().collect();
    let by = match by {
        ByArg::Id => CompareBy::Id,
        ByArg::Pgn => CompareBy::Pgn,
    };
    let table = compare(&refs, reference - 1, by, &DiffWeights::default());
    // Scores that round to zero (a frame more or less) are not differences.
    let mut rows: Vec<_> = table.rows.iter().filter(|r| all || r.score >= 0.5).collect();
    rows.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
    let labels: Vec<String> = captures.iter().map(|c| c.label.clone()).collect();
    let name_of = |row: &cantilever_core::compare::CompareRow| -> String {
        project.as_ref().and_then(|p| row.keys.iter().find_map(|k| p.name(*k))).unwrap_or("").to_string()
    };
    let mut out = std::io::stdout().lock();
    if csv {
        let text = to_csv(rows.iter().copied(), &labels, table.reference, |r| (name_of(r), String::new()));
        out.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut w = |s: String| writeln!(out, "{s}").map_err(|e| e.to_string());
    for (i, cap) in captures.iter().enumerate() {
        w(format!(
            "{} {}: {} frames, {} IDs, {}, only here: {}{}",
            i + 1,
            cap.label,
            cap.frames.len(),
            cap.key_count(),
            fmt_time(cap.duration_us),
            table.presence.unique[i],
            if i == table.reference { "  (reference)" } else { "" }
        ))?;
    }
    w(format!(
        "in all: {} · in some: {} · showing {} of {} rows{}",
        table.presence.in_all,
        table.presence.in_some,
        rows.len(),
        table.rows.len(),
        if all { "" } else { " (differences only; --all shows everything)" }
    ))?;
    let mut header = format!("{:<11} {:<20} {:>5}", "ID", "Name", "Diff");
    for l in &labels {
        header.push_str(&format!("  {:>18}", format!("{l} n/Hz/bits")));
    }
    w(header)?;
    for row in rows {
        let id = match row.key {
            RowKey::Message(k) => id_column(k),
            RowKey::Pgn(p) => format!("PGN {p:05X}"),
        };
        let mut line = format!("{:<11} {:<20} {:>5.0}", id, name_of(row), row.score);
        for cell in &row.cells {
            let text = match cell {
                Some(c) => format!("{}/{}/{}", c.count, fmt_rate(c.rate_hz), c.changing_bits.count()),
                None => "absent".to_string(),
            };
            line.push_str(&format!("  {text:>18}"));
        }
        w(line)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn export_cmd(cli: &Cli) -> Result<ExitCode, String> {
    let Some(Command::Export { project, out, include_guesses, include_stubs, cycle_times, tag, encoding, no_captures }) =
        &cli.command
    else {
        unreachable!()
    };
    let mut app = App::new(Config { autosave_secs: 0, ..Config::default() });
    if *no_captures {
        let project = Project::load(project).map_err(|e| e.to_string())?;
        app.project = project;
    } else {
        app.open_project(project).map_err(|e| e.to_string())?;
        app.wait_for_loads();
        for (i, slot) in app.slots.iter().enumerate() {
            if let crate::app::SlotState::Failed { error, .. } = &slot.state {
                eprintln!("warning: capture {} not loaded: {error}", app.label(i));
            }
        }
    }
    let s = &mut app.project.dbc_settings;
    s.include_guesses |= *include_guesses;
    s.include_stubs |= *include_stubs;
    s.emit_cycle_time |= *cycle_times;
    if let Some(t) = tag {
        s.scope = ExportScope::Tagged(t.clone());
    }
    if let Some(e) = encoding {
        s.encoding = match e {
            EncodingArg::Auto => DbcEncoding::Auto,
            EncodingArg::Utf8 => DbcEncoding::Utf8,
            EncodingArg::Cp1252 => DbcEncoding::Cp1252,
        };
    }
    let path = out.clone().or_else(|| s.output.clone()).ok_or("no output file: pass --out <FILE>")?;
    match app.run_export() {
        Err(report) => {
            for issue in &report.issues {
                eprintln!("{issue}");
            }
            eprintln!("cantilever: export failed, nothing written");
            Ok(ExitCode::FAILURE)
        }
        Ok(exported) => {
            for issue in &exported.report.issues {
                eprintln!("{issue}");
            }
            for r in &exported.report.renames {
                eprintln!("note: {} `{}` written as `{}`", r.what, r.from, r.to);
            }
            cantilever_core::project::write_atomic(&path, &exported.bytes)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            println!("{}: {} ({})", path.display(), exported.report.summary(), exported.report.encoding);
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The session the interactive UI starts with: the project, captures, DBC
/// files and options named on the command line.
fn session(cli: &Cli) -> Result<App, String> {
    let config = load_config(&cli.common)?;
    let mut app = App::new(config);
    if let Some(theme) = app.config.theme {
        app.theme = Theme::new(theme);
    }
    for f in cli.files.iter().chain(&cli.dbc).chain(&cli.dtc) {
        if !f.is_file() {
            return Err(format!("{}: no such file", f.display()));
        }
    }
    // A project may be named by the option or, like in the open dialog, among the files.
    let (projects, files): (Vec<&PathBuf>, Vec<&PathBuf>) = cli.files.iter().partition(|f| is_project(f));
    let mut named = cli.project.iter().chain(projects);
    let project = named.next();
    if let (Some(a), Some(b)) = (project, named.next()) {
        return Err(format!("only one project can be open: {} or {}", a.display(), b.display()));
    }
    if let Some(p) = project {
        if p.exists() {
            app.open_project(p).map_err(|e| e.to_string())?;
        } else {
            // A new project: remember where to save it.
            app.project_path = Some(std::path::absolute(p).unwrap_or_else(|_| p.clone()));
        }
    }
    // Databases are read before anything is opened, so a broken one stops the start.
    let (dbcs, logs): (Vec<&PathBuf>, Vec<&PathBuf>) = files.into_iter().partition(|f| is_dbc(f));
    let imports = dbcs
        .into_iter()
        .chain(&cli.dbc)
        .map(|f| app.read_dbc(f).map(|imported| (f.clone(), imported)))
        .collect::<Result<Vec<_>, _>>()?;
    app.split_on_load = cli.split_iface;
    for f in &logs {
        app.add_capture_path(f, cli.iface.clone());
    }
    for spec in &cli.bitrate {
        let (target, rate) = match spec.split_once('=') {
            Some((t, r)) => (Some(t), r),
            None => (None, spec.as_str()),
        };
        let rate = parse_bitrate(rate).ok_or_else(|| format!("--bitrate {spec}: `{rate}` is not a bitrate"))?;
        let mut hit = false;
        for c in &mut app.project.captures {
            let file = c.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if target.is_none_or(|t| t == c.label || t == file) {
                c.bitrate = Some(rate);
                hit = true;
            }
        }
        if !hit {
            return Err(format!("--bitrate {spec}: no capture named `{}`", target.unwrap_or("")));
        }
    }
    if cli.j1939 {
        app.project.protocol = Protocol::J1939;
        app.playback.j1939_columns = true;
    }
    if let Some(n) = &cli.names {
        app.load_names(n)?;
    }
    if let Some(f) = &cli.filter {
        app.set_filter(f).map_err(|e| format!("--filter: {e}"))?;
    }
    // Opening files is not an edit the user needs to be asked about on quit.
    if project.is_none() || logs.is_empty() {
        app.dirty = false;
    }
    app.status = None;
    // Tables of trouble codes. Like a database, a table is an edit and one
    // undo step, and one that says something else than the project asks first.
    for f in &cli.dtc {
        app.import_dtcs(f)?;
    }
    // Under the question about an autosave, if there is one: that is answered first.
    if let Some(interface) = &cli.live {
        app.open_live(Some(interface.as_str()).filter(|name| !name.is_empty()));
    }
    app.offer_recovery();
    // Importing is an edit (and one undo step per file). It comes last: the
    // merge waits for the answer about the autosave, which may replace the project.
    app.queue_imports(imports);
    Ok(app)
}

fn run_tui(cli: &Cli) -> Result<ExitCode, String> {
    init_logging(cli.common.log_file.as_deref())?;
    let mut app = session(cli)?;

    let mut terminal = ratatui::try_init().map_err(|e| format!("cannot set up the terminal: {e}"))?;
    let mouse = app.config.mouse;
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    if mouse {
        let _ = execute!(std::io::stdout(), EnableMouseCapture);
    }
    let result = crate::run(&mut terminal, &mut app);
    if mouse {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    // A capture that is still being recorded ends here: its file is complete before we leave.
    if !app.live_slots().is_empty() {
        app.stop_all_live();
        if let Some(status) = &app.status {
            eprintln!("cantilever: {}", status.text);
        }
    }
    // Files still being written when the user quit are completed, not abandoned.
    if app.is_writing() {
        eprintln!("cantilever: finishing a file export…");
    }
    let mut failed = false;
    for report in app.finish_writers() {
        match report {
            Ok(text) => eprintln!("cantilever: {text}"),
            Err(text) => {
                eprintln!("cantilever: {text}");
                failed = true;
            }
        }
    }
    result.map_err(|e| e.to_string())?;
    Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_the_documented_invocations() {
        let cli = Cli::try_parse_from(["cantilever", "a.log", "b.log.gz", "--bitrate", "a.log=250k", "--split-iface"])
            .unwrap();
        assert_eq!(cli.files.len(), 2);
        assert!(cli.split_iface && cli.command.is_none());
        let cli = Cli::try_parse_from(["cantilever", "--project", "analysis.cantilever.toml"]).unwrap();
        assert_eq!(cli.project.as_deref(), Some(Path::new("analysis.cantilever.toml")));
        let cli = Cli::try_parse_from([
            "cantilever",
            "export",
            "--project",
            "p.cantilever.toml",
            "--out",
            "car.dbc",
            "--include-guesses",
        ])
        .unwrap();
        assert!(matches!(cli.command, Some(Command::Export { include_guesses: true, .. })));
        let cli = Cli::try_parse_from(["cantilever", "summary", "a.log"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Summary { .. })));
        let cli = Cli::try_parse_from(["cantilever", "compare", "a.log", "b.log", "--by", "pgn", "--csv"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Compare { csv: true, by: ByArg::Pgn, .. })));
        assert!(Cli::try_parse_from(["cantilever", "compare", "only-one.log"]).is_err());
        assert!(Cli::try_parse_from(["cantilever", "export"]).is_err());
        let cli = Cli::try_parse_from(["cantilever", "a.log", "car.dbc", "--dbc", "x.txt", "--dbc", "y"]).unwrap();
        assert_eq!((cli.files.len(), cli.dbc.len(), &cli.live), (2, 2, &None));
        let cli = Cli::try_parse_from(["cantilever", "--live", "can0", "idle.log"]).unwrap();
        assert_eq!((cli.live.as_deref(), cli.files.len()), (Some("can0"), 1));
        let cli = Cli::try_parse_from(["cantilever", "idle.log", "--live"]).unwrap();
        assert_eq!((cli.live.as_deref(), cli.files.len()), (Some(""), 1));
        let cli =
            Cli::try_parse_from(["cantilever", "truck.log", "--j1939", "--dtc", "a.csv", "--dtc", "b.csv"]).unwrap();
        assert_eq!((cli.dtc.len(), cli.files.len(), cli.j1939), (2, 1, true));
    }

    #[test]
    fn tables_of_trouble_codes_on_the_command_line_are_imported() {
        use cantilever_core::project::DtcId;
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let (log, table) = (root.join("tests/data/dtc.log"), root.join("tests/data/dtc_codes.csv"));
        let start = |args: &[&Path]| {
            let args = [Path::new("cantilever"), Path::new("--no-config")].into_iter().chain(args.iter().copied());
            session(&Cli::try_parse_from(args).unwrap())
        };
        let mut app = start(&[&log, Path::new("--j1939"), Path::new("--dtc"), &table]).unwrap();
        let said = app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
        assert_eq!(said, "Imported dtc_codes.csv: 2 codes and 2 SPN names new, 0 completed, 0 unchanged");
        assert_eq!(app.project.spn_name(100), Some("Engine oil pressure"));
        assert!(app.project.dtc(DtcId::new(520_200, 31)).is_some());
        // Unlike opening a log, an import is something to save.
        assert!(app.dirty && app.popups.is_empty());
        app.wait_for_loads();
        assert_eq!(app.dtc_rows().len(), 4, "the codes the capture reports");
        // Nothing starts with a table that is missing or is none.
        let err = |args: &[&Path]| start(args).err().expect("refused");
        assert!(err(&[Path::new("--dtc"), &root.join("tests/data/absent.csv")]).contains("absent.csv: no such file"));
        assert!(err(&[Path::new("--dtc"), &log]).contains("dtc.log: no `spn` column"));
    }

    #[test]
    fn a_project_among_the_files_is_opened() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let dir = std::env::temp_dir().join(format!("cantilever-cli-project-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(root.join("tests/data/idle.log"), dir.join("idle.log")).unwrap();
        std::fs::copy(root.join("tests/data/brake.log"), dir.join("brake.log")).unwrap();
        let project = dir.join("car.cantilever.toml");
        std::fs::write(
            &project,
            "version = 1\n\n[[capture]]\npath = \"idle.log\"\nlabel = \"idle\"\n\n[message.0x0C9]\nname = \"EngineData\"\n",
        )
        .unwrap();
        let start = |args: &[&Path]| {
            let args = [Path::new("cantilever"), Path::new("--no-config")].into_iter().chain(args.iter().copied());
            session(&Cli::try_parse_from(args).unwrap())
        };
        let engine = MessageKey::standard(0x0C9);

        // As a file it does what --project does.
        for args in [&[project.as_path()][..], &[Path::new("--project"), &project]] {
            let mut app = start(args).unwrap();
            app.wait_for_loads();
            assert_eq!(app.project_path.as_deref(), Some(project.as_path()));
            assert_eq!(app.project.name(engine), Some("EngineData"));
            assert_eq!((app.project.captures.len(), app.ready_slots().len()), (1, 1), "the project is not a capture");
            assert!(!app.dirty);
        }
        // Logs named next to it are added to the project, which then has something to save.
        let mut app = start(&[&dir.join("brake.log"), &project]).unwrap();
        app.wait_for_loads();
        assert_eq!(app.project_path.as_deref(), Some(project.as_path()));
        assert_eq!((app.project.captures.len(), app.ready_slots().len()), (2, 2));
        assert!(app.dirty);
        // A relative path works like an absolute one.
        let cwd = std::env::current_dir().unwrap();
        let relative = cantilever_core::project::relative_to(&project, &cwd);
        assert!(relative.is_relative(), "{}", relative.display());
        let app = start(&[&relative]).unwrap();
        assert_eq!(app.project.name(engine), Some("EngineData"));
        assert_eq!(app.project.captures[0].path, dir.join("idle.log"));

        // One project at a time, and only one that exists: --project alone may name a new one.
        let err = |args: &[&Path]| start(args).err().expect("refused");
        assert!(err(&[&project, &project]).contains("only one project can be open"));
        assert!(err(&[Path::new("--project"), &project, &project]).contains("only one project can be open"));
        assert!(err(&[&dir.join("new.cantilever.toml")]).contains("new.cantilever.toml: no such file"));
        let app = start(&[Path::new("--project"), &dir.join("new.cantilever.toml")]).unwrap();
        assert_eq!(app.project_path, Some(dir.join("new.cantilever.toml")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dbc_files_on_the_command_line_are_imported() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let log = root.join("tests/data/idle.log");
        let dbc = root.join("crates/cantilever-dbc/tests/data/sample.dbc");
        let dir = std::env::temp_dir().join(format!("cantilever-cli-dbc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // The same database under a name that does not give it away.
        let plain = dir.join("database.txt");
        std::fs::copy(&dbc, &plain).unwrap();
        let start = |args: &[&Path]| {
            let args = [Path::new("cantilever"), Path::new("--no-config")].into_iter().chain(args.iter().copied());
            session(&Cli::try_parse_from(args).unwrap())
        };
        let engine = MessageKey::standard(201);

        // By extension among the files: the log is a capture, the DBC is not.
        let mut app = start(&[&log, &dbc]).unwrap();
        let said = app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
        assert!(said.starts_with("Imported sample.dbc: 5 new"), "{said}");
        assert!(app.popups.is_empty());
        app.wait_for_loads();
        assert_eq!(app.project.captures.len(), 1);
        assert_eq!(app.project.name(engine), Some("EngineData"));
        // Unlike opening a log, an import is something to save.
        assert!(app.dirty);
        assert!(!start(&[&log]).unwrap().dirty);

        // By option, whatever the file is called; without it the file is taken for a log.
        let app = start(&[Path::new("--dbc"), &plain]).unwrap();
        assert!(app.project.captures.is_empty());
        assert_eq!(app.project.name(engine), Some("EngineData"));
        let mut app = start(&[&plain]).unwrap();
        app.wait_for_loads();
        assert_eq!((app.project.captures.len(), app.project.name(engine)), (1, None));

        // A relative path works like an absolute one.
        let cwd = std::env::current_dir().unwrap();
        let relative = cantilever_core::project::relative_to(&crate::util::absolute_clean(&dbc), &cwd);
        assert!(relative.is_relative(), "{}", relative.display());
        assert_eq!(start(&[&relative]).unwrap().project.name(engine), Some("EngineData"));

        // Nothing starts with a database that is missing or broken.
        let broken = dir.join("broken.dbc");
        std::fs::write(&broken, "BO_ this is not dbc").unwrap();
        let err = |args: &[&Path]| start(args).err().expect("refused");
        assert!(err(&[&log, &broken]).contains("broken.dbc: not a valid DBC file"));
        assert!(err(&[Path::new("--dbc"), &dir.join("absent.dbc")]).contains("absent.dbc: no such file"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
