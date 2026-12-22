//! New comments on lines of the Files tab, as github.com starts them: pick a line
//! or a range of one hunk (a press or a drag on the line numbers, whose "+" shows on hover;
//! `Shift+C` on the line cursor or a Shift+↑/↓ range; "Comment on lines …" in the diff's
//! menu), and a composer opens under the last line.
//!
//! - **Lines.** `line` is the last line and `start_line` the first when there are several;
//!   a deleted line is on the `LEFT` side, every other line on the `RIGHT` (GitHub's
//!   `side`/`startSide`). GitHub takes comments only on lines of the pull request's full diff
//!   at the head. Under "All commits" those are the lines of the shown hunks; under another
//!   commit range `anchor.rs` finds the line there. The composer keeps both: the lines on
//!   screen, and the ones GitHub gets.
//! - **Refused lines.** A line GitHub cannot take a comment on (revealed context, a line a
//!   later commit changed) says why under it ([`Refusal`]) until dismissed or another line is
//!   picked.
//! - **A moved head.** GitHub numbers a comment at the head it is sent for, so one is sent only
//!   while the pending review's head is the one its lines were read at. When the diff moves on
//!   to a new head under an open composer, line 5 may be another line: the first send is
//!   refused with a word to check it, the next one goes. A commit's own lines never move.
//! - **Composer.** The conversation's [`Composer`], under the lines: "Add review comment"
//!   (`Ctrl+Enter`, the primary action) adds it to the pending review, starting one when
//!   there is none ([`PendingReview::add_comment`]); "Add single comment" posts it at once
//!   ([`PendingReview::comment_now`]), offered only while no review is pending, as on
//!   github.com; Cancel or Esc closes it. Its draft is kept per commit range, file and lines
//!   (`DraftSlot::NewThread`), so closing it, switching files or commits, or restarting loses
//!   nothing, and a draft never shows under another range's lines.
//! - **Suggest change**, on `RIGHT` lines only: inserts a ```` ```suggestion ````
//!   block holding the lines' current text.
//! - **Pending comments** are drawn under their lines with "Pending" until the review is
//!   submitted or discarded; a thread GitHub already lists for such a comment is drawn as
//!   that pending comment instead, so nothing shows twice.
//! - **Failures.** A refused write (a moved head, lines that no longer exist, no access)
//!   opens the composer again under the comment's lines with its text and the reason below
//!   it; the draft is never lost.
//!
//! # Threading
//!
//! Everything here runs on the UI thread and only reads what the models hold; Markdown is
//! parsed on the background executor.

use std::collections::{HashMap, HashSet};

use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, WeakEntity, Window,
    div, prelude::FluentBuilder as _,
};
use lycoris_diff::FileDiff;
use lycoris_git::RemoteRepo;
use lycoris_github::{DiffSide as GitHubSide, NewReviewThread, PendingComment, ReviewThreads};
use lycoris_state::{
    Draft, DraftItem, DraftKey, DraftSlot, GitHubDraftKey, PendingReview, PendingReviewEvent,
    ScopeSync, WriteError,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Annotation, AnnotationId, Button, ButtonSize, DiffSide, LineRef, MarkerTone, StyledExt as _,
};

use super::CommitRange;
use super::anchor::{Placing, Refused};
use super::threads::annotation_id;
use crate::conversation::{Composer, ComposerAction, ComposerCancelled, ComposerEvent};
use crate::markdown::{LinkContext, MarkdownView, Rendered};

/// The primary button: adds the comment to the pending review.
pub const ADD_REVIEW_COMMENT: &str = "Add review comment";
/// The secondary button: posts the comment at once, outside a review.
pub const ADD_SINGLE_COMMENT: &str = "Add single comment";

/// What a new comment on lines asks of the Files tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommentKind {
    /// Into the pending review.
    Review,
    /// Posted at once.
    Single,
}

/// The lines a comment is on: the commits shown, its file, first and last line (the same for
/// one line). Those of [`CommitRange::All`] are the lines as GitHub numbers them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct CommentLines {
    pub(super) range: CommitRange,
    pub(super) path: String,
    pub(super) start: LineRef,
    pub(super) end: LineRef,
}

impl CommentLines {
    /// The comment GitHub takes for these lines (of "All commits"), with `body`.
    fn thread(&self, body: String) -> NewReviewThread {
        let several = self.start != self.end;
        NewReviewThread {
            path: self.path.clone(),
            line: u64::from(self.end.line),
            side: github_side(self.end.side),
            start_line: several.then_some(u64::from(self.start.line)),
            start_side: several.then_some(github_side(self.start.side)),
            body,
        }
    }

    /// The lines of `thread` as the diff of all commits names them.
    fn of_thread(thread: &NewReviewThread) -> Option<CommentLines> {
        let end = line_ref(thread.side, thread.line)?;
        let start = match thread.start_line {
            Some(start) => line_ref(thread.start_side.unwrap_or(thread.side), start)?,
            None => end,
        };
        Some(CommentLines {
            range: CommitRange::All,
            path: thread.path.clone(),
            start,
            end,
        })
    }

    /// Where the composer keeps its draft.
    fn draft_slot(&self) -> DraftSlot {
        DraftSlot::NewThread {
            path: self.path.clone(),
            line: self.end.line,
            start_line: (self.start != self.end).then_some(self.start.line),
            right: self.end.side == DiffSide::New,
            commits: match &self.range {
                CommitRange::All => None,
                CommitRange::One(oid) => Some(format!("one:{oid}")),
                CommitRange::Range { first, last } => Some(format!("{first}..{last}")),
                CommitRange::Since(oid) => Some(format!("since:{oid}")),
            },
        }
    }

    /// The annotation id of what `kind` draws under them: one per file and lines, so the row
    /// keeps its height.
    fn annotation_id(&self, kind: &str) -> AnnotationId {
        annotation_id(&format!(
            "{kind}:{}:{:?}:{}:{:?}:{}",
            self.path, self.start.side, self.start.line, self.end.side, self.end.line
        ))
    }

    /// `block` under these lines, marking them.
    fn annotate<V: Render>(&self, kind: &str, block: Entity<V>, tone: MarkerTone) -> Annotation {
        let annotation =
            Annotation::block(self.annotation_id(kind), self.end, block).with_marker(tone);
        if self.start == self.end {
            annotation
        } else {
            annotation.starting_at(self.start)
        }
    }
}

/// Where GitHub gets a comment: the lines of "All commits", and the head they are numbered at
/// (empty when the pull request is not known yet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) lines: CommentLines,
    pub(super) head: String,
}

/// GitHub's name of a diff side.
fn github_side(side: DiffSide) -> GitHubSide {
    match side {
        DiffSide::Old => GitHubSide::Left,
        DiffSide::New => GitHubSide::Right,
    }
}

/// The diff's line for line `line` of GitHub's `side`.
fn line_ref(side: GitHubSide, line: u64) -> Option<LineRef> {
    let line = u32::try_from(line).ok().filter(|line| *line > 0)?;
    Some(match side {
        GitHubSide::Left => LineRef::old(line),
        GitHubSide::Right => LineRef::new(line),
    })
}

/// Whether `start` through `end` are lines of one hunk of `file` (GitHub takes comments only
/// there).
pub(super) fn in_one_hunk(file: &FileDiff, start: LineRef, end: LineRef) -> bool {
    let has = |lines: &[lycoris_diff::Line], at: LineRef| {
        lines.iter().any(|line| match at.side {
            DiffSide::Old => line.old_line == Some(at.line),
            DiffSide::New => line.new_line == Some(at.line),
        })
    };
    file.hunks()
        .iter()
        .any(|hunk| has(&hunk.lines, start) && has(&hunk.lines, end))
}

/// The current text of new lines `start` through `end` of `file`, one per line, for a
/// suggested change; `None` unless both are on the new side.
pub(super) fn suggested_lines(file: &FileDiff, start: LineRef, end: LineRef) -> Option<String> {
    if start.side != DiffSide::New || end.side != DiffSide::New {
        return None;
    }
    let (first, last) = (start.line.min(end.line), start.line.max(end.line));
    let lines: Vec<String> = file
        .hunks()
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.new_line.is_some_and(|n| (first..=last).contains(&n)))
        .map(|line| {
            let text = String::from_utf8_lossy(&line.text);
            text.strip_suffix('\r').unwrap_or(&text).to_owned()
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The open composer and the lines it is about.
struct Open {
    lines: CommentLines,
    /// Where GitHub gets the comment, or why it cannot any more (new commits).
    target: Result<Target, Refused>,
    /// The heads the user picked the lines at or was told to check them at.
    checked_at: Vec<String>,
    row: Entity<ComposerRow>,
    _subscriptions: Vec<Subscription>,
}

/// New comments on lines for one pull request's Files tab: the open composer, the pending
/// comments' rows and the sides of comments sent this run. See the module docs.
pub(super) struct LineComments {
    repo: RemoteRepo,
    number: u64,
    pending: Option<Entity<PendingReview>>,
    open: Option<Open>,
    /// Rows of pending comments, by comment id.
    rows: HashMap<String, Entity<PendingRow>>,
    /// The side of each comment sent this run, by (path, line, start line): the pending
    /// review GitHub sends back names no side.
    sides: HashMap<(String, u64, Option<u64>), GitHubSide>,
    /// The lines each comment sent this run was written on, and the head it was sent for: one
    /// that comes back goes there.
    written_on: Vec<(NewReviewThread, CommentLines, String)>,
    /// Why the lines picked last take no comment.
    refusal: Option<(CommentLines, Entity<Refusal>)>,
    /// Comments GitHub gave no clear answer to, waiting for the threads to be read again,
    /// and what hears that read end.
    unsure: Vec<NewReviewThread>,
    _unsure_read: Option<Subscription>,
}

impl LineComments {
    pub(super) fn new(repo: RemoteRepo, number: u64) -> Self {
        Self {
            repo,
            number,
            pending: None,
            open: None,
            rows: HashMap::new(),
            sides: HashMap::new(),
            written_on: Vec::new(),
            refusal: None,
            unsure: Vec::new(),
            _unsure_read: None,
        }
    }

    /// Holds `thread`, which got no clear answer, until the threads were read again; `read`
    /// hears that read end.
    #[expect(
        clippy::used_underscore_binding,
        reason = "the subscription is held, never read"
    )]
    pub(super) fn hold_unsure(&mut self, thread: NewReviewThread, read: Subscription) {
        self.unsure.push(thread);
        self._unsure_read = Some(read);
    }

    /// Whether comments wait for the threads to be read again.
    pub(super) fn has_unsure(&self) -> bool {
        !self.unsure.is_empty()
    }

    /// The comments held by [`LineComments::hold_unsure`] that `listed` (the threads read
    /// again) does not show: those may not have been sent. The rest are on GitHub and drawn
    /// as its threads.
    #[expect(
        clippy::used_underscore_binding,
        reason = "the subscription is held, never read"
    )]
    pub(super) fn settle_unsure(&mut self, listed: Option<&ReviewThreads>) -> Vec<NewReviewThread> {
        self._unsure_read = None;
        std::mem::take(&mut self.unsure)
            .into_iter()
            .filter(|thread| !listed.is_some_and(|listed| landed(listed, thread)))
            .collect()
    }

    pub(super) fn pending(&self) -> Option<&Entity<PendingReview>> {
        self.pending.as_ref()
    }

    pub(super) fn set_pending(&mut self, pending: Entity<PendingReview>) {
        self.pending = Some(pending);
    }

    /// The open composer, if any.
    pub(super) fn composer(&self, cx: &App) -> Option<Entity<Composer>> {
        Some(self.open.as_ref()?.row.read(cx).composer.clone())
    }

    /// The lines of the open composer.
    pub(super) fn open_lines(&self) -> Option<&CommentLines> {
        self.open.as_ref().map(|open| &open.lines)
    }

    /// Offers "Add single comment" only while no review is pending (github.com's rule), once
    /// whether one is pending is known.
    pub(super) fn sync_single(&self, cx: &mut App) {
        let (Some(open), Some(pending)) = (self.open.as_ref(), self.pending.as_ref()) else {
            return;
        };
        let single = !pending.read(cx).has_review(cx);
        let composer = open.row.read(cx).composer.clone();
        composer.update(cx, |composer, cx| {
            let actions = if single {
                vec![ComposerAction {
                    label: ADD_SINGLE_COMMENT.into(),
                    with_comment: ADD_SINGLE_COMMENT.into(),
                }]
            } else {
                Vec::new()
            };
            composer.set_actions(actions, cx);
        });
    }

    /// Closes the composer; its draft stays.
    pub(super) fn close(&mut self) -> bool {
        self.open.take().is_some()
    }

    /// Says under `lines` why GitHub takes no comment on them, instead of what was said
    /// before. `host` hears the dismissal.
    pub(super) fn refuse(
        &mut self,
        lines: CommentLines,
        why: Refused,
        host: &Entity<super::PullFilesView>,
        cx: &mut App,
    ) {
        let host = host.downgrade();
        let row = cx.new(|_| Refusal { why, host });
        self.refusal = Some((lines, row));
    }

    /// Takes the refusal away; whether there was one.
    pub(super) fn clear_refusal(&mut self) -> bool {
        self.refusal.take().is_some()
    }

    /// The open composer's lines are at `target` now: the diff around them was read again.
    pub(super) fn set_target(&mut self, target: Result<Target, Refused>) {
        if let Some(open) = self.open.as_mut() {
            open.target = target;
        }
    }

    /// The open composer's lines were picked at `head`, which may not be the one shown now.
    pub(super) fn set_picked_at(&mut self, head: String) {
        if let Some(open) = self.open.as_mut() {
            open.checked_at = vec![head];
        }
    }

    /// Opens the composer under `lines` (keeping one already open there), focused, with
    /// `suggestion` offered and `error` under it. What it sends goes to `target`; `host` hears
    /// what it asks.
    pub(super) fn open(
        &mut self,
        lines: CommentLines,
        target: Target,
        suggestion: Option<String>,
        error: Option<Note>,
        host: &Entity<super::PullFilesView>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.refusal = None;
        if let Some(open) = self.open.as_mut().filter(|open| open.lines == lines) {
            open.checked_at.push(target.head.clone());
            open.target = Ok(target);
            open.row.update(cx, |row, cx| {
                if error.is_some() {
                    row.error = error;
                }
                cx.notify();
            });
            let focus = open.row.read(cx).composer.focus_handle(cx);
            window.focus(&focus, cx);
            return;
        }
        let single = self
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.read(cx).has_review(cx));
        let repo = self.repo.clone();
        let item = DraftItem::Pull(self.number);
        let slot = lines.draft_slot();
        let composer = cx.new(|cx| {
            let mut composer = Composer::new(repo, window, cx);
            composer.keep_drafts(item, slot, window, cx);
            composer.set_primary_label(ADD_REVIEW_COMMENT, cx);
            if single {
                composer.set_actions(
                    vec![ComposerAction {
                        label: ADD_SINGLE_COMMENT.into(),
                        with_comment: ADD_SINGLE_COMMENT.into(),
                    }],
                    cx,
                );
            }
            composer.set_actions_need_text(true, cx);
            composer.set_cancellable(true, cx);
            composer.set_suggestion(suggestion, cx);
            composer
        });
        let row = cx.new(|_| ComposerRow {
            composer: composer.clone(),
            error,
        });
        let submitted = {
            let host = host.downgrade();
            let lines = lines.clone();
            window.subscribe(
                &composer,
                cx,
                move |_, event: &ComposerEvent, window, cx| {
                    let ComposerEvent::Submit { body, action } = event;
                    let kind = if action.is_some() {
                        CommentKind::Single
                    } else {
                        CommentKind::Review
                    };
                    host.update(cx, |tab, cx| {
                        tab.send_comment(&lines, body, kind, window, cx);
                    })
                    .ok();
                },
            )
        };
        let cancelled = {
            let host = host.downgrade();
            window.subscribe(
                &composer,
                cx,
                move |_, _: &ComposerCancelled, window, cx| {
                    host.update(cx, |tab, cx| tab.close_comment(window, cx))
                        .ok();
                },
            )
        };
        window.focus(&composer.focus_handle(cx), cx);
        self.open = Some(Open {
            lines,
            checked_at: vec![target.head.clone()],
            target: Ok(target),
            row,
            _subscriptions: vec![submitted, cancelled],
        });
    }

    /// Sends what the composer under `lines` submitted: into the pending review, or at once.
    /// On a refusal before anything was sent the text goes back with the reason. Whether it
    /// was sent.
    pub(super) fn send(
        &mut self,
        lines: &CommentLines,
        body: &str,
        kind: CommentKind,
        cx: &mut App,
    ) -> bool {
        let Some(open) = self.open.as_mut().filter(|open| &open.lines == lines) else {
            return false;
        };
        let row = open.row.clone();
        // These lines are numbered at the head, so they name others once it moved.
        let at_head = matches!(lines.range, CommitRange::All | CommitRange::Since(_));
        let moved = match &open.target {
            Ok(target) if at_head && !open.checked_at.contains(&target.head) => {
                open.checked_at.push(target.head.clone());
                true
            }
            _ => false,
        };
        let sent = match (open.target.clone(), self.pending.clone()) {
            (Err(why), _) => Err(Note::refused(why)),
            (_, None) => Err(Note::failed(&WriteError::Offline)),
            (Ok(target), Some(pending)) if moved => {
                // The review may not know the new head either: read it for the next send.
                reviewed_at(&target, &pending, cx).ok();
                Err(Note::moved(true))
            }
            (Ok(target), Some(pending)) => self.send_to(lines, &target, &pending, body, kind, cx),
        };
        match sent {
            Ok(()) => {
                self.open = None;
                true
            }
            Err(note) => {
                row.update(cx, |row, cx| {
                    row.composer
                        .update(cx, |composer, cx| composer.restore(body, cx));
                    row.error = Some(note);
                    cx.notify();
                });
                false
            }
        }
    }

    /// Sends `body`, written on `lines`, to `target`. GitHub numbers it at the pending review's
    /// head, so nothing is sent while that is another commit than the target's.
    fn send_to(
        &mut self,
        lines: &CommentLines,
        target: &Target,
        pending: &Entity<PendingReview>,
        body: &str,
        kind: CommentKind,
        cx: &mut App,
    ) -> Result<(), Note> {
        if let Err(head) = reviewed_at(target, pending, cx) {
            let known = head.is_some();
            if let (Some(open), Some(head)) = (self.open.as_mut(), head) {
                open.checked_at.push(head);
            }
            return Err(Note::moved(known));
        }
        let thread = target.lines.thread(body.to_owned());
        let key = (thread.path.clone(), thread.line, thread.start_line);
        let side = thread.side;
        let written = thread.clone();
        pending
            .update(cx, |pending, cx| match kind {
                CommentKind::Review => pending.add_comment(thread, cx),
                CommentKind::Single => pending.comment_now(thread, cx),
            })
            .map_err(|error| Note::failed(&error))?;
        self.sides.insert(key, side);
        self.written_on
            .push((written, lines.clone(), target.head.clone()));
        Ok(())
    }

    /// A comment that GitHub refused (`PendingReviewEvent::CommentFailed`): its text is the
    /// draft of the lines it was written on again (unless something newer is), and those lines
    /// to open the composer under, what GitHub was given, and the reason.
    pub(super) fn failed(
        &mut self,
        thread: &NewReviewThread,
        error: Option<&WriteError>,
        cx: &mut App,
    ) -> Option<(CommentLines, Target, Note)> {
        let sent_to = CommentLines::of_thread(thread)?;
        let written = self.written_on.iter().position(|sent| sent.0 == *thread);
        let (lines, head) = match written {
            Some(at) => {
                let (_, lines, head) = self.written_on.remove(at);
                (lines, head)
            }
            None => (sent_to.clone(), String::new()),
        };
        let sent_to = Target {
            lines: sent_to,
            head,
        };
        if let Some((account, _)) = super::super::viewer_account(&self.repo, cx) {
            let key = DraftKey::GitHub(GitHubDraftKey {
                account,
                repo: self.repo.clone(),
                item: DraftItem::Pull(self.number),
                slot: lines.draft_slot(),
            });
            let drafts = crate::AppState::global(cx).drafts.clone();
            drafts.update(cx, |drafts, cx| {
                let empty = drafts
                    .get(&key)
                    .and_then(Draft::body)
                    .is_none_or(|body| body.trim().is_empty());
                if empty {
                    drafts.set(key, Draft::text(&thread.body), cx);
                }
            });
        }
        // An open composer elsewhere keeps its own draft; this one takes its place.
        self.open = None;
        let note = error.map_or_else(Note::unsure, Note::failed);
        Some((lines, sent_to, note))
    }

    /// The ids of the pending review's comments that start threads, which `threads.rs` leaves
    /// to these rows.
    pub(super) fn pending_ids(&self, cx: &App) -> HashSet<String> {
        self.pending.as_ref().map_or_else(HashSet::new, |pending| {
            pending
                .read(cx)
                .comments(cx)
                .into_iter()
                .filter(|comment| comment.reply_to.is_none())
                .map(|comment| comment.id)
                .collect()
        })
    }

    /// The open composer and the refusal, when they are on file `path` of `range`.
    pub(super) fn written_here(&self, range: &CommitRange, path: &str) -> Vec<Annotation> {
        let here = |lines: &CommentLines| lines.path == path && lines.range == *range;
        let composer = self
            .open
            .as_ref()
            .filter(|open| here(&open.lines))
            .map(|open| {
                open.lines
                    .annotate("composer", open.row.clone(), MarkerTone::Attention)
            });
        let refusal = self
            .refusal
            .as_ref()
            .filter(|(lines, _)| here(lines))
            .map(|(lines, row)| lines.annotate("refusal", row.clone(), MarkerTone::Muted));
        composer.into_iter().chain(refusal).collect()
    }

    /// The annotations of the pending comments `placing` puts in the shown file.
    pub(super) fn annotations(
        &mut self,
        placing: Placing<'_>,
        threads: Option<&ReviewThreads>,
        cx: &mut App,
    ) -> Vec<Annotation> {
        let comments: Vec<PendingComment> = self.pending.as_ref().map_or_else(Vec::new, |p| {
            p.read(cx)
                .comments(cx)
                .into_iter()
                .filter(|comment| comment.reply_to.is_none() && !comment.outdated)
                .collect()
        });
        self.rows
            .retain(|id, _| comments.iter().any(|comment| &comment.id == id));
        let mut annotations = Vec::new();
        for comment in comments {
            let Some((at, from)) = self
                .place(&comment, threads)
                .and_then(|(at, from)| placing.place(&comment.path, at, from))
            else {
                continue;
            };
            let shown = (from.unwrap_or(at).line, at.line);
            let id = comment.id.clone();
            let row = if let Some(row) = self.rows.get(&id) {
                row.update(cx, |row, cx| row.set(comment, shown, cx));
                row.clone()
            } else {
                let repo = self.repo.clone();
                let row = cx.new(|cx| PendingRow::new(repo, comment, shown, cx));
                self.rows.insert(id.clone(), row.clone());
                row
            };
            let annotation = Annotation::block(annotation_id(&format!("pending:{id}")), at, row)
                .with_marker(MarkerTone::Attention);
            annotations.push(match from {
                Some(from) => annotation.starting_at(from),
                None => annotation,
            });
        }
        annotations
    }

    /// Where pending `comment` is on GitHub's diff: its side from the thread GitHub lists for it, else from
    /// when it was sent, else the new side (GitHub's default).
    fn place(
        &self,
        comment: &PendingComment,
        threads: Option<&ReviewThreads>,
    ) -> Option<(LineRef, Option<LineRef>)> {
        let listed = threads.and_then(|all| {
            all.threads.iter().find(|thread| {
                thread
                    .comments
                    .first()
                    .is_some_and(|first| first.id == comment.id)
            })
        });
        let (side, start_side) = if let Some(thread) = listed {
            (thread.side, thread.start_side.unwrap_or(thread.side))
        } else {
            let key = (comment.path.clone(), comment.line?, comment.start_line);
            let side = self.sides.get(&key).copied().unwrap_or(GitHubSide::Right);
            (side, side)
        };
        let at = line_ref(side, comment.line?)?;
        let from = comment
            .start_line
            .and_then(|start| line_ref(start_side, start))
            .filter(|from| *from != at);
        Some((at, from))
    }
}

/// Whether `pending` was read at `target`'s head. When not, it is read again, and the error is
/// the head it has now, if any.
fn reviewed_at(
    target: &Target,
    pending: &Entity<PendingReview>,
    cx: &mut App,
) -> Result<(), Option<String>> {
    let sync = pending.read(cx).sync().clone();
    let head = sync.read(cx).value().map(|value| value.state.head.clone());
    if head.as_ref() == Some(&target.head) {
        return Ok(());
    }
    sync.update(cx, ScopeSync::refresh);
    Err(head)
}

/// What shows under a composer whose comment came back.
#[derive(Clone)]
pub(super) struct Note {
    text: SharedString,
    /// GitHub gave no clear answer and the comment is not listed: quiet, not an error.
    unsure: bool,
}

impl Note {
    /// GitHub refused the comment: why.
    fn failed(error: &WriteError) -> Note {
        Note {
            text: format!("Your comment wasn't sent. {error}").into(),
            unsure: false,
        }
    }

    /// New commits left the lines without a place on GitHub.
    fn refused(why: Refused) -> Note {
        Note {
            text: format!("Your comment wasn't sent. {}", why.words()).into(),
            unsure: false,
        }
    }

    /// The lines were read at another head than the review's (`known`), or the review's head
    /// is not known yet.
    fn moved(known: bool) -> Note {
        Note {
            text: if known { HEAD_MOVED } else { HEAD_UNKNOWN }.into(),
            unsure: false,
        }
    }

    /// GitHub gave no clear answer and the threads read again do not show the comment.
    fn unsure() -> Note {
        Note {
            text: MAY_NOT_BE_SENT.into(),
            unsure: true,
        }
    }
}

/// The note under a comment that got no clear answer and is not on GitHub's list.
pub const MAY_NOT_BE_SENT: &str =
    "This comment may not have been sent. Check the pull request before sending it again.";

/// The note under a comment on lines read at another head than GitHub has now.
const HEAD_MOVED: &str = "Your comment wasn't sent. The pull request has new commits, so its \
     lines may have moved. Check the line, then send it again.";

/// The note under a comment sent before the pull request's head was read.
const HEAD_UNKNOWN: &str = "Your comment wasn't sent. Lycoris is still reading the pull request's \
     latest commit. Send it again in a moment.";

/// Why GitHub takes no comment on the lines above, as a diff row.
pub(super) struct Refusal {
    why: Refused,
    host: WeakEntity<super::PullFilesView>,
}

impl Render for Refusal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let host = self.host.clone();
        div()
            .debug_selector(|| "line-comment-refused".into())
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .type_style(typography.sm())
                    .text_color(colors.text_secondary)
                    .child(self.why.words()),
            )
            .child(
                Button::new("line-comment-refused-dismiss", "Dismiss")
                    .size(ButtonSize::Sm)
                    .on_click(move |_, window, cx| {
                        host.update(cx, |tab, cx| tab.dismiss_refusal(window, cx))
                            .ok();
                    }),
            )
    }
}

/// Whether `listed` shows `thread`: a thread on its path, lines and side whose first comment
/// is its text.
fn landed(listed: &ReviewThreads, thread: &NewReviewThread) -> bool {
    listed.threads.iter().any(|listed| {
        listed.path == thread.path
            && listed.line == Some(thread.line)
            && listed.side == thread.side
            && listed.start_line == thread.start_line
            && listed
                .comments
                .first()
                .is_some_and(|first| first.body.trim() == thread.body.trim())
    })
}

/// The composer as a diff row, with the reason the last send failed under it.
pub(super) struct ComposerRow {
    composer: Entity<Composer>,
    error: Option<Note>,
}

impl Render for ComposerRow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        div()
            .debug_selector(|| "line-comment".into())
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .child(self.composer.clone())
            .when_some(self.error.clone(), |row, note| {
                let (selector, color) = if note.unsure {
                    ("line-comment-unsure", colors.text_secondary)
                } else {
                    ("line-comment-error", colors.danger)
                };
                row.child(
                    div()
                        .debug_selector(move || selector.into())
                        .px_2()
                        .type_style(typography.sm())
                        .text_color(color)
                        .child(note.text),
                )
            })
    }
}

/// One comment of the pending review under its lines, marked "Pending".
pub(super) struct PendingRow {
    repo: RemoteRepo,
    comment: PendingComment,
    /// The first and last line it is under, as the shown diff numbers them.
    lines: (u32, u32),
    rendered: Rendered,
    _parse: Task<()>,
}

impl PendingRow {
    fn new(
        repo: RemoteRepo,
        comment: PendingComment,
        lines: (u32, u32),
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let mut row = Self {
            repo,
            comment,
            lines,
            rendered: Rendered::default(),
            _parse: Task::ready(()),
        };
        row.parse(cx);
        row
    }

    /// Takes the comment as the review has it now; a changed body is parsed again.
    fn set(&mut self, comment: PendingComment, lines: (u32, u32), cx: &mut Context<'_, Self>) {
        let changed = comment.body != self.comment.body;
        self.comment = comment;
        if self.lines != lines {
            self.lines = lines;
            cx.notify();
        }
        if changed {
            self.parse(cx);
        }
    }

    #[expect(
        clippy::used_underscore_binding,
        reason = "the task is held, never read"
    )]
    fn parse(&mut self, cx: &mut Context<'_, Self>) {
        let task =
            crate::markdown::render(self.comment.body.clone(), LinkContext::from(&self.repo), cx);
        self._parse = cx.spawn(async move |this, cx| {
            let rendered = task.await;
            this.update(cx, |this, cx| {
                this.rendered = rendered;
                cx.notify();
            })
            .ok();
        });
    }
}

impl Render for PendingRow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (colors, typography) = (theme.colors, theme.typography.clone());
        let lines = match self.lines {
            (start, end) if start != end => format!("Lines {start}–{end}"),
            (_, line) => format!("Line {line}"),
        };
        let selector = format!("pending-comment {}", self.comment.id);
        let body_id = SharedString::from(format!("pending-comment-body-{}", self.comment.id));
        div().px_3().py_2().child(
            div()
                .debug_selector(move || selector)
                .flex()
                .flex_col()
                .rounded(metrics::RADIUS_MD)
                .bg(colors.bg_panel)
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .h(metrics::ROW_HEIGHT)
                        .bg(colors.bg_inset)
                        .type_style(typography.code_sm())
                        .text_color(colors.text_secondary)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(typography.code_family.clone())
                                .child(lines),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_family(typography.ui_family.clone())
                                .type_style(typography.xs())
                                .text_color(colors.warning)
                                .child("Pending"),
                        ),
                )
                .child(
                    div()
                        .p_2()
                        .child(MarkdownView::new(body_id, self.rendered.clone())),
                ),
        )
    }
}

/// What the tab does when the pending review tells of a comment on lines.
pub(super) fn on_pending_event(
    tab: &mut super::PullFilesView,
    _: &Entity<PendingReview>,
    event: &PendingReviewEvent,
    window: &mut Window,
    cx: &mut Context<'_, super::PullFilesView>,
) {
    match event {
        PendingReviewEvent::CommentFailed { thread, error } => {
            tab.comment_failed(thread, Some(error), window, cx);
        }
        PendingReviewEvent::CommentUnsure { thread, .. } => {
            tab.comment_unsure(thread, window, cx);
        }
        PendingReviewEvent::Commented(_) => {
            // A single comment is a new thread on GitHub: read the threads again.
            if let Some(threads) = tab.threads().cloned() {
                threads.update(cx, crate::review::ReviewThreads::refresh);
            }
        }
        PendingReviewEvent::Submitted(_)
        | PendingReviewEvent::Discarded
        | PendingReviewEvent::Failed(_)
        | PendingReviewEvent::ReplyFailed { .. }
        | PendingReviewEvent::ReplyUnsure { .. } => {}
    }
    tab.refresh_annotations(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(start: LineRef, end: LineRef) -> CommentLines {
        CommentLines {
            range: CommitRange::All,
            path: "src/fetch.rs".to_owned(),
            start,
            end,
        }
    }

    #[test]
    fn one_line_has_no_start_and_a_range_names_its_first_line_and_side() {
        let one = lines(LineRef::new(3), LineRef::new(3)).thread("Nit".to_owned());
        assert_eq!((one.line, one.side), (3, GitHubSide::Right));
        assert_eq!((one.start_line, one.start_side), (None, None));
        let deleted = lines(LineRef::old(2), LineRef::old(2)).thread(String::new());
        assert_eq!(
            deleted.side,
            GitHubSide::Left,
            "a deleted line is on the left"
        );
        let across = lines(LineRef::old(2), LineRef::new(3)).thread(String::new());
        assert_eq!(
            (
                across.start_line,
                across.start_side,
                across.line,
                across.side
            ),
            (Some(2), Some(GitHubSide::Left), 3, GitHubSide::Right)
        );
        assert_eq!(
            CommentLines::of_thread(&across),
            Some(lines(LineRef::old(2), LineRef::new(3))),
            "a failed comment goes back under the same lines"
        );
    }
}
