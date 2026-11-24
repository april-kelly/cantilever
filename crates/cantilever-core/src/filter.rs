//! The filter expression language shared by the Playback and Compare views.
//!
//! ```text
//! id:0x100-0x1FF  id:18FEF100  ext  std  fd
//! tag:brake  -tag:ignore  named  unnamed  annotated  conf:guess
//! iface:can1  capture:idle  changing  static  rate>10  count<100  dlc:8
//! data[1]&0x80  data[0]=0x10  data[2]>5
//! pgn:0xFEF1  pgn:65265  sa:0x00  da:0xFF  prio:<4
//! "free text"   (matches names, descriptions, signal names and notes)
//! ```
//!
//! Terms separated by spaces are ANDed, `|` ORs, `-` or `!` negates and
//! parentheses group. Numbers after `id:` are hexadecimal; elsewhere they
//! are decimal unless prefixed with `0x`.
//!
//! Terms that cannot be decided in a given context (for example a `data[]`
//! test where no payload is available) are ignored rather than failing.

use std::fmt;

use crate::frame::MessageKey;
use crate::j1939;
use crate::project::{Confidence, MessageAnnotation};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

impl Cmp {
    fn test(self, a: f64, b: f64) -> bool {
        match self {
            Cmp::Lt => a < b,
            Cmp::Le => a <= b,
            Cmp::Gt => a > b,
            Cmp::Ge => a >= b,
            Cmp::Eq => a == b,
            Cmp::Ne => a != b,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Term {
    Id(u32, u32),
    Ext,
    Std,
    Fd,
    Tag(String),
    Named,
    Unnamed,
    Annotated,
    Conf(Confidence),
    Iface(String),
    Capture(String),
    Changing,
    Static,
    Rate(Cmp, f64),
    Count(Cmp, f64),
    Dlc(Cmp, f64),
    DataMask { byte: usize, mask: u8 },
    DataCmp { byte: usize, cmp: Cmp, value: u8 },
    Pgn(u32, u32),
    Sa(u32, u32),
    Da(u32, u32),
    Prio(Cmp, f64),
    Text(String),
}

#[derive(Clone, Debug, PartialEq)]
enum Expr {
    Or(Vec<Expr>),
    And(Vec<Expr>),
    Not(Box<Expr>),
    Term(Term),
}

/// Everything a filter may look at. Fields that are unknown in a given
/// context are left `None`; terms that need them are then ignored.
#[derive(Clone, Copy, Debug, Default)]
pub struct FilterContext<'a> {
    pub key: MessageKey,
    pub annotation: Option<&'a MessageAnnotation>,
    /// Whether the payload ever changes.
    pub changing: Option<bool>,
    pub rate_hz: Option<f64>,
    pub count: Option<u64>,
    pub dlc: Option<u8>,
    /// Interface of the frame, or all interfaces the message was seen on.
    pub ifaces: Option<&'a [&'a str]>,
    pub data: Option<&'a [u8]>,
    /// Label of the capture the row or frame belongs to.
    pub capture: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterError(pub String);

impl fmt::Display for FilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FilterError {}

/// A parsed filter expression.
#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    expr: Option<Expr>,
    source: String,
}

impl Default for Filter {
    fn default() -> Self {
        Self::all()
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Open,
    Close,
    Pipe,
    /// A word and whether any part of it was quoted.
    Word(String, bool),
}

fn tokenize(src: &str) -> Result<Vec<Tok>, FilterError> {
    let mut out = Vec::new();
    let mut chars = src.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            c if c.is_whitespace() => {
                chars.next();
            }
            '(' => {
                chars.next();
                out.push(Tok::Open);
            }
            ')' => {
                chars.next();
                out.push(Tok::Close);
            }
            '|' => {
                chars.next();
                out.push(Tok::Pipe);
            }
            _ => {
                let mut word = String::new();
                let mut quoted = false;
                let mut in_quote = false;
                while let Some(&c) = chars.peek() {
                    if in_quote {
                        chars.next();
                        if c == '"' {
                            in_quote = false;
                        } else {
                            word.push(c);
                        }
                    } else if c == '"' {
                        chars.next();
                        in_quote = true;
                        quoted = true;
                    } else if c.is_whitespace() || matches!(c, '(' | ')' | '|') {
                        break;
                    } else {
                        chars.next();
                        word.push(c);
                    }
                }
                if in_quote {
                    return Err(FilterError("unterminated quote".into()));
                }
                out.push(Tok::Word(word, quoted));
            }
        }
    }
    Ok(out)
}

fn parse_num(s: &str, hex_default: bool) -> Option<u64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(h, 16).ok();
    }
    if hex_default { u64::from_str_radix(s, 16).ok() } else { s.parse().ok() }
}

fn parse_range(s: &str, hex_default: bool, what: &str) -> Result<(u32, u32), FilterError> {
    let err = || FilterError(format!("invalid {what} `{s}`"));
    let conv = |t: &str| parse_num(t, hex_default).and_then(|v| u32::try_from(v).ok()).ok_or_else(err);
    match s.split_once('-') {
        Some((a, b)) => {
            let (a, b) = (conv(a)?, conv(b)?);
            if a > b {
                return Err(FilterError(format!("empty {what} range `{s}`")));
            }
            Ok((a, b))
        }
        None => {
            let v = conv(s)?;
            Ok((v, v))
        }
    }
}

/// Split a leading comparison operator off `s` (default `=`).
fn split_cmp(s: &str) -> (Cmp, &str) {
    for (pat, cmp) in [
        (">=", Cmp::Ge),
        ("<=", Cmp::Le),
        ("!=", Cmp::Ne),
        ("==", Cmp::Eq),
        (">", Cmp::Gt),
        ("<", Cmp::Lt),
        ("=", Cmp::Eq),
    ] {
        if let Some(rest) = s.strip_prefix(pat) {
            return (cmp, rest);
        }
    }
    (Cmp::Eq, s)
}

/// Parse `name[:]<cmp><number>` style terms such as `rate>10` or `prio:<4`.
fn parse_cmp_term(word: &str, name: &str) -> Option<Result<(Cmp, f64), FilterError>> {
    let rest = word.strip_prefix(name)?;
    let had_colon = rest.starts_with(':');
    let rest = rest.strip_prefix(':').unwrap_or(rest);
    let (cmp, num) = split_cmp(rest);
    // `rate` followed by other letters is some other word (e.g. free text "rated").
    if !had_colon && rest.len() == num.len() {
        return None;
    }
    Some(
        parse_num(num, false)
            .map(|v| v as f64)
            .or_else(|| num.parse::<f64>().ok())
            .map(|v| (cmp, v))
            .ok_or_else(|| FilterError(format!("invalid number in `{word}`"))),
    )
}

fn parse_data_term(word: &str) -> Result<Term, FilterError> {
    let err = || FilterError(format!("invalid data term `{word}` (expected e.g. data[1]&0x80 or data[0]=0x10)"));
    let rest = word.strip_prefix("data[").ok_or_else(err)?;
    let (idx, rest) = rest.split_once(']').ok_or_else(err)?;
    let byte = parse_num(idx, false).filter(|&b| b < 64).ok_or_else(err)? as usize;
    if let Some(mask) = rest.strip_prefix('&') {
        let mask = parse_num(mask, false).and_then(|m| u8::try_from(m).ok()).ok_or_else(err)?;
        return Ok(Term::DataMask { byte, mask });
    }
    let (cmp, num) = split_cmp(rest);
    if num.len() == rest.len() {
        return Err(err());
    }
    let value = parse_num(num, false).and_then(|m| u8::try_from(m).ok()).ok_or_else(err)?;
    Ok(Term::DataCmp { byte, cmp, value })
}

fn parse_term(word: &str, quoted: bool) -> Result<Term, FilterError> {
    if quoted && !word.contains(':') {
        return Ok(Term::Text(word.to_lowercase()));
    }
    let lower = word.to_ascii_lowercase();
    match lower.as_str() {
        "ext" | "extended" => return Ok(Term::Ext),
        "std" | "standard" => return Ok(Term::Std),
        "fd" => return Ok(Term::Fd),
        "named" => return Ok(Term::Named),
        "unnamed" => return Ok(Term::Unnamed),
        "annotated" => return Ok(Term::Annotated),
        "changing" => return Ok(Term::Changing),
        "static" => return Ok(Term::Static),
        _ => {}
    }
    if lower.starts_with("data[") {
        return parse_data_term(&lower);
    }
    for (name, make) in
        [("rate", Term::Rate as fn(Cmp, f64) -> Term), ("count", Term::Count), ("dlc", Term::Dlc), ("prio", Term::Prio)]
    {
        if let Some(r) = parse_cmp_term(&lower, name) {
            let (cmp, v) = r?;
            return Ok(make(cmp, v));
        }
    }
    if let Some((key, value)) = word.split_once(':') {
        let need = |v: &str| -> Result<String, FilterError> {
            if v.is_empty() { Err(FilterError(format!("`{key}:` needs a value"))) } else { Ok(v.to_string()) }
        };
        return match key.to_ascii_lowercase().as_str() {
            "id" => parse_range(value, true, "ID").map(|(a, b)| Term::Id(a, b)),
            "pgn" => parse_range(value, false, "PGN").map(|(a, b)| Term::Pgn(a, b)),
            "sa" => parse_range(value, false, "source address").map(|(a, b)| Term::Sa(a, b)),
            "da" => parse_range(value, false, "destination address").map(|(a, b)| Term::Da(a, b)),
            "tag" => need(value).map(Term::Tag),
            "iface" | "if" => need(value).map(Term::Iface),
            "capture" | "cap" => need(value).map(Term::Capture),
            "conf" | "confidence" => match value.to_ascii_lowercase().as_str() {
                "unknown" => Ok(Term::Conf(Confidence::Unknown)),
                "guess" => Ok(Term::Conf(Confidence::Guess)),
                "likely" => Ok(Term::Conf(Confidence::Likely)),
                "confirmed" => Ok(Term::Conf(Confidence::Confirmed)),
                _ => Err(FilterError(format!("unknown confidence `{value}`"))),
            },
            "text" => need(value).map(|v| Term::Text(v.to_lowercase())),
            _ => Err(FilterError(format!("unknown filter term `{key}:`"))),
        };
    }
    Ok(Term::Text(word.to_lowercase()))
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn or_expr(&mut self) -> Result<Expr, FilterError> {
        let mut alts = vec![self.and_expr()?];
        while self.peek() == Some(&Tok::Pipe) {
            self.pos += 1;
            alts.push(self.and_expr()?);
        }
        Ok(if alts.len() == 1 { alts.pop().unwrap() } else { Expr::Or(alts) })
    }

    fn and_expr(&mut self) -> Result<Expr, FilterError> {
        let mut terms = Vec::new();
        while !matches!(self.peek(), None | Some(Tok::Pipe | Tok::Close)) {
            terms.push(self.unary()?);
        }
        match terms.len() {
            0 => Err(FilterError("expected a filter term".into())),
            1 => Ok(terms.pop().unwrap()),
            _ => Ok(Expr::And(terms)),
        }
    }

    fn unary(&mut self) -> Result<Expr, FilterError> {
        match self.toks.get(self.pos).cloned() {
            Some(Tok::Open) => {
                self.pos += 1;
                let inner = self.or_expr()?;
                if self.peek() != Some(&Tok::Close) {
                    return Err(FilterError("missing `)`".into()));
                }
                self.pos += 1;
                Ok(inner)
            }
            Some(Tok::Word(word, quoted)) => {
                self.pos += 1;
                if !quoted && (word == "-" || word == "!") {
                    return Ok(Expr::Not(Box::new(self.unary()?)));
                }
                if !quoted
                    && let Some(rest) = word.strip_prefix('-').or_else(|| word.strip_prefix('!'))
                    && !rest.is_empty()
                {
                    return Ok(Expr::Not(Box::new(Expr::Term(parse_term(rest, false)?))));
                }
                Ok(Expr::Term(parse_term(&word, quoted)?))
            }
            _ => Err(FilterError("expected a filter term".into())),
        }
    }
}

impl Filter {
    /// The filter that matches everything.
    pub fn all() -> Self {
        Self { expr: None, source: String::new() }
    }

    pub fn parse(src: &str) -> Result<Filter, FilterError> {
        let toks = tokenize(src)?;
        if toks.is_empty() {
            return Ok(Self::all());
        }
        let mut p = Parser { toks, pos: 0 };
        let expr = p.or_expr()?;
        match p.peek() {
            None => Ok(Filter { expr: Some(expr), source: src.trim().to_string() }),
            Some(Tok::Close) => Err(FilterError("unexpected `)`".into())),
            Some(_) => Err(FilterError("unexpected input".into())),
        }
    }

    /// The text this filter was parsed from.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// True for the match-everything filter.
    pub fn is_all(&self) -> bool {
        self.expr.is_none()
    }

    /// Whether the result can differ between frames of the same message
    /// (the filter looks at payload bytes or the interface).
    pub fn is_frame_level(&self) -> bool {
        fn walk(e: &Expr) -> bool {
            match e {
                Expr::Or(v) | Expr::And(v) => v.iter().any(walk),
                Expr::Not(inner) => walk(inner),
                Expr::Term(t) => matches!(t, Term::DataMask { .. } | Term::DataCmp { .. } | Term::Iface(_)),
            }
        }
        self.expr.as_ref().is_some_and(walk)
    }

    pub fn matches(&self, ctx: &FilterContext) -> bool {
        match &self.expr {
            None => true,
            Some(e) => eval(e, ctx).unwrap_or(true),
        }
    }

    /// Whether the filter looks at statistics of a message (`changing`,
    /// `static`, `rate`, `count`, `dlc`): figures that are not final while a
    /// capture is still being recorded.
    pub fn uses_statistics(&self) -> bool {
        let mut any = false;
        self.statistics_terms(&mut |_| any = true);
        any
    }

    /// What the terms that look at statistics say about the message in
    /// `ctx`. For as long as this is unchanged, the filter decides every
    /// frame of the message the way it did before, whatever else the
    /// statistics have become.
    pub fn statistics_verdict(&self, ctx: &FilterContext) -> u64 {
        let mut verdict = 0u64;
        self.statistics_terms(&mut |term| {
            let outcome = match eval_term(term, ctx) {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            };
            verdict = verdict.rotate_left(2) ^ outcome;
        });
        verdict
    }

    /// Visit the terms that look at statistics, in the order they were written.
    fn statistics_terms(&self, visit: &mut dyn FnMut(&Term)) {
        fn walk(e: &Expr, visit: &mut dyn FnMut(&Term)) {
            match e {
                Expr::Or(v) | Expr::And(v) => v.iter().for_each(|e| walk(e, visit)),
                Expr::Not(inner) => walk(inner, visit),
                Expr::Term(t @ (Term::Changing | Term::Static | Term::Rate(..) | Term::Count(..) | Term::Dlc(..))) => {
                    visit(t)
                }
                Expr::Term(_) => {}
            }
        }
        if let Some(e) = &self.expr {
            walk(e, visit);
        }
    }
}

fn eval(e: &Expr, ctx: &FilterContext) -> Option<bool> {
    match e {
        Expr::Term(t) => eval_term(t, ctx),
        Expr::Not(inner) => eval(inner, ctx).map(|b| !b),
        Expr::And(terms) => {
            let mut unknown = false;
            for t in terms {
                match eval(t, ctx) {
                    Some(false) => return Some(false),
                    None => unknown = true,
                    Some(true) => {}
                }
            }
            if unknown { None } else { Some(true) }
        }
        Expr::Or(terms) => {
            let mut unknown = false;
            for t in terms {
                match eval(t, ctx) {
                    Some(true) => return Some(true),
                    None => unknown = true,
                    Some(false) => {}
                }
            }
            if unknown { None } else { Some(false) }
        }
    }
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_lowercase().contains(needle_lower)
}

fn eval_term(t: &Term, ctx: &FilterContext) -> Option<bool> {
    let key = ctx.key;
    let in_range = |v: u32, a: u32, b: u32| v >= a && v <= b;
    Some(match t {
        Term::Id(a, b) => in_range(key.id, *a, *b),
        Term::Ext => key.extended,
        Term::Std => !key.extended,
        Term::Fd => key.fd,
        Term::Tag(tag) => {
            ctx.annotation.is_some_and(|m| m.tags.contains(tag) || m.signals.iter().any(|s| s.tags.contains(tag)))
        }
        Term::Named => ctx.annotation.is_some_and(|m| m.name.is_some()),
        Term::Unnamed => !ctx.annotation.is_some_and(|m| m.name.is_some()),
        Term::Annotated => ctx.annotation.is_some(),
        Term::Conf(c) => ctx.annotation.map_or(Confidence::Unknown, |m| m.confidence) == *c,
        Term::Iface(name) => ctx.ifaces?.iter().any(|i| i.eq_ignore_ascii_case(name)),
        Term::Capture(label) => contains_ci(ctx.capture?, &label.to_lowercase()),
        Term::Changing => ctx.changing?,
        Term::Static => !ctx.changing?,
        Term::Rate(cmp, v) => cmp.test(ctx.rate_hz?, *v),
        Term::Count(cmp, v) => cmp.test(ctx.count? as f64, *v),
        Term::Dlc(cmp, v) => cmp.test(ctx.dlc? as f64, *v),
        Term::DataMask { byte, mask } => ctx.data?.get(*byte).is_some_and(|b| b & mask != 0),
        Term::DataCmp { byte, cmp, value } => ctx.data?.get(*byte).is_some_and(|b| cmp.test(*b as f64, *value as f64)),
        Term::Pgn(a, b) => key.extended && in_range(j1939::J1939Id::from_can_id(key.id).pgn, *a, *b),
        Term::Sa(a, b) => key.extended && in_range(j1939::J1939Id::from_can_id(key.id).sa as u32, *a, *b),
        Term::Da(a, b) => {
            key.extended && j1939::J1939Id::from_can_id(key.id).da.is_some_and(|da| in_range(da as u32, *a, *b))
        }
        Term::Prio(cmp, v) => key.extended && cmp.test(j1939::J1939Id::from_can_id(key.id).priority as f64, *v),
        Term::Text(needle) => ctx.annotation.is_some_and(|m| {
            m.name.as_deref().is_some_and(|n| contains_ci(n, needle))
                || m.description.as_deref().is_some_and(|d| contains_ci(d, needle))
                || m.signals.iter().any(|s| {
                    contains_ci(&s.name, needle) || s.description.as_deref().is_some_and(|d| contains_ci(d, needle))
                })
                || m.byte_notes.values().any(|n| contains_ci(n, needle))
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{BitSpan, ByteOrder, SignalAnnotation};

    fn ann() -> MessageAnnotation {
        let mut m = MessageAnnotation {
            name: Some("BrakeStatus".into()),
            description: Some("Changes when the pedal is pressed".into()),
            confidence: Confidence::Likely,
            ..Default::default()
        };
        m.tags.insert("brake".into());
        let mut s = SignalAnnotation::new("PedalPos", 8, 8, ByteOrder::Intel);
        s.tags.insert("analog".into());
        m.signals.push(s);
        m.byte_notes.insert(BitSpan::byte(3), "rolling counter".into());
        m
    }

    fn check(expr: &str, ctx: &FilterContext) -> bool {
        Filter::parse(expr).unwrap_or_else(|e| panic!("{expr}: {e}")).matches(ctx)
    }

    #[test]
    fn empty_filter_matches_everything() {
        let f = Filter::parse("   ").unwrap();
        assert!(f.is_all());
        assert!(f.matches(&FilterContext::default()));
        assert!(!f.is_frame_level());
    }

    #[test]
    fn id_terms() {
        let ctx = FilterContext { key: MessageKey::standard(0x1A0), ..Default::default() };
        assert!(check("id:0x1A0", &ctx));
        assert!(check("id:1a0", &ctx));
        assert!(check("id:0x100-0x1FF", &ctx));
        assert!(check("id:100-1ff", &ctx));
        assert!(!check("id:0x200-0x2FF", &ctx));
        assert!(check("std", &ctx));
        assert!(!check("ext", &ctx));
        assert!(!check("fd", &ctx));
        let ext = FilterContext { key: MessageKey::extended(0x18FEF100).with_fd(true), ..Default::default() };
        assert!(check("ext fd id:18FEF100", &ext));
        assert!(Filter::parse("id:0x200-0x100").is_err());
        assert!(Filter::parse("id:zz").is_err());
        assert!(Filter::parse("id:").is_err());
    }

    #[test]
    fn annotation_terms() {
        let a = ann();
        let ctx = FilterContext { key: MessageKey::standard(0x1A0), annotation: Some(&a), ..Default::default() };
        let none = FilterContext { key: MessageKey::standard(0x1A1), ..Default::default() };
        assert!(check("tag:brake", &ctx));
        assert!(check("tag:analog", &ctx)); // signal tag
        assert!(!check("tag:engine", &ctx));
        assert!(check("-tag:engine", &ctx));
        assert!(check("!tag:engine", &ctx));
        assert!(!check("tag:brake", &none));
        assert!(check("named", &ctx) && !check("named", &none));
        assert!(check("unnamed", &none) && !check("unnamed", &ctx));
        assert!(check("annotated", &ctx) && !check("annotated", &none));
        assert!(check("conf:likely", &ctx) && check("conf:unknown", &none));
        assert!(Filter::parse("conf:maybe").is_err());
    }

    #[test]
    fn free_text() {
        let a = ann();
        let ctx = FilterContext { annotation: Some(&a), ..Default::default() };
        assert!(check("brake", &ctx));
        assert!(check("PEDAL", &ctx));
        assert!(check("\"pedal is pressed\"", &ctx));
        assert!(check("pedalpos", &ctx));
        assert!(check("rolling", &ctx));
        assert!(!check("engine", &ctx));
        assert!(check("text:pedal", &ctx));
        assert!(!check("brake", &FilterContext::default()));
        // Words that merely start like keywords are free text.
        assert!(!check("rated", &ctx));
        assert!(!check("counter-clockwise", &ctx));
    }

    #[test]
    fn stats_terms() {
        let ctx = FilterContext {
            changing: Some(true),
            rate_hz: Some(50.0),
            count: Some(1200),
            dlc: Some(8),
            ..Default::default()
        };
        assert!(check("changing", &ctx));
        assert!(!check("static", &ctx));
        assert!(check("rate>10", &ctx));
        assert!(check("rate>=50", &ctx));
        assert!(!check("rate<50", &ctx));
        assert!(check("rate:>10", &ctx));
        assert!(check("rate=50", &ctx));
        assert!(check("rate>0.5", &ctx));
        assert!(check("count>1000 count<=1200", &ctx));
        assert!(check("dlc:8", &ctx) && check("dlc>4", &ctx) && !check("dlc!=8", &ctx));
        assert!(Filter::parse("rate>fast").is_err());
    }

    #[test]
    fn data_terms() {
        let data = [0x10u8, 0x80, 0x05];
        let ctx = FilterContext { data: Some(&data), ..Default::default() };
        assert!(check("data[1]&0x80", &ctx));
        assert!(!check("data[1]&0x40", &ctx));
        assert!(check("data[0]=0x10", &ctx));
        assert!(check("data[0]==16", &ctx));
        assert!(check("data[2]>4 data[2]<6", &ctx));
        assert!(check("data[2]!=0", &ctx));
        // Byte beyond the payload: no match.
        assert!(!check("data[7]&0xFF", &ctx));
        assert!(check("-data[7]&0xFF", &ctx));
        for bad in ["data[1]", "data[x]&1", "data[1]&0x100", "data[99]&1", "data[1&2"] {
            assert!(Filter::parse(bad).is_err(), "{bad}");
        }
        assert!(Filter::parse("data[1]&0x80").unwrap().is_frame_level());
        assert!(Filter::parse("tag:a | (iface:can0 named)").unwrap().is_frame_level());
        assert!(!Filter::parse("tag:a rate>1").unwrap().is_frame_level());
    }

    #[test]
    fn statistics_terms_are_told_apart() {
        for expr in ["changing", "-static", "tag:a | (rate>1 named)", "count<100 data[0]=1", "!dlc:8"] {
            assert!(Filter::parse(expr).unwrap().uses_statistics(), "{expr}");
        }
        for expr in ["", "id:100-1FF tag:a", "data[0]&1 | iface:can0", "pgn:0xFEF1 \"rate\"", "named ext fd"] {
            let f = Filter::parse(expr).unwrap();
            assert!(!f.uses_statistics(), "{expr}");
            assert_eq!(f.statistics_verdict(&FilterContext { count: Some(5), ..Default::default() }), 0);
        }
        // The verdict follows the outcome of each such term, not the figures behind it.
        let f = Filter::parse("changing | (rate>10 data[0]=1) count<100").unwrap();
        let ctx = |changing: bool, rate: f64, count: u64| FilterContext {
            changing: Some(changing),
            rate_hz: Some(rate),
            count: Some(count),
            ..Default::default()
        };
        let base = f.statistics_verdict(&ctx(false, 5.0, 10));
        assert_eq!(f.statistics_verdict(&ctx(false, 9.9, 99)), base);
        let mut seen = vec![base];
        for other in [ctx(true, 5.0, 10), ctx(false, 10.5, 10), ctx(false, 5.0, 100), ctx(true, 50.0, 500)] {
            let verdict = f.statistics_verdict(&other);
            assert!(!seen.contains(&verdict), "{other:?}");
            seen.push(verdict);
        }
        // Statistics that are not known are an outcome of their own.
        assert!(!seen.contains(&f.statistics_verdict(&FilterContext::default())));
    }

    #[test]
    fn unknown_values_are_ignored_not_failed() {
        // No payload, stats, interface or capture known.
        let ctx = FilterContext { key: MessageKey::standard(0x100), ..Default::default() };
        assert!(check("data[1]&0x80", &ctx));
        assert!(check("-data[1]&0x80", &ctx));
        assert!(check("changing rate>10 iface:can1 capture:x", &ctx));
        // ...but decidable terms still decide.
        assert!(!check("data[1]&0x80 id:0x200", &ctx));
        assert!(check("data[1]&0x80 | id:0x200", &ctx));
        assert!(check("id:0x100 | data[1]&0x80", &ctx));
    }

    #[test]
    fn interface_and_capture() {
        let ifaces = ["can0", "can1"];
        let ctx = FilterContext { ifaces: Some(&ifaces), capture: Some("idle-run"), ..Default::default() };
        assert!(check("iface:can1", &ctx));
        assert!(check("iface:CAN0", &ctx));
        assert!(!check("iface:can2", &ctx));
        assert!(check("capture:idle", &ctx) && check("cap:RUN", &ctx));
        assert!(!check("capture:brake", &ctx));
    }

    #[test]
    fn j1939_terms() {
        // Priority 6, PGN 0xFEF1 (PDU2), SA 0x00.
        let ctx = FilterContext { key: MessageKey::extended(0x18FEF100), ..Default::default() };
        assert!(check("pgn:0xFEF1", &ctx));
        assert!(check("pgn:65265", &ctx));
        assert!(check("pgn:0xFE00-0xFEFF", &ctx));
        assert!(check("sa:0x00", &ctx) && check("sa:0", &ctx));
        assert!(!check("sa:0x21", &ctx));
        assert!(check("prio:6", &ctx) && check("prio:<7", &ctx) && !check("prio:<4", &ctx));
        // PDU2 has no destination address.
        assert!(!check("da:0xFF", &ctx));
        // PDU1: PGN 0xEA00, DA 0xFF, SA 0x21.
        let pdu1 = FilterContext { key: MessageKey::extended(0x18EAFF21), ..Default::default() };
        assert!(check("pgn:0xEA00 da:0xFF sa:0x21", &pdu1));
        assert!(check("da:255", &pdu1));
        // Standard IDs never match J1939 terms.
        let std = FilterContext { key: MessageKey::standard(0x100), ..Default::default() };
        assert!(!check("pgn:0x100", &std) && !check("sa:0", &std));
    }

    #[test]
    fn boolean_structure() {
        let a = ann();
        let ctx = FilterContext {
            key: MessageKey::standard(0x1A0),
            annotation: Some(&a),
            changing: Some(false),
            ..Default::default()
        };
        assert!(check("tag:brake | tag:engine", &ctx));
        assert!(check("tag:engine|tag:brake", &ctx));
        assert!(!check("tag:engine | changing", &ctx));
        assert!(check("(tag:engine | tag:brake) named", &ctx));
        assert!(!check("(tag:engine | tag:brake) unnamed", &ctx));
        assert!(check("-(tag:engine | changing)", &ctx));
        assert!(check("- changing", &ctx));
        // AND binds tighter than OR.
        assert!(check("tag:engine changing | tag:brake static", &ctx));
        for bad in ["(", ")", "tag:a |", "| tag:a", "(tag:a", "tag:a )", "-", "\"open", "bogus:1", "tag:"] {
            assert!(Filter::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn source_is_kept() {
        let f = Filter::parse("  tag:brake changing ").unwrap();
        assert_eq!(f.source(), "tag:brake changing");
    }
}
