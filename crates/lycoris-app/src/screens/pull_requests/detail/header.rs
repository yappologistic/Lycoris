//! The detail's header: back link; title and `#n` (click or F2 edits); "Ready for
//! review", "Check out", Copy link and Open on GitHub at the right; then the state pill,
//! "author wants to merge N commits into base from head" with branch chips, what it changes
//! ("12 files +46 −15" and the diffstat bar, as History's commit detail shows a commit) and
//! the checks summary; a stacked pull request also says its place in the stack, with a step
//! down and up (`stack.rs`). While the pull request is open and the viewer may edit it, the base
//! chip is a button that opens the base branch picker below it. Offline, "Check out"
//! is disabled with "Offline" beside it and the reason in its tooltip.

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_github::{
    LockReason, PullDetail, PullRow, PullState, RepoRef, RollupState, WriteRequest,
};
use lycoris_state::{Connectivity, NewWrite, PullChange, PullConversation, RepositoryModel};
use lycoris_theme::ActiveTheme as _;
use lycoris_theme::metrics;
use lycoris_ui::github::{CiDot, CiState, ItemState, StatePill};
use lycoris_ui::{
    BranchName, Button, ButtonSize, DiffStat, DiffStatSize, HoverFill as _, Icon, IconButton,
    PopoverAnchor, PopoverPadding, PopoverPlacement, PopoverSurface, StyledExt as _, Tooltip,
};

use super::{DetailEvent, PullRequestDetail, Tab, changes};
use crate::AppState;
use crate::conversation::{self, Timeline};
use crate::inline_text::TitleText;
use crate::pull_requests::checkout::{checkout, checkout_in_worktree};
use crate::pull_requests::context::{GitHubRepo, clone_of};
use crate::pull_requests::{ConvertToDraft, EditTitle, MarkReady, Merge};
use crate::screens::pull_requests::Checkout;

/// Beside a disabled "Check out" while GitHub cannot be reached.
const CHECKOUT_OFFLINE_STATUS: &str = "Offline";

/// The tooltip of a disabled "Check out" while GitHub cannot be reached.
const CHECKOUT_OFFLINE_REASON: &str =
    "Checking out fetches the pull request from GitHub, which can't be reached right now.";

/// The pill of `pull`'s state.
pub(super) fn item_state(pull: &PullDetail) -> ItemState {
    match pull.state {
        PullState::Open if pull.draft => ItemState::PullDraft,
        PullState::Open => ItemState::PullOpen,
        PullState::Merged => ItemState::PullMerged,
        PullState::Closed => ItemState::PullClosed,
    }
}

/// The head as GitHub names it: `branch` in the same repository, `owner:branch` from a
/// fork, `None` when the fork was deleted.
pub(super) fn head_label(pull: &PullDetail) -> Option<String> {
    let repo = pull.head.repo.as_ref()?;
    Some(if pull.cross_repository {
        format!("{}:{}", repo.owner, pull.head.branch)
    } else {
        pull.head.branch.clone()
    })
}

/// The pill of a list row's state.
fn row_state(row: &PullRow) -> ItemState {
    match row.state {
        PullState::Open if row.draft => ItemState::PullDraft,
        PullState::Open => ItemState::PullOpen,
        PullState::Merged => ItemState::PullMerged,
        PullState::Closed => ItemState::PullClosed,
    }
}

/// Line 2 drawn from the list's row until the conversation is read: the state pill and who
/// merges what where, laid out as [`PullRequestDetail::render_byline`] lays them out, so the
/// line stays put when the rest (commit count, diffstat, checks) arrives.
fn seed_byline(row: &PullRow, cx: &App) -> AnyElement {
    let colors = cx.theme().colors;
    let typography = cx.theme().typography.clone();
    let author = row
        .author
        .as_ref()
        .map_or_else(|| "ghost".to_owned(), |author| author.login.clone());
    let head = match &row.head_repo {
        Some(repo) if !repo.owner.eq_ignore_ascii_case(&row.repo.owner) => {
            format!("{}:{}", repo.owner, row.head)
        }
        _ => row.head.clone(),
    };
    let wants = match row.state {
        PullState::Open => "wants to merge into",
        PullState::Merged => "merged into",
        PullState::Closed => "proposed for",
    };
    div()
        .debug_selector(|| "pull-detail-seed".into())
        .flex()
        .items_start()
        .gap_2()
        .min_w_0()
        .type_style(typography.md())
        .text_color(colors.text_secondary)
        .child(
            byline_line()
                .child(byline_lead(
                    StatePill::new(row_state(row)),
                    byline_unit("pull-detail-author")
                        .child(div().font_weight(gpui::FontWeight::MEDIUM).child(author))
                        .children(conversation::bot::chip("pull-author", row.author.as_ref()))
                        .child(wants)
                        .child(BranchName::new(row.base.clone())),
                ))
                .child(
                    byline_unit("pull-detail-head")
                        .child("from")
                        .child(BranchName::new(head)),
                ),
        )
        .into_any_element()
}

/// The wrapping part of line 2. It wraps between whole phrases ([`byline_unit`]), never
/// inside one, and a phrase that moves to the next line starts at the line's left edge: the
/// page column, under the state pill ([`byline_lead`]).
fn byline_line() -> gpui::Div {
    div()
        .flex()
        .flex_1()
        .flex_wrap()
        .items_center()
        .gap_x_3()
        .gap_y_1()
        .min_w_0()
}

/// One phrase of line 2 that stays on one line: "monalisa wants to merge 3 commits into
/// main", "from fetch-scheduler", the diffstat. Each is a control high (the copy button's
/// height), so every wrapped line has one height.
fn byline_unit(selector: &'static str) -> gpui::Div {
    div()
        .debug_selector(move || selector.into())
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .min_h(metrics::CONTROL_HEIGHT)
}

/// The start of line 2: the state pill and the first phrase, kept together as one unit of
/// [`byline_line`]. The pill is inside the wrapping line, not beside it, so the phrases that
/// wrap start on the page column under the pill instead of indented by its width.
fn byline_lead(pill: StatePill, phrase: gpui::Div) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .child(first_line("pull-detail-state").child(pill))
        .child(phrase)
}

/// What sits beside line 2's phrases (the state pill, the checks summary): centred on the
/// first line of phrases, so it stays put when the phrases wrap on a narrow window.
fn first_line(selector: &'static str) -> gpui::Div {
    div()
        .debug_selector(move || selector.into())
        .flex()
        .flex_none()
        .items_center()
        .h(metrics::CONTROL_HEIGHT)
}

fn is_offline(cx: &App) -> bool {
    matches!(
        AppState::global(cx).session.read(cx).connectivity(),
        Connectivity::Offline { .. }
    )
}

impl PullRequestDetail {
    /// The active repository and its GitHub remote when they are this pull request's
    /// repository: then "Check out" works.
    pub(super) fn local_clone(&self, cx: &App) -> Option<(Entity<RepositoryModel>, GitHubRepo)> {
        clone_of(&self.repo, cx)
    }

    /// The actions of the header's and the merge box's buttons, on `detail`: each is handled
    /// only while its button is offered, so the palette offers the same.
    pub(super) fn header_actions(
        &self,
        detail: gpui::Stateful<gpui::Div>,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let Some(pull) = self.conversation(cx).map(|shown| &shown.pull) else {
            return detail;
        };
        let (open, edits, draft) = (
            pull.state == PullState::Open,
            pull.viewer.update,
            pull.draft,
        );
        let checks_out = open && self.local_clone(cx).is_some() && !is_offline(cx);
        detail
            .when(edits, |detail| {
                detail.on_action(
                    cx.listener(|this, _: &EditTitle, window, cx| this.edit_title(window, cx)),
                )
            })
            .when(open && edits && draft, |detail| {
                detail.on_action(cx.listener(|this, _: &MarkReady, _, cx| {
                    this.send(PullChange::Draft(false), cx);
                }))
            })
            .when(open && edits && !draft, |detail| {
                detail.on_action(cx.listener(|this, _: &ConvertToDraft, _, cx| {
                    this.send(PullChange::Draft(true), cx);
                }))
            })
            .when(checks_out, |detail| {
                detail.on_action(cx.listener(|this, _: &Checkout, _, cx| this.check_out(cx)))
            })
            .when(self.merge_box.read(cx).can_merge(), |detail| {
                detail.on_action(cx.listener(|this, _: &Merge, window, cx| {
                    this.show_tab(Tab::Conversation, window, cx);
                    // The box is at the end of the page and is drawn only near it.
                    this.timeline.update(cx, Timeline::scroll_to_end);
                    this.merge_box
                        .update(cx, |merge_box, cx| merge_box.ask_to_merge(window, cx));
                }))
            })
    }

    fn check_out(&mut self, cx: &mut Context<'_, Self>) {
        let Some(pull) = self
            .conversation(cx)
            .map(|conversation| conversation.pull.clone())
        else {
            return;
        };
        let Some((model, github)) = self.local_clone(cx) else {
            return;
        };
        checkout(&model, &github, &changes::summary(&pull), cx).detach();
    }

    /// Checks the pull request out in a new worktree and switches to it; the
    /// worktree the user is in keeps its branch.
    fn check_out_in_worktree(&mut self, cx: &mut Context<'_, Self>) {
        let Some(pull) = self
            .conversation(cx)
            .map(|conversation| conversation.pull.clone())
        else {
            return;
        };
        let Some((model, github)) = self.local_clone(cx) else {
            return;
        };
        checkout_in_worktree(&model, &github, &changes::summary(&pull), cx).detach();
    }

    /// The title the header shows, before its `#n`: the pull request's, before the
    /// conversation is read the list's row's, else a plain "Pull request" (the number follows
    /// in every case, once).
    pub fn title(&self, cx: &App) -> String {
        self.conversation(cx)
            .map(|conversation| conversation.pull.title.clone())
            .or_else(|| self.seed.as_ref().map(|seed| seed.title.clone()))
            .unwrap_or_else(|| "Pull request".to_owned())
    }

    fn open_lock_dialog(&mut self, window: &mut gpui::Window, cx: &mut Context<'_, Self>) {
        let view = cx.entity().downgrade();
        conversation::lock::LockDialog::open(
            self.number,
            move |reason, _, cx| {
                let reason = reason.unwrap_or(LockReason::Unknown);
                let _ = view.update(cx, |view, cx| view.set_locked(Some(reason), cx));
            },
            window,
            cx,
        );
    }

    /// Locks the conversation for `Some(reason)` ([`LockReason::Unknown`]: no reason) or
    /// unlocks it for `None`: the header's lock button changes at once, a refusal
    /// rolls it back and shows GitHub's error under the title.
    pub(super) fn set_locked(&mut self, locked: Option<LockReason>, cx: &mut Context<'_, Self>) {
        let Some((account, _)) = self.account(cx) else {
            return;
        };
        let repo = RepoRef::new(self.repo.owner.clone(), self.repo.name.clone());
        let (label, request) = match locked {
            Some(reason) => (
                format!("Lock #{}", self.number),
                WriteRequest::lock_conversation(
                    &repo,
                    self.number,
                    (reason != LockReason::Unknown).then_some(reason),
                ),
            ),
            None => (
                format!("Unlock #{}", self.number),
                WriteRequest::unlock_conversation(&repo, self.number),
            ),
        };
        self.error = None;
        let write = NewWrite::new(account, label, request);
        // The outcome shows through the scope (`WriteFailed` rolls the edit back).
        self.sync
            .update(cx, |sync, cx| {
                sync.write(
                    write,
                    move |value: &mut PullConversation| value.conversation.pull.locked = locked,
                    cx,
                )
            })
            .detach();
        cx.notify();
    }

    /// The header: back, title and actions, byline. `compact` (a short window,
    /// [`metrics::COMPACT_HEADER_BELOW`]) puts the back button beside the title and keeps the
    /// title on one line.
    pub(super) fn render_header(&self, compact: bool, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let pull = self
            .conversation(cx)
            .map(|conversation| conversation.pull.clone());
        // Lock and Unlock for write access; toggled while locked.
        let lock = pull
            .as_ref()
            .filter(|pull| pull.merge.viewer.merge)
            .map(|pull| {
                let locked = pull.locked.is_some();
                let tip = if locked {
                    conversation::lock::UNLOCK_ENTRY
                } else {
                    conversation::lock::LOCK_ENTRY
                };
                IconButton::new("pull-lock", IconName::Lock)
                    .toggled(locked)
                    .tooltip(tip, None)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if locked {
                            this.set_locked(None, cx);
                        } else {
                            this.open_lock_dialog(window, cx);
                        }
                    }))
            });
        let title: AnyElement = match (&self.title_editor, &pull) {
            (Some((editor, _)), _) => div()
                .flex_1()
                .min_w_0()
                .child(editor.clone())
                .into_any_element(),
            (None, pull) => {
                let editable = pull.as_ref().is_some_and(|pull| pull.viewer.update);
                let text = self.title(cx);
                let title = TitleText::new(text, typography.xxl(), colors.text_primary);
                div()
                    .id("pull-detail-title")
                    .debug_selector(|| "pull-detail-title".into())
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .when(!compact, gpui::Styled::flex_wrap)
                    .items_baseline()
                    // A column gap, not a margin on the number: when the number wraps under
                    // the title it starts on the title's edge, not 8 px in.
                    .gap_x_2()
                    .type_style(typography.xxl())
                    .text_color(colors.text_primary)
                    .map(|row| {
                        if compact {
                            row.child(div().min_w_0().truncate().child(title))
                        } else {
                            row.child(title)
                        }
                    })
                    .child(
                        div()
                            .debug_selector(|| "pull-detail-number".into())
                            .flex_none()
                            .font_weight(gpui::FontWeight::NORMAL)
                            .text_color(colors.text_tertiary)
                            .child(format!("#{}", self.number)),
                    )
                    .when(editable, |title| {
                        title
                            .cursor_text()
                            .tooltip(Tooltip::builder("Edit title", Some("F2".into())))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.edit_title(window, cx)),
                            )
                    })
                    .into_any_element()
            }
        };
        let ready = pull
            .as_ref()
            .filter(|pull| pull.state == PullState::Open && pull.draft && pull.viewer.update)
            .map(|_| {
                Button::new("pull-ready", "Ready for review")
                    .primary()
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, _, cx| this.send(PullChange::Draft(false), cx)))
            });
        // Checking out fetches from GitHub: offline it is disabled, and says why both beside
        // it and in its tooltip.
        let offline = is_offline(cx);
        // Beside "Check out", the same into a worktree of its own.
        let check_out_worktree = pull
            .as_ref()
            .filter(|pull| pull.state == PullState::Open && self.local_clone(cx).is_some())
            .map(|_| {
                IconButton::new("pull-check-out-worktree", IconName::FolderPlus)
                    .tooltip("Check out in new worktree", None)
                    .disabled(offline)
                    .on_click(cx.listener(|this, _, _, cx| this.check_out_in_worktree(cx)))
            });
        let check_out = pull
            .as_ref()
            .filter(|pull| pull.state == PullState::Open && self.local_clone(cx).is_some())
            .map(|_| {
                // A disabled button takes no click.
                let button = Button::new("pull-check-out", "Check out")
                    .size(ButtonSize::Sm)
                    .icon(IconName::GitBranch)
                    .disabled(offline)
                    .on_click(cx.listener(|this, _, _, cx| this.check_out(cx)));
                if offline {
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .debug_selector(|| {
                                    format!("pull-check-out-offline {CHECKOUT_OFFLINE_STATUS}")
                                })
                                .type_style(typography.sm())
                                .text_color(colors.text_tertiary)
                                .child(CHECKOUT_OFFLINE_STATUS),
                        )
                        .child(button.tooltip(CHECKOUT_OFFLINE_REASON, None))
                        .into_any_element()
                } else {
                    button.into_any_element()
                }
            });
        let review = pull
            .as_ref()
            .filter(|pull| pull.state == PullState::Open)
            .map(|_| self.render_review_button(cx));
        let url = pull.as_ref().map(|pull| pull.url.clone());
        let back = Button::new("pull-back", "Pull requests")
            .icon(IconName::ChevronLeft)
            .ghost()
            .flush()
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(DetailEvent::Back)));
        let (back_row, back_beside) = if compact {
            (None, Some(div().flex_none().child(back)))
        } else {
            (Some(div().flex().items_center().child(back)), None)
        };

        conversation::page_column()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .when(compact, |header| header.pt_2().pb_2())
            .when(!compact, |header| header.pt_4().pb_3())
            .children(back_row)
            .child(
                div()
                    .flex()
                    // A wrapped title keeps the actions at its first line.
                    .when(compact, gpui::Styled::items_center)
                    .when(!compact, gpui::Styled::items_start)
                    .gap_3()
                    .children(back_beside)
                    .child(title)
                    .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .children(ready)
                        .children(check_out)
                        .children(check_out_worktree)
                        .children(review)
                        .when_some(url, |actions, url| {
                            let copy = url.clone();
                            actions
                                .child(
                                    IconButton::new("pull-copy-link", IconName::Link)
                                        .tooltip("Copy link", None)
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy.clone(),
                                            ));
                                        }),
                                )
                                .child(
                                    IconButton::new("pull-open-on-github", IconName::ExternalLink)
                                        .tooltip("Open on GitHub", None)
                                        .on_click(move |_, _, cx| {
                                            crate::github_status::open_web(&url, cx);
                                        }),
                                )
                        })
                        .children(lock),
                ),
            )
            .children(match &pull {
                Some(pull) => Some(self.render_byline(pull, cx)),
                None => self.seed.as_ref().map(|seed| seed_byline(seed, cx)),
            })
            .children(self.error.clone().map(|error| {
                div()
                    .debug_selector(|| "pull-detail-error".into())
                    .type_style(typography.sm())
                    .text_color(colors.danger)
                    .child(error)
            }))
            .into_any_element()
    }

    /// "Review changes", or "Finish your review" with the count while the viewer's pending
    /// review has comments (as on github.com); it opens the panel that submits the review.
    fn render_review_button(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let count = self.pending_comments;
        let label = if count == 0 {
            crate::review::REVIEW_CHANGES
        } else {
            "Finish your review"
        };
        let trigger = div()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                Button::new("pull-review", label)
                    .size(ButtonSize::Sm)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.toggle_review_panel(window, cx)),
                    ),
            )
            .when(count > 0, |trigger| {
                trigger.child(
                    div()
                        .debug_selector(|| "pull-review-count".into())
                        .type_style(typography.sm())
                        .text_color(colors.text_secondary)
                        .child(count.to_string()),
                )
            });
        let popover = self.review_panel.as_ref().map(|(panel, _)| {
            PopoverSurface::new().child(div().w(metrics::DIALOG_WIDTH_SM).child(panel.clone()))
        });
        PopoverAnchor::new(trigger)
            .placement(PopoverPlacement::BelowEnd)
            .popover(popover)
            .into_any_element()
    }

    /// Line 2: the state pill, who merges what where, what it changes, and the checks
    /// summary.
    fn render_byline(&self, pull: &PullDetail, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let typography = cx.theme().typography.clone();
        let author = pull
            .author
            .as_ref()
            .map_or_else(|| "ghost".to_owned(), |author| author.login.clone());
        let head = head_label(pull);
        let copy = head.clone();
        let head_chip: AnyElement = match head {
            Some(head) => BranchName::new(head).into_any_element(),
            None => div()
                .id("pull-head-deleted")
                .debug_selector(|| "pull-head-deleted".into())
                .text_color(colors.text_tertiary)
                .tooltip(Tooltip::builder(
                    "The repository this pull request came from was deleted.",
                    None,
                ))
                .child("unknown repository")
                .into_any_element(),
        };
        let checks = pull.checks.map(|state| {
            let (ci, text) = match state {
                RollupState::Success => (CiState::Passing, "Checks passed"),
                RollupState::Failure => (CiState::Failing, "Checks failing"),
                RollupState::Pending => (CiState::Pending, "Checks running"),
            };
            div()
                .id("pull-detail-checks")
                .debug_selector(|| "pull-detail-checks".into())
                .flex()
                .flex_none()
                .items_center()
                .gap_1p5()
                .hover(|summary| summary.text_color(colors.text_primary))
                .on_click(cx.listener(|this, _, window, cx| this.show_tab(Tab::Checks, window, cx)))
                .child(CiDot::new(ci).summary(text))
        });
        div()
            .flex()
            .items_start()
            .gap_2()
            .min_w_0()
            .type_style(typography.md())
            .text_color(colors.text_secondary)
            .child(
                byline_line()
                    .child(byline_lead(
                        StatePill::new(item_state(pull)),
                        byline_unit("pull-detail-author")
                            .child(div().font_weight(gpui::FontWeight::MEDIUM).child(author))
                            .children(conversation::bot::chip("pull-author", pull.author.as_ref()))
                            .child(changes::merge_words(pull))
                            .child(self.render_base(pull, cx)),
                    ))
                    .child(
                        byline_unit("pull-detail-head")
                            .child(
                                div()
                                    .debug_selector(|| "pull-detail-from".into())
                                    .child("from"),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "pull-detail-head-branch".into())
                                    .child(head_chip),
                            )
                            .when_some(copy, |line, head| {
                                line.child(
                                    IconButton::new("pull-copy-branch", IconName::Copy)
                                        .tooltip("Copy branch name", None)
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                head.clone(),
                                            ));
                                        }),
                                )
                            }),
                    )
                    .children(
                        pull.stack
                            .as_ref()
                            .map(|stack| Self::render_stack_step(stack, cx)),
                    )
                    .child(
                        byline_unit("pull-detail-diffstat").child(
                            DiffStat::new(pull.additions, pull.deletions)
                                .files(pull.diffstat().changed_files)
                                .bar()
                                .size(DiffStatSize::Medium),
                        ),
                    ),
            )
            .children(checks.map(|checks| first_line("pull-detail-checks-line").child(checks)))
            .into_any_element()
    }

    /// The base chip: plain text, or, while the base can be changed, a button showing a
    /// chevron that opens the base branch picker under it.
    fn render_base(&self, pull: &PullDetail, cx: &mut Context<'_, Self>) -> AnyElement {
        if !self.base_editable(cx) {
            return BranchName::new(pull.base.clone()).into_any_element();
        }
        let colors = cx.theme().colors;
        let open = self.base_picker.is_some();
        let trigger = div()
            .id("pull-base")
            .debug_selector(|| "pull-base".into())
            .flex()
            .flex_none()
            .items_center()
            .gap_0p5()
            .rounded(metrics::RADIUS_SM)
            .cursor_pointer()
            .hover_fill(colors.field_hover)
            .when(open, |chip| chip.bg(colors.field_hover))
            .tooltip(Tooltip::builder("Change base branch", None))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_base_picker(window, cx)))
            .child(BranchName::new(pull.base.clone()))
            .child(
                div().pr_0p5().child(
                    Icon::new(IconName::ChevronDown)
                        .size(metrics::ICON_XS)
                        .color(colors.icon_default),
                ),
            );
        let popover = self.base_picker.as_ref().map(|(picker, _)| {
            PopoverSurface::new()
                .padding(PopoverPadding::List)
                .child(picker.clone())
        });
        PopoverAnchor::new(trigger)
            .placement(PopoverPlacement::BelowStart)
            .popover(popover)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use lycoris_github::{Conversation, FromBody as _, RepoRef};

    use super::*;

    fn pull() -> PullDetail {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../lycoris-github/tests/fixtures/pull_conversation.json"
        ))
        .unwrap();
        let data = |index: usize| fixture["exchanges"][index]["response"]["body"]["data"].clone();
        let body = serde_json::json!({ "pull": data(0), "timeline": [data(1)] });
        Conversation::from_body(body.to_string().as_bytes())
            .unwrap()
            .pull
    }

    #[test]
    fn a_fork_head_is_owner_qualified_and_a_deleted_fork_has_none() {
        let mut pull = pull();
        pull.head.branch = "fix".to_owned();
        pull.head.repo = Some(RepoRef::new("octocat", "Hello-World"));
        pull.cross_repository = false;
        assert_eq!(head_label(&pull).as_deref(), Some("fix"));
        pull.head.repo = Some(RepoRef::new("mona", "Hello-World"));
        pull.cross_repository = true;
        assert_eq!(head_label(&pull).as_deref(), Some("mona:fix"));
        pull.head.repo = None;
        assert_eq!(head_label(&pull), None);
    }

    #[test]
    fn the_pill_shows_draft_closed_and_merged() {
        let mut pull = pull();
        pull.state = PullState::Open;
        pull.draft = true;
        assert_eq!(item_state(&pull), ItemState::PullDraft);
        pull.draft = false;
        assert_eq!(item_state(&pull), ItemState::PullOpen);
        pull.state = PullState::Closed;
        assert_eq!(item_state(&pull), ItemState::PullClosed);
        pull.state = PullState::Merged;
        assert_eq!(item_state(&pull), ItemState::PullMerged);
    }
}
