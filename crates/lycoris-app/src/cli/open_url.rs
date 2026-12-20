//! "Open GitHub URL…": a one-field dialog from the command palette that routes any
//! pasted GitHub link into Lycoris (pull requests, issues, workflow runs, commits and `/blob/`
//! or `/tree/` links in a local clone) and hands everything else to the browser.
//!
//! # What the field takes
//!
//! The text is checked before the dialog closes ([`link_for`]), so nothing typed there is
//! dropped without a word:
//!
//! - a web address (`https://…` or `http://…`) is routed as it is;
//! - an address without its scheme (`github.com/owner/repo/pull/12`) gets `https://`;
//! - `owner/repo#12` opens that item when one of the listed repositories has that GitHub
//!   remote (its host is taken from the remote, so Enterprise repositories work too);
//! - anything else stays in the field with an error under it, and the dialog stays open.
//!
//! The check reads the listed repositories from memory; nothing touches the disk or GitHub.

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Window, actions, div,
};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, Dialog, StyledExt as _, Surface, TextInput, TextInputEvent};

use super::route::{known_remote, open_github_url};
use crate::Shell;
use crate::commands::{Category, Command, CommandRegistry};
use crate::github_status::is_web;
use crate::navigation::in_main_window;
use crate::shell::{close_dialog, dialog_handler};

/// The field's error while it is empty.
const EMPTY: &str = "Paste a GitHub link";
/// The field's error for text that is no web address and no `owner/repo#number`.
const NOT_A_LINK: &str = "Enter a link that starts with https://";

actions!(
    cli,
    [
        /// Opens the "Open GitHub URL…" dialog.
        OpenGitHubUrl,
    ]
);

/// Registers the "Open GitHub URL…" action and palette command.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &OpenGitHubUrl, cx| open(cx));
    CommandRegistry::register(
        Command::new(OpenGitHubUrl, "Open GitHub URL…", Category::View).synonyms(&[
            "open url",
            "open link",
            "github link",
            "paste url",
        ]),
        cx,
    );
}

/// Opens the "Open GitHub URL…" dialog in the main window.
pub fn open(cx: &mut App) {
    in_main_window(cx, |window, cx| {
        Shell::open_dialog(window, cx, OpenUrlDialog::new);
    });
}

/// One-field dialog for routing a pasted GitHub URL.
pub struct OpenUrlDialog {
    field: Entity<TextInput>,
    /// Clears the field's error at the next edit.
    _edits: Subscription,
}

impl std::fmt::Debug for OpenUrlDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenUrlDialog").finish_non_exhaustive()
    }
}

impl OpenUrlDialog {
    /// Creates the dialog with an empty, focused URL field.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let field = cx.new(|cx| {
            TextInput::new(window, cx)
                .surface(Surface::Raised)
                .placeholder("https://github.com/owner/repo/pull/123")
        });
        field.focus_handle(cx).focus(window, cx);
        let edits = cx.subscribe(&field, |_, field, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Changed) {
                field.update(cx, |field, cx| {
                    if field.error().is_some() {
                        field.set_error(None, cx);
                    }
                });
            }
        });
        OpenUrlDialog {
            field,
            _edits: edits,
        }
    }

    /// The URL field (for tests).
    pub fn field(&self) -> &Entity<TextInput> {
        &self.field
    }

    /// Routes what the field holds and closes the dialog. Text that names nothing (module
    /// docs) stays in the field with the reason under it, and the dialog stays open.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let text = self.field.read(cx).text().trim().to_owned();
        match link_for(&text, cx) {
            Ok(url) => {
                close_dialog(window, cx);
                open_github_url(&url, cx);
            }
            Err(error) => {
                self.field.update(cx, |field, cx| {
                    field.set_error(Some(error), cx);
                });
            }
        }
    }
}

/// The web address `text` (trimmed) stands for, or the error to show under the field
/// (module docs). Reads the listed repositories from memory only.
fn link_for(text: &str, cx: &App) -> Result<String, SharedString> {
    if text.is_empty() {
        return Err(EMPTY.into());
    }
    if text.contains("://") {
        return if is_web(text) {
            Ok(text.to_owned())
        } else {
            Err(NOT_A_LINK.into())
        };
    }
    if let Some((owner, name, number)) = shorthand(text) {
        return match known_remote(owner, name, cx) {
            // `/issues/<n>` is what `#<n>` links to; the router opens a pull request's
            // number in its own screen (`navigation::links`).
            Some(repo) => Ok(format!(
                "https://{}/{}/{}/issues/{number}",
                repo.host, repo.owner, repo.name
            )),
            None => Err(format!(
                "{owner}/{name} isn't one of your repositories here. Paste the full link."
            )
            .into()),
        };
    }
    let with_scheme = format!("https://{text}");
    if names_a_host(text) && is_web(&with_scheme) {
        Ok(with_scheme)
    } else {
        Err(NOT_A_LINK.into())
    }
}

/// Whether `text` starts with a host name (`github.com`, `github.example.com:8443`): labels
/// with a dot between them before the first `/`, so a bare word or a typo is no address.
fn names_a_host(text: &str) -> bool {
    let host = text.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.split(':').next().unwrap_or_default();
    host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// The owner, name and number of `owner/repo#12`, when `text` is exactly that.
fn shorthand(text: &str) -> Option<(&str, &str, u64)> {
    let (repo, number) = text.split_once('#')?;
    let (owner, name) = repo.split_once('/')?;
    let named = |part: &str| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let number = number.parse::<u64>().ok().filter(|number| *number > 0)?;
    (named(owner) && named(name)).then_some((owner, name, number))
}

impl Focusable for OpenUrlDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for OpenUrlDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let note = div()
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_tertiary)
            .child(
                "Pull requests, issues, runs, commits and files open here. Other links open in \
                 your browser.",
            );
        Dialog::new("open-github-url", "Open GitHub URL")
            .on_confirm(dialog_handler(cx, Self::submit))
            .on_cancel(close_dialog)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.field.clone())
                    .child(note),
            )
            .footer(
                Button::new("open-github-url-cancel", "Cancel")
                    .ghost()
                    .on_click(|_, window, cx| close_dialog(window, cx)),
            )
            .footer(
                Button::new("open-github-url-submit", "Open")
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shorthand_is_owner_name_and_a_number_and_nothing_else() {
        assert_eq!(shorthand("ada/widgets#12"), Some(("ada", "widgets", 12)));
        assert_eq!(shorthand("a-b/c.d_e#7"), Some(("a-b", "c.d_e", 7)));
        for text in [
            "widgets#12",
            "ada/widgets",
            "ada/widgets#",
            "ada/widgets#0",
            "ada/widgets#twelve",
            "ada/wid gets#12",
            "ada/../#12",
            "/widgets#12",
            "ada/#12",
            "a/b/c#12",
        ] {
            assert_eq!(shorthand(text), None, "{text}");
        }
    }

    #[test]
    fn a_host_has_a_dot_between_labels() {
        for text in [
            "github.com/ada/widgets/pull/12",
            "github.com",
            "github.example.com:8443/ada/widgets",
            "www.github.com#top",
        ] {
            assert!(names_a_host(text), "{text}");
        }
        for text in [
            "hello",
            "ada/widgets",
            ".",
            "github./x",
            ".com/x",
            "a b.com",
            "",
        ] {
            assert!(!names_a_host(text), "{text}");
        }
    }
}
