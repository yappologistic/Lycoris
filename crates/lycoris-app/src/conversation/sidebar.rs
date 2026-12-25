//! [`MetaSidebar`]: the column to the right of a conversation: reviewers (code
//! owners marked), assignees, labels, milestone, linked issues, a pull request's
//! deployments (the latest per environment with "View deployment"), notifications,
//! "Convert to draft", and for the author of an open pull request from a fork "Allow edits
//! from maintainers".
//!
//! Sections are a small muted title over their content, 16 px apart, with no boxes. When
//! the viewer may edit, a section's pencil opens its picker in a popover; every pick is one
//! [`MetaSidebarEvent`], which the screen turns into one write. The sidebar never changes its
//! own [`Metadata`]: the screen's scope applies the change optimistically and feeds it back.
//!
//! [`MetaSection`] is public so a screen can add sections of its own (an issue's type or
//! parent) that look the same.
//!
//! # Keys
//!
//! The column is a pane of its screen (F6 reaches it while the viewer may edit). With focus
//! on it, ↑/↓, Home and End move a cursor over the editable sections, shown as a focus ring
//! on the section's pencil, and Enter opens that section's picker. Esc in a picker closes it
//! and gives focus back to the column.

use std::fmt::Write as _;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, Hsla, InteractiveElement as _, IntoElement, ParentElement, Render, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription as GpuiSubscription,
    Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{
    Actor, Deployment, DeploymentState, Label, LinkedBranch, Milestone, Reference, ReferenceState,
    RequestedReviewer, Reviewer, ReviewerState, Subscription, SuggestedReviewer, TeamSummary,
};
use lycoris_theme::{ActiveTheme as _, Colors, metrics};
use lycoris_ui::github::LabelChip;
use lycoris_ui::menu_actions::{Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use lycoris_ui::{
    Avatar, AvatarSize, Button, ButtonSize, Icon, IconButton, IconButtonSize, PopoverAnchor,
    PopoverPadding, PopoverPlacement, PopoverSurface, StyledExt as _, Tooltip,
};

use super::pickers::{
    LabelPicker, LabelPickerEvent, MilestonePicker, MilestonePickerEvent, PeoplePicker,
    PeoplePickerEvent, TeamPickerEvent,
};

/// What the sidebar shows. Sections whose field is `None` are left out (an issue has no
/// reviewers and no draft state; notifications need the `notifications` scope).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    /// The reviewers and where each stands; `None` for an issue.
    pub reviewers: Option<Vec<Reviewer>>,
    /// The people GitHub suggests as reviewers, first in the reviewer picker.
    pub suggested_reviewers: Vec<SuggestedReviewer>,
    /// The latest deployment per environment; the section is left out without any.
    pub deployments: Vec<Deployment>,
    /// The assignees.
    pub assignees: Vec<Actor>,
    /// The labels.
    pub labels: Vec<Label>,
    /// The milestone.
    pub milestone: Option<Milestone>,
    /// Linked issues (a pull request) or linked pull requests (an issue), under
    /// "Development" in both, as GitHub names the section.
    pub linked: Vec<Reference>,
    /// The viewer's notification subscription, when it is known.
    pub subscription: Option<Subscription>,
    /// Whether the pull request is a draft; `None` for an issue.
    pub draft: Option<bool>,
    /// Whether the viewer may edit (shows the pencils and the draft switch).
    pub can_edit: bool,
    /// Whether the base's maintainers may push to the head branch, for the author of an open
    /// pull request from a fork (the switch is theirs); `None` hides it.
    pub maintainer_edits: Option<bool>,
    /// The signed-in person, when they may assign people: with nobody assigned, "Assign
    /// yourself" is offered.
    pub self_assignable: Option<Actor>,
    /// The author's login, never offered as a reviewer.
    pub author: Option<String>,
    /// Logins of the reviewers whose review GitHub would let the viewer request again
    /// (`Reviewer::can_re_request`); each gets a ↻ button.
    pub re_requestable: Vec<String>,
}

/// One edit in the sidebar. The screen sends exactly one write for each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetaSidebarEvent {
    /// Assign these people.
    AddAssignees(Vec<Actor>),
    /// Unassign this person.
    RemoveAssignee(Actor),
    /// Add these labels.
    AddLabels(Vec<Label>),
    /// Remove this label.
    RemoveLabel(Label),
    /// Set the milestone, or clear it with `None`.
    SetMilestone(Option<Milestone>),
    /// Change the viewer's subscription.
    Subscribe(Subscription),
    /// Request reviews from these people.
    RequestReviewers(Vec<Actor>),
    /// Ask this team to review.
    RequestTeamReview(TeamSummary),
    /// Withdraw a review request.
    RemoveReviewer(RequestedReviewer),
    /// Ask this reviewer to review again.
    ReRequestReview(Actor),
    /// Convert to a draft (`true`) or mark ready for review (`false`).
    SetDraft(bool),
    /// Let the base's maintainers push to the head branch, or not.
    SetMaintainerEdits(bool),
}

/// The picker open in the sidebar.
enum OpenPicker {
    Reviewers(Entity<PeoplePicker>),
    Assignees(Entity<PeoplePicker>),
    Labels(Entity<LabelPicker>),
    Milestone(Entity<MilestonePicker>),
}

/// Which section's picker is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Reviewers,
    Assignees,
    Labels,
    Milestone,
}

impl OpenPicker {
    fn section(&self) -> Section {
        match self {
            Self::Reviewers(..) => Section::Reviewers,
            Self::Assignees(..) => Section::Assignees,
            Self::Labels(..) => Section::Labels,
            Self::Milestone(..) => Section::Milestone,
        }
    }

    fn view(&self) -> AnyElement {
        match self {
            Self::Reviewers(picker) | Self::Assignees(picker) => picker.clone().into_any_element(),
            Self::Labels(picker) => picker.clone().into_any_element(),
            Self::Milestone(picker) => picker.clone().into_any_element(),
        }
    }
}

/// A conversation's metadata column. Build it once, then call
/// [`MetaSidebar::set_metadata`] whenever the conversation changes.
pub struct MetaSidebar {
    /// The column's own focus: the keyboard cursor moves while it holds it.
    focus: FocusHandle,
    /// The editable section the keyboard cursor is on, by index in `editable_sections`.
    cursor: usize,
    repo: RemoteRepo,
    metadata: Metadata,
    /// Branches linked to an issue on GitHub, listed under "Development" after the linked
    /// pull requests ([`MetaSidebar::set_branches`]).
    branches: Vec<LinkedBranch>,
    /// The open picker and the subscription forwarding its events.
    open: Option<(OpenPicker, GpuiSubscription)>,
    /// The reviewer picker's team picks, forwarded while it is open.
    team_events: Option<GpuiSubscription>,
    /// Whether the column itself held focus when last drawn, so the cursor shows.
    cursor_shown: bool,
}

impl EventEmitter<MetaSidebarEvent> for MetaSidebar {}

impl std::fmt::Debug for MetaSidebar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetaSidebar")
            .field("repo", &self.repo)
            .field("metadata", &self.metadata)
            .field("open", &self.open.as_ref().map(|(open, _)| open.section()))
            .field("cursor", &self.cursor)
            .finish_non_exhaustive()
    }
}

impl MetaSidebar {
    /// An empty column for a conversation in `repo`.
    pub fn new(repo: RemoteRepo, _window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            cursor: 0,
            repo,
            metadata: Metadata::default(),
            branches: Vec::new(),
            open: None,
            team_events: None,
            cursor_shown: false,
        }
    }

    /// Shows `metadata`. An open picker stays open; it keeps its own selection.
    pub fn set_metadata(&mut self, metadata: Metadata, cx: &mut Context<'_, Self>) {
        if !metadata.can_edit {
            self.open = None;
            self.team_events = None;
        }
        self.metadata = metadata;
        cx.notify();
    }

    /// Shows `branches` (an issue's linked branches) under "Development".
    pub fn set_branches(&mut self, branches: Vec<LinkedBranch>, cx: &mut Context<'_, Self>) {
        if self.branches != branches {
            self.branches = branches;
            cx.notify();
        }
    }

    /// Whether the viewer may edit, so the column is worth a pane stop.
    pub fn can_edit(&self) -> bool {
        self.metadata.can_edit
    }

    /// The sections with a picker, top to bottom; empty when the viewer may not edit.
    fn editable_sections(&self) -> Vec<Section> {
        if !self.metadata.can_edit {
            return Vec::new();
        }
        let mut sections = Vec::with_capacity(4);
        if self.metadata.reviewers.is_some() {
            sections.push(Section::Reviewers);
        }
        sections.extend([Section::Assignees, Section::Labels, Section::Milestone]);
        sections
    }

    /// The section under the keyboard cursor.
    fn cursor_section(&self) -> Option<Section> {
        let sections = self.editable_sections();
        sections
            .get(self.cursor.min(sections.len().saturating_sub(1)))
            .copied()
    }

    /// Moves the keyboard cursor to `index` among the editable sections, kept in range.
    fn move_cursor(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let last = self.editable_sections().len().saturating_sub(1);
        self.cursor = index.min(last);
        cx.notify();
    }

    /// Opens `section`'s picker, or closes it when it is the one open.
    fn toggle(&mut self, section: Section, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.open.as_ref().map(|(open, _)| open.section()) == Some(section) {
            self.close(window, cx);
            return;
        }
        self.team_events = None;
        let repo = self.repo.clone();
        let open = match section {
            Section::Reviewers => {
                let selected = self
                    .metadata
                    .reviewers
                    .iter()
                    .flatten()
                    .filter_map(|reviewer| match &reviewer.reviewer {
                        RequestedReviewer::User(actor) => Some(actor.clone()),
                        RequestedReviewer::Team { .. } => None,
                    })
                    .collect();
                let teams = self
                    .metadata
                    .reviewers
                    .iter()
                    .flatten()
                    .filter_map(|reviewer| match &reviewer.reviewer {
                        RequestedReviewer::Team { slug, .. } => Some(slug.clone()),
                        RequestedReviewer::User(_) => None,
                    })
                    .collect();
                let excluded = self.metadata.author.iter().cloned().collect();
                let suggested = self.metadata.suggested_reviewers.clone();
                let picker = cx.new(|cx| {
                    PeoplePicker::new(repo, "Request reviews", selected, window, cx)
                        .excluding(excluded)
                        .suggesting(suggested)
                        .with_teams(teams, cx)
                });
                let people =
                    cx.subscribe_in(&picker, window, |this, _, event, window, cx| match event {
                        PeoplePickerEvent::Added(actor) => {
                            cx.emit(MetaSidebarEvent::RequestReviewers(vec![actor.clone()]));
                        }
                        PeoplePickerEvent::Removed(actor) => {
                            cx.emit(MetaSidebarEvent::RemoveReviewer(RequestedReviewer::User(
                                actor.clone(),
                            )));
                        }
                        PeoplePickerEvent::Dismissed => this.dismissed(window, cx),
                    });
                self.team_events = Some(cx.subscribe(&picker, |_, _, event, cx| match event {
                    TeamPickerEvent::Added(team) => {
                        cx.emit(MetaSidebarEvent::RequestTeamReview(team.clone()));
                    }
                    TeamPickerEvent::Removed(team) => {
                        cx.emit(MetaSidebarEvent::RemoveReviewer(RequestedReviewer::Team {
                            slug: team.slug.clone(),
                            name: team.name.clone(),
                        }));
                    }
                }));
                picker.focus_handle(cx).focus(window, cx);
                (OpenPicker::Reviewers(picker), people)
            }
            Section::Assignees => {
                let selected = self.metadata.assignees.clone();
                let picker =
                    cx.new(|cx| PeoplePicker::new(repo, "Assign people", selected, window, cx));
                let subscription =
                    cx.subscribe_in(&picker, window, |this, _, event, window, cx| match event {
                        PeoplePickerEvent::Added(actor) => {
                            cx.emit(MetaSidebarEvent::AddAssignees(vec![actor.clone()]));
                        }
                        PeoplePickerEvent::Removed(actor) => {
                            cx.emit(MetaSidebarEvent::RemoveAssignee(actor.clone()));
                        }
                        PeoplePickerEvent::Dismissed => this.dismissed(window, cx),
                    });
                picker.focus_handle(cx).focus(window, cx);
                (OpenPicker::Assignees(picker), subscription)
            }
            Section::Labels => {
                let selected = self.metadata.labels.clone();
                let picker = cx.new(|cx| LabelPicker::new(repo, selected, window, cx));
                let subscription =
                    cx.subscribe_in(&picker, window, |this, _, event, window, cx| match event {
                        LabelPickerEvent::Added(label) => {
                            cx.emit(MetaSidebarEvent::AddLabels(vec![label.clone()]));
                        }
                        LabelPickerEvent::Removed(label) => {
                            cx.emit(MetaSidebarEvent::RemoveLabel(label.clone()));
                        }
                        LabelPickerEvent::Dismissed => this.dismissed(window, cx),
                    });
                picker.focus_handle(cx).focus(window, cx);
                (OpenPicker::Labels(picker), subscription)
            }
            Section::Milestone => {
                let selected = self.metadata.milestone.clone();
                let picker = cx.new(|cx| MilestonePicker::new(repo, selected, window, cx));
                let subscription =
                    cx.subscribe_in(&picker, window, |this, _, event, window, cx| match event {
                        MilestonePickerEvent::Chose(milestone) => {
                            cx.emit(MetaSidebarEvent::SetMilestone(milestone.clone()));
                        }
                        MilestonePickerEvent::Dismissed => this.dismissed(window, cx),
                    });
                picker.focus_handle(cx).focus(window, cx);
                (OpenPicker::Milestone(picker), subscription)
            }
        };
        self.open = Some(open);
        cx.notify();
    }

    fn close(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.open = None;
        self.team_events = None;
        cx.notify();
    }

    /// The open picker asked to close. When it still held focus (Esc, not a click
    /// elsewhere), focus comes back to the column so the keyboard carries on from there.
    fn dismissed(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let had_focus = self.open.as_ref().is_some_and(|(open, _)| match open {
            OpenPicker::Reviewers(picker) | OpenPicker::Assignees(picker) => {
                picker.focus_handle(cx).contains_focused(window, cx)
            }
            OpenPicker::Labels(picker) => picker.focus_handle(cx).contains_focused(window, cx),
            OpenPicker::Milestone(picker) => picker.focus_handle(cx).contains_focused(window, cx),
        });
        self.close(window, cx);
        if had_focus {
            self.focus.focus(window, cx);
        }
    }

    /// The pencil of `section`, when the viewer may edit, and its popover while open.
    fn editable(
        &self,
        section: MetaSection,
        which: Section,
        cx: &mut Context<'_, Self>,
    ) -> MetaSection {
        if !self.metadata.can_edit {
            return section;
        }
        let popover = self
            .open
            .as_ref()
            .filter(|(open, _)| open.section() == which)
            .map(|(open, _)| open.view());
        let entity = cx.entity();
        section
            .on_edit(move |window, cx| {
                entity.update(cx, |this, cx| this.toggle(which, window, cx));
            })
            .popover(popover)
            .at_cursor(self.cursor_shown && self.cursor_section() == Some(which))
    }

    fn reviewers(&self, reviewers: &[Reviewer], cx: &mut Context<'_, Self>) -> MetaSection {
        let colors = cx.theme().colors;
        let section = MetaSection::new("meta-reviewers", "Reviewers");
        let section = if reviewers.is_empty() {
            section.child(none_yet("No reviews", cx))
        } else {
            section.children(reviewers.iter().enumerate().map(|(index, reviewer)| {
                let (icon, text, color) = reviewer_state(reviewer.state, &colors);
                let name = reviewer.reviewer.display_name().to_owned();
                let actor = match &reviewer.reviewer {
                    RequestedReviewer::User(actor) => Some(actor),
                    RequestedReviewer::Team { .. } => None,
                };
                let re_request = actor
                    .filter(|actor| self.metadata.re_requestable.contains(&actor.login))
                    .cloned()
                    .map(|actor| {
                        let entity = cx.entity();
                        IconButton::new(("reviewer-re-request", index), IconName::RefreshCw)
                            .size(IconButtonSize::Sm)
                            .icon_size(metrics::ICON_XS)
                            .tooltip("Re-request review", None)
                            .on_click(move |_, _, cx| {
                                entity.update(cx, |_, cx| {
                                    cx.emit(MetaSidebarEvent::ReRequestReview(actor.clone()));
                                });
                            })
                    });
                let code_owner = reviewer.code_owner.then(|| {
                    div()
                        .id(("reviewer-code-owner", index))
                        .debug_selector(move || format!("reviewer-code-owner-{index}"))
                        .flex_none()
                        .type_style(cx.theme().typography.xs())
                        .text_color(colors.text_tertiary)
                        .child(CODE_OWNER)
                        .tooltip(Tooltip::builder(CODE_OWNER_REASON, None))
                });
                person_row(("reviewer", index), &name, actor, cx)
                    .children(code_owner)
                    // The button's reach goes past the row: a row with one is as high as the rest.
                    .children(re_request.map(|button| div().flex().my_neg_1().child(button)))
                    .child(
                        div()
                            .id(("reviewer-state", index))
                            .child(Icon::new(icon).size(metrics::ICON_SM).color(color))
                            .tooltip(Tooltip::builder(text, None)),
                    )
            }))
        };
        self.editable(section, Section::Reviewers, cx)
    }

    fn assignees(&self, cx: &mut Context<'_, Self>) -> MetaSection {
        let section = MetaSection::new("meta-assignees", "Assignees");
        let section = if self.metadata.assignees.is_empty() {
            section.child(none_yet("No one assigned", cx)).children(
                self.metadata.self_assignable.clone().map(|viewer| {
                    Button::new("meta-assign-self", "Assign yourself")
                        .size(ButtonSize::Sm)
                        .full_width()
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(MetaSidebarEvent::AddAssignees(vec![viewer.clone()]));
                        }))
                }),
            )
        } else {
            let rows: Vec<_> = self
                .metadata
                .assignees
                .iter()
                .enumerate()
                .map(|(index, actor)| {
                    person_row(("assignee", index), &actor.login, Some(actor), cx)
                })
                .collect();
            section.children(rows)
        };
        self.editable(section, Section::Assignees, cx)
    }

    fn labels(&self, cx: &mut Context<'_, Self>) -> MetaSection {
        let section = MetaSection::new("meta-labels", "Labels");
        let section = if self.metadata.labels.is_empty() {
            section.child(none_yet("None yet", cx))
        } else {
            section.child(
                div().flex().flex_wrap().gap_1().children(
                    self.metadata
                        .labels
                        .iter()
                        .map(|label| LabelChip::new(label.name.clone(), &label.color)),
                ),
            )
        };
        self.editable(section, Section::Labels, cx)
    }

    fn milestone(&self, cx: &mut Context<'_, Self>) -> MetaSection {
        let section = MetaSection::new("meta-milestone", "Milestone");
        let section = match &self.metadata.milestone {
            Some(milestone) => {
                section.child(icon_row(IconName::Milestone, milestone.title.clone(), cx))
            }
            None => section.child(none_yet("No milestone", cx)),
        };
        self.editable(section, Section::Milestone, cx)
    }

    fn linked(&self, cx: &mut Context<'_, Self>) -> MetaSection {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let section = MetaSection::new("meta-linked", "Development");
        if self.metadata.linked.is_empty() && self.branches.is_empty() {
            return section.child(none_yet("None yet", cx));
        }
        let host = self.repo.host.clone();
        let branches = self.branches.iter().enumerate().map(|(index, branch)| {
            let url = web_url(&branch_url(&host, &branch.repository, &branch.name));
            div()
                .id(("linked-branch", index))
                .debug_selector(move || format!("linked-branch-{index}"))
                .flex()
                .items_center()
                .gap_1p5()
                .min_w_0()
                .type_style(typography.sm())
                .text_color(colors.text_secondary)
                .child(
                    Icon::new(IconName::GitBranch)
                        .size(metrics::ICON_SM)
                        .color(colors.icon_default),
                )
                .child(
                    div()
                        .truncate()
                        .font_family(typography.code_family.clone())
                        .child(branch.name.clone()),
                )
                .when_some(url, |row, url| {
                    row.cursor_pointer()
                        .hover(|row| row.text_color(colors.text_primary))
                        .tooltip(Tooltip::builder(url.clone(), None))
                        .on_click(move |_, _, cx| crate::github_status::open_web(&url, cx))
                })
        });
        section
            .children(branches)
            .children(
                self.metadata
                    .linked
                    .iter()
                    .enumerate()
                    .map(|(index, reference)| {
                        let (icon, color) = reference_icon(reference, &colors);
                        let url = web_url(&reference.url);
                        div()
                            .id(("linked", index))
                            .debug_selector(move || format!("linked-{index}"))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .type_style(typography.sm())
                            .text_color(colors.text_secondary)
                            .child(Icon::new(icon).size(metrics::ICON_SM).color(color))
                            .child(
                                div()
                                    .truncate()
                                    .child(format!("#{} {}", reference.number, reference.title)),
                            )
                            .when_some(url, |row, url| {
                                row.cursor_pointer()
                                    .hover(|row| row.text_color(colors.text_primary))
                                    .tooltip(Tooltip::builder(url.clone(), None))
                                    .on_click(move |_, _, cx| {
                                        crate::github_status::open_web(&url, cx);
                                    })
                            })
                    }),
            )
    }

    /// The latest deployment per environment: its state, the environment and "View
    /// deployment" when it says where it is deployed.
    fn deployments(&self, cx: &mut Context<'_, Self>) -> MetaSection {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let section = MetaSection::new("meta-deployments", "Deployments");
        section.children(
            self.metadata
                .deployments
                .iter()
                .enumerate()
                .map(|(index, deployment)| {
                    let (icon, words, color) = deployment_state(deployment.state, &colors);
                    let url = deployment.url.as_deref().and_then(web_url);
                    div()
                        .id(("deployment", index))
                        .debug_selector(move || format!("deployment-{index}"))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .type_style(typography.sm())
                        .text_color(colors.text_secondary)
                        .child(
                            div()
                                .id(("deployment-state", index))
                                .flex_none()
                                .child(Icon::new(icon).size(metrics::ICON_SM).color(color))
                                .tooltip(Tooltip::builder(words, None)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(deployment.environment.clone()),
                        )
                        .when_some(url, |row, url| {
                            row.child(
                                Button::new(("deployment-view", index), "View deployment")
                                    .size(ButtonSize::Sm)
                                    .ghost()
                                    .tooltip(url.clone(), None)
                                    .on_click(move |_, _, cx| {
                                        crate::github_status::open_web(&url, cx);
                                    }),
                            )
                        })
                }),
        )
    }

    fn notifications(subscription: Subscription, cx: &mut Context<'_, Self>) -> MetaSection {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let (label, next, explanation) = match subscription {
            Subscription::Subscribed => (
                "Unsubscribe",
                Subscription::Unsubscribed,
                "You're receiving notifications because you're subscribed to this thread.",
            ),
            Subscription::Unsubscribed => (
                "Subscribe",
                Subscription::Subscribed,
                "You're not receiving notifications from this thread.",
            ),
            Subscription::Ignored => (
                "Subscribe",
                Subscription::Subscribed,
                "You're ignoring this repository.",
            ),
        };
        MetaSection::new("meta-notifications", "Notifications")
            .child(
                Button::new("meta-subscribe", label)
                    .size(ButtonSize::Sm)
                    .full_width()
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(MetaSidebarEvent::Subscribe(next));
                    })),
            )
            .child(
                div()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(explanation),
            )
    }

    /// "Still in progress? Convert to draft" under the other sections of an open pull
    /// request that is ready for review. A draft's way back is the header's "Ready for
    /// review" button, so this column never offers it a second time.
    fn draft(cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        div()
            .flex()
            .items_center()
            .gap_1()
            .type_style(typography.sm())
            .text_color(colors.text_tertiary)
            .child("Still in progress?")
            .child(
                Button::new("meta-draft", "Convert to draft")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(MetaSidebarEvent::SetDraft(true));
                    })),
            )
            .into_any_element()
    }
}

impl MetaSidebar {
    /// "Allow edits from maintainers", a switch for the author of a fork's pull request.
    fn maintainer_edits(allowed: bool, cx: &mut Context<'_, Self>) -> AnyElement {
        let sidebar = cx.entity().downgrade();
        div()
            .debug_selector(|| "meta-maintainer-edits".into())
            .child(
                lycoris_ui::Toggle::new("meta-maintainer-edits", allowed)
                    .label("Allow edits from maintainers")
                    .on_change(move |on, _, cx| {
                        sidebar
                            .update(cx, |_, cx| {
                                cx.emit(MetaSidebarEvent::SetMaintainerEdits(on));
                            })
                            .ok();
                    }),
            )
            .into_any_element()
    }
}

impl Focusable for MetaSidebar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MetaSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let reviewers = self.metadata.reviewers.clone();
        let subscription = self.metadata.subscription;
        let convertible = self.metadata.draft == Some(false) && self.metadata.can_edit;
        self.cursor_shown = self.focus.is_focused(window);
        div()
            .id("meta-sidebar")
            .debug_selector(|| "meta-sidebar".into())
            .key_context("MetaSidebar Menu")
            .track_focus(&self.focus)
            // Not while a picker is open: these keys are its own then (`pickers::move_highlight`).
            .when(self.open.is_none(), |column| {
                column
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                        this.move_cursor(this.cursor + 1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| {
                        this.move_cursor(this.cursor.saturating_sub(1), cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.move_cursor(0, cx)))
                    .on_action(
                        cx.listener(|this, _: &SelectLast, _, cx| this.move_cursor(usize::MAX, cx)),
                    )
                    .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                        if let Some(section) = this.cursor_section() {
                            this.toggle(section, window, cx);
                        }
                    }))
            })
            // The page sizes the column (`conversation::sidebar_column`).
            .w_full()
            .flex()
            .flex_col()
            .gap_4()
            .when_some(reviewers, |column, reviewers| {
                column.child(self.reviewers(&reviewers, cx))
            })
            .child(self.assignees(cx))
            .child(self.labels(cx))
            .child(self.milestone(cx))
            .child(self.linked(cx))
            .when(!self.metadata.deployments.is_empty(), |column| {
                column.child(self.deployments(cx))
            })
            .when_some(subscription, |column, subscription| {
                column.child(Self::notifications(subscription, cx))
            })
            .when(convertible, |column| column.child(Self::draft(cx)))
            .when_some(self.metadata.maintainer_edits, |column, allowed| {
                column.child(Self::maintainer_edits(allowed, cx))
            })
    }
}

/// Runs when a section's pencil is clicked.
type OnEdit = Rc<dyn Fn(&mut Window, &mut App)>;

/// One section of a metadata column: a muted title, its pencil when editable, and content.
#[derive(IntoElement)]
pub struct MetaSection {
    id: ElementId,
    title: SharedString,
    children: Vec<AnyElement>,
    on_edit: Option<OnEdit>,
    popover: Option<AnyElement>,
    /// The column's keyboard cursor is on this section: its pencil shows a focus ring.
    at_cursor: bool,
}

impl std::fmt::Debug for MetaSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetaSection")
            .field("id", &self.id)
            .field("title", &self.title)
            .field("editable", &self.on_edit.is_some())
            .finish_non_exhaustive()
    }
}

impl MetaSection {
    /// A section titled `title`; `id` must be unique within the column.
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            children: Vec::new(),
            on_edit: None,
            popover: None,
            at_cursor: false,
        }
    }

    /// Marks the section as under the column's keyboard cursor: a ring around its pencil.
    #[must_use]
    pub fn at_cursor(mut self, at_cursor: bool) -> Self {
        self.at_cursor = at_cursor;
        self
    }

    /// Shows a pencil after the title that runs `handler`.
    #[must_use]
    pub fn on_edit(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_edit = Some(Rc::new(handler));
        self
    }

    /// Draws `popover` (usually a picker) attached below the pencil while it is `Some`.
    #[must_use]
    pub fn popover(mut self, popover: Option<AnyElement>) -> Self {
        self.popover = popover;
        self
    }
}

impl ParentElement for MetaSection {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for MetaSection {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let title = self.title.clone();
        let pencil = self.on_edit.map(|on_edit| {
            let edit = ElementId::Name(format!("{}-edit", self.id).into());
            let button = IconButton::new(edit, IconName::Pencil)
                .size(IconButtonSize::Sm)
                .tooltip(format!("Edit {}", title.to_lowercase()), None)
                .on_click(move |_, window, cx| on_edit(window, cx));
            let popover = self.popover.map(|content| {
                PopoverSurface::new()
                    .padding(PopoverPadding::List)
                    .child(content)
            });
            // The keyboard cursor's ring sits outside the pencil, out of layout, like every
            // control's focus ring.
            let offset = -metrics::FOCUS_RING_OFFSET;
            let pencil = div()
                .relative()
                .child(button)
                .when(self.at_cursor, |pencil| {
                    pencil.child(
                        div()
                            .absolute()
                            .top(offset)
                            .left(offset)
                            .right(offset)
                            .bottom(offset)
                            .rounded(metrics::RADIUS_SM + metrics::FOCUS_RING_OFFSET)
                            .border(metrics::FOCUS_RING_WIDTH)
                            .border_color(colors.accent_focus),
                    )
                });
            PopoverAnchor::new(pencil)
                .placement(PopoverPlacement::BelowEnd)
                .popover(popover)
        });
        div()
            .id(self.id)
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .min_h(metrics::CONTROL_HEIGHT_SM)
                    .type_style(typography.xs())
                    .text_color(colors.text_tertiary)
                    .child(self.title)
                    .children(pencil),
            )
            .children(self.children)
    }
}

/// A person: avatar and name, with room for a trailing cell.
fn person_row(
    id: impl Into<ElementId>,
    name: &str,
    actor: Option<&Actor>,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let colors = cx.theme().colors;
    let typography = cx.theme().typography.clone();
    let avatar = Avatar::new(name.to_owned()).size(AvatarSize::Xs);
    let avatar = match actor {
        Some(actor) if !actor.avatar_url.is_empty() => {
            avatar.image(SharedString::from(actor.avatar_url.clone()))
        }
        _ => avatar,
    };
    div()
        .id(id.into())
        .flex()
        .items_center()
        .gap_1p5()
        .min_w_0()
        .type_style(typography.sm())
        .text_color(colors.text_secondary)
        .child(avatar)
        .child(
            // The name truncates; a bot's "bot" stays whole right after it.
            div()
                .flex()
                .flex_1()
                .items_center()
                .gap_1p5()
                .min_w_0()
                .child(div().min_w_0().truncate().child(name.to_owned()))
                .children(super::bot::chip("sidebar", actor)),
        )
}

fn icon_row(icon: IconName, text: String, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors;
    let typography = cx.theme().typography.clone();
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .min_w_0()
        .type_style(typography.sm())
        .text_color(colors.text_secondary)
        .child(
            Icon::new(icon)
                .size(metrics::ICON_SM)
                .color(colors.text_tertiary),
        )
        .child(div().truncate().child(text))
}

fn none_yet(text: &'static str, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors;
    let typography = cx.theme().typography.clone();
    div()
        .type_style(typography.sm())
        .text_color(colors.text_tertiary)
        .child(text)
}

/// The icon, words and colour of a reviewer's state.
fn reviewer_state(state: ReviewerState, colors: &Colors) -> (IconName, &'static str, Hsla) {
    match state {
        ReviewerState::Requested => (IconName::Clock, "Awaiting review", colors.text_tertiary),
        ReviewerState::Approved => (IconName::CircleCheck, "Approved", colors.success),
        ReviewerState::ChangesRequested => (IconName::CircleX, "Requested changes", colors.danger),
        ReviewerState::Commented => (IconName::MessageSquare, "Commented", colors.text_tertiary),
        ReviewerState::Dismissed => (
            IconName::CircleSlash,
            "Review dismissed",
            colors.text_tertiary,
        ),
    }
}

/// What marks a reviewer asked because they own code the pull request changes.
const CODE_OWNER: &str = "Code owner";
/// The marker's tooltip.
const CODE_OWNER_REASON: &str = "Asked to review because they own code this changes (CODEOWNERS)";

/// The icon, words and colour of a deployment's latest status.
fn deployment_state(
    state: Option<DeploymentState>,
    colors: &Colors,
) -> (IconName, &'static str, Hsla) {
    match state {
        Some(DeploymentState::Success) => (IconName::CircleCheck, "Deployed", colors.success),
        Some(DeploymentState::Failure | DeploymentState::Error) => {
            (IconName::CircleX, "Deployment failed", colors.danger)
        }
        Some(DeploymentState::InProgress) => (IconName::CircleDot, "Deploying", colors.warning),
        Some(DeploymentState::Pending | DeploymentState::Queued) => {
            (IconName::Clock, "Waiting to deploy", colors.text_tertiary)
        }
        Some(DeploymentState::Waiting) => (IconName::Clock, "Waiting for approval", colors.warning),
        Some(DeploymentState::Inactive) => (
            IconName::CircleSlash,
            "No longer active",
            colors.text_tertiary,
        ),
        Some(DeploymentState::Other) | None => (
            IconName::CircleDashed,
            "No status yet",
            colors.text_tertiary,
        ),
    }
}

/// The state icon of a linked issue or pull request.
pub(crate) fn reference_icon(reference: &Reference, colors: &Colors) -> (IconName, Hsla) {
    match (reference.is_pull, reference.state) {
        (true, ReferenceState::Merged) => (IconName::GitMerge, colors.state_merged),
        (true, ReferenceState::ClosedPull | ReferenceState::ClosedIssue(_)) => {
            (IconName::GitPullRequestClosed, colors.danger)
        }
        (true, ReferenceState::Open) => (IconName::GitPullRequest, colors.success),
        (false, ReferenceState::Open) => (IconName::CircleDot, colors.success),
        (false, _) => (IconName::CircleCheck, colors.state_merged),
    }
}

/// The page of branch `name` in `repository` (`owner/name`) on `host`. A branch name may
/// hold any character a URL reads as structure (`#`, `?`, `%`, a space), so every byte of it
/// outside RFC 3986's unreserved set is written `%XX`; its slashes stay, as GitHub's own
/// links keep them.
fn branch_url(host: &str, repository: &str, name: &str) -> String {
    let mut encoded = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            encoded.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    format!("https://{host}/{repository}/tree/{encoded}")
}

/// `url` when it is an `http` or `https` address (nothing else opens).
fn web_url(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://")).then(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{branch_url, web_url};

    #[test]
    fn a_branch_page_keeps_slashes_and_encodes_what_a_url_would_misread() {
        assert_eq!(
            branch_url("github.com", "ada/widgets", "fix/12-spin"),
            "https://github.com/ada/widgets/tree/fix/12-spin"
        );
        assert_eq!(
            branch_url("github.com", "ada/widgets", "fix#12 100%?é"),
            "https://github.com/ada/widgets/tree/fix%2312%20100%25%3F%C3%A9"
        );
    }

    #[test]
    fn only_web_addresses_open() {
        assert_eq!(
            web_url("https://github.com/o/r/issues/1").as_deref(),
            Some("https://github.com/o/r/issues/1")
        );
        assert_eq!(
            web_url("HTTP://example.com").as_deref(),
            Some("HTTP://example.com")
        );
        assert_eq!(web_url("javascript:alert(1)"), None);
        assert_eq!(web_url("file:///etc/passwd"), None);
    }
}
