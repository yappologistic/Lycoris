//! [`LogDocument`]: a GitHub Actions log parsed once into display lines.
//!
//! A job log is UTF-8 text, usually starting with a byte-order mark, one line per output
//! line, each prefixed with its time (`2026-12-04T06:20:10.1234567Z text`). The runner marks
//! lines with workflow commands: `##[group]` / `##[endgroup]` fold, `##[error]`,
//! `##[warning]` and `##[notice]` report problems, `##[debug]` lines come from debug logging,
//! and `[command]` (or `##[command]`) echoes a command line the runner ran.
//!
//! Parsing does everything that does not depend on the window: it splits lines, reads each
//! time, recognises the marker, removes terminal escapes and turns SGR colours into syntax
//! spans ([`super::sgr`]). The display text of every line lives in one string, so a 100k-line
//! log is a handful of allocations. A carriage return inside a line keeps only what follows
//! the last one, as a terminal would show a progress line after it redrew itself.
//!
//! Offsets are `u32` to halve the line table; parsing stops at 4 GiB of display text.

use std::ops::Range;

use lycoris_syntax::Span;

use super::sgr;

/// What a line is, from its workflow-command marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineKind {
    /// Ordinary output.
    Output,
    /// `##[group]`: starts a foldable group; the text is the group's title.
    GroupStart,
    /// `##[endgroup]`: ends the innermost group. Never shown.
    GroupEnd,
    /// `##[error]`.
    Error,
    /// `##[warning]`.
    Warning,
    /// `##[notice]`.
    Notice,
    /// `##[debug]`, present when debug logging was on.
    Debug,
    /// `[command]`: a command line the runner echoes before running it.
    Command,
}

/// When a line was written, as the runner stamped it (UTC).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineTime {
    /// Seconds since the Unix epoch.
    pub seconds: i64,
    /// Milliseconds within the second.
    pub millis: u16,
}

impl LineTime {
    /// `HH:MM:SS.mmm` in UTC, the timestamp column's text.
    pub fn clock(self) -> String {
        let of_day = self.seconds.rem_euclid(86_400);
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            of_day / 3600,
            (of_day / 60) % 60,
            of_day % 60,
            self.millis
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineRecord {
    text: (u32, u32),
    spans: (u32, u32),
    time: Option<LineTime>,
    kind: LineKind,
}

/// A parsed log. Cheap to read from any thread; build it off the UI thread with
/// [`LogDocument::parse`] (or [`LogDocument::parse_prefix`] for a quick first screen).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogDocument {
    text: String,
    lines: Vec<LineRecord>,
    spans: Vec<Span>,
    /// Whether parsing stopped before the end of the input.
    truncated: bool,
}

/// The display text cap: line offsets are `u32`.
const MAX_TEXT: usize = u32::MAX as usize;

impl LogDocument {
    /// Parses a whole log.
    pub fn parse(bytes: &[u8]) -> LogDocument {
        LogDocument::parse_prefix(bytes, usize::MAX)
    }

    /// Parses the first `max_lines` lines of a log; [`LogDocument::is_truncated`] then says
    /// whether more followed. A view shows this first while the whole log parses.
    pub fn parse_prefix(bytes: &[u8], max_lines: usize) -> LogDocument {
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let mut document = LogDocument::default();
        let mut rest = bytes;
        while !rest.is_empty() {
            if document.lines.len() == max_lines || document.text.len() >= MAX_TEXT {
                document.truncated = true;
                break;
            }
            let (line, after) = match rest.iter().position(|&byte| byte == b'\n') {
                Some(end) => (rest.get(..end), rest.get(end + 1..)),
                None => (Some(rest), None),
            };
            let (line, after) = (line.unwrap_or_default(), after.unwrap_or_default());
            document.push_line(line);
            rest = after;
        }
        document
    }

    /// Appends one more log (a step's own log while its job runs), parsed like the first.
    pub fn append(&mut self, other: LogDocument) {
        let text_base = offset(self.text.len());
        let span_base = offset(self.spans.len());
        self.text.push_str(&other.text);
        self.spans.extend(other.spans);
        self.lines.extend(other.lines.into_iter().map(|mut line| {
            line.text = (
                line.text.0.saturating_add(text_base),
                line.text.1.saturating_add(text_base),
            );
            line.spans = (
                line.spans.0.saturating_add(span_base),
                line.spans.1.saturating_add(span_base),
            );
            line
        }));
        self.truncated |= other.truncated;
    }

    fn push_line(&mut self, raw: &[u8]) {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let (time, rest) = match split_time(raw) {
            Some((time, rest)) => (Some(time), rest),
            None => (None, raw),
        };
        // A redrawn progress line: only what followed the last carriage return shows.
        let rest = match rest.iter().rposition(|&byte| byte == b'\r') {
            Some(at) => rest.get(at + 1..).unwrap_or_default(),
            None => rest,
        };
        let (kind, body) = split_marker(rest);
        let body = String::from_utf8_lossy(body);
        let start = self.text.len();
        let span_start = self.spans.len();
        // Spans come back relative to the line, which is what the line drawing expects.
        sgr::strip_into(&body, &mut self.text, &mut self.spans);
        self.lines.push(LineRecord {
            text: (offset(start), offset(self.text.len())),
            spans: (offset(span_start), offset(self.spans.len())),
            time,
            kind,
        });
    }

    /// The number of lines.
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// Whether the log has no lines.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Whether parsing stopped early ([`LogDocument::parse_prefix`], or the size cap).
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Line `index`'s display text: no time, no marker, no escapes.
    pub fn text(&self, index: usize) -> &str {
        self.lines
            .get(index)
            .and_then(|line| self.text.get(line.text.0 as usize..line.text.1 as usize))
            .unwrap_or_default()
    }

    /// Line `index`'s colour spans, relative to its text.
    pub fn spans(&self, index: usize) -> &[Span] {
        self.lines
            .get(index)
            .and_then(|line| self.spans.get(line.spans.0 as usize..line.spans.1 as usize))
            .unwrap_or_default()
    }

    /// Line `index`'s kind ([`LineKind::Output`] past the end).
    pub fn kind(&self, index: usize) -> LineKind {
        self.lines
            .get(index)
            .map_or(LineKind::Output, |line| line.kind)
    }

    /// Line `index`'s time, when it had one.
    pub fn time(&self, index: usize) -> Option<LineTime> {
        self.lines.get(index).and_then(|line| line.time)
    }

    /// The lines of `kind` within `range`, in order.
    pub fn lines_of(&self, kind: LineKind, range: Range<usize>) -> Vec<usize> {
        let end = range.end.min(self.lines.len());
        let start = range.start.min(end);
        self.lines
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .filter(|(_, line)| line.kind == kind)
            .map(|(index, _)| start + index)
            .collect()
    }

    /// The longest display text in characters (for the horizontal scroll range).
    pub fn widest(&self) -> usize {
        (0..self.lines.len())
            .map(|index| self.text(index).chars().count())
            .max()
            .unwrap_or(0)
    }
}

/// `n` as a stored offset; text beyond 4 GiB is never stored (parsing stops first).
fn offset(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Splits `YYYY-MM-DDTHH:MM:SS[.fraction]Z ` off the start of a line.
fn split_time(line: &[u8]) -> Option<(LineTime, &[u8])> {
    let digits = |range: Range<usize>| -> Option<i64> {
        let part = line.get(range)?;
        part.iter().try_fold(0i64, |value, &byte| {
            byte.is_ascii_digit()
                .then(|| value * 10 + i64::from(byte - b'0'))
        })
    };
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    if separators
        .iter()
        .any(|&(at, expected)| line.get(at) != Some(&expected))
    {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    let mut at = 19;
    let mut millis = 0u16;
    if line.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        while line.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        // The first three fraction digits are the milliseconds.
        let wanted = (at - start).min(3);
        let value = digits(start..start + wanted)?;
        let scale = match wanted {
            0 => 1000,
            1 => 100,
            2 => 10,
            _ => 1,
        };
        millis = u16::try_from(value * scale).unwrap_or(0);
    }
    if line.get(at) != Some(&b'Z') {
        return None;
    }
    at += 1;
    // The text follows one space; a line with nothing after its time has none.
    let rest = match line.get(at) {
        Some(b' ') => line.get(at + 1..).unwrap_or_default(),
        None => &[][..],
        Some(_) => return None,
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second.min(60);
    Some((LineTime { seconds, millis }, rest))
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The marker at the start of a line's text and the text after it.
fn split_marker(text: &[u8]) -> (LineKind, &[u8]) {
    if let Some(rest) = text.strip_prefix(b"[command]") {
        return (LineKind::Command, rest);
    }
    let Some(after) = text.strip_prefix(b"##[") else {
        return (LineKind::Output, text);
    };
    let Some(close) = after.iter().position(|&byte| byte == b']') else {
        return (LineKind::Output, text);
    };
    // `##[error file=src/a.rs,line=3]` style properties may follow the name.
    let name = after
        .get(..close)
        .unwrap_or_default()
        .split(|&byte| byte == b' ')
        .next()
        .unwrap_or_default();
    let kind = match name {
        b"group" => LineKind::GroupStart,
        b"endgroup" => LineKind::GroupEnd,
        b"error" => LineKind::Error,
        b"warning" => LineKind::Warning,
        b"notice" => LineKind::Notice,
        b"debug" => LineKind::Debug,
        b"command" => LineKind::Command,
        _ => return (LineKind::Output, text),
    };
    (kind, after.get(close + 1..).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use lycoris_syntax::Highlight;

    use super::*;

    const LOG: &str = "\u{feff}2026-12-04T06:20:10.1234567Z ##[group]Run cargo test\n\
        2026-12-04T06:20:10.2000000Z \u{1b}[36;1mcargo test --workspace\u{1b}[0m\n\
        2026-12-04T06:20:10.3000000Z ##[endgroup]\n\
        2026-12-04T06:20:11.0000000Z [command]/usr/bin/git version\r\n\
        2026-12-04T06:26:37.5000000Z Downloading 10%\rDownloading 100%\n\
        2026-12-04T06:26:38.0000000Z ##[error]Process completed with exit code 101.\n\
        no timestamp here\n\
        2026-12-04T06:26:39.0000000Z\n\
        2026-12-04T06:26:40.0000000Z ##[shout]not a command\n";

    #[test]
    fn lines_carry_time_kind_and_clean_text() {
        let document = LogDocument::parse(LOG.as_bytes());
        let rows: Vec<(&str, LineKind)> = (0..document.len())
            .map(|index| (document.text(index), document.kind(index)))
            .collect();
        assert_eq!(
            rows,
            [
                ("Run cargo test", LineKind::GroupStart),
                ("cargo test --workspace", LineKind::Output),
                ("", LineKind::GroupEnd),
                ("/usr/bin/git version", LineKind::Command),
                ("Downloading 100%", LineKind::Output),
                ("Process completed with exit code 101.", LineKind::Error),
                ("no timestamp here", LineKind::Output),
                ("", LineKind::Output),
                ("##[shout]not a command", LineKind::Output),
            ]
        );
        assert_eq!(document.spans(1).len(), 1);
        assert_eq!(document.spans(1)[0].class, Highlight::Property);
        assert_eq!(
            document.spans(1)[0].range,
            0.."cargo test --workspace".len()
        );
        assert_eq!(
            document.time(0).map(LineTime::clock).as_deref(),
            Some("06:20:10.123")
        );
        assert_eq!(document.time(6), None);
        assert!(document.time(7).is_some());
        assert_eq!(document.lines_of(LineKind::Error, 0..document.len()), [5]);
        assert!(!document.is_truncated());
    }

    #[test]
    fn times_are_unix_seconds() {
        let (time, rest) = split_time(b"2026-12-04T06:20:10.5Z hi").unwrap();
        // `date -u -d 2026-12-04T06:20:10Z +%s`
        assert_eq!(time.seconds, 1_796_365_210);
        assert_eq!(time.millis, 500);
        assert_eq!(rest, b"hi");
        assert_eq!(split_time(b"1970-01-01T00:00:00Z x").unwrap().0.seconds, 0);
        assert_eq!(
            split_time(b"2000-03-01T00:00:00Z x").unwrap().0.seconds,
            951_868_800
        );
        assert!(split_time(b"2026-13-04T06:20:10Z x").is_none());
        assert!(split_time(b"2026-12-04 06:20:10Z x").is_none());
        assert!(split_time(b"2026-12-04T06:20:10Zx").is_none());
    }

    #[test]
    fn a_prefix_stops_early_and_says_so() {
        let document = LogDocument::parse_prefix(LOG.as_bytes(), 3);
        assert_eq!(document.len(), 3);
        assert!(document.is_truncated());
        assert_eq!(document.text(2), "");
        let whole = LogDocument::parse_prefix(LOG.as_bytes(), 9);
        assert!(!whole.is_truncated());
    }

    #[test]
    fn appended_logs_keep_their_own_text_and_spans() {
        let mut document = LogDocument::parse(b"2026-12-04T06:20:10Z first\n");
        document.append(LogDocument::parse(
            "\u{1b}[31mred\u{1b}[0m second\n".as_bytes(),
        ));
        assert_eq!(document.len(), 2);
        assert_eq!(document.text(0), "first");
        assert_eq!(document.text(1), "red second");
        assert_eq!(document.spans(0), []);
        assert_eq!(document.spans(1)[0].range, 0..3);
    }

    #[test]
    fn invalid_utf8_is_shown_lossily() {
        let document = LogDocument::parse(b"ok \xff\xfe done\n");
        assert_eq!(document.text(0), "ok \u{fffd}\u{fffd} done");
    }
}
