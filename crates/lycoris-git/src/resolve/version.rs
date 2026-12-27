//! Looking up many runs of lines in one version of a file.

use std::cell::OnceCell;
use std::collections::HashMap;

use bstr::ByteSlice as _;

/// One of the versions git merged, `None` when it is not known.
///
/// The conflict blocks of a file ask for their sections one after the other. Reading the
/// version from its start each time makes the work grow with blocks times lines, so the first
/// question notes where each line is, and a section is looked for only where its rarest line is.
#[derive(Debug)]
pub(super) struct Version<'a> {
    text: Option<&'a [u8]>,
    index: OnceCell<Index<'a>>,
}

#[derive(Debug)]
struct Index<'a> {
    /// The lines, each with its line ending.
    lines: Vec<&'a [u8]>,
    /// The first place of each distinct line, and how many it has.
    places: HashMap<&'a [u8], (usize, usize)>,
    /// For each line the next one with the same text, or its own place when it is the last.
    next: Vec<usize>,
}

impl<'a> Index<'a> {
    fn new(text: &'a [u8]) -> Self {
        let lines: Vec<&[u8]> = text.lines_with_terminator().collect();
        let mut places: HashMap<&[u8], (usize, usize)> = HashMap::new();
        let mut next = vec![0; lines.len()];
        for (at, (line, next)) in lines.iter().zip(&mut next).enumerate().rev() {
            let (first, count) = places.entry(line).or_insert((at, 0));
            *next = *first;
            (*first, *count) = (at, *count + 1);
        }
        Index {
            lines,
            places,
            next,
        }
    }

    /// Where `line` is, in order.
    fn places_of(&self, line: &[u8]) -> impl Iterator<Item = usize> + '_ {
        let first = self.places.get(line).map(|&(first, _)| first);
        std::iter::successors(first, |&at| {
            self.next.get(at).copied().filter(|&next| next != at)
        })
    }

    /// Whether `section` stands at line `start`. The last line may lack its line ending: git
    /// then gave it the block's.
    fn holds_at(&self, start: usize, section: &[&[u8]]) -> bool {
        let Some(here) = self.lines.get(start..start + section.len()) else {
            return false;
        };
        here.iter().zip(section).all(|(here, line)| {
            here == line
                || !here.ends_with(b"\n")
                    && matches!(line.strip_prefix(*here), Some(b"\n" | b"\r\n"))
        })
    }
}

impl<'a> Version<'a> {
    pub(super) fn new(text: Option<&'a [u8]>) -> Self {
        Version {
            text,
            index: OnceCell::new(),
        }
    }

    /// Whether `section` is whole lines of the version (not known: anything fits). git copies
    /// each side's lines as they are, ending a last line that had no newline with the block's
    /// line ending (`\n`, or `\r\n` in a CR LF block).
    pub(super) fn holds(&self, section: &[u8]) -> bool {
        let Some(text) = self.text else {
            return true;
        };
        let section: Vec<&[u8]> = section.lines_with_terminator().collect();
        let index = self.index.get_or_init(|| Index::new(text));
        let at_the_end = index.lines.len().checked_sub(section.len());
        if section.is_empty() || at_the_end.is_some_and(|start| index.holds_at(start, &section)) {
            return true;
        }
        // Anywhere else each line of the section is a line of the version, ending included.
        let count = |line: &[u8]| index.places.get(line).map_or(0, |&(_, count)| count);
        let rarest = section
            .iter()
            .enumerate()
            .min_by_key(|(_, line)| count(line));
        rarest.is_some_and(|(offset, line)| {
            index
                .places_of(line)
                .filter_map(|at| at.checked_sub(offset))
                .any(|start| index.holds_at(start, &section))
        })
    }
}

#[cfg(test)]
mod tests {
    use bstr::ByteSlice as _;
    use proptest::prelude::*;

    use super::Version;

    /// The rule, read from the start of the version for every section.
    fn holds_lines(version: &[u8], section: &[u8]) -> bool {
        let whole_lines_of = |haystack: &[u8]| {
            std::iter::once(0)
                .chain(haystack.find_iter(b"\n").map(|newline| newline + 1))
                .any(|at| {
                    let end = at + section.len();
                    haystack[at..].starts_with(section)
                        && (section.ends_with(b"\n") || end == haystack.len())
                })
        };
        section.is_empty()
            || whole_lines_of(version)
            || !version.is_empty()
                && !version.ends_with(b"\n")
                && [&b"\n"[..], b"\r\n"]
                    .iter()
                    .any(|ending| whole_lines_of(&[version, ending].concat()))
    }

    fn lines(most: usize) -> impl Strategy<Value = Vec<u8>> {
        let line = prop_oneof![
            4 => Just("\n"), 4 => Just("a\n"), 2 => Just("a\r\n"), 2 => Just("b\n"),
            1 => Just("\r\n"), 1 => Just("a"), 1 => Just("a\r"), 1 => Just("ab\n"),
        ];
        prop::collection::vec(line, 0..most).prop_map(|lines| lines.concat().into_bytes())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4000))]

        #[test]
        fn a_section_is_found_exactly_where_reading_the_version_finds_it(
            version in lines(12),
            others in lines(4),
            cut in any::<(prop::sample::Index, prop::sample::Index)>(),
        ) {
            // A run of the version's own lines, which is there, and lines that may not be.
            let own: Vec<&[u8]> = version.lines_with_terminator().collect();
            let (a, b) = (cut.0.index(own.len() + 1), cut.1.index(own.len() + 1));
            let mut run = own[a.min(b)..a.max(b)].concat();
            let sections = [others.clone(), [run.clone(), others].concat(), run.clone(), {
                run.push(b'\n');
                run
            }];
            let index = Version::new(Some(&version));
            for section in &sections {
                prop_assert_eq!(
                    index.holds(section),
                    holds_lines(&version, section),
                    "{:?} in {:?}", section.as_bstr(), version.as_bstr()
                );
            }
        }
    }

    #[test]
    fn a_side_line_that_lost_its_newline_or_shares_blank_lines_still_fits() {
        let holds = |version: &[u8], section: &[u8]| Version::new(Some(version)).holds(section);
        assert!(holds(b"b\n\n\n", b"\n\n"), "overlapping blank lines");
        assert!(holds(b"x\nend", b"end\n"), "git ended the last line");
        assert!(holds(b"x\r\nend", b"end\r\n"), "with CR LF in such a block");
        assert!(!holds(b"xend\n", b"end\n"), "not from a line start");
        assert!(!holds(b"end more\n", b"end"), "not to a line end");
        assert!(
            Version::new(None).holds(b"anything\n"),
            "an unknown version fits"
        );
    }

    /// Reading the version from its start for each section takes half a minute here. The limit is
    /// many times what looking them up takes.
    #[test]
    fn many_sections_are_found_without_reading_the_version_for_each() {
        let version: String = (0..60_000).map(|line| line.to_string() + "\n").collect();
        let index = Version::new(Some(version.as_bytes()));
        let started = std::time::Instant::now();
        for section in version.as_bytes().lines_with_terminator() {
            assert!(index.holds(section));
        }
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
    }
}
