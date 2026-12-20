//! Renders of the Changes screen: twelve changed files with one partially staged and
//! its diff open, the split staging mode, the empty state, and a commit a hook refused.

use std::pin::Pin;
use std::task::Poll;

use gpui::{Action, AsyncWindowContext, ClipboardItem, Context, Window};
use lycoris_app::changes::Changes;
use lycoris_app::{AppState, Screen, Shell};
use lycoris_store::{StagingMode, ThemeSetting};
use lycoris_testkit::TestRepo;
use lycoris_ui::diff_actions::{CursorDown, ToggleLine};
use lycoris_ui::{TextPoint, TextSide, menu_actions::SelectNext, text_actions::Paste};

use super::golden::at_golden_now;
use super::{
    assert_golden, assert_inked, can_render, count_matching, render_app, rows_matching, save,
};

/// The file the renders open, the sixth row of the list.
const FETCH: &str = "crates/sync/src/fetch.rs";

/// The summary the renders type.
const SUMMARY: &str = "Back off fetches when the remote is rate limited";

/// The description, which comes from `commit.template`.
const TEMPLATE: &str = "Retries now wait 2, 4, 8… up to 300 s and reset after a successful \
                        fetch. The poll module is folded into the scheduler.\n";

/// `fetch.rs` as committed.
const FETCH_BEFORE: &str = r#"//! Fetching remotes on a schedule.

use std::time::{Duration, Instant};

use crate::backoff::Backoff;
use crate::metrics::Metrics;
use crate::remote::Remote;
use crate::settings::SyncSettings;
use crate::transport::{FetchError, Transport};

/// What a fetch did.
pub enum FetchOutcome {
    /// New objects arrived and these refs moved.
    Updated(Vec<RefUpdate>),
    /// The remote asked us to wait; the fetch runs again later.
    Deferred,
}

/// A ref the fetch moved.
pub struct RefUpdate {
    pub name: String,
    pub old: Option<String>,
    pub new: String,
}

/// Fetches each remote in turn and decides when to try again.
pub struct Fetcher {
    transport: Box<dyn Transport>,
    settings: SyncSettings,
    metrics: Metrics,
    backoff: Backoff,
    failures: u32,
    last_fetch: Instant,
}

impl Fetcher {
    /// Fetches `remote` now.
    pub async fn fetch(&mut self, remote: &Remote) -> Result<FetchOutcome, FetchError> {
        let started = Instant::now();
        let result = self.transport.fetch(remote).await?;
        self.metrics.record(remote.name(), started.elapsed());
        self.backoff.reset();
        Ok(FetchOutcome::Updated(result.refs))
    }

    /// Fetches every remote, one after another.
    pub async fn fetch_all(&mut self, remotes: &[Remote]) -> Vec<FetchOutcome> {
        let mut outcomes = Vec::with_capacity(remotes.len());
        for remote in remotes {
            match self.fetch(remote).await {
                Ok(outcome) => outcomes.push(outcome),
                Err(_) => self.failures += 1,
            }
        }
        self.last_fetch = Instant::now();
        outcomes
    }

    /// Runs the next fetch right away.
    pub fn schedule_now(&self) {
        self.metrics.count("fetch.scheduled");
    }

    /// How many fetches failed in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// Delay before the next scheduled fetch for this remote.
    fn next_delay(&self) -> Duration {
        let base = Duration::from_secs(60);
        if self.failures == 0 { return base; }
        base * 2u32.pow(self.failures.min(5))
    }

    /// Called by the shell when the window regains focus.
    pub fn on_focus(&self) {
        if self.last_fetch.elapsed() > Duration::from_secs(30) {
            self.schedule_now();
        }
    }
}
"#;

/// Everything else in the repository, as committed: (path, contents).
const OTHER_FILES: &[(&str, &str)] = &[
    ("CHANGELOG.md", "# Changelog\n\n## Unreleased\n"),
    ("Cargo.lock", "version = 4\n"),
    (
        "assets/settings/defaults.toml",
        "[sync]\nfetch_interval = 60\n",
    ),
    ("crates/app/src/settings.rs", "pub struct Settings;\n"),
    ("crates/sync/src/lib.rs", "pub mod fetch;\npub mod poll;\n"),
    ("crates/sync/src/poll.rs", "pub fn poll() {}\n"),
    ("crates/sync/src/scheduler.rs", "pub struct Scheduler;\n"),
    (
        "crates/ui/src/shell/status_bar.rs",
        "pub struct StatusBar;\n",
    ),
    (
        "crates/ui/src/shell/sync_button.rs",
        "pub struct SyncButton;\n",
    ),
];

/// A clone of `origin` on `fetch-scheduler`, two commits ahead of its upstream. With
/// `changes`, the working tree holds the twelve files of the design: `scheduler.rs` and
/// `backoff.rs` staged, `fetch.rs` partly staged, the rest unstaged.
pub(super) fn fixture(changes: bool) -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let repo = TestRepo::clone_of(&origin);
    repo.write(FETCH, FETCH_BEFORE);
    for (path, contents) in OTHER_FILES {
        repo.write(path, contents);
    }
    repo.run(
        "commit Split fetching out of the poller
         git checkout -b fetch-scheduler
         git push -u origin fetch-scheduler",
    );
    repo.write(
        "crates/sync/src/scheduler.rs",
        "pub struct Scheduler {\n    interval: u64,\n}\n",
    );
    repo.run("commit Add the fetch scheduler");
    repo.write(
        "crates/app/src/settings.rs",
        "pub struct Settings {\n    pub fetch_interval: u64,\n}\n",
    );
    repo.run("commit Read the fetch interval from settings");
    let template = repo.path().join(".git/commit-template");
    repo.git(&["config", "commit.template", &template.to_string_lossy()]);
    repo.write(
        ".git/commit-template",
        format!("{TEMPLATE}# Lines starting with # are left out.\n"),
    );
    if changes {
        change_files(&repo);
    }
    (repo, origin)
}

/// The working-tree changes of [`fixture`].
fn change_files(repo: &TestRepo) {
    // Staged: a new module and the scheduler, plus the first line of fetch.rs.
    repo.write(
        "crates/sync/src/backoff.rs",
        "pub struct Backoff {\n    attempts: u32,\n}\n",
    );
    repo.write(
        "crates/sync/src/scheduler.rs",
        "pub struct Scheduler {\n    interval: u64,\n    backoff: Backoff,\n}\n",
    );
    let staged_fetch = FETCH_BEFORE.replacen(
        "//! Fetching remotes on a schedule.",
        "//! Fetching remotes on a schedule, backing off when a remote asks.",
        1,
    );
    repo.write(FETCH, &staged_fetch);
    repo.git(&[
        "add",
        "crates/sync/src/backoff.rs",
        "crates/sync/src/scheduler.rs",
        FETCH,
    ]);
    // Unstaged: the rest of fetch.rs, the hunks the diff shows.
    let worktree_fetch = staged_fetch
        .replacen(
            "        let result = self.transport.fetch(remote).await?;\n",
            "        let result = self.transport.fetch(remote).await;
        if let Err(FetchError::RateLimited { retry_after }) = &result {
            self.backoff.defer(*retry_after);
            return Ok(FetchOutcome::Deferred);
        }
        let result = result?;\n",
            1,
        )
        .replacen(
            "        let base = Duration::from_secs(60);
        if self.failures == 0 { return base; }
        base * 2u32.pow(self.failures.min(5))\n",
            "        let base = Duration::from_secs(self.settings.fetch_interval_secs);
        self.backoff.delay().unwrap_or(base)\n",
            1,
        );
    repo.write(FETCH, worktree_fetch);
    repo.write(
        "crates/sync/src/lib.rs",
        "pub mod backoff;\npub mod fetch;\npub mod scheduler;\n",
    );
    repo.write(
        "crates/ui/src/shell/status_bar.rs",
        "pub struct StatusBar {\n    fetched: u64,\n}\n",
    );
    repo.write(
        "crates/ui/src/shell/sync_button.rs",
        "pub struct SyncButton {\n    busy: bool,\n}\n",
    );
    repo.write(
        "crates/app/src/settings.rs",
        "pub struct Settings {\n    pub fetch_interval_secs: u64,\n}\n",
    );
    repo.write(
        "assets/settings/defaults.toml",
        "[sync]\nfetch_interval_secs = 60\n",
    );
    repo.write(
        "Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"sync\"\n",
    );
    repo.write(
        "CHANGELOG.md",
        "# Changelog\n\n## Unreleased\n\n- Fetches back off when rate limited.\n",
    );
    repo.write(
        "crates/sync/tests/scheduler.rs",
        "#[test]\nfn backs_off() {}\n",
    );
    repo.run("rm crates/sync/src/poll.rs");
}

/// Builds the `changes` action `name`.
fn action(name: &str, cx: &gpui::App) -> Box<dyn Action> {
    cx.build_action(&format!("changes::{name}"), None).unwrap()
}

/// A future that is ready the second time it is polled, waking itself in between: lets the
/// test dispatcher run everything else that is ready (a diff loading in the background).
#[derive(Default)]
struct YieldNow(bool);

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// The file the Changes screen's diff pane shows, and whether its diff has loaded.
fn diff_shown(cx: &mut AsyncWindowContext) -> (Option<String>, bool) {
    cx.update(|_, cx| {
        let shell = AppState::global(cx).shell().unwrap();
        let changes = shell
            .read(cx)
            .screen_view(Screen::Changes)
            .and_then(|view| view.downcast::<Changes>().ok())
            .unwrap();
        let pane = changes.read(cx).diff_pane().read(cx);
        let file = pane.file().map(|file| file.path.to_string());
        (file, !pane.is_loading() && pane.diff(cx).is_some())
    })
    .unwrap()
}

/// Yields until the diff pane has loaded the diff of the file it shows. Panics when it never
/// does, rather than capturing a half-drawn scene.
async fn diff_loaded(cx: &mut AsyncWindowContext) -> Option<String> {
    for _ in 0..10_000 {
        if let (file, true) = diff_shown(cx) {
            return file;
        }
        YieldNow::default().await;
    }
    panic!("the diff never loaded");
}

/// Moves the list cursor down, one row at a time once each diff has loaded, until the diff
/// pane shows `path`.
async fn select_file(cx: &mut AsyncWindowContext, path: &str) {
    for _ in 0..OTHER_FILES.len() + 6 {
        cx.update(|window, cx| window.dispatch_action(SelectNext.boxed_clone(), cx))
            .unwrap();
        if diff_loaded(cx).await.as_deref() == Some(path) {
            return;
        }
    }
    panic!("the list never reached {path}");
}

/// What to do once the summary is typed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Then {
    /// Nothing: the summary keeps focus.
    Stay,
    /// Commit (the hook refuses it).
    Commit,
}

/// Opens `fetch.rs`, selects the first added line of its diff (as in the design) and types
/// the summary, each step once the one before has finished; `then` follows.
pub(super) fn open_fetch_and_type(
    shell: &mut Shell,
    then: Then,
    window: &mut Window,
    cx: &mut Context<'_, Shell>,
) {
    shell.navigate(Screen::Changes, window, cx);
    window
        .spawn(cx, async move |cx| {
            let step = |cx: &mut AsyncWindowContext, actions: Vec<Box<dyn Action>>| {
                cx.update(|window, cx| {
                    for action in actions {
                        window.dispatch_action(action, cx);
                    }
                })
                .ok();
            };
            select_file(cx, FETCH).await;
            // The diff is loaded, so the rest are plain key presses that act at once.
            let focus_diff = cx.update(|_, cx| action("FocusDiff", cx)).unwrap();
            step(cx, vec![focus_diff]);
            // The rows of the first hunk: three of context, the removed line, the added one.
            let mut keys: Vec<_> = (0..5).map(|_| CursorDown.boxed_clone()).collect();
            keys.push(ToggleLine.boxed_clone());
            step(cx, keys);
            let focus_summary = cx.update(|_, cx| action("FocusSummary", cx)).unwrap();
            step(cx, vec![focus_summary]);
            cx.update(|_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(SUMMARY.to_owned()));
            })
            .ok();
            step(cx, vec![Paste.boxed_clone()]);
            if then == Then::Commit {
                let commit = cx.update(|_, cx| action("Commit", cx)).unwrap();
                step(cx, vec![commit]);
            }
        })
        .detach();
}

#[test]
fn changes_in_both_themes() {
    if !can_render() {
        return;
    }
    let (repo, _origin) = fixture(true);
    for (name, theme) in [
        ("changes-dark", ThemeSetting::Dark),
        ("changes-light", ThemeSetting::Light),
    ] {
        let (image, _) = at_golden_now(|| {
            render_app(theme, Some(&repo), |shell, window, cx| {
                open_fetch_and_type(shell, Then::Stay, window, cx);
            })
        });
        save(name, &image);
        assert_golden(name, &image);
    }
}

#[test]
fn changes_split_light() {
    if !can_render() {
        return;
    }
    let (repo, _origin) = fixture(true);
    let (image, colors) = render_app(ThemeSetting::Light, Some(&repo), |shell, window, cx| {
        let settings = AppState::global(cx).settings.clone();
        settings.update(cx, |settings, cx| {
            settings.update(
                |settings| settings.behaviour.staging_mode = StagingMode::Split,
                cx,
            );
        });
        open_fetch_and_type(shell, Then::Stay, window, cx);
    });
    save("changes-split-light", &image);
    // The staged files are listed together under their own header: the column of
    // checkboxes (x 241, inside each box, left of its tick) shows three filled boxes on consecutive rows. Mixed
    // in with the unstaged files they would sit on rows 5, 6 and 9.
    let checked = rows_matching(&image, 241, 110..520, colors.accent_solid);
    let starts: Vec<u16> = checked
        .iter()
        .zip(std::iter::once(&0).chain(&checked))
        .filter(|&(&y, &previous)| y != previous + 1)
        .map(|(&y, _)| y)
        .collect();
    assert_eq!(
        starts.len(),
        3,
        "changes-split-light: three staged checkboxes, got boxes starting at {starts:?}"
    );
    let steps: Vec<u16> = starts.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(
        steps.iter().all(|&step| step == steps[0] && step <= 32),
        "changes-split-light: the staged files are not on consecutive rows ({starts:?})"
    );
}

#[test]
fn changes_empty_dark() {
    if !can_render() {
        return;
    }
    let (repo, _origin) = fixture(false);
    let (image, colors) = render_app(ThemeSetting::Dark, Some(&repo), |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    let name = "changes-empty-dark";
    save(name, &image);
    // The list column says so in its heading, centred in the column above the composer (from
    // y 666), and shows no rows at all above or below it.
    assert_inked(
        name,
        "the empty heading",
        &image,
        300..480,
        330..354,
        colors.text_primary,
        colors.bg_panel,
        40,
    );
    for (xs, ys) in [(240..540, 56..300), (240..540, 390..640)] {
        let area = xs.len() * ys.len();
        let plain = count_matching(&image, xs, ys, colors.bg_panel);
        assert_eq!(plain, area, "{name}: the empty list draws something");
    }
}

#[test]
fn changes_hook_failed_light() {
    if !can_render() {
        return;
    }
    let (repo, _origin) = fixture(true);
    repo.write(
        ".git/hooks/pre-commit",
        "#!/bin/sh\necho 'warning: unused variable: `retry_after`' >&2\n\
         echo '  --> crates/sync/src/fetch.rs:41:30' >&2\n\
         echo 'error: aborting due to 1 previous error' >&2\nexit 1\n",
    );
    repo.run("chmod +x .git/hooks/pre-commit");
    let (image, colors) = render_app(ThemeSetting::Light, Some(&repo), |shell, window, cx| {
        open_fetch_and_type(shell, Then::Commit, window, cx);
    });
    let name = "changes-hook-failed-light";
    save(name, &image);
    // Under the commit button the composer reports the refusal in the danger colour (icon
    // and message) above its recovery actions.
    assert_inked(
        name,
        "the hook failure",
        &image,
        230..540,
        805..832,
        colors.danger,
        colors.bg_panel,
        30,
    );
}

/// Text selected across three lines of a diff, without the line numbers or markers.
#[test]
fn diff_selection_dark() {
    if !can_render() {
        return;
    }
    let (repo, _origin) = fixture(true);
    let (image, colors) = render_app(ThemeSetting::Dark, Some(&repo), |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
        window
            .spawn(cx, async move |cx| {
                select_file(cx, FETCH).await;
                cx.update(|_, cx| {
                    let shell = AppState::global(cx).shell().unwrap();
                    let changes = shell
                        .read(cx)
                        .screen_view(Screen::Changes)
                        .and_then(|view| view.downcast::<Changes>().ok())
                        .unwrap();
                    let view = changes.read(cx).diff_pane().read(cx).view().clone();
                    // From inside the second context line to inside the added line.
                    view.update(cx, |view, cx| {
                        view.select_text(
                            TextPoint { row: 2, offset: 4 },
                            TextPoint { row: 5, offset: 24 },
                            TextSide::Unified,
                            cx,
                        );
                    });
                })
                .ok();
            })
            .detach();
    });
    let name = "diff-selection-dark";
    save(name, &image);
    // The selection tints the code of the first hunk's rows (from x 690) and leaves the
    // line-number and marker columns (x 556 to 689: with no sheet outline they start a pixel
    // further left) alone.
    let rows = 110..230;
    let code = count_matching(&image, 690..1420, rows.clone(), colors.text_selection);
    assert!(
        code > 5_000,
        "{name}: only {code} selected pixels in the code"
    );
    let gutter = count_matching(&image, 556..689, rows, colors.text_selection);
    assert_eq!(gutter, 0, "{name}: the selection covers the gutter");
}

/// The commit box on a detached `HEAD`.
#[test]
fn changes_detached_dark() {
    if !can_render() {
        return;
    }
    let (repo, _origin) = fixture(true);
    repo.git(&["checkout", "-q", "--detach"]);
    let (image, colors) = render_app(ThemeSetting::Dark, Some(&repo), |shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    let name = "changes-detached-dark";
    save(name, &image);
    // Above the commit button the composer warns "Not on a branch." in the warning colour.
    assert_inked(
        name,
        "the detached warning",
        &image,
        230..540,
        790..815,
        colors.warning,
        colors.bg_panel,
        40,
    );
}
