//! One-line texts as GitHub draws them outside Markdown bodies:
//!
//! - [`TitleText`]: a pull request or issue title. Only its `code spans` render (in the code
//!   font, on a chip tint); `*stars*`, `#12` and `@user` stay as typed.
//! - [`CommitText`]: a commit message: plain text with its line breaks kept, backticks
//!   literal, and its URLs, `#refs`, mentions and commit hashes in the link colour.
//!
//! Both draw one [`StyledText`], so a title in a list row still truncates with an ellipsis,
//! which a [`MarkdownView`](crate::markdown::MarkdownView) paragraph cannot do. The parsing
//! is `lycoris-markdown`'s (`parse_title`, `parse_commit_message`); this module only styles
//! it. The fonts are passed in rather than inherited because runs are built while
//! rendering, before the parent's text style applies.

use gpui::{
    App, Font, FontStyle, FontWeight, Hsla, IntoElement, RenderOnce, SharedString, StyledText,
    TextRun, Window,
};
use lycoris_markdown::{CommitReference, Inline, IssueReference, Mention};
use lycoris_theme::{ActiveTheme as _, TypeStyle, Typography};

/// How a piece of a one-line text is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    /// Text in the line's own font and colour.
    Plain,
    /// A code span: code font, chip tint.
    Code,
    /// A URL, reference, mention or commit hash: the link colour.
    Link,
}

/// A title's pieces: its code spans apart from the text around them.
pub(crate) fn title_pieces(title: &str) -> Vec<(String, Piece)> {
    let mut pieces = Vec::new();
    for inline in lycoris_markdown::parse_title(title) {
        match inline {
            Inline::Code(code) => pieces.push((code, Piece::Code)),
            other => push_flat(&other, Piece::Plain, &mut pieces),
        }
    }
    pieces
}

/// A commit message's pieces: its text with line breaks as `\n`, and its links.
pub(crate) fn commit_pieces(message: &str) -> Vec<(String, Piece)> {
    let mut pieces = Vec::new();
    for inline in lycoris_markdown::parse_commit_message(message) {
        push_flat(&inline, Piece::Plain, &mut pieces);
    }
    pieces
}

/// Appends the visible text of `inline` as `piece` (links as [`Piece::Link`]).
fn push_flat(inline: &Inline, piece: Piece, pieces: &mut Vec<(String, Piece)>) {
    match inline {
        Inline::Text(text) => push(pieces, text.clone(), piece),
        Inline::Code(code) => push(pieces, code.clone(), piece),
        Inline::LineBreak | Inline::SoftBreak => push(pieces, "\n".to_owned(), piece),
        Inline::Link(link) => {
            for child in &link.content {
                push_flat(child, Piece::Link, pieces);
            }
        }
        Inline::Issue(reference) => push(pieces, issue_text(reference), Piece::Link),
        Inline::Commit(reference) => push(pieces, commit_text(reference), Piece::Link),
        Inline::Mention(mention) => push(pieces, mention_text(mention), Piece::Link),
        Inline::Emphasis(children)
        | Inline::Strong(children)
        | Inline::Strikethrough(children)
        | Inline::Superscript(children)
        | Inline::Subscript(children)
        | Inline::Keyboard(children)
        | Inline::Inserted(children)
        | Inline::Marked(children) => {
            for child in children {
                push_flat(child, piece, pieces);
            }
        }
        // Neither parser makes these; keep nothing rather than guess at a form.
        _ => {}
    }
}

/// Appends `text` as `piece`, joining it to the last piece when they look the same.
fn push(pieces: &mut Vec<(String, Piece)>, text: String, piece: Piece) {
    if text.is_empty() {
        return;
    }
    match pieces.last_mut() {
        Some((last, kind)) if *kind == piece => last.push_str(&text),
        _ => pieces.push((text, piece)),
    }
}

/// `#12`, `GH-12` or `owner/repo#12`, as written.
fn issue_text(reference: &IssueReference) -> String {
    match (&reference.repository, &reference.prefix) {
        (Some(repo), _) => format!("{}/{}#{}", repo.owner, repo.name, reference.number),
        (None, Some(prefix)) => format!("{prefix}{}", reference.number),
        (None, None) => format!("#{}", reference.number),
    }
}

/// The hash shortened to seven characters, as GitHub shows it (with `owner/repo@` for
/// another repository).
fn commit_text(reference: &CommitReference) -> String {
    let short = reference.sha.get(..7).unwrap_or(&reference.sha);
    match &reference.repository {
        Some(repo) => format!("{}/{}@{short}", repo.owner, repo.name),
        None => short.to_owned(),
    }
}

fn mention_text(mention: &Mention) -> String {
    match mention {
        Mention::User(login) => format!("@{login}"),
        Mention::Team { org, team } => format!("@{org}/{team}"),
    }
}

/// The text and runs that draw `pieces` in `style` and `color`.
fn styled(pieces: &[(String, Piece)], style: TypeStyle, color: Hsla, cx: &App) -> StyledText {
    let theme = cx.theme();
    let typography = &theme.typography;
    let colors = theme.colors;
    let font = |family: &SharedString, weight: FontWeight, features| Font {
        family: family.clone(),
        features,
        fallbacks: None,
        weight,
        style: FontStyle::Normal,
    };
    let ui = font(
        &typography.ui_family,
        style.weight,
        Typography::ui_features(),
    );
    let code = font(
        &typography.code_family,
        FontWeight::NORMAL,
        Typography::code_features(false),
    );
    let mut text = String::new();
    let mut runs = Vec::with_capacity(pieces.len());
    for (piece_text, piece) in pieces {
        text.push_str(piece_text);
        let (font, color, background) = match piece {
            Piece::Plain => (ui.clone(), color, None),
            Piece::Code => (code.clone(), color, Some(colors.chip_fill)),
            Piece::Link => (ui.clone(), colors.accent_text, None),
        };
        runs.push(TextRun {
            len: piece_text.len(),
            font,
            color,
            background_color: background,
            underline: None,
            strikethrough: None,
        });
    }
    StyledText::new(text).with_runs(runs)
}

/// A pull request or issue title with its code spans drawn as code. Its parent sets the
/// size, line height and truncation; `style` gives the weight and `color` the colour.
#[derive(IntoElement)]
pub(crate) struct TitleText {
    title: SharedString,
    style: TypeStyle,
    color: Hsla,
}

impl TitleText {
    /// `title` drawn in `style` and `color`.
    pub(crate) fn new(title: impl Into<SharedString>, style: TypeStyle, color: Hsla) -> Self {
        Self {
            title: title.into(),
            style,
            color,
        }
    }
}

impl RenderOnce for TitleText {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        styled(&title_pieces(&self.title), self.style, self.color, cx)
    }
}

/// A commit message (or its first line) with its links in the link colour.
#[derive(IntoElement)]
pub(crate) struct CommitText {
    message: SharedString,
    style: TypeStyle,
    color: Hsla,
}

impl CommitText {
    /// `message` drawn in `style` and `color`.
    pub(crate) fn new(message: impl Into<SharedString>, style: TypeStyle, color: Hsla) -> Self {
        Self {
            message: message.into(),
            style,
            color,
        }
    }
}

impl RenderOnce for CommitText {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        styled(&commit_pieces(&self.message), self.style, self.color, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(list: &[(&str, Piece)]) -> Vec<(String, Piece)> {
        list.iter()
            .map(|(text, piece)| ((*text).to_owned(), *piece))
            .collect()
    }

    #[test]
    fn a_title_draws_only_its_code_spans_as_code() {
        assert_eq!(
            title_pieces("Fix `cargo fmt` on *stars* and #12"),
            pieces(&[
                ("Fix ", Piece::Plain),
                ("cargo fmt", Piece::Code),
                (" on *stars* and #12", Piece::Plain),
            ])
        );
        assert_eq!(
            title_pieces("An unclosed ` stays"),
            pieces(&[("An unclosed ` stays", Piece::Plain)])
        );
    }

    #[test]
    fn a_commit_message_keeps_its_lines_and_backticks_and_links_references() {
        assert_eq!(
            commit_pieces("Cap `retry` (#12)\n\nSee https://example.com/a by @ada"),
            pieces(&[
                ("Cap `retry` (", Piece::Plain),
                ("#12", Piece::Link),
                (")\n\nSee ", Piece::Plain),
                ("https://example.com/a", Piece::Link),
                (" by ", Piece::Plain),
                ("@ada", Piece::Link),
            ])
        );
    }
}
