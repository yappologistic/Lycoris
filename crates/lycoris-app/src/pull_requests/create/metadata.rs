//! The create dialog's assignees and labels: two sections like the detail's
//! metadata column, each with a pencil that opens the conversation's picker. Nothing is sent
//! while the dialog is open; after GitHub creates the pull request, the dialog adds the
//! labels and assignees (GitHub's create endpoint takes neither).

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window, div,
};
use lycoris_git::RemoteRepo;
use lycoris_github::{Actor, Label};
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::github::LabelChip;
use lycoris_ui::{Avatar, AvatarSize, StyledExt as _};

use crate::conversation::{
    LabelPicker, LabelPickerEvent, MetaSection, PeoplePicker, PeoplePickerEvent,
};

/// The picker open.
enum Open {
    Assignees(Entity<PeoplePicker>),
    Labels(Entity<LabelPicker>),
}

/// The people and labels a new pull request gets.
pub(crate) struct CreateMetadata {
    repo: RemoteRepo,
    assignees: Vec<Actor>,
    labels: Vec<Label>,
    /// The open picker and the subscription that reads its picks.
    open: Option<(Open, Subscription)>,
}

impl std::fmt::Debug for CreateMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateMetadata")
            .field("repo", &self.repo)
            .field("assignees", &self.assignees.len())
            .field("labels", &self.labels.len())
            .finish_non_exhaustive()
    }
}

impl CreateMetadata {
    /// No assignees and no labels, for a pull request into `repo`.
    pub(crate) fn new(repo: RemoteRepo) -> Self {
        Self {
            repo,
            assignees: Vec::new(),
            labels: Vec::new(),
            open: None,
        }
    }

    /// The pull request goes into `repo` now (the fork's parent, or back): labels and
    /// people of the other repository no longer apply.
    pub(crate) fn set_repo(&mut self, repo: RemoteRepo, cx: &mut Context<'_, Self>) {
        if self.repo != repo {
            self.repo = repo;
            self.assignees.clear();
            self.labels.clear();
            self.open = None;
            cx.notify();
        }
    }

    /// The logins to assign.
    pub(crate) fn assignees(&self) -> Vec<String> {
        self.assignees
            .iter()
            .map(|actor| actor.login.clone())
            .collect()
    }

    /// The label names to add.
    pub(crate) fn labels(&self) -> Vec<String> {
        self.labels.iter().map(|label| label.name.clone()).collect()
    }

    fn toggle_assignees(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if matches!(self.open, Some((Open::Assignees(_), _))) {
            self.open = None;
            cx.notify();
            return;
        }
        let (repo, selected) = (self.repo.clone(), self.assignees.clone());
        let picker = cx.new(|cx| PeoplePicker::new(repo, "Assignees", selected, window, cx));
        let subscription = cx.subscribe(&picker, |this, _, event: &PeoplePickerEvent, cx| {
            match event {
                PeoplePickerEvent::Added(actor) => this.assignees.push(actor.clone()),
                PeoplePickerEvent::Removed(actor) => {
                    this.assignees.retain(|known| known.login != actor.login);
                }
                PeoplePickerEvent::Dismissed => this.open = None,
            }
            cx.notify();
        });
        picker.focus_handle(cx).focus(window, cx);
        self.open = Some((Open::Assignees(picker), subscription));
        cx.notify();
    }

    fn toggle_labels(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if matches!(self.open, Some((Open::Labels(_), _))) {
            self.open = None;
            cx.notify();
            return;
        }
        let (repo, selected) = (self.repo.clone(), self.labels.clone());
        let picker = cx.new(|cx| LabelPicker::new(repo, selected, window, cx));
        let subscription = cx.subscribe(&picker, |this, _, event: &LabelPickerEvent, cx| {
            match event {
                LabelPickerEvent::Added(label) => this.labels.push(label.clone()),
                LabelPickerEvent::Removed(label) => {
                    this.labels.retain(|known| known.name != label.name);
                }
                LabelPickerEvent::Dismissed => this.open = None,
            }
            cx.notify();
        });
        picker.focus_handle(cx).focus(window, cx);
        self.open = Some((Open::Labels(picker), subscription));
        cx.notify();
    }

    fn none(text: &'static str, cx: &App) -> AnyElement {
        div()
            .type_style(cx.theme().typography.sm())
            .text_color(cx.theme().colors.text_tertiary)
            .child(text)
            .into_any_element()
    }
}

impl Render for CreateMetadata {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let people: AnyElement = if self.assignees.is_empty() {
            Self::none("No one", cx)
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(self.assignees.iter().map(|actor| {
                    let avatar = Avatar::new(actor.login.clone()).size(AvatarSize::Xs);
                    let avatar = if actor.avatar_url.is_empty() {
                        avatar
                    } else {
                        avatar.image(gpui::SharedString::from(actor.avatar_url.clone()))
                    };
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .type_style(typography.sm())
                        .text_color(colors.text_secondary)
                        .child(avatar)
                        .child(actor.login.clone())
                }))
                .into_any_element()
        };
        let labels: AnyElement = if self.labels.is_empty() {
            Self::none("None", cx)
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(
                    self.labels
                        .iter()
                        .map(|label| LabelChip::new(label.name.clone(), &label.color)),
                )
                .into_any_element()
        };
        let (people_popover, labels_popover) = match &self.open {
            Some((Open::Assignees(picker), _)) => (Some(picker.clone().into_any_element()), None),
            Some((Open::Labels(picker), _)) => (None, Some(picker.clone().into_any_element())),
            None => (None, None),
        };
        let entity = cx.entity();
        let other = entity.clone();
        div()
            .flex()
            .gap_6()
            .child(
                div().flex_1().min_w_0().child(
                    MetaSection::new("pr-assignees", "Assignees")
                        .child(people)
                        .on_edit(move |window, cx| {
                            entity.update(cx, |this, cx| this.toggle_assignees(window, cx));
                        })
                        .popover(people_popover),
                ),
            )
            .child(
                div().flex_1().min_w_0().child(
                    MetaSection::new("pr-labels", "Labels")
                        .child(labels)
                        .on_edit(move |window, cx| {
                            other.update(cx, |this, cx| this.toggle_labels(window, cx));
                        })
                        .popover(labels_popover),
                ),
            )
    }
}
