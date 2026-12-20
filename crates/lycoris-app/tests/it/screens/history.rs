//! Renders of the History screen: the list with its graph and the commit detail in
//! both themes, the context menu, and a run of selected commits with the action bar.

use std::fmt::Write as _;

use gpui::{Context, Entity, Window, point, px};
use lycoris_app::history::{HistoryScreen, Scope};
use lycoris_app::{Screen, Shell};
use lycoris_git::Oid;
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;

use super::golden::{GOLDEN_NOW, at_golden_now};
use super::{
    HEIGHT, WIDTH, assert_band, assert_color, assert_golden, assert_inked, can_render,
    count_matching, matches, pixel, render_app, render_app_sized, save,
};

/// A column through the commit list in the gap between the graph and the subjects, where a
/// selected row is a flat fill: the fixture needs two lanes, so its gutter runs from x 240 to
/// 268 and the subjects start 8 px later.
const LIST_COLUMN: u16 = 272;

/// The commit list's rows, from under its toolbar to above the status bar.
const LIST_ROWS: std::ops::Range<u16> = 86..860;

/// [`fixture_at`] now.
fn fixture() -> TestRepo {
    fixture_at(chrono::Utc::now().timestamp())
}

/// A feature branch with a merge from `main`, a tag, remote-tracking branches and two
/// commits not pushed, dated relative to `now` so the list reads "12m", "3h", "2w".
pub(super) fn fixture_at(now: i64) -> TestRepo {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    let commit = |message: &str, ago: i64| {
        format!(
            "git add -A\ngit commit -q -m \"{message}\" --date=@{}\n",
            now - ago
        )
    };
    let main = [
        ("Initial commit", 23 * DAY),
        ("Initial window shell and sidebar", 22 * DAY),
        ("Start the device-flow sign-in from onboarding", 21 * DAY),
        ("Cache avatars on disk", 16 * DAY),
        (
            "Open the file under the cursor in the configured editor",
            15 * DAY,
        ),
        ("Sign commits with SSH keys", 14 * DAY),
        ("Add stash list with apply and drop", 12 * DAY),
        ("Use the desktop accent colour", 11 * DAY),
        ("Draw word-level highlights in diffs", 10 * DAY),
        ("Resolve conflicts from the operation banner", 9 * DAY),
        ("Remember the diff layout per repository", 8 * DAY),
        ("Reorder commits from the history list", 6 * DAY),
        ("Show what changed after an update", 5 * DAY),
        ("Load repository state in the background", 4 * DAY),
        ("List co-authors in the commit detail", 3 * DAY),
        ("Detect CRLF in files before committing", 2 * DAY),
    ];
    let mut script = String::from(
        "write src/fetch.rs pub async fn fetch(&mut self, remote: &Remote) -> Result<FetchOutcome> {\\n    let started = Instant::now();\\n    let result = self.transport.fetch(remote).await?;\\n    self.metrics.record(remote.name(), started.elapsed());\\n    Ok(FetchOutcome::Updated(result.refs))\\n}\n\
         write src/scheduler.rs fn next_delay(&self) -> Duration {\\n    let base = Duration::from_secs(60);\\n    if self.failures == 0 { return base; }\\n    base\\n}\n\
         write src/poll.rs pub fn poll() {}\n",
    );
    for (index, (message, ago)) in main.iter().enumerate() {
        writeln!(script, "write notes/{index}.txt {message}").unwrap();
        script.push_str(&commit(message, *ago));
        if index == 12 {
            script.push_str("tag v0.3.0\n");
        }
    }
    script.push_str("branch fetch-scheduler\nswitch fetch-scheduler\n");
    script.push_str("write src/remote.rs per remote\n");
    script.push_str(&commit(
        "Schedule fetches per remote instead of per repository",
        DAY + 2 * HOUR,
    ));
    script.push_str("switch main\nwrite src/layout.rs keep scroll\n");
    script.push_str(&commit(
        "Keep the scroll position when switching diff layout",
        DAY,
    ));
    script.push_str("switch fetch-scheduler\nwrite src/settings.rs interval\n");
    script.push_str(&commit("Add a per-remote fetch interval setting", 5 * HOUR));
    script.push_str("switch main\nwrite src/branches.rs ahead behind\n");
    script.push_str(&commit(
        "Show ahead and behind counts in the branch list",
        4 * HOUR,
    ));
    script.push_str("switch fetch-scheduler\nmerge --no-ff main\n");
    writeln!(
        script,
        "git commit -q --amend --no-edit --date=@{}",
        now - 3 * HOUR
    )
    .unwrap();
    script.push_str("write src/scheduler.rs fn next_delay(&self) -> Duration {\\n    let base = Duration::from_secs(self.settings.fetch_interval);\\n    base\\n}\n");
    script.push_str(&commit("Fold the poll module into the scheduler", HOUR));
    script.push_str(
        "write src/fetch.rs pub async fn fetch(&mut self, remote: &Remote) -> Result<FetchOutcome> {\\n    let started = Instant::now();\\n    let result = self.transport.fetch(remote).await;\\n    if let Err(FetchError::RateLimited { retry_after }) = result {\\n        self.backoff.defer(retry_after);\\n        return Ok(FetchOutcome::Deferred);\\n    }\\n    let result = result?;\\n    self.metrics.record(remote.name(), started.elapsed());\\n    self.backoff.reset();\\n    Ok(FetchOutcome::Updated(result.refs))\\n}\n\
         write src/scheduler.rs fn next_delay(&self) -> Duration {\\n    let base = Duration::from_secs(self.settings.fetch_interval);\\n    self.backoff.delay().max(base)\\n}\n\
         write src/backoff.rs pub struct Backoff { failures: u32 }\n\
         rm src/poll.rs\n\
         write tests/scheduler.rs #[test]\\nfn backs_off() {}\n\
         git add -A\n",
    );
    writeln!(
        script,
        "git commit -q -m \"Back off fetches when the remote is rate limited\" -m \"Retries now wait 2, 4, 8… up to 300 s and reset after a successful fetch. The poll module is folded into the scheduler.\" --date=@{}",
        now - 12 * MINUTE
    )
    .unwrap();
    script.push_str(
        "git remote add origin https://example.invalid/lycoris.git\n\
         git update-ref refs/remotes/origin/main main\n\
         git update-ref refs/remotes/origin/fetch-scheduler HEAD~2\n\
         git config branch.fetch-scheduler.remote origin\n\
         git config branch.fetch-scheduler.merge refs/heads/fetch-scheduler\n",
    );
    TestRepo::script(&script)
}

/// Shows the History screen and returns its view.
pub(super) fn show(
    shell: &mut Shell,
    window: &mut Window,
    cx: &mut Context<'_, Shell>,
) -> Entity<HistoryScreen> {
    shell.navigate(Screen::History, window, cx);
    shell
        .screen_view(Screen::History)
        .and_then(|view| view.downcast::<HistoryScreen>().ok())
        .expect("the history screen")
}

/// History's golden in each theme: the list, its graph and the detail of `HEAD`, seen at a
/// fixed moment.
#[test]
fn history_goldens() {
    if !can_render() {
        return;
    }
    let repo = fixture_at(GOLDEN_NOW);
    for (name, theme) in [
        ("history-dark", ThemeSetting::Dark),
        ("history-light", ThemeSetting::Light),
    ] {
        let (image, colors) = at_golden_now(|| {
            render_app(theme, Some(&repo), |shell, window, cx| {
                show(shell, window, cx);
            })
        });
        save(name, &image);
        super::assert_sheet_corners(name, &image, &colors);
        assert_golden(name, &image);
    }
}

/// The working-copy row above the commits while the tree has changes. Seen at the golden
/// moment, so every run draws the same commits, ids and ages and two captures can be
/// compared.
#[test]
fn history_working_copy_light() {
    if !can_render() {
        return;
    }
    let repo = fixture_at(GOLDEN_NOW);
    repo.write("src/fetch.rs", "pub fn fetch() {}\n");
    repo.write("notes.md", "Retry budget\n");
    let (image, colors) = at_golden_now(|| {
        render_app(ThemeSetting::Light, Some(&repo), |shell, window, cx| {
            show(shell, window, cx);
        })
    });
    let name = "history-working-copy-light";
    save(name, &image);
    // `HEAD` is selected, but its row is no longer the list's first (from y 89): the working
    // copy's row sits above it.
    let (top, _) = assert_band(
        name,
        "selected row",
        &image,
        LIST_COLUMN,
        LIST_ROWS,
        colors.accent_subtle,
        28..=36,
    );
    assert!(
        (110..140).contains(&top),
        "{name}: HEAD's row starts at y {top}, not one row below the top"
    );
}

#[test]
fn history_menu_dark() {
    if !can_render() {
        return;
    }
    let repo = fixture();
    let target: Oid = repo.rev_parse("fetch-scheduler~4").parse().unwrap();
    let (image, colors) = render_app(ThemeSetting::Dark, Some(&repo), move |shell, window, cx| {
        let history = show(shell, window, cx);
        history.update(cx, |history, cx| {
            history.select_commit(target, window, cx);
            history.open_context_menu(point(px(402.), px(305.)), window, cx);
        });
    });
    let name = "history-menu-dark";
    save(name, &image);
    // The commit's row stays selected while the menu has focus (the unfocused selection),
    // and the menu opens at the click, 232 px wide, with "Drop commit" last, in danger.
    let (top, bottom) = assert_band(
        name,
        "selected row",
        &image,
        LIST_COLUMN,
        LIST_ROWS,
        colors.sel_panel,
        28..=36,
    );
    assert!(
        (top..=bottom).contains(&297),
        "{name}: the selected row (y {top}–{bottom}) is not the clicked one"
    );
    assert_color(name, "menu", &image, (628, 450), colors.bg_raised);
    assert_inked(
        name,
        "Drop commit",
        &image,
        410..530,
        // The rewrite entries (amend, move to a new branch, cherry-pick onto) put it at y ≈ 862.
        851..875,
        colors.danger,
        colors.bg_raised,
        30,
    );
}

#[test]
fn history_multi_select_light() {
    if !can_render() {
        return;
    }
    let repo = fixture();
    let head: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let parent: Oid = repo.rev_parse("HEAD~1").parse().unwrap();
    let (image, colors) = render_app(
        ThemeSetting::Light,
        Some(&repo),
        move |shell, window, cx| {
            let history = show(shell, window, cx);
            history.update(cx, |history, cx| {
                history.select_range(head, parent, window, cx);
            });
        },
    );
    let name = "history-multi-select-light";
    save(name, &image);
    // The two commits are selected as one run: a single band two rows tall.
    assert_band(
        name,
        "selected run",
        &image,
        LIST_COLUMN,
        LIST_ROWS,
        colors.accent_subtle,
        56..=72,
    );
}

/// The detail of an older commit whose body runs to dozens of lines, in each theme: the body
/// is clamped to six lines with "Show more" under it, and the files and diff keep the rest
/// of the pane.
#[test]
fn history_long_message() {
    if !can_render() {
        return;
    }
    let repo = fixture_at(GOLDEN_NOW);
    let mut message = String::from(
        "Rework how the scheduler decides when to fetch\n\n\
         Fetches used to run on one timer per repository, so a repository with three remotes \
         fetched all of them at once and a slow remote held up the rest.\n\n",
    );
    for step in 1..=40 {
        writeln!(
            message,
            "- Step {step}: move one more piece of the timer logic behind the per-remote queue."
        )
        .unwrap();
    }
    std::fs::write(repo.path().join(".git/LONG_MESSAGE"), message).unwrap();
    repo.write("src/queue.rs", "pub struct Queue;\n");
    repo.git(&["add", "-A"]);
    repo.git(&[
        "commit",
        "-q",
        "-F",
        ".git/LONG_MESSAGE",
        &format!("--date=@{}", GOLDEN_NOW - 6 * 60),
    ]);
    repo.write(
        "src/queue.rs",
        "pub struct Queue {\n    remotes: Vec<String>,\n}\n",
    );
    repo.git(&["add", "-A"]);
    repo.git(&[
        "commit",
        "-q",
        "-m",
        "Name the queue's remotes",
        &format!("--date=@{}", GOLDEN_NOW - 2 * 60),
    ]);
    let target: Oid = repo.rev_parse("HEAD~1").parse().unwrap();
    for (name, theme) in [
        ("history-long-message-dark", ThemeSetting::Dark),
        ("history-long-message-light", ThemeSetting::Light),
    ] {
        let (image, colors) = at_golden_now(|| {
            render_app(theme, Some(&repo), move |shell, window, cx| {
                let history = show(shell, window, cx);
                history.update(cx, |history, cx| history.select_commit(target, window, cx));
            })
        });
        save(name, &image);
        // Six body lines end near y 195; "Show more" sits under them, and nothing of the
        // seventh line or later is drawn beside it.
        assert_inked(
            name,
            "Show more",
            &image,
            678..745,
            206..224,
            colors.text_secondary,
            colors.bg_panel,
            30,
        );
        assert_eq!(
            count_matching(&image, 760..1280, 198..232, colors.text_secondary),
            0,
            "{name}: body text runs past its six lines"
        );
        // The diff keeps the pane: its added line is drawn high up, under the files header.
        let (top, _) = assert_band(
            name,
            "added line",
            &image,
            1100,
            380..870,
            colors.diff_add_bg,
            18..=22,
        );
        assert!(top < 480, "{name}: the diff starts at y {top}, pushed down");
    }
}

/// A team's repository with two dozen branches open at once, all committed to after `main`:
/// a 40-commit `main` (checked out) that merged four earlier branches, and 24 feature
/// branches forked from it at different points, each two commits ahead.
fn many_branches_at(now: i64) -> TestRepo {
    const HOUR: i64 = 60 * 60;
    let mut stream = String::new();
    let mut marks = 0usize;
    let mut commit = |stream: &mut String, subject: &str, parents: &[usize], at: i64| {
        marks += 1;
        writeln!(stream, "reset refs/heads/_work").unwrap();
        writeln!(stream, "commit refs/heads/_work\nmark :{marks}").unwrap();
        for role in ["author", "committer"] {
            writeln!(stream, "{role} Ann <ann@example.invalid> {at} +0000").unwrap();
        }
        writeln!(stream, "data {}\n{subject}", subject.len()).unwrap();
        for (index, parent) in parents.iter().enumerate() {
            let keyword = if index == 0 { "from" } else { "merge" };
            writeln!(stream, "{keyword} :{parent}").unwrap();
        }
        writeln!(stream).unwrap();
        marks
    };
    let mut main = Vec::new();
    for index in 0..40i64 {
        let at = now - (200 - index * 3) * HOUR;
        let parents: Vec<usize> = main.last().copied().into_iter().collect();
        let mark = if index % 10 == 9 {
            let side = commit(
                &mut stream,
                &format!("Tidy the module behind change {index}"),
                &[main[main.len() - 4]],
                at - HOUR,
            );
            commit(
                &mut stream,
                &format!("Merge branch 'cleanup-{index}'"),
                &[parents[0], side],
                at,
            )
        } else {
            commit(
                &mut stream,
                &format!("Change {index} on the main line"),
                &parents,
                at,
            )
        };
        main.push(mark);
    }
    let mut refs = format!("reset refs/heads/main\nfrom :{}\n\n", main[39]);
    for (index, branch) in (1..=24i64).enumerate() {
        let fork = main[39 - ((index + 1) * 7) % 30];
        let at = now - (60 - branch * 2) * HOUR;
        let first = commit(&mut stream, &format!("Start feature {branch}"), &[fork], at);
        let tip = commit(
            &mut stream,
            &format!("Finish feature {branch}"),
            &[first],
            at + HOUR,
        );
        writeln!(refs, "reset refs/heads/feature-{branch:02}\nfrom :{tip}\n").unwrap();
    }
    stream.push_str(&refs);
    let repo = TestRepo::new();
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    repo.git(&["update-ref", "-d", "refs/heads/_work"]);
    repo.git(&["reset", "-q", "--hard", "main"]);
    repo
}

/// Many lanes, all branches shown, in each theme and at two sizes: the reference
/// window with the list at its default width, and a 2560 × 1440 window with the list at its
/// widest. `HEAD` keeps column 0 although 24 newer branch tips come first, and the 24
/// branch lines all cross `HEAD`'s row: the widest list draws every one of them (closer
/// together than the full pitch), the default list most of them, with the rest a sideways
/// scroll away (`history_extras.rs` scrolls it). It used to draw seven.
#[test]
fn history_many_branches() {
    if !can_render() {
        return;
    }
    let repo = many_branches_at(GOLDEN_NOW);
    let head: Oid = repo.rev_parse("HEAD").parse().unwrap();
    for (size, list, lanes, suffix) in [
        ((WIDTH, HEIGHT), 432u16, 15..=24usize, ""),
        ((2560, 1440), 720, 24..=24, "-wide"),
    ] {
        for (theme, theme_name) in [(ThemeSetting::Dark, "dark"), (ThemeSetting::Light, "light")] {
            let name = format!("history-many-branches{suffix}-{theme_name}");
            let (image, colors) = at_golden_now(|| {
                render_app_sized(theme, Some(&repo), &[], size, move |shell, window, cx| {
                    let history = show(shell, window, cx);
                    history.update(cx, |history, cx| {
                        history.set_list_width(px(f32::from(list)), cx);
                        history.set_scope(Scope::All, cx);
                        history.select_commit(head, window, cx);
                    });
                })
            });
            save(&name, &image);
            check_many_branches(&name, &image, &colors, list, lanes.clone(), size.1);
        }
    }
}

/// The left edge of the graph gutter in the History list.
const GUTTER_LEFT: u16 = 240;
/// The row height (`metrics::HISTORY_ROW_HEIGHT`).
const ROW: u16 = 32;

/// Checks a many-branches render with the list `list` px wide; the window is `height` high
/// and `HEAD` is selected in its bottom row. `lanes` is how many branch lines must be drawn
/// across the top of `HEAD`'s row.
fn check_many_branches(
    name: &str,
    image: &image::RgbaImage,
    colors: &lycoris_theme::Colors,
    list: u16,
    lanes: std::ops::RangeInclusive<usize>,
    height: u16,
) {
    // The bottom row of the list, 50 px above the window's bottom (status bar and inset).
    let head_row = height - 50;
    // HEAD's dot is the first lane's: its outline starts within the first slot.
    let dot_left = (GUTTER_LEFT..GUTTER_LEFT + 14)
        .find(|&x| matches(pixel(image, x, head_row), colors.graph_lane(1)))
        .unwrap_or_else(|| panic!("{name}: HEAD's dot is not in the first lane"));
    let lane_zero = dot_left + 4;
    for y in LIST_ROWS.start..head_row - 18 {
        assert!(
            matches(pixel(image, lane_zero, y), colors.bg_panel),
            "{name}: column 0 is drawn on at y {y}, above HEAD"
        );
    }
    // The lines crossing the top of HEAD's row, left to right within the gutter's share
    // of the list (two fifths): one run of ink per lane. HEAD is selected, so the row's
    // fill is read from its padding left of the gutter, below its rounded corner.
    let top = head_row - ROW / 2 + 6;
    let fill = pixel(image, GUTTER_LEFT - 2, top);
    let room = GUTTER_LEFT + list * 2 / 5;
    let mut runs = 0;
    let mut inked = false;
    for x in GUTTER_LEFT..room {
        let got = pixel(image, x, top);
        let ink = got.0[..3]
            .iter()
            .zip(&fill.0[..3])
            .any(|(got, fill)| got.abs_diff(*fill) > 6);
        if ink && !inked {
            runs += 1;
        }
        inked = ink;
    }
    assert!(
        lanes.contains(&runs),
        "{name}: {runs} lines cross the top of HEAD's row, expected {lanes:?}"
    );
}

/// The shape of a real repository (`LYCORIS_GRAPH_REPO`, for example a team's clone with
/// thousands of remote-tracking branches), copied into a fixture: every commit with its
/// parents, author time and subject, every branch and tag, `HEAD` and its upstream, but no
/// files and no author names. The source is only read (`git log`, `git for-each-ref`).
#[expect(
    clippy::disallowed_methods,
    reason = "the repository to copy is the caller's choice"
)]
fn real_shape() -> Option<TestRepo> {
    let source = std::path::PathBuf::from(std::env::var_os("LYCORIS_GRAPH_REPO")?);
    let read = |args: &[&str]| lycoris_testkit::git_in(&source, args);
    let log = read(&[
        "log",
        "--all",
        "--topo-order",
        "--reverse",
        "--format=%H%x00%P%x00%at%x00%s",
    ]);
    let mut marks = std::collections::HashMap::new();
    let mut stream = String::new();
    for line in log.lines() {
        let mut fields = line.splitn(4, '\0');
        let (oid, parents, time, subject) = (
            fields.next().unwrap(),
            fields.next().unwrap(),
            fields.next().unwrap(),
            fields.next().unwrap_or(""),
        );
        let mark = marks.len() + 1;
        marks.insert(oid.to_owned(), mark);
        writeln!(stream, "reset refs/heads/_work").unwrap();
        writeln!(stream, "commit refs/heads/_work\nmark :{mark}").unwrap();
        for role in ["author", "committer"] {
            writeln!(stream, "{role} Ann <ann@example.invalid> {time} +0000").unwrap();
        }
        writeln!(stream, "data {}\n{subject}", subject.len()).unwrap();
        for (index, parent) in parents.split(' ').filter(|p| !p.is_empty()).enumerate() {
            let keyword = if index == 0 { "from" } else { "merge" };
            writeln!(stream, "{keyword} :{}", marks[parent]).unwrap();
        }
        writeln!(stream).unwrap();
    }
    let refs = read(&[
        "for-each-ref",
        "--format=%(objectname) %(*objectname) %(refname)",
        "refs/heads",
        "refs/remotes",
        "refs/tags",
    ]);
    for line in refs.lines() {
        let mut fields = line.split(' ');
        let (object, peeled, name) = (
            fields.next().unwrap(),
            fields.next().unwrap(),
            fields.next().unwrap(),
        );
        let target = if peeled.is_empty() { object } else { peeled };
        if name.ends_with("/HEAD") {
            continue;
        }
        if let Some(mark) = marks.get(target) {
            writeln!(stream, "reset {name}\nfrom :{mark}\n").unwrap();
        }
    }
    let head = read(&["symbolic-ref", "--short", "HEAD"]);
    let head = head.trim();
    let repo = TestRepo::new();
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    repo.git(&["update-ref", "-d", "refs/heads/_work"]);
    repo.git(&[
        "config",
        "remote.origin.url",
        "https://example.invalid/team.git",
    ]);
    repo.git(&[
        "config",
        "remote.origin.fetch",
        "+refs/heads/*:refs/remotes/origin/*",
    ]);
    repo.git(&["config", &format!("branch.{head}.remote"), "origin"]);
    repo.git(&[
        "config",
        &format!("branch.{head}.merge"),
        &format!("refs/heads/{head}"),
    ]);
    repo.git(&["symbolic-ref", "HEAD", &format!("refs/heads/{head}")]);
    repo.git(&["commit-graph", "write", "--reachable"]);
    repo.git(&["reset", "-q", "--hard"]);
    Some(repo)
}

/// History over the shape of a real team repository ([`real_shape`]) in both themes, at
/// three window sizes, in "All branches" as it opens (remote-only branches left out) and
/// with every remote-only branch shown, for looking at: the gutter must stay calm and
/// clipped lanes must fade at its edge. Only saves the PNGs.
#[test]
#[ignore = "needs LYCORIS_GRAPH_REPO pointing at a large team repository"]
fn history_on_a_real_repository_shape() {
    if !can_render() {
        return;
    }
    let repo = real_shape().expect("LYCORIS_GRAPH_REPO");
    // A commit of the current branch some way down, to look at a busier stretch too.
    let deeper: Oid = repo
        .git(&["rev-list", "--skip=300", "-1", "HEAD"])
        .trim()
        .parse()
        .unwrap();
    for (width, height, list) in [
        (1280, 800, None),
        (1920, 1080, Some(560.)),
        (2560, 1440, Some(720.)),
    ] {
        for (theme, theme_name) in [(ThemeSetting::Dark, "dark"), (ThemeSetting::Light, "light")] {
            for (remote_only, scrolled) in [(false, false), (true, false), (true, true)] {
                let (image, _) = render_app_sized(
                    theme,
                    Some(&repo),
                    &[],
                    (width, height),
                    |shell, window, cx| {
                        let history = show(shell, window, cx);
                        history.update(cx, |history, cx| {
                            if let Some(list) = list {
                                history.set_list_width(px(list), cx);
                            }
                            history.set_scope(Scope::All, cx);
                            if remote_only {
                                history.set_remote_only(true, cx);
                            }
                            if scrolled {
                                history.select_commit(deeper, window, cx);
                            }
                        });
                    },
                );
                let scope = match (remote_only, scrolled) {
                    (false, _) => "all",
                    (true, false) => "all-remotes",
                    (true, true) => "all-remotes-deeper",
                };
                save(&format!("real-shape-{width}-{scope}-{theme_name}"), &image);
            }
        }
    }
}

/// On a github.com repository each row shows its author's picture, loaded through the avatar
/// client: a 16 px picture served for the author's private address fills the row's avatar.
#[test]
fn rows_show_the_authors_picture_on_github_repositories() {
    const PICTURE: [u8; 3] = [0x1f, 0xb8, 0x9a];
    if !can_render() {
        return;
    }
    let repo = TestRepo::script(
        "write a.txt one
         git add -A
         git commit -q -m \"Add the parser\" --author=\"Octo Cat <583231+octocat@users.noreply.github.com>\"
         git remote add origin https://github.com/octo/repo.git",
    );
    let mut png = Vec::new();
    image::RgbImage::from_pixel(16, 16, image::Rgb(PICTURE))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let exchange = serde_json::json!({
        "request": {
            "method": "GET",
            "url": "https://avatars.githubusercontent.com/u/583231?s=16"
        },
        "response": {
            "status": 200,
            "headers": { "content-type": "image/png" },
            "body_bytes": png
        }
    })
    .to_string();
    let committer = serde_json::json!({
        "request": {
            "method": "GET",
            "url": "https://avatars.githubusercontent.com/u/e?email=test%40lycoris.invalid&s=16"
        },
        "response": { "status": 404 }
    })
    .to_string();
    let (image, _) = super::with_images(vec![exchange, committer], || {
        render_app(ThemeSetting::Dark, Some(&repo), |shell, window, cx| {
            show(shell, window, cx);
        })
    });
    save("history-author-picture-dark", &image);
    // The first row's avatar sits after the graph gutter, near the list's left edge.
    let painted = (240..340u32)
        .flat_map(|x| (88..120u32).map(move |y| (x, y)))
        .filter(|&(x, y)| {
            let pixel = image.get_pixel(x, y).0;
            (0..3).all(|channel| pixel[channel].abs_diff(PICTURE[channel]) <= 4)
        })
        .count();
    assert!(
        painted >= 120,
        "the author's picture fills the first row's avatar: {painted} pixels in its colour"
    );
}
