//! Parsing git's progress lines (clone, fetch, push, LFS) into [`Progress`].

/// One progress report parsed from a git stderr line.
///
/// Git reports progress only with `--progress` when stderr is not a terminal, as lines such as
/// `Receiving objects:  83% (2272/2737), 2.34 MiB | 14.35 MiB/s` separated by `\r` while a
/// phase runs and ending with `, done.`.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    /// The phase name as git prints it (`"Receiving objects"`), without a `remote: ` prefix.
    pub phase: String,
    /// Units done so far.
    pub done: u64,
    /// Total units, when git knows them (counting phases print only a running count).
    pub total: Option<u64>,
    /// Bytes transferred, when git reports a size (`2.34 MiB` → 2 453 667).
    pub bytes: Option<u64>,
    /// Whether this line ends the phase (`, done.`).
    pub finished: bool,
}

/// Parses one progress line; `None` for any other line (warnings, hook output, remote
/// messages), which the caller keeps verbatim.
///
/// Accepts `[remote: ]<Phase>: <pct>% (<done>/<total>)[, <size> | <rate>][, done.]` and the
/// count-only form `[remote: ]<Phase>: <done>[, done.]`. Split git's stderr on both `\r` and
/// `\n` before calling this; trailing padding spaces are ignored.
pub fn parse_progress(line: &str) -> Option<Progress> {
    let line = line.trim_end();
    let line = line.strip_prefix("remote: ").unwrap_or(line);
    let (phase, rest) = line.split_once(": ")?;
    let valid_phase = phase.starts_with(|ch: char| ch.is_ascii_alphabetic())
        && phase
            .chars()
            .all(|ch| ch.is_ascii_alphabetic() || ch == ' ');
    if !valid_phase {
        return None;
    }
    let rest = rest.trim_start();
    let (rest, finished) = match rest.strip_suffix(", done.") {
        Some(rest) => (rest, true),
        None => (rest, false),
    };

    if let Some((percent, rest)) = rest.split_once("% (") {
        percent.trim().parse::<u8>().ok()?;
        let (counts, extra) = rest.split_once(')')?;
        let (done, total) = counts.split_once('/')?;
        let bytes = extra
            .strip_prefix(", ")
            .and_then(|extra| parse_size(extra.split('|').next()?.trim()));
        return Some(Progress {
            phase: phase.to_owned(),
            done: done.parse().ok()?,
            total: Some(total.parse().ok()?),
            bytes,
            finished,
        });
    }
    Some(Progress {
        phase: phase.to_owned(),
        done: rest.parse().ok()?,
        total: None,
        bytes: None,
        finished,
    })
}

/// Parses git's human sizes (`512 bytes`, `1.50 KiB`, `2.34 MiB`, `1.00 GiB`) using exact
/// integer arithmetic, rejecting non-finite, negative, malformed or overflowing values.
fn parse_size(text: &str) -> Option<u64> {
    let (number, unit) = text.split_once(' ')?;
    let scale: u128 = match unit {
        "bytes" | "byte" => 1,
        "KiB" => 1_024,
        "MiB" => 1_024 * 1_024,
        "GiB" => 1_024 * 1_024 * 1_024,
        "TiB" => 1_024 * 1_024 * 1_024 * 1_024,
        _ => return None,
    };
    let (whole_str, frac_str) = match number.split_once('.') {
        Some((whole, frac)) => (whole, frac),
        None => (number, ""),
    };
    if whole_str.is_empty() && frac_str.is_empty() {
        return None;
    }
    if !whole_str.bytes().all(|b| b.is_ascii_digit())
        || !frac_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole: u128 = if whole_str.is_empty() {
        0
    } else {
        whole_str.parse().ok()?
    };
    let mut bytes = whole.checked_mul(scale)?;
    if !frac_str.is_empty() {
        // Use up to 12 fractional digits (far beyond git's 2-digit precision) to avoid
        // overflowing `10u128.pow(frac_digits)` on arbitrarily long decimal tails.
        let capped = frac_str.get(..frac_str.len().min(12)).unwrap_or(frac_str);
        let frac: u128 = capped.parse().ok()?;
        let denom = 10u128.checked_pow(u32::try_from(capped.len()).ok()?)?;
        let scaled = frac.checked_mul(scale)?;
        // Round half to even / half up (matches git's 2-decimal sizes like 2.34 MiB -> 2_453_668).
        let rounded = scaled.checked_add(denom / 2)? / denom;
        bytes = bytes.checked_add(rounded)?;
    }
    u64::try_from(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(
        phase: &str,
        done: u64,
        total: Option<u64>,
        bytes: Option<u64>,
        finished: bool,
    ) -> Progress {
        Progress {
            phase: phase.to_owned(),
            done,
            total,
            bytes,
            finished,
        }
    }

    #[test]
    fn parses_git_progress_lines() {
        let cases = [
            (
                "remote: Counting objects:   1% (28/2737)        ",
                Some(progress("Counting objects", 28, Some(2737), None, false)),
            ),
            (
                "Receiving objects:  83% (2272/2737), 2.34 MiB | 14.35 MiB/s",
                Some(progress(
                    "Receiving objects",
                    2272,
                    Some(2737),
                    Some(2_453_668),
                    false,
                )),
            ),
            (
                "Receiving objects: 100% (2737/2737), 2.34 MiB | 14.35 MiB/s, done.",
                Some(progress(
                    "Receiving objects",
                    2737,
                    Some(2737),
                    Some(2_453_668),
                    true,
                )),
            ),
            (
                "Resolving deltas: 100% (1749/1749), done.",
                Some(progress("Resolving deltas", 1749, Some(1749), None, true)),
            ),
            (
                "remote: Enumerating objects: 2737, done.        ",
                Some(progress("Enumerating objects", 2737, None, None, true)),
            ),
            (
                "Uploading LFS objects:  50% (1/2), 1.2 MB | 2 MB/s",
                Some(progress("Uploading LFS objects", 1, Some(2), None, false)),
            ),
            (
                "Writing objects: 100% (3/3), 512 bytes | 512.00 KiB/s, done.",
                Some(progress("Writing objects", 3, Some(3), Some(512), true)),
            ),
            ("Cloning into 'clonetest'...", None),
            (
                "remote: Create a pull request for 'x' on GitHub by visiting:",
                None,
            ),
            ("warning: redirecting to https://example.com/", None),
            ("hint: Updates were rejected: 50% (1/2)", None),
            ("", None),
        ];
        for (line, expected) in cases {
            assert_eq!(parse_progress(line), expected, "{line:?}");
        }
    }
}
