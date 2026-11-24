//! Small formatting and parsing helpers shared by the views.

use std::path::{Component, Path, PathBuf};

use cantilever_core::project::{clean_path, relative_to};

/// `mm:ss.mmm`, or `h:mm:ss.mmm` past one hour.
pub fn fmt_time(us: u64) -> String {
    let ms = us / 1000;
    let (h, m, s, milli) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    if h > 0 { format!("{h}:{m:02}:{s:02}.{milli:03}") } else { format!("{m:02}:{s:02}.{milli:03}") }
}

/// Seconds with microsecond precision, e.g. `12.345678`.
pub fn fmt_secs(us: u64) -> String {
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}

/// A moment given in microseconds since the Unix epoch, as a date and a
/// time of day in UTC: `2023-11-14 22:13:20 UTC`.
pub fn fmt_utc(us: u64) -> String {
    let secs = us / 1_000_000;
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // The civil date of a day number, counting from 1 March of year 0 so that
    // the leap day comes last (Howard Hinnant's `civil_from_days`).
    let z = days as i64 + 719_468;
    let (era, day_of_era) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC", rest / 3600, rest / 60 % 60, rest % 60)
}

/// A signed offset such as `+1.250 s` or `-250.0 ms`.
pub fn fmt_offset(us: i64) -> String {
    let sign = if us < 0 { '-' } else { '+' };
    let a = us.unsigned_abs();
    if a >= 1_000_000 {
        format!("{sign}{:.3} s", a as f64 / 1e6)
    } else if a >= 1000 {
        format!("{sign}{:.1} ms", a as f64 / 1e3)
    } else {
        format!("{sign}{a} µs")
    }
}

/// A short period such as `9.98 ms` or `1.20 s`.
pub fn fmt_period(us: f64) -> String {
    if us >= 1e6 {
        format!("{:.2} s", us / 1e6)
    } else if us >= 1e3 {
        format!("{:.2} ms", us / 1e3)
    } else {
        format!("{us:.0} µs")
    }
}

/// A range of periods, naming the unit once when both ends share it:
/// `49.60–50.40 ms`, `900 µs–1.20 ms`.
pub fn fmt_period_range(min_us: f64, max_us: f64) -> String {
    let (lo, hi) = (fmt_period(min_us), fmt_period(max_us));
    match (lo.rsplit_once(' '), hi.rsplit_once(' ')) {
        (Some((a, unit_a)), Some((b, unit_b))) if unit_a == unit_b => format!("{a}–{b} {unit_a}"),
        _ => format!("{lo}–{hi}"),
    }
}

/// A message as it is referred to in titles: `0x1A0 BrakeStatus`, or just the ID.
pub fn id_and_name(key: cantilever_core::frame::MessageKey, name: &str) -> String {
    if name.is_empty() { format!("0x{}", key.id_hex()) } else { format!("0x{} {name}", key.id_hex()) }
}

/// A rate with sensible precision: `100`, `9.8`, `0.20`.
pub fn fmt_rate(hz: f64) -> String {
    if hz <= 0.0 {
        "0".to_string()
    } else if hz >= 99.95 {
        format!("{hz:.0}")
    } else if hz >= 9.995 {
        format!("{hz:.1}")
    } else {
        format!("{hz:.2}")
    }
}

/// Compact count: `999`, `12.3k`, `4.56M`.
pub fn fmt_count(n: u64) -> String {
    if n < 10_000 {
        n.to_string()
    } else if n < 1_000_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        format!("{:.2}M", n as f64 / 1e6)
    }
}

pub fn fmt_size(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.2} GB", bytes as f64 / (1u64 << 30) as f64)
    } else if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / (1u64 << 20) as f64)
    } else if bytes >= 1 << 10 {
        format!("{:.1} kB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub fn hex_bytes(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len() * 3);
    for (i, b) in data.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!("{b:02X}"));
    }
    s
}

/// A point in time or a distance, as typed by the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeSpec {
    Absolute(u64),
    Relative(i64),
}

/// Parse a duration without sign: `1:23.456`, `1:02:03`, `83.5`, `83.5s`,
/// `250ms`, `10us`, `2m`, `1h`. Bare numbers are seconds.
fn parse_duration_us(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() > 3 {
            return None;
        }
        let mut total = 0f64;
        for (i, part) in parts.iter().enumerate() {
            let last = i == parts.len() - 1;
            let v: f64 = part.parse().ok()?;
            if v < 0.0 || !v.is_finite() || (!last && v.fract() != 0.0) {
                return None;
            }
            total = total * 60.0 + v;
        }
        return Some((total * 1e6).round() as u64);
    }
    let (num, scale) = if let Some(n) = s.strip_suffix("ms") {
        (n, 1e3)
    } else if let Some(n) = s.strip_suffix("us").or_else(|| s.strip_suffix("µs")) {
        (n, 1.0)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1e6)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60e6)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3600e6)
    } else {
        (s, 1e6)
    };
    let v: f64 = num.trim().parse().ok()?;
    if v < 0.0 || !v.is_finite() {
        return None;
    }
    Some((v * scale).round() as u64)
}

/// Parse a time for go-to: absolute (`1:23.456`) or relative (`+5s`, `-250ms`).
pub fn parse_time(s: &str) -> Option<TimeSpec> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('+') {
        return parse_duration_us(rest).map(|us| TimeSpec::Relative(us as i64));
    }
    if let Some(rest) = s.strip_prefix('-') {
        return parse_duration_us(rest).map(|us| TimeSpec::Relative(-(us as i64)));
    }
    parse_duration_us(s).map(TimeSpec::Absolute)
}

/// Parse a signed offset such as `-1.25s`, `+250ms` or `0`.
pub fn parse_offset(s: &str) -> Option<i64> {
    match parse_time(s)? {
        TimeSpec::Absolute(us) => i64::try_from(us).ok(),
        TimeSpec::Relative(us) => Some(us),
    }
}

/// Parse a bitrate such as `500000`, `500k`, `250kbit` or `1M`.
pub fn parse_bitrate(s: &str) -> Option<u32> {
    let t = s.trim().to_ascii_lowercase();
    let t = t.trim_end_matches("bit/s").trim_end_matches("bps").trim_end_matches("bit").trim();
    let (num, scale) = if let Some(n) = t.strip_suffix('k') {
        (n, 1e3)
    } else if let Some(n) = t.strip_suffix('m') {
        (n, 1e6)
    } else {
        (t, 1.0)
    };
    let v: f64 = num.trim().parse().ok()?;
    let bps = v * scale;
    (1.0..=20e6).contains(&bps).then(|| bps.round() as u32)
}

/// A path as the user typed it, with a leading `~` replaced by the home
/// directory. Relative paths stay relative (to the working directory).
pub fn expand_home(path: &str) -> PathBuf {
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else { return PathBuf::from(path) };
    match path.strip_prefix('~') {
        Some("") => PathBuf::from(home),
        Some(rest) if rest.starts_with(['/', std::path::MAIN_SEPARATOR]) => {
            PathBuf::from(home).join(rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]))
        }
        _ => PathBuf::from(path),
    }
}

/// An absolute path without `.` or `..` for a file the user named, relative
/// paths being resolved against the working directory. This is what the
/// project stores, so that it does not depend on where cantilever was started.
pub fn absolute_clean(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let clean = clean_path(&abs);
    if !abs.components().any(|c| c == std::path::Component::ParentDir) {
        return clean;
    }
    // `link/..` is the parent of the link's target to the OS but of the link
    // itself to `clean_path`. Where the two disagree the OS is right.
    match std::fs::canonicalize(&abs) {
        Ok(real) if std::fs::canonicalize(&clean).ok().as_ref() != Some(&real) => real,
        _ => clean,
    }
}

/// A path as short as it can be said to someone who knows where `base`
/// is: relative to `base` when it lies in it or near it, and otherwise in
/// full, with `~` for the home directory.
pub fn short_path(path: &Path, base: &Path) -> String {
    let relative = relative_to(path, base);
    let ups = relative.components().take_while(|c| *c == Component::ParentDir).count();
    // Near means a step or two up, and not by way of the root.
    if relative.is_relative() && ups <= 2 && ups + 1 < base.components().count() {
        return relative.display().to_string();
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    match home.and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// Whether a file is a CAN database rather than a capture, going by its name.
pub fn is_dbc(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dbc"))
}

/// Whether a file is a project (`<name>.cantilever.toml`) rather than a capture, going by its name.
pub fn is_project(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml"))
}

/// Complete a partial path: returns the candidates and the longest common
/// completion. Directories get a trailing separator.
pub fn complete_path(partial: &str) -> (Vec<String>, String) {
    use std::path::MAIN_SEPARATOR;
    let expanded = if let Some(rest) = partial.strip_prefix("~/") {
        match std::env::var_os("HOME") {
            Some(home) => format!("{}/{rest}", home.to_string_lossy()),
            None => partial.to_string(),
        }
    } else {
        partial.to_string()
    };
    let (dir, prefix) = match expanded.rfind(['/', MAIN_SEPARATOR]) {
        Some(i) => (&expanded[..=i], &expanded[i + 1..]),
        None => ("", expanded.as_str()),
    };
    let read_from = if dir.is_empty() { Path::new(".") } else { Path::new(dir) };
    let mut out: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(read_from) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with(prefix) || (name.starts_with('.') && !prefix.starts_with('.')) {
                continue;
            }
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false)
                || std::fs::metadata(e.path()).map(|m| m.is_dir()).unwrap_or(false);
            out.push(format!("{dir}{name}{}", if is_dir { "/" } else { "" }));
        }
    }
    out.sort();
    let common = match out.split_first() {
        None => expanded.clone(),
        Some((first, rest)) => {
            let mut len = first.len();
            for o in rest {
                len = first.bytes().zip(o.bytes()).take(len).take_while(|(a, b)| a == b).count();
            }
            // Never cut a multi-byte character in half.
            let mut end = len;
            while !first.is_char_boundary(end) {
                end -= 1;
            }
            first[..end].to_string()
        }
    };
    (out, common)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn period_ranges_and_titles() {
        assert_eq!(fmt_period_range(49_600.0, 50_400.0), "49.60–50.40 ms");
        assert_eq!(fmt_period_range(900.0, 1_200.0), "900 µs–1.20 ms");
        assert_eq!(fmt_period_range(1.5e6, 2e6), "1.50–2.00 s");
        assert_eq!(fmt_period_range(10.0, 10.0), "10–10 µs");
        let key = cantilever_core::frame::MessageKey::standard(0x1A0);
        assert_eq!(id_and_name(key, "BrakeStatus"), "0x1A0 BrakeStatus");
        assert_eq!(id_and_name(key, ""), "0x1A0");
    }

    #[test]
    fn time_formatting() {
        assert_eq!(fmt_time(0), "00:00.000");
        assert_eq!(fmt_time(83_456_000), "01:23.456");
        assert_eq!(fmt_time(3_723_004_999), "1:02:03.004");
        assert_eq!(fmt_secs(12_345_678), "12.345678");
        assert_eq!(fmt_offset(-1_250_000), "-1.250 s");
        assert_eq!(fmt_offset(250_000), "+250.0 ms");
        assert_eq!(fmt_offset(0), "+0 µs");
        assert_eq!(fmt_period(9_980.0), "9.98 ms");
        assert_eq!(fmt_period(1_200_000.0), "1.20 s");
        assert_eq!(fmt_period(250.0), "250 µs");
    }

    #[test]
    fn dates_in_utc() {
        assert_eq!(fmt_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(fmt_utc(1_700_000_000_123_456), "2023-11-14 22:13:20 UTC");
        // Leap days, and the days around them.
        assert_eq!(fmt_utc(951_782_399_000_000), "2000-02-28 23:59:59 UTC");
        assert_eq!(fmt_utc(951_782_400_000_000), "2000-02-29 00:00:00 UTC");
        assert_eq!(fmt_utc(951_868_800_000_000), "2000-03-01 00:00:00 UTC");
        assert_eq!(fmt_utc(1_709_251_199_000_000), "2024-02-29 23:59:59 UTC");
        // 1900 was not a leap year, 2100 will not be one.
        assert_eq!(fmt_utc(4_107_542_400_000_000), "2100-03-01 00:00:00 UTC");
        assert_eq!(fmt_utc(1_735_689_599_999_999), "2024-12-31 23:59:59 UTC");
    }

    #[test]
    fn paths_are_said_as_short_as_they_can_be() {
        let base = Path::new("/work/car/project");
        assert_eq!(short_path(Path::new("/work/car/project/logs/idle.log"), base), "logs/idle.log");
        assert_eq!(short_path(Path::new("/work/car/idle.log"), base), "../idle.log");
        assert_eq!(short_path(Path::new("/work/logs/idle.log"), base), "../../logs/idle.log");
        // Further away than that, the way there is longer than the place itself.
        assert_eq!(short_path(Path::new("/elsewhere/logs/idle.log"), base), "/elsewhere/logs/idle.log");
        // Two steps up is the root here: that is no nearer than saying where it is.
        assert_eq!(short_path(Path::new("/var/logs/idle.log"), Path::new("/tmp/x")), "/var/logs/idle.log");
        assert_eq!(short_path(Path::new("/tmp/idle.log"), Path::new("/tmp/x")), "../idle.log");
        if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from) {
            let far = home.join("a/b/c/idle.log");
            if far.strip_prefix("/work").is_err() {
                assert_eq!(short_path(&far, Path::new("/x/y/z/w")), "~/a/b/c/idle.log");
            }
        }
    }

    #[test]
    fn number_formatting() {
        assert_eq!(fmt_rate(0.0), "0");
        assert_eq!(fmt_rate(0.2), "0.20");
        assert_eq!(fmt_rate(9.84), "9.84");
        assert_eq!(fmt_rate(50.04), "50.0");
        assert_eq!(fmt_rate(1000.4), "1000");
        assert_eq!(fmt_rate(99.96), "100");
        assert_eq!(fmt_rate(9.996), "10.0");
        assert_eq!(fmt_count(9_999), "9999");
        assert_eq!(fmt_count(12_345), "12.3k");
        assert_eq!(fmt_count(4_560_000), "4.56M");
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_size(1536), "1.5 kB");
        assert_eq!(fmt_size(5 << 20), "5.0 MB");
        assert_eq!(hex_bytes(&[0xDE, 0xAD, 0x01]), "DE AD 01");
        assert_eq!(hex_bytes(&[]), "");
    }

    #[test]
    fn time_parsing() {
        use TimeSpec::*;
        assert_eq!(parse_time("1:23.456"), Some(Absolute(83_456_000)));
        assert_eq!(parse_time("1:02:03"), Some(Absolute(3_723_000_000)));
        assert_eq!(parse_time("83.5"), Some(Absolute(83_500_000)));
        assert_eq!(parse_time("83.5s"), Some(Absolute(83_500_000)));
        assert_eq!(parse_time("250ms"), Some(Absolute(250_000)));
        assert_eq!(parse_time("10us"), Some(Absolute(10)));
        assert_eq!(parse_time("2m"), Some(Absolute(120_000_000)));
        assert_eq!(parse_time("1h"), Some(Absolute(3_600_000_000)));
        assert_eq!(parse_time("+5s"), Some(Relative(5_000_000)));
        assert_eq!(parse_time("-250ms"), Some(Relative(-250_000)));
        assert_eq!(parse_time(" +1:00 "), Some(Relative(60_000_000)));
        for bad in ["", "abc", "1:2:3:4", "1.5:00", "--5", "5x", "nan", "+"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
        assert_eq!(parse_offset("-1.25s"), Some(-1_250_000));
        assert_eq!(parse_offset("2"), Some(2_000_000));
        assert_eq!(parse_offset("+0"), Some(0));
        assert_eq!(parse_offset("zz"), None);
    }

    #[test]
    fn bitrate_parsing() {
        assert_eq!(parse_bitrate("500000"), Some(500_000));
        assert_eq!(parse_bitrate("500k"), Some(500_000));
        assert_eq!(parse_bitrate("250kbit"), Some(250_000));
        assert_eq!(parse_bitrate("1M"), Some(1_000_000));
        assert_eq!(parse_bitrate("125 kbit/s"), Some(125_000));
        assert_eq!(parse_bitrate("0"), None);
        assert_eq!(parse_bitrate("fast"), None);
        assert_eq!(parse_bitrate("999M"), None);
    }

    #[test]
    fn home_is_expanded_only_at_the_start() {
        let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from) else { return };
        assert_eq!(expand_home("~"), home);
        assert_eq!(expand_home("~/logs/idle.log"), home.join("logs/idle.log"));
        assert_eq!(expand_home("~//logs"), home.join("logs"));
        // Other users' homes, relative and absolute paths are left alone.
        for same in ["~root/x.log", "logs/~/x.log", "../x.log", "./x.log", "x~", "/tmp/x.log", ""] {
            assert_eq!(expand_home(same), PathBuf::from(same), "{same}");
        }
    }

    #[test]
    fn databases_are_recognised_by_extension() {
        for yes in ["car.dbc", "CAR.DBC", "../dir.d/car.Dbc", "/tmp/a.log.dbc"] {
            assert!(is_dbc(Path::new(yes)), "{yes}");
        }
        for no in ["car.log", "dbc", "car.dbc.gz", "car.dbc/idle.log", "cardbc", ".dbc"] {
            assert!(!is_dbc(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn projects_are_recognised_by_extension() {
        for yes in ["car.cantilever.toml", "CAR.TOML", "../x.d/car.toml"] {
            assert!(is_project(Path::new(yes)) && !is_dbc(Path::new(yes)), "{yes}");
        }
        for no in ["car.log", "toml", "car.cantilever.toml.autosave", "car.toml/idle.log", "car.dbc", ".toml"] {
            assert!(!is_project(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn user_paths_become_absolute_and_clean() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(absolute_clean(Path::new("logs/idle.log")), cwd.join("logs/idle.log"));
        assert_eq!(absolute_clean(Path::new("./logs/../idle.log")), cwd.join("idle.log"));
        assert_eq!(absolute_clean(Path::new("../idle.log")), cwd.parent().unwrap().join("idle.log"));
        assert_eq!(absolute_clean(&cwd.join("a/./b/../c.log")), cwd.join("a/c.log"));
    }

    #[cfg(unix)]
    #[test]
    fn dot_dot_after_a_symlink_follows_the_file_system() {
        let dir = std::env::temp_dir().join(format!("cantilever-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real/deep")).unwrap();
        std::fs::create_dir_all(dir.join("links")).unwrap();
        std::fs::write(dir.join("real/x.log"), "").unwrap();
        std::os::unix::fs::symlink(dir.join("real/deep"), dir.join("links/deep")).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        // links/deep/.. is real/, not links/: folding the `..` textually would name a file that is not there.
        assert_eq!(absolute_clean(&dir.join("links/deep/../x.log")), dir.join("real/x.log"));
        // Without `..` a symlink is kept as the user wrote it.
        assert_eq!(absolute_clean(&dir.join("links/./deep")), dir.join("links/deep"));
        // Where both readings agree, or the file does not exist yet, the path is simply tidied.
        assert_eq!(absolute_clean(&dir.join("real/deep/../x.log")), dir.join("real/x.log"));
        assert_eq!(absolute_clean(&dir.join("real/nope/../new.log")), dir.join("real/new.log"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn path_completion() {
        let dir = std::env::temp_dir().join(format!("cantilever-complete-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("idle.log"), "").unwrap();
        std::fs::write(dir.join("idle2.log"), "").unwrap();
        std::fs::write(dir.join(".hidden"), "").unwrap();
        let base = dir.to_string_lossy().into_owned();
        let (all, common) = complete_path(&format!("{base}/"));
        assert_eq!(all, vec![format!("{base}/idle.log"), format!("{base}/idle2.log"), format!("{base}/logs/")]);
        assert_eq!(common, format!("{base}/"));
        let (some, common) = complete_path(&format!("{base}/id"));
        assert_eq!(some.len(), 2);
        assert_eq!(common, format!("{base}/idle"));
        let (one, common) = complete_path(&format!("{base}/lo"));
        assert_eq!(one, vec![format!("{base}/logs/")]);
        assert_eq!(common, format!("{base}/logs/"));
        let (hidden, _) = complete_path(&format!("{base}/.h"));
        assert_eq!(hidden.len(), 1);
        let (none, common) = complete_path(&format!("{base}/zzz"));
        assert!(none.is_empty());
        assert_eq!(common, format!("{base}/zzz"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
