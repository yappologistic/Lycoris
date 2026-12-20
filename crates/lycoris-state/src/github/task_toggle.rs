//! Task-list checkboxes ticked in a description or comment, sent without undoing edits made
//! on GitHub meanwhile.
//!
//! Ticking a checkbox changes one character of the Markdown, but GitHub's REST API takes the
//! whole body (`PATCH` with `body`) and has no `If-Match` for issues, pull requests or
//! comments. Sending the body as the user saw it would silently undo any edit someone made on
//! GitHub since the conversation was read. So a toggle reads the body GitHub has right before
//! it is sent ([`Client::current_body`]) and makes the same one-character change there
//! ([`TaskToggle::reapply`]) when the checkbox's line is still exactly as the user saw it.
//! When it is not (the line was edited, removed, or ticked by someone else), nothing is sent
//! and the toggle fails with [`WriteError::Changed`]: "This changed on GitHub; refresh and try
//! again".
//!
//! The pull request and issue details send toggles with
//! [`toggle_pull_task`](crate::toggle_pull_task) and
//! [`toggle_issue_task`](crate::toggle_issue_task), which read the body with
//! [`current_toggle`] and then submit the write like any other edit.
//!
//! # Threading
//!
//! [`TaskToggle::reapply`] is pure; [`current_toggle`] is a runtime-agnostic future awaited
//! from a foreground task.

use lycoris_github::{BodyOf, Client, RepoRef};

use crate::github::writes::WriteError;

/// One task-list checkbox flipped by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskToggle {
    /// Whose body the checkbox is in.
    pub of: BodyOf,
    /// The body as the user saw it.
    pub seen: String,
    /// `seen` with the checkbox flipped: exactly one character differs.
    pub toggled: String,
}

impl TaskToggle {
    /// `current` with the same checkbox flipped, when the checkbox's line appears in `current`
    /// exactly as the user saw it. Lines are matched by their text and by which occurrence of
    /// that text they are, so a toggle still lands when lines were added or removed elsewhere,
    /// and never lands on a different line that happens to read the same. `None` when the line
    /// changed or is gone, when identical lines were added or removed (the occurrence is then
    /// ambiguous), or when `seen` and `toggled` do not differ in exactly one character.
    pub fn reapply(&self, current: &str) -> Option<String> {
        let (seen, toggled) = (self.seen.as_bytes(), self.toggled.as_bytes());
        if seen.len() != toggled.len() {
            return None;
        }
        let mut differing = seen
            .iter()
            .zip(toggled)
            .enumerate()
            .filter(|(_, (before, after))| before != after);
        let (at, (before, &after)) = differing.next()?;
        if differing.next().is_some() || !after.is_ascii() || !before.is_ascii() {
            return None;
        }
        let line_start = self.seen[..at].rfind('\n').map_or(0, |newline| newline + 1);
        let line_end = self.seen[at..]
            .find('\n')
            .map_or(self.seen.len(), |newline| at + newline);
        let line = &self.seen[line_start..line_end];
        let column = at - line_start;

        let occurrence = line_starts(&self.seen)
            .take_while(|&start| start < line_start)
            .filter(|&start| line_at(&self.seen, start) == line)
            .count();
        let in_seen = line_starts(&self.seen)
            .filter(|&start| line_at(&self.seen, start) == line)
            .count();
        let matches: Vec<usize> = line_starts(current)
            .filter(|&start| line_at(current, start) == line)
            .collect();
        if matches.len() != in_seen {
            return None;
        }
        let target = matches.get(occurrence)? + column;
        let mut reapplied = current.as_bytes().to_vec();
        *reapplied.get_mut(target)? = after;
        String::from_utf8(reapplied).ok()
    }
}

/// The byte offset where each line of `text` starts.
fn line_starts(text: &str) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0).chain(text.match_indices('\n').map(|(newline, _)| newline + 1))
}

/// The line of `text` that starts at `start`, without its newline.
fn line_at(text: &str, start: usize) -> &str {
    let rest = &text[start..];
    rest.find('\n').map_or(rest, |end| &rest[..end])
}

/// The body to send for `toggle`: the body GitHub has now with the checkbox flipped
/// ([`TaskToggle::reapply`]). [`WriteError::Changed`] when the checkbox's line changed on
/// GitHub; the read's own failure (offline, signed out, gone) as its [`WriteError`].
pub async fn current_toggle(
    client: &Client,
    repo: &RepoRef,
    toggle: &TaskToggle,
) -> Result<String, WriteError> {
    let current = client
        .current_body(repo, toggle.of)
        .await
        .map_err(|error| WriteError::from_api(&error))?;
    toggle.reapply(&current).ok_or(WriteError::Changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEEN: &str = "Plan:\n\n- [x] Parse\n- [ ] Render\n- [ ] Ship\n";

    /// The toggle of `- [ ] Render` in [`SEEN`].
    fn render_ticked() -> TaskToggle {
        TaskToggle {
            of: BodyOf::Issue(7),
            seen: SEEN.to_owned(),
            toggled: SEEN.replacen("- [ ] Render", "- [x] Render", 1),
        }
    }

    #[test]
    fn an_unchanged_body_gets_exactly_the_toggle() {
        let toggle = render_ticked();
        assert_eq!(toggle.reapply(SEEN), Some(toggle.toggled));
    }

    #[test]
    fn edits_elsewhere_are_kept_and_the_checkbox_still_flips() {
        let current = "Plan (updated on GitHub):\n\n- [x] Parse\n- [ ] Lex\n- [ ] Render\n- [ ] Ship\n\nCloses #3\n";
        assert_eq!(
            render_ticked().reapply(current).as_deref(),
            Some(
                "Plan (updated on GitHub):\n\n- [x] Parse\n- [ ] Lex\n- [x] Render\n- [ ] Ship\n\nCloses #3\n"
            )
        );
    }

    #[test]
    fn windows_line_endings_as_github_keeps_them_work_too() {
        let seen = "- [ ] One\r\n- [ ] Two\r\n";
        let toggle = TaskToggle {
            of: BodyOf::Comment(1),
            seen: seen.to_owned(),
            toggled: "- [ ] One\r\n- [x] Two\r\n".to_owned(),
        };
        assert_eq!(
            toggle
                .reapply("Added\r\n- [ ] One\r\n- [ ] Two\r\n")
                .as_deref(),
            Some("Added\r\n- [ ] One\r\n- [x] Two\r\n")
        );
    }

    #[test]
    fn a_changed_or_missing_line_is_not_toggled() {
        let toggle = render_ticked();
        // Edited on GitHub.
        assert_eq!(
            toggle.reapply("Plan:\n\n- [x] Parse\n- [ ] Render it\n- [ ] Ship\n"),
            None
        );
        // Removed.
        assert_eq!(toggle.reapply("Plan:\n\n- [x] Parse\n- [ ] Ship\n"), None);
        // Ticked by someone else already: the line no longer reads as the user saw it.
        assert_eq!(toggle.reapply(&toggle.toggled), None);
    }

    #[test]
    fn identical_lines_are_told_apart_by_occurrence() {
        let seen = "- [ ] Test\n- [ ] Test\n";
        let second = TaskToggle {
            of: BodyOf::Issue(1),
            seen: seen.to_owned(),
            toggled: "- [ ] Test\n- [x] Test\n".to_owned(),
        };
        assert_eq!(
            second.reapply("Intro\n- [ ] Test\n- [ ] Test\n").as_deref(),
            Some("Intro\n- [ ] Test\n- [x] Test\n")
        );
        // A third identical line makes "the second one" ambiguous.
        assert_eq!(second.reapply("- [ ] Test\n- [ ] Test\n- [ ] Test\n"), None);
    }

    #[test]
    fn anything_but_a_one_character_change_is_refused() {
        let more = TaskToggle {
            of: BodyOf::Issue(1),
            seen: SEEN.to_owned(),
            toggled: SEEN.replace("[ ]", "[x]"),
        };
        assert_eq!(more.reapply(SEEN), None);
        let same = TaskToggle {
            of: BodyOf::Issue(1),
            seen: SEEN.to_owned(),
            toggled: SEEN.to_owned(),
        };
        assert_eq!(same.reapply(SEEN), None);
    }
}
