//! The compare view and several commits shown as one change, over
//! the real app. git is the oracle: `rev-list --left-right --count`, `git log A..B`,
//! `git merge-tree --write-tree`, `git diff A...B` and `git diff <oldest>^ <newest>`.

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::compare::{ComparePicker, CompareSheet, CompareWith, MergeIntoCurrent, Tab};
use lycoris_app::history::{HistoryScreen, Show};
use lycoris_app::operations::MergePicker;
use lycoris_git::Oid;

use crate::blame::{dialog, settle};
use crate::support::{TestApp, active_model};

/// `main` two commits past the fork; `feature` two commits past it in other files (it merges
/// cleanly); `clash` one commit past it that changes what `main` changed too; a tag at the
/// fork and a remote-tracking branch.
const FORKED: &str = "write a.txt one\nwrite b.txt one\nwrite shared.txt base\ncommit base
tag v1
branch feature
branch clash
write b.txt main\ncommit main changes b
write shared.txt main\ncommit main changes shared
switch feature
write new.txt new\ncommit feature adds new
write a.txt feature\ncommit feature changes a
switch clash
write shared.txt clash\nwrite other.txt x\ncommit clash changes shared
switch main
git update-ref refs/remotes/origin/feature feature";

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

fn git_lines(app: &TestApp, args: &[&str]) -> Vec<String> {
    lines(&app.repo().git(args))
}

fn oid(app: &TestApp, rev: &str) -> Oid {
    app.repo().rev_parse(rev).parse().unwrap()
}

/// Compares with `name` through the action the Branches screen sends and waits for the read.
fn compare(app: &TestApp, name: &str, cx: &mut VisualTestContext) -> Entity<CompareSheet> {
    cx.dispatch_action(CompareWith {
        name: name.to_owned(),
    });
    settle(cx);
    dialog::<CompareSheet>(app, cx).expect("the comparison is open")
}

/// The ids of the two lists: (behind, ahead).
fn listed(sheet: &Entity<CompareSheet>, cx: &mut VisualTestContext) -> (Vec<String>, Vec<String>) {
    sheet.read_with(cx, |sheet, _| {
        let comparison = sheet.comparison().expect("the comparison was read");
        let ids = |side: &lycoris_git::ComparedSide| -> Vec<String> {
            side.commits
                .iter()
                .map(|commit| commit.oid.to_string())
                .collect()
        };
        (ids(&comparison.behind), ids(&comparison.ahead))
    })
}

fn labels(sheet: &Entity<CompareSheet>, cx: &mut VisualTestContext) -> [String; 3] {
    sheet.read_with(cx, CompareSheet::tab_labels)
}

fn history(app: &TestApp, cx: &mut VisualTestContext) -> Entity<HistoryScreen> {
    cx.dispatch_action(Show);
    cx.run_until_parked();
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::History))
        .expect("the screen was built")
        .downcast::<HistoryScreen>()
        .expect("a history screen")
}

/// The lines `git diff --numstat <args>` adds and removes in all.
fn numstat(app: &TestApp, args: &[&str]) -> (u64, u64) {
    let mut command = vec!["diff", "--numstat", "--find-renames"];
    command.extend_from_slice(args);
    git_lines(app, &command)
        .iter()
        .fold((0, 0), |(added, removed), line| {
            let mut columns = line.split_whitespace();
            let mut next = || columns.next().unwrap().parse::<u64>().unwrap();
            (added + next(), removed + next())
        })
}

#[gpui::test]
fn ctrl_shift_b_asks_what_to_compare_with_and_enter_compares(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FORKED, cx);
    cx.simulate_keystrokes("ctrl-shift-b");
    settle(cx);
    let picker = dialog::<ComparePicker>(&app, cx).expect("Ctrl+Shift+B opens the picker");
    assert!(cx.debug_bounds("compare-picker").is_some());
    let mut shown: Vec<String> = picker.read_with(cx, |picker, _| {
        picker.shown().iter().map(ToString::to_string).collect()
    });
    // Local branches other than the current one, then remote ones, then tags.
    assert_eq!(shown.split_off(2), ["origin/feature", "v1"]);
    shown.sort();
    assert_eq!(shown, ["clash", "feature"]);

    // Typing narrows to the best match; Enter compares with it.
    cx.simulate_input("featur");
    settle(cx);
    assert_eq!(
        picker
            .read_with(cx, |picker, _| picker.selection())
            .as_deref(),
        Some("feature")
    );
    cx.simulate_keystrokes("enter");
    settle(cx);
    let sheet = dialog::<CompareSheet>(&app, cx).expect("the comparison takes the picker's place");
    assert!(cx.debug_bounds("compare").is_some());
    sheet.read_with(cx, |sheet, _| {
        assert_eq!(sheet.current().as_ref(), "main");
        assert_eq!(sheet.other().as_ref(), "feature");
        assert_eq!(sheet.tab(), Tab::Behind);
    });

    // The counts are `git rev-list --left-right --count`, the lists `git log` each way.
    let counts = app
        .repo()
        .git(&["rev-list", "--left-right", "--count", "main...feature"]);
    let mut counts = counts.split_whitespace();
    let (ahead, behind) = (counts.next().unwrap(), counts.next().unwrap());
    assert_eq!((ahead, behind), ("2", "2"));
    assert_eq!(
        labels(&sheet, cx),
        [
            format!("Behind ({behind})"),
            format!("Ahead ({ahead})"),
            "Files".to_owned()
        ]
    );
    let (listed_behind, listed_ahead) = listed(&sheet, cx);
    assert_eq!(
        listed_behind,
        git_lines(
            &app,
            &["log", "--topo-order", "--format=%H", "main..feature"]
        )
    );
    assert_eq!(
        listed_ahead,
        git_lines(
            &app,
            &["log", "--topo-order", "--format=%H", "feature..main"]
        )
    );
    assert!(cx.debug_bounds("compare-row-1").is_some());
    assert!(cx.debug_bounds("compare-row-2").is_none());

    // The newest commit of the list is selected and shown; Down moves, Right changes tab.
    let selected = |cx: &mut VisualTestContext| {
        sheet.read_with(cx, |sheet, _| {
            sheet.selected_commit().map(|oid| oid.to_string())
        })
    };
    assert_eq!(selected(cx), listed_behind.first().cloned());
    cx.simulate_keystrokes("down");
    settle(cx);
    assert_eq!(selected(cx), listed_behind.get(1).cloned());
    cx.simulate_keystrokes("right");
    settle(cx);
    assert_eq!(sheet.read_with(cx, |sheet, _| sheet.tab()), Tab::Ahead);
    assert_eq!(selected(cx), listed_ahead.first().cloned());

    // The merge line is what `git merge-tree --write-tree` finds: no conflict.
    let merged = app
        .repo()
        .git_output(&["merge-tree", "--write-tree", "main", "feature"]);
    assert!(merged.status.success());
    sheet.read_with(cx, |sheet, cx| {
        assert_eq!(sheet.merge_line(cx).as_deref(), Some("Can merge cleanly"));
        assert_eq!(sheet.conflicting_files(), None);
        assert!(sheet.can_merge());
    });

    // Files: `git diff main...feature`, as names and as line counts.
    cx.simulate_keystrokes("right");
    settle(cx);
    assert_eq!(sheet.read_with(cx, |sheet, _| sheet.tab()), Tab::Files);
    let files: Vec<String> = sheet.read_with(cx, |sheet, cx| {
        sheet
            .files(cx)
            .expect("the files were read")
            .iter()
            .map(|file| file.path().to_string())
            .collect()
    });
    assert_eq!(
        files,
        git_lines(&app, &["diff", "--name-only", "main...feature"])
    );
    assert_eq!(files, ["a.txt", "new.txt"]);
    assert_eq!(
        sheet.read_with(cx, CompareSheet::file_lines),
        Some(numstat(&app, &["main...feature"]))
    );

    // Esc leaves the comparison.
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(dialog::<CompareSheet>(&app, cx).is_none());
    assert!(app.shell.read_with(cx, |shell, _| shell.dialog().is_none()));
}

#[gpui::test]
fn a_branch_that_would_conflict_says_in_how_many_files(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FORKED, cx);
    let sheet = compare(&app, "clash", cx);
    // git exits 1 and names the file.
    let merged = app.repo().git_output(&[
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        "main",
        "clash",
    ]);
    assert_eq!(merged.status.code(), Some(1));
    let conflicted: Vec<String> = lines(&String::from_utf8_lossy(&merged.stdout))
        .into_iter()
        .skip(1)
        .collect();
    assert_eq!(conflicted, ["shared.txt"]);
    sheet.read_with(cx, |sheet, cx| {
        assert_eq!(
            sheet.merge_line(cx).as_deref(),
            Some("1 file will conflict")
        );
        assert_eq!(sheet.conflicting_files(), Some(conflicted.clone()));
        assert!(
            sheet.can_merge(),
            "a merge that conflicts can still be started"
        );
    });
    assert!(cx.debug_bounds("compare-merge-line").is_some());
}

#[gpui::test]
fn tags_and_commit_ids_compare_but_only_a_branch_merges(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FORKED, cx);
    // The tag is the fork: nothing behind, so the comparison opens on what is ahead.
    let sheet = compare(&app, "v1", cx);
    assert_eq!(labels(&sheet, cx)[..2], ["Behind (0)", "Ahead (2)"]);
    sheet.read_with(cx, |sheet, cx| {
        assert_eq!(sheet.tab(), Tab::Ahead);
        assert!(!sheet.can_merge());
        assert_eq!(
            sheet.merge_line(cx).as_deref(),
            Some("Already merged; nothing to bring in")
        );
    });

    // An abbreviated commit id is resolved by git.
    let feature = app.repo().rev_parse("feature");
    let sheet = compare(&app, &feature[..9], cx);
    assert_eq!(labels(&sheet, cx)[..2], ["Behind (2)", "Ahead (2)"]);
    assert!(!sheet.read_with(cx, |sheet, _| sheet.can_merge()));
    assert_eq!(
        listed(&sheet, cx).0,
        git_lines(
            &app,
            &["log", "--topo-order", "--format=%H", "main..feature"]
        )
    );

    // The remote-tracking branch is a branch.
    let sheet = compare(&app, "origin/feature", cx);
    assert!(sheet.read_with(cx, |sheet, _| sheet.can_merge()));

    // A name git does not know says so.
    let sheet = compare(&app, "no-such-thing", cx);
    assert_eq!(
        sheet
            .read_with(cx, |sheet, _| sheet.failure().cloned())
            .as_deref(),
        Some("There is no branch, tag or commit named no-such-thing.")
    );
    assert!(cx.debug_bounds("compare-message").is_some());
}

#[gpui::test]
fn enter_shows_the_commit_in_history_and_merge_opens_the_merge_dialog(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FORKED, cx);
    let screen = history(&app, cx);
    let sheet = compare(&app, "feature", cx);
    let newest = oid(&app, "feature");
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.selected_commit()),
        Some(newest)
    );
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(dialog::<CompareSheet>(&app, cx).is_none());
    assert_eq!(
        screen.read_with(cx, HistoryScreen::detail_commit),
        Some(newest),
        "History shows the commit, widened to every branch"
    );

    // "Merge into current" hands the branch to the merge dialog.
    compare(&app, "feature", cx);
    cx.dispatch_action(MergeIntoCurrent);
    settle(cx);
    let merge = dialog::<MergePicker>(&app, cx).expect("the merge dialog took the sheet's place");
    assert_eq!(
        merge.read_with(cx, |merge, _| merge
            .selection()
            .map(|candidate| candidate.name.to_string())),
        Some("feature".to_owned())
    );
}

#[gpui::test]
fn a_comparison_is_read_again_when_a_side_moves(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FORKED, cx);
    let sheet = compare(&app, "feature", cx);
    assert_eq!(labels(&sheet, cx)[..2], ["Behind (2)", "Ahead (2)"]);
    app.repo().run("write c.txt more\ncommit main goes on");
    let model = active_model(cx).unwrap();
    model.update(cx, |model, cx| {
        model.refresh(lycoris_state::RefreshScope::ALL, cx);
    });
    settle(cx);
    assert_eq!(labels(&sheet, cx)[..2], ["Behind (2)", "Ahead (3)"]);
    assert_eq!(
        listed(&sheet, cx).1,
        git_lines(
            &app,
            &["log", "--topo-order", "--format=%H", "feature..main"]
        )
    );
}

/// Another branch at the same commit is checked out, and the compared one goes: no commit
/// moved, but the sheet names what is there now.
#[gpui::test]
fn a_comparison_names_the_branch_checked_out_now(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FORKED, cx);
    let sheet = compare(&app, "feature", cx);
    app.repo().run("branch twin\nswitch twin");
    let refresh = |cx: &mut VisualTestContext| {
        let model = active_model(cx).unwrap();
        model.update(cx, |model, cx| {
            model.refresh(lycoris_state::RefreshScope::ALL, cx);
        });
        settle(cx);
    };
    refresh(cx);
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.current().to_string()),
        "twin"
    );
    assert!(sheet.read_with(cx, |sheet, _| sheet.can_merge()));
    app.repo().git(&["branch", "-D", "feature"]);
    refresh(cx);
    assert!(
        !sheet.read_with(cx, |sheet, _| sheet.can_merge()),
        "a branch that is gone can't be merged"
    );
}

/// A line of five commits, then a merge of a side branch that forked at the third.
const MERGED: &str = "write a.txt 1\ncommit one
write a.txt 2\nwrite b.txt b\ncommit two
write c.txt c\ncommit three
branch side
write a.txt 4\ncommit four
write d.txt d\nrm b.txt\ncommit five
switch side
write s.txt s\ncommit side one
write s.txt t\ncommit side two
switch main
merge side
write e.txt e\ncommit six";

#[gpui::test]
fn several_selected_commits_show_the_diff_of_them_all(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(MERGED, cx);
    let screen = history(&app, cx);
    let merge = oid(&app, "HEAD~1");
    let (three, five) = (oid(&app, "HEAD~1~3"), oid(&app, "HEAD~1~1"));
    assert_eq!(app.repo().rev_parse("HEAD~1^1"), five.to_string());

    // One commit: no combined header.
    screen.update_in(cx, |screen, window, cx| {
        screen.select_commit(five, window, cx);
    });
    settle(cx);
    assert_eq!(screen.read_with(cx, HistoryScreen::combined_header), None);

    // five, four and three are a straight line: `git diff three^ five`.
    screen.update_in(cx, |screen, window, cx| {
        screen.select_range(three, five, window, cx);
    });
    settle(cx);
    assert_eq!(
        screen.read_with(cx, |screen, cx| screen.selected_commits(cx).len()),
        3
    );
    let (added, removed) = numstat(&app, &["HEAD~1~4", "HEAD~1~1"]);
    assert_eq!(
        screen.read_with(cx, HistoryScreen::combined_header),
        Some(format!("3 commits · +{added} \u{2212}{removed}"))
    );
    assert_eq!(
        screen.read_with(cx, HistoryScreen::detail_files),
        Some(git_lines(
            &app,
            &["diff", "--name-only", "HEAD~1~4", "HEAD~1~1"]
        ))
    );
    assert_eq!(screen.read_with(cx, HistoryScreen::combined_extras), None);
    assert!(cx.debug_bounds("combined-diff-header").is_some());
    assert!(cx.debug_bounds("combined-diff-note").is_none());
    // The diff shown is the first file between the two ends.
    let pane = screen.read_with(cx, HistoryScreen::diff_pane);
    let shown = pane.read_with(cx, |pane, _| pane.file().map(|file| file.source.clone()));
    assert_eq!(
        shown,
        Some(lycoris_app::DiffSource::Range {
            from: oid(&app, "HEAD~1~4"),
            to: five,
        })
    );

    // The merge and the row under it are not a straight line: the note shows, with the
    // commits the diff holds besides the two selected.
    let rows = screen.read_with(cx, HistoryScreen::shown_commits);
    let merge_row = rows.iter().position(|row| *row == merge).unwrap();
    let below = rows[merge_row + 1];
    screen.update_in(cx, |screen, window, cx| {
        screen.select_range(below, merge, window, cx);
    });
    settle(cx);
    assert!(cx.debug_bounds("combined-diff-note").is_some());
    let from = format!("{below}^");
    let mut expected: Vec<Oid> = git_lines(
        &app,
        &["rev-list", "--topo-order", &format!("{from}..{merge}")],
    )
    .iter()
    .map(|line| line.parse().unwrap())
    .collect();
    expected.retain(|commit| *commit != merge && *commit != below);
    assert_ne!(expected, Vec::new());
    assert_eq!(
        screen.read_with(cx, HistoryScreen::combined_extras),
        Some(expected)
    );
    let (added, removed) = numstat(&app, &[&from, &merge.to_string()]);
    assert_eq!(
        screen.read_with(cx, HistoryScreen::combined_header),
        Some(format!("2 commits · +{added} \u{2212}{removed}"))
    );

    // Back to one commit: the message is back.
    screen.update_in(cx, |screen, window, cx| {
        screen.select_commit(merge, window, cx);
    });
    settle(cx);
    assert_eq!(screen.read_with(cx, HistoryScreen::combined_header), None);
    assert!(cx.debug_bounds("combined-diff-header").is_none());
}

/// A commit's menu copies its id and shows it in History.
#[gpui::test]
fn a_commits_menu_copies_its_sha_and_shows_it_in_history(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FORKED, cx);
    let screen = history(&app, cx);
    let sheet = compare(&app, "feature", cx);
    let (behind, _) = listed(&sheet, cx);
    let choose = |sheet: &Entity<CompareSheet>, label: &str, cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        settle(cx);
        let row = cx
            .debug_bounds("compare-row-1")
            .expect("the second commit is drawn");
        cx.simulate_mouse_down(
            row.center(),
            gpui::MouseButton::Right,
            gpui::Modifiers::none(),
        );
        cx.simulate_mouse_up(
            row.center(),
            gpui::MouseButton::Right,
            gpui::Modifiers::none(),
        );
        settle(cx);
        for _ in 0..4 {
            let at = sheet.read_with(cx, CompareSheet::row_menu_highlight);
            if at.as_deref() == Some(label) {
                cx.simulate_keystrokes("enter");
                settle(cx);
                return;
            }
            cx.simulate_keystrokes("down");
            settle(cx);
        }
        panic!("the commit's menu has no {label:?}");
    };

    choose(&sheet, "Copy SHA", cx);
    let second: Oid = behind[1].parse().unwrap();
    assert_eq!(
        sheet.read_with(cx, |sheet, _| sheet.selected_commit()),
        Some(second),
        "the right click selected it"
    );
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(behind[1].clone())
    );

    choose(&sheet, "Show in History", cx);
    assert!(
        dialog::<CompareSheet>(&app, cx).is_none(),
        "the sheet closed"
    );
    assert_eq!(
        screen.read_with(cx, HistoryScreen::detail_commit),
        Some(second)
    );
}
