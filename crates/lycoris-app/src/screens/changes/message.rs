//! Commit messages as the composer edits them: a summary line, a description, and
//! co-authors kept apart from the text until the commit writes them as trailers.

use lycoris_git::CoAuthor;

/// The trailer key git and GitHub use for co-authors.
const CO_AUTHOR_TRAILER: &str = "Co-authored-by:";

/// A message split into the composer's fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Draft {
    /// The first line.
    pub(crate) summary: String,
    /// Everything after the blank line that follows the summary, co-author trailers removed.
    pub(crate) description: String,
    /// The `Co-authored-by` trailers of the message's last paragraph.
    pub(crate) co_authors: Vec<CoAuthor>,
}

impl Draft {
    /// Whether the fields hold nothing.
    pub(crate) fn is_empty(&self) -> bool {
        self.summary.trim().is_empty()
            && self.description.trim().is_empty()
            && self.co_authors.is_empty()
    }

    /// What is left of these fields once `sent` was committed: a field `sent` still starts keeps
    /// what follows it, any other field stays whole, and so do the co-authors `sent` lacks.
    pub(crate) fn without(&self, sent: &Draft) -> Draft {
        fn rest<'a>(now: &'a str, sent: &str) -> Option<&'a str> {
            now.strip_prefix(sent).filter(|_| !sent.is_empty())
        }
        let summary = rest(&self.summary, &sent.summary).map(str::trim_start);
        // Without the blank lines between the two, but with the indentation of its first line.
        let description = rest(&self.description, &sent.description).map(|rest| {
            let text = rest.trim_start();
            let blank = rest.len() - text.len();
            match rest[..blank].rfind('\n') {
                Some(newline) if !text.is_empty() => &rest[newline + 1..],
                _ => text,
            }
        });
        Draft {
            summary: summary.unwrap_or(&self.summary).to_owned(),
            description: description.unwrap_or(&self.description).to_owned(),
            co_authors: self
                .co_authors
                .iter()
                .filter(|co_author| !sent.co_authors.contains(co_author))
                .cloned()
                .collect(),
        }
    }
}

/// The message `git commit` receives for `summary` and `description`: the summary, then a
/// blank line and the description when there is one. Co-authors are not part of it; the
/// commit adds them as trailers.
pub(crate) fn assemble(summary: &str, description: &str) -> String {
    let summary = summary.trim_end();
    let description = description.trim_end();
    if description.trim().is_empty() {
        summary.to_owned()
    } else {
        format!("{summary}\n\n{description}")
    }
}

/// Splits a commit's message back into fields (amend, undo last commit). `Co-authored-by`
/// lines of the last paragraph become co-authors when that paragraph holds only trailers;
/// other trailers stay in the description.
pub(crate) fn split(message: &str) -> Draft {
    let message = message.trim_end();
    let (summary, rest) = message.split_once('\n').unwrap_or((message, ""));
    let rest = rest.trim_start_matches('\n');
    let mut paragraphs: Vec<String> = rest.split("\n\n").map(str::to_owned).collect();
    let mut co_authors = Vec::new();
    if let Some(last) = paragraphs.pop() {
        let lines: Vec<&str> = last.lines().collect();
        let parsed: Vec<Option<CoAuthor>> = lines.iter().map(|line| co_author_line(line)).collect();
        let only_trailers = lines.iter().all(|line| is_trailer(line));
        if only_trailers && parsed.iter().any(Option::is_some) {
            co_authors = parsed.iter().flatten().cloned().collect();
            let others: Vec<&str> = lines
                .iter()
                .zip(&parsed)
                .filter(|(_, co_author)| co_author.is_none())
                .map(|(line, _)| *line)
                .collect();
            if !others.is_empty() {
                paragraphs.push(others.join("\n"));
            }
        } else {
            paragraphs.push(last);
        }
    }
    Draft {
        summary: summary.to_owned(),
        description: paragraphs.join("\n\n").trim_end().to_owned(),
        co_authors,
    }
}

/// The co-author a `Co-authored-by: Name <email>` line names.
fn co_author_line(line: &str) -> Option<CoAuthor> {
    let value = line.strip_prefix(CO_AUTHOR_TRAILER)?.trim();
    super::co_authors::parse(value).ok()
}

/// Whether `line` looks like a git trailer (`Key: value`, the key without spaces).
fn is_trailer(line: &str) -> bool {
    line.split_once(':').is_some_and(|(key, _)| {
        !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What was typed behind a committed description starts at its own first line, indented as
    /// it was; blank lines alone are nothing.
    #[test]
    fn what_follows_a_committed_description_keeps_its_indentation() {
        let draft = |description: &str| Draft {
            description: description.to_owned(),
            ..Draft::default()
        };
        let left = |now: &str| draft(now).without(&draft("Why.")).description;
        assert_eq!(
            left("Why.\n\n    code()\n    more()"),
            "    code()\n    more()"
        );
        assert_eq!(left("Why. And how."), "And how.");
        assert_eq!(left("Why.\n\n  "), "");
        assert_eq!(left("Rewritten"), "Rewritten");
    }

    #[test]
    fn assembles_summary_and_description() {
        assert_eq!(assemble("Fix it  ", ""), "Fix it");
        assert_eq!(assemble("Fix it", "  \n"), "Fix it");
        assert_eq!(
            assemble("Fix it", "Why.\n\nHow.\n"),
            "Fix it\n\nWhy.\n\nHow."
        );
    }

    #[test]
    fn splits_messages_and_takes_co_authors_out_of_the_trailers() {
        let draft = split(
            "Back off fetches\n\nRetries wait longer.\n\nSigned-off-by: Me <me@example.com>\n\
             Co-authored-by: Ada <ada@example.com>\n",
        );
        assert_eq!(draft.summary, "Back off fetches");
        assert_eq!(
            draft.description,
            "Retries wait longer.\n\nSigned-off-by: Me <me@example.com>"
        );
        assert_eq!(
            draft.co_authors,
            [CoAuthor {
                name: "Ada".into(),
                email: "ada@example.com".into()
            }]
        );
    }

    #[test]
    fn a_prose_paragraph_mentioning_co_authors_is_left_alone() {
        let message = "Summary\n\nThanks to\nCo-authored-by: Ada <ada@example.com> for this";
        let draft = split(message);
        assert_eq!(draft.co_authors, Vec::new());
        assert_eq!(assemble(&draft.summary, &draft.description), message);
    }

    #[test]
    fn summary_only_round_trips() {
        let draft = split("Just a summary\n");
        assert_eq!(draft.summary, "Just a summary");
        assert_eq!(draft.description, "");
        assert_eq!(
            assemble(&draft.summary, &draft.description),
            "Just a summary"
        );
    }
}
