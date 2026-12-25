//! Changes before the working tree has been read.
//!
//! A repository's first snapshot arrives as soon as its branch and refs are in, with
//! [`RepoSnapshot::status_pending`](lycoris_state::RepoSnapshot::status_pending) set: its
//! status is empty because the working tree is still being read, which takes seconds when
//! the files are cold. The rest of the screen is real already (the composer knows the branch,
//! the right side shows the last commit), so the screen draws at once and only the file
//! column waits:
//!
//! - nothing for [`LOADING_DELAY`](lycoris_theme::motion::LOADING_DELAY), so a working tree that
//!   is read in time (the usual case) never flashes an indicator;
//! - then a quiet "Reading changes…" centred where the list will be, never a spinner over the
//!   screen;
//! - "Changes couldn't be read" with Try again when the read failed (the model's notice
//!   carries git's reason).
//!
//! An empty pending status is "not known yet", never "clean": no list is derived from it,
//! so nothing says "No local changes", and the paths of the first real status are recorded
//! as the starting point rather than staged as new work (`behaviour.stage_new_changes`).

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use lycoris_state::{RefreshScope, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::{Button, ButtonSize, Placeholder, Spinner, StyledExt as _, loading_shows};

use super::{Changes, Derived};
use crate::DiffPane;

/// What the file column shows instead of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pending {
    /// The working tree is being read.
    Reading,
    /// Its read failed; the status is still unknown.
    Failed,
}

impl Changes {
    /// Whether the active repository's working tree has not been read yet, and whether that
    /// is because its read failed. A status whose list is still being worked out counts as
    /// being read; `None` once there is a list.
    pub(super) fn pending(&self, cx: &App) -> Option<Pending> {
        let model = self.repository.model(cx)?.read(cx);
        if !model.snapshot()?.status_pending {
            return self
                .derived
                .generation
                .is_none()
                .then_some(Pending::Reading);
        }
        Some(if model.unread_parts().contains(RefreshScope::STATUS) {
            Pending::Failed
        } else {
            Pending::Reading
        })
    }

    /// Follows a snapshot whose status is pending: shows no list (the one of another
    /// repository included), and keeps what does not depend on the working tree current.
    pub(super) fn wait_for_status(
        &mut self,
        model: &Entity<RepositoryModel>,
        cx: &mut Context<'_, Self>,
    ) {
        self.forget_list(cx);
        self.summary.update(cx, |summary, cx| {
            summary.set_text(SharedString::default(), cx);
        });
        self.update_composer_context(model, cx);
        self.load_last_commit(model, cx);
    }

    /// Drops the file list with its selection, and a list still being worked out: nothing on
    /// screen may act on the files of a status, or a repository, that is no longer shown.
    pub(super) fn forget_list(&mut self, cx: &mut Context<'_, Self>) {
        self.derived = Derived::default();
        self.derive_task = None;
        self.selection.clear();
        self.cursor = None;
        self.anchor = None;
        self.staged_side = false;
        self.diff.update(cx, DiffPane::clear);
    }

    /// The file column's body while the status is pending. The list's focus lives here while
    /// there is no list, so keys still reach the screen.
    pub(super) fn render_pending_column(
        &self,
        pending: Pending,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let reading_shows =
            pending == Pending::Reading && loading_shows("changes-reading-delay", window, cx);
        let theme = cx.theme();
        let body = match pending {
            Pending::Reading => div()
                .debug_selector(|| "changes-reading".into())
                .flex()
                .items_center()
                .gap_2()
                .child(Spinner::new("changes-reading").immediate())
                .child(
                    div()
                        .type_style(theme.typography.md())
                        .text_color(theme.colors.text_secondary)
                        .child("Reading changes…"),
                )
                // Invisible until the delay is over: a status that arrives in time shows
                // no indicator at all.
                .when(!reading_shows, |line| line.opacity(0.))
                .into_any_element(),
            Pending::Failed => {
                let model = self.repository.model(cx).map(Entity::downgrade);
                div()
                    .debug_selector(|| "changes-unread".into())
                    .flex()
                    .flex_col()
                    .items_center()
                    .text_center()
                    .gap_1()
                    .child(
                        div()
                            .type_style(theme.typography.md_medium())
                            .text_color(theme.colors.text_primary)
                            .child("Changes couldn't be read"),
                    )
                    .child(
                        div()
                            .type_style(theme.typography.md())
                            .text_color(theme.colors.text_secondary)
                            .child("The rest of the repository is shown."),
                    )
                    .child(
                        div()
                            .debug_selector(|| "changes-read-again".into())
                            .pt_2()
                            .child(
                                Button::new("changes-read-again", "Try again")
                                    .size(ButtonSize::Sm)
                                    .on_click(move |_, _, cx| {
                                        if let Some(model) =
                                            model.as_ref().and_then(gpui::WeakEntity::upgrade)
                                        {
                                            model.update(cx, |model, cx| {
                                                model.refresh(RefreshScope::STATUS, cx);
                                            });
                                        }
                                    }),
                            ),
                    )
                    .into_any_element()
            }
        };
        Placeholder::new("changes-pending", body)
            .track_focus(&self.list_focus)
            .into_any_element()
    }
}
