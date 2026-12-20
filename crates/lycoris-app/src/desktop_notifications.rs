//! Desktop notifications: inbox activity the user asked to hear
//! about, shown through the desktop's notification service while Lycoris is in the
//! background.
//!
//! The [`Inbox`](lycoris_state::Inbox) announces threads with new unread activity ([`InboxEvent::Arrived`]), each
//! with its subject state before and after. [`event_for`] decides what an arrival is about:
//!
//! - **Review requested** and **mentioned** (the user or one of their teams), by reason.
//! - **The user's own pull request** approved, changes requested, merged, or (any other
//!   activity) commented on, from the state change the arrival carries.
//! - **A workflow run finished** on a branch pushed from Lycoris in the last 24 hours
//!   (`record_push`). The pushes are kept in memory ([`RecentPushes`]) and in the cache
//!   database (`recent_pushes`), so a run that ends after a restart still notifies: `init`
//!   reads them back once, off the UI thread, dropping the ones older than the window, and
//!   every push is written through in the background. Deciding about an arrival only looks at
//!   memory.
//!
//! [`plan`] keeps the events `[notifications]` turns on (review requests and mentions by
//! default, the rest opt-in) and turns them into notifications: one per event, or a single
//! summary once more than [`GROUP_ABOVE`] arrive together. Nothing is shown while a Lycoris
//! window is focused (the inbox badge says it already), and never with a sound.
//!
//! Clicking a notification focuses the main window (opening one when Lycoris runs in the
//! background without a window, [`crate::background`]) and shows the thread in the Inbox;
//! the summary opens the Inbox. Notifications go through GPUI's `App::show_system_notification`
//! (XDG notifications over D-Bus on Linux); tests read them from the test platform.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use gpui::{App, AppContext as _, SharedString, SystemNotification, SystemNotificationResponse};
use lycoris_git::RemoteRepo;
use lycoris_github::{Reason, ReviewDecision, RunOutcome, SubjectState, SubjectTarget, ThreadId};
use lycoris_state::{Arrival, InboxEvent, RepoSnapshot, ThreadKey};
use lycoris_store::{NotificationSettings, RecentPush};

use crate::screens::inbox;
use crate::{APP_ID, AppState};

/// More arrivals than this at once become one summary notification.
pub const GROUP_ABOVE: usize = 3;

/// How long a push from Lycoris makes its branch's workflow runs worth a notification.
const PUSH_WINDOW: Duration = Duration::hours(24);

/// The tag of the summary notification; a thread's tag is [`thread_tag`].
const SUMMARY_TAG: &str = "inbox";

/// What an arrival is about, as far as desktop notifications go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopEvent {
    /// Someone asked the user, or one of their teams, for a review.
    ReviewRequested,
    /// Someone mentioned the user or one of their teams.
    Mentioned,
    /// The user's pull request was approved.
    Approved,
    /// Changes were requested on the user's pull request.
    ChangesRequested,
    /// The user's pull request was merged.
    Merged,
    /// Other activity on the user's pull request, comments mostly.
    Commented,
    /// A workflow run finished on a branch the user pushed from Lycoris.
    RunFinished {
        /// The workflow's name.
        workflow: String,
        /// How it ended.
        outcome: RunOutcome,
        /// The branch it ran on.
        branch: String,
    },
}

impl DesktopEvent {
    /// Whether `settings` turns this kind of event on.
    pub fn enabled(&self, settings: &NotificationSettings) -> bool {
        settings.desktop
            && match self {
                Self::ReviewRequested => settings.review_requests,
                Self::Mentioned => settings.mentions,
                Self::Approved | Self::ChangesRequested | Self::Merged | Self::Commented => {
                    settings.my_pull_requests
                }
                Self::RunFinished { .. } => settings.workflow_runs,
            }
    }

    /// The notification's headline for a thread titled `title`.
    fn headline(&self, title: &str) -> String {
        match self {
            Self::ReviewRequested => format!("Review requested: {title}"),
            Self::Mentioned => format!("You were mentioned: {title}"),
            Self::Approved => format!("Approved: {title}"),
            Self::ChangesRequested => format!("Changes requested: {title}"),
            Self::Merged => format!("Merged: {title}"),
            Self::Commented => format!("New activity: {title}"),
            Self::RunFinished {
                workflow,
                outcome,
                branch,
            } => {
                let ended = match outcome {
                    RunOutcome::Succeeded => "succeeded",
                    RunOutcome::Failed => "failed",
                    RunOutcome::Cancelled => "was cancelled",
                    RunOutcome::Other => "finished",
                };
                format!("{workflow} {ended} on {branch}")
            }
        }
    }
}

/// Branches pushed from Lycoris, with when: a workflow run on one of them within
/// `PUSH_WINDOW` is worth a notification.
#[derive(Debug, Default, Clone)]
pub struct RecentPushes {
    pushed: HashMap<(RemoteRepo, String), DateTime<Utc>>,
}

impl RecentPushes {
    /// Records that `branch` of `repo` was pushed at `at`, forgetting pushes older than the
    /// window.
    pub fn record(&mut self, repo: RemoteRepo, branch: impl Into<String>, at: DateTime<Utc>) {
        self.pushed.retain(|_, pushed| at - *pushed < PUSH_WINDOW);
        self.pushed.insert((repo, branch.into()), at);
    }

    /// Takes pushes read back from the cache database: each is kept unless this run already
    /// recorded a later push of the same branch.
    pub fn restore(&mut self, stored: impl IntoIterator<Item = RecentPush>) {
        for push in stored {
            let repo = RemoteRepo {
                host: push.host,
                owner: push.owner,
                name: push.name,
            };
            let at = self
                .pushed
                .entry((repo, push.branch))
                .or_insert(push.pushed_at);
            *at = (*at).max(push.pushed_at);
        }
    }

    /// Whether `branch` of `repo` was pushed within the window before `now`.
    pub fn pushed_recently(&self, repo: &RemoteRepo, branch: &str, now: DateTime<Utc>) -> bool {
        self.pushed
            .get(&(repo.clone(), branch.to_owned()))
            .is_some_and(|at| now - *at < PUSH_WINDOW)
    }
}

impl gpui::Global for RecentPushes {}

/// The GitHub repository and branch a push from `snapshot`'s `remote` went to, when the
/// remote is a GitHub remote: what the sync controller passes to [`record_push`].
pub(crate) fn pushed_branch(
    snapshot: &RepoSnapshot,
    remote: &str,
    branch: &str,
) -> Option<(RemoteRepo, String)> {
    let remote = snapshot
        .remotes
        .iter()
        .find(|candidate| candidate.name == remote)?;
    let repo = lycoris_git::parse_remote_url(remote.push_url.as_ref())?;
    Some((repo, branch.to_owned()))
}

/// Records a push that went through, so its branch's workflow runs notify: in memory at
/// once, and in the cache database in the background so it outlives a restart.
pub(crate) fn record_push(pushed: (RemoteRepo, String), cx: &mut App) {
    let (repo, branch) = pushed;
    let at = Utc::now();
    let stored = RecentPush {
        host: repo.host.clone(),
        owner: repo.owner.clone(),
        name: repo.name.clone(),
        branch: branch.clone(),
        pushed_at: at,
    };
    cx.default_global::<RecentPushes>().record(repo, branch, at);
    let cache = AppState::global(cx).cache.clone();
    cx.background_spawn(async move {
        if let Err(error) = cache.record_push(&stored) {
            // The push still counts for this run; only a restart forgets it.
            tracing::warn!(%error, "couldn't keep the push for later notifications");
        }
    })
    .detach();
}

/// Reads the pushes of the last [`PUSH_WINDOW`] back from the cache database, once, off the
/// UI thread; older rows are deleted there.
fn restore_pushes(cx: &mut App) {
    let cache = AppState::global(cx).cache.clone();
    let cutoff = Utc::now() - PUSH_WINDOW;
    let stored = cx.background_spawn(async move { cache.recent_pushes(cutoff) });
    cx.spawn(async move |cx| match stored.await {
        Ok(stored) => cx.update(|cx| cx.default_global::<RecentPushes>().restore(stored)),
        Err(error) => tracing::warn!(%error, "couldn't read the pushes kept for notifications"),
    })
    .detach();
}

/// What `arrival` is about, or `None` when it is nothing desktop notifications cover.
/// `pushes` and `now` decide whether a workflow run counts.
pub fn event_for(
    arrival: &Arrival,
    pushes: &RecentPushes,
    now: DateTime<Utc>,
) -> Option<DesktopEvent> {
    let thread = &arrival.thread;
    match thread.thread.reason {
        Reason::ReviewRequested => return Some(DesktopEvent::ReviewRequested),
        Reason::Mention | Reason::TeamMention => return Some(DesktopEvent::Mentioned),
        _ => {}
    }
    if thread.is_my_pull_request() {
        let before = arrival.previous_status;
        let after = thread.status;
        let became = |state: SubjectState| {
            after.is_some_and(|status| status.state == state)
                && before.is_none_or(|status| status.state != state)
        };
        let decided = |decision: ReviewDecision| {
            after.is_some_and(|status| status.review_decision == Some(decision))
                && before.is_none_or(|status| status.review_decision != Some(decision))
        };
        return Some(if became(SubjectState::Merged) {
            DesktopEvent::Merged
        } else if decided(ReviewDecision::Approved) {
            DesktopEvent::Approved
        } else if decided(ReviewDecision::ChangesRequested) {
            DesktopEvent::ChangesRequested
        } else {
            DesktopEvent::Commented
        });
    }
    if thread.thread.reason == Reason::CiActivity
        && let SubjectTarget::WorkflowRun(run) = thread.thread.subject.target()
    {
        let repository = &thread.thread.repository;
        let repo = RemoteRepo {
            host: thread.host.clone(),
            owner: repository.owner.clone(),
            name: repository.name.clone(),
        };
        if pushes.pushed_recently(&repo, &run.branch, now) {
            return Some(DesktopEvent::RunFinished {
                workflow: run.workflow,
                outcome: run.outcome,
                branch: run.branch,
            });
        }
    }
    None
}

/// The notifications for `arrivals` under `settings`: one per enabled event, or one summary
/// when more than [`GROUP_ABOVE`] are enabled.
pub fn plan(
    arrivals: &[Arrival],
    settings: &NotificationSettings,
    pushes: &RecentPushes,
    now: DateTime<Utc>,
) -> Vec<SystemNotification> {
    let events: Vec<(&Arrival, DesktopEvent)> = arrivals
        .iter()
        .filter_map(|arrival| {
            event_for(arrival, pushes, now)
                .filter(|event| event.enabled(settings))
                .map(|event| (arrival, event))
        })
        .collect();
    if events.len() > GROUP_ABOVE {
        let titles: Vec<String> = events
            .iter()
            .take(GROUP_ABOVE)
            .map(|(arrival, _)| body_text(&arrival.thread.thread.subject.title))
            .collect();
        let more = events.len() - titles.len();
        let body = format!("{}\nand {more} more", titles.join("\n"));
        return vec![SystemNotification {
            tag: SUMMARY_TAG.into(),
            title: format!("{} new notifications", events.len()).into(),
            body: body.into(),
            actions: Vec::new(),
        }];
    }
    events
        .into_iter()
        .map(|(arrival, event)| {
            let thread = &arrival.thread.thread;
            // GitHub limits these names to letters, digits, `.`, `-` and `_`; escaped anyway,
            // as the body is markup.
            let repository = body_text(&format!(
                "{}/{}",
                thread.repository.owner, thread.repository.name
            ));
            let body = match thread.subject.target() {
                SubjectTarget::PullRequest { number } | SubjectTarget::Issue { number } => {
                    format!("{repository} #{number}")
                }
                _ => repository,
            };
            SystemNotification {
                tag: thread_tag(&arrival.thread.key()),
                title: event.headline(&thread.subject.title).into(),
                body: body.into(),
                actions: Vec::new(),
            }
        })
        .collect()
}

/// `text` for a notification's body, where most notification servers read markup (`<b>`,
/// `<a href>`, `<img src>`; the `body-markup` capability): `&`, `<` and `>` are escaped, so a
/// title anyone on GitHub can write shows as written and never becomes a link or an image.
/// The title line (the summary) is plain text by the specification.
fn body_text(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// The tag naming a thread's notification: `inbox:<host>:<id>`, so a click finds it and a
/// newer notification about the same thread replaces the older one.
pub fn thread_tag(key: &ThreadKey) -> SharedString {
    format!("{SUMMARY_TAG}:{}:{}", key.host, key.id).into()
}

/// The thread a notification tag names; `None` for the summary.
pub fn tag_thread(tag: &str) -> Option<ThreadKey> {
    let rest = tag.strip_prefix(SUMMARY_TAG)?.strip_prefix(':')?;
    let (host, id) = rest.rsplit_once(':')?;
    (!host.is_empty() && !id.is_empty()).then(|| ThreadKey {
        host: host.to_owned(),
        id: ThreadId::new(id),
    })
}

/// Names the app to the notification service and starts listening to the inbox. Called
/// from [`crate::init`] after the screens, so the inbox exists.
pub(crate) fn init(cx: &mut App) {
    cx.set_app_identity(APP_ID, "Lycoris");
    cx.on_system_notification_response(|response, cx| on_response(&response, cx));
    restore_pushes(cx);
    let Some(inbox) = inbox::model(cx) else {
        return;
    };
    cx.subscribe(&inbox, |_, event, cx| {
        if let InboxEvent::Arrived(arrivals) = event {
            notify(arrivals, cx);
        }
    })
    .detach();
}

/// Shows the notifications for `arrivals`, unless a Lycoris window has focus.
fn notify(arrivals: &[Arrival], cx: &mut App) {
    if cx.active_window().is_some() {
        return;
    }
    let settings = AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .notifications
        .clone();
    let pushes = cx.try_global::<RecentPushes>().cloned().unwrap_or_default();
    for notification in plan(arrivals, &settings, &pushes, Utc::now()) {
        cx.show_system_notification(notification);
    }
}

/// A click: focus the main window and show the thread (or, for the summary, the Inbox).
fn on_response(response: &SystemNotificationResponse, cx: &mut App) {
    // Opens a window first when Lycoris was running in the background without one.
    crate::background::show_main_window(cx);
    match tag_thread(&response.tag) {
        Some(key) => inbox::reveal(key, cx),
        None => {
            crate::navigate(crate::Screen::Inbox, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use lycoris_github::{FromBody as _, NotificationThread, SubjectStatus};
    use lycoris_state::InboxThread;

    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_796_400_000, 0).unwrap()
    }

    fn repo() -> RemoteRepo {
        RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octo-org".to_owned(),
            name: "scheduler".to_owned(),
        }
    }

    fn thread(id: &str, kind: &str, title: &str, reason: &str) -> InboxThread {
        let url = match kind {
            "PullRequest" => json_str("https://api.github.com/repos/octo-org/scheduler/pulls/418"),
            "Issue" => json_str("https://api.github.com/repos/octo-org/scheduler/issues/77"),
            _ => serde_json::Value::Null,
        };
        let body = serde_json::json!({
            "id": id,
            "repository": { "full_name": "octo-org/scheduler" },
            "subject": { "title": title, "url": url, "latest_comment_url": null, "type": kind },
            "reason": reason,
            "unread": true,
            "updated_at": "2026-12-04T15:20:00Z",
            "last_read_at": null
        });
        let thread = NotificationThread::from_body(&serde_json::to_vec(&body).unwrap()).unwrap();
        InboxThread::new("github.com", thread)
    }

    fn json_str(text: &str) -> serde_json::Value {
        serde_json::Value::String(text.to_owned())
    }

    fn status(state: SubjectState, decision: Option<ReviewDecision>) -> SubjectStatus {
        SubjectStatus {
            state,
            review_decision: decision,
        }
    }

    fn arrival(
        thread: InboxThread,
        before: Option<SubjectStatus>,
        after: Option<SubjectStatus>,
    ) -> Arrival {
        let mut thread = thread;
        thread.status = after;
        Arrival {
            thread,
            previous_status: before,
        }
    }

    fn my_pull(before: Option<SubjectStatus>, after: Option<SubjectStatus>) -> Arrival {
        arrival(
            thread("1", "PullRequest", "Run fetches on a timer wheel", "author"),
            before,
            after,
        )
    }

    fn all_on() -> NotificationSettings {
        let mut settings = NotificationSettings::default();
        settings.my_pull_requests = true;
        settings.workflow_runs = true;
        settings
    }

    #[test]
    fn reasons_and_state_changes_name_the_event() {
        let none = RecentPushes::default();
        let event = |arrival: &Arrival| event_for(arrival, &none, now());
        let open = Some(status(SubjectState::Open, None));
        assert_eq!(
            event(&arrival(
                thread("1", "PullRequest", "t", "review_requested"),
                None,
                open
            )),
            Some(DesktopEvent::ReviewRequested)
        );
        assert_eq!(
            event(&arrival(
                thread("1", "Issue", "t", "team_mention"),
                None,
                None
            )),
            Some(DesktopEvent::Mentioned)
        );
        assert_eq!(
            event(&my_pull(open, Some(status(SubjectState::Merged, None)))),
            Some(DesktopEvent::Merged)
        );
        let approved = Some(status(SubjectState::Open, Some(ReviewDecision::Approved)));
        assert_eq!(
            event(&my_pull(open, approved)),
            Some(DesktopEvent::Approved)
        );
        assert_eq!(
            event(&my_pull(
                open,
                Some(status(
                    SubjectState::Open,
                    Some(ReviewDecision::ChangesRequested)
                ))
            )),
            Some(DesktopEvent::ChangesRequested)
        );
        // Still approved, as before: the new activity is a comment, not a second approval.
        assert_eq!(
            event(&my_pull(approved, approved)),
            Some(DesktopEvent::Commented)
        );
        // Someone else's pull request the user merely comments on is not "my pull request".
        assert_eq!(
            event(&arrival(
                thread("1", "PullRequest", "t", "comment"),
                open,
                Some(status(SubjectState::Merged, None))
            )),
            None
        );
    }

    #[test]
    fn workflow_runs_notify_only_for_branches_pushed_from_lycoris_lately() {
        let run = arrival(
            thread(
                "9",
                "CheckSuite",
                "CI workflow run failed for fetch-wheel branch",
                "ci_activity",
            ),
            None,
            None,
        );
        let mut pushes = RecentPushes::default();
        assert_eq!(event_for(&run, &pushes, now()), None);
        pushes.record(repo(), "fetch-wheel", now() - Duration::hours(23));
        assert_eq!(
            event_for(&run, &pushes, now()),
            Some(DesktopEvent::RunFinished {
                workflow: "CI".to_owned(),
                outcome: RunOutcome::Failed,
                branch: "fetch-wheel".to_owned(),
            })
        );
        assert_eq!(
            event_for(&run, &pushes, now() + Duration::hours(2)),
            None,
            "a push more than a day old no longer counts"
        );
        pushes.record(repo(), "main", now());
        assert!(
            !pushes.pushed_recently(&repo(), "fetch-wheel", now() + Duration::hours(2)),
            "old pushes are forgotten"
        );
    }

    #[test]
    fn stored_pushes_come_back_without_overriding_a_later_push_of_this_run() {
        let stored = |branch: &str, at: DateTime<Utc>| RecentPush {
            host: "github.com".to_owned(),
            owner: "octo-org".to_owned(),
            name: "scheduler".to_owned(),
            branch: branch.to_owned(),
            pushed_at: at,
        };
        let mut pushes = RecentPushes::default();
        pushes.record(repo(), "topic", now());
        pushes.restore([
            stored("topic", now() - Duration::hours(30)),
            stored("fetch-wheel", now() - Duration::hours(23)),
        ]);
        assert!(pushes.pushed_recently(&repo(), "fetch-wheel", now()));
        assert!(
            pushes.pushed_recently(&repo(), "topic", now() + Duration::hours(23)),
            "the push made in this run is the one that counts"
        );
        assert!(!pushes.pushed_recently(&repo(), "other", now()));
    }

    #[test]
    fn settings_choose_which_events_notify() {
        let defaults = NotificationSettings::default();
        assert!(DesktopEvent::ReviewRequested.enabled(&defaults));
        assert!(DesktopEvent::Mentioned.enabled(&defaults));
        assert!(!DesktopEvent::Merged.enabled(&defaults));
        assert!(DesktopEvent::Merged.enabled(&all_on()));
        let mut off = all_on();
        off.desktop = false;
        assert!(!DesktopEvent::ReviewRequested.enabled(&off));
    }

    #[test]
    fn one_notification_per_event_until_more_than_three() {
        let pushes = RecentPushes::default();
        let review = |id: &str| {
            arrival(
                thread(id, "PullRequest", &format!("Pull {id}"), "review_requested"),
                None,
                None,
            )
        };
        let watching = arrival(thread("w", "Issue", "Watched", "subscribed"), None, None);
        let three = [review("1"), watching.clone(), review("2"), review("3")];
        let shown = plan(&three, &all_on(), &pushes, now());
        assert_eq!(shown.len(), 3, "the watched thread is not an event");
        assert_eq!(shown[0].title, "Review requested: Pull 1");
        assert_eq!(shown[0].body, "octo-org/scheduler #418");
        assert_eq!(
            tag_thread(&shown[0].tag),
            Some(ThreadKey {
                host: "github.com".to_owned(),
                id: ThreadId::new("1"),
            })
        );

        let four = [review("1"), review("2"), review("3"), review("4"), watching];
        let [summary] = plan(&four, &all_on(), &pushes, now()).try_into().unwrap();
        assert_eq!(summary.title, "4 new notifications");
        assert_eq!(summary.body, "Pull 1\nPull 2\nPull 3\nand 1 more");
        assert_eq!(tag_thread(&summary.tag), None);
    }

    /// The grouped notification's body lists titles; a title is written by
    /// whoever opened the issue, and a notification server reads markup in the body.
    #[test]
    fn titles_in_a_grouped_body_never_become_markup() {
        let pushes = RecentPushes::default();
        let mention =
            |id: &str, title: &str| arrival(thread(id, "Issue", title, "mention"), None, None);
        let hostile = [
            mention("1", "<a href=\"https://evil.example\">Sign in</a>"),
            mention("2", "<img src=\"https://evil.example/p.png\"/> & co"),
            mention("3", "Plain"),
            mention("4", "Four"),
        ];
        let [summary] = plan(&hostile, &all_on(), &pushes, now())
            .try_into()
            .unwrap();
        assert_eq!(
            summary.body,
            "&lt;a href=\"https://evil.example\"&gt;Sign in&lt;/a&gt;\n\
             &lt;img src=\"https://evil.example/p.png\"/&gt; &amp; co\nPlain\nand 1 more"
        );
        assert!(!summary.body.contains('<'));
    }

    #[test]
    fn tags_name_the_thread_and_nothing_else() {
        let key = ThreadKey {
            host: "ghe.example.com".to_owned(),
            id: ThreadId::new("21000000001"),
        };
        assert_eq!(tag_thread(&thread_tag(&key)), Some(key));
        assert_eq!(tag_thread("inbox"), None);
        assert_eq!(tag_thread("inbox:github.com:"), None);
        assert_eq!(tag_thread("other:github.com:1"), None);
    }
}
