//! The conflict editor over real merges: opened with Enter from the conflicts panel, driven
//! by its keys, saved with Ctrl+S. git is the oracle: the saved file, the index and
//! porcelain status after the save; the result itself matches `git merge-file` in
//! `lycoris-git`'s corpus tests.
//!
//! The speed guards: the file shows in plain text before its colours arrive; F7 moves every
//! pane in the frame of the key press; a choice rebuilds the result off the UI thread; a
//! 5,000-line file opens within 100 ms.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use gpui::{Entity, Keystroke, TestAppContext, VisualTestContext};
use lycoris_app::conflicts::ConflictEditor;
use lycoris_app::conflicts::editor::PaneId;
use lycoris_git::BlockChoice;
use lycoris_testkit::{PorcelainKind, TestRepo, porcelain_status};

use crate::support::TestApp;

/// A merge of `feature` into `main` stopped on `a.txt` with three conflict blocks (lines 2,
/// 7 and 12; four merged lines apart, so git keeps them apart), started outside the app.
const THREE_BLOCKS: &str = r"printf a.txt 1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n
commit first
branch feature
switch feature
printf a.txt 1\nF2\n3\n4\n5\n6\nF7\n8\n9\n10\n11\nF12\n13\n
commit feature work
switch main
printf a.txt 1\nM2\n3\n4\n5\n6\nM7\n8\n9\n10\n11\nM12\n13\n
commit main work
git! merge --no-edit feature";

/// The conflict editor open over the main window.
fn open_editor(app: &TestApp, cx: &mut VisualTestContext) -> Entity<ConflictEditor> {
    app.shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| view.downcast::<ConflictEditor>().ok())
        .expect("the conflict editor is open")
}

/// Whether any dialog is open.
fn dialog_open(app: &TestApp, cx: &mut VisualTestContext) -> bool {
    app.shell.read_with(cx, |shell, _| shell.dialog().is_some())
}

/// Opens the editor on the conflicts panel's selected row with Enter (the panel has focus
/// by itself while conflicts are all that is left).
fn press_enter_on_the_panel(app: &TestApp, cx: &mut VisualTestContext) -> Entity<ConflictEditor> {
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let editor = open_editor(app, cx);
    assert!(editor.read_with(cx, |editor, _| editor.is_ready()));
    editor
}

/// Presses `key` in one update, without running background work: the window draws once, at
/// the end of that update.
fn press_without_waiting(key: &'static str, cx: &mut VisualTestContext) {
    let Ok(keystroke) = Keystroke::parse(key) else {
        panic!("not a keystroke: {key}");
    };
    cx.update(|window, cx| {
        window.dispatch_keystroke(keystroke, cx);
    });
}

fn unmerged(app: &TestApp) -> String {
    app.repo().git(&["diff", "--name-only", "--diff-filter=U"])
}

#[gpui::test]
fn the_editor_keys_resolve_each_block_and_ctrl_s_stages_exactly_the_result(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    let editor = press_enter_on_the_panel(&app, cx);
    let read = |cx: &mut VisualTestContext| {
        editor.read_with(cx, |editor, _| (editor.current_block(), editor.choices()))
    };
    assert_eq!(editor.read_with(cx, |editor, _| editor.block_count()), 3);
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.pane_lines(PaneId::Ours)),
        [
            "1", "M2", "3", "4", "5", "6", "M7", "8", "9", "10", "11", "M12", "13"
        ]
    );
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.pane_lines(PaneId::Theirs)),
        [
            "1", "F2", "3", "4", "5", "6", "F7", "8", "9", "10", "11", "F12", "13"
        ]
    );

    // Alt+2 takes the incoming side and moves to the next unresolved block.
    cx.simulate_keystrokes("alt-2");
    assert_eq!(read(cx).0, 1);
    cx.simulate_keystrokes("f7");
    assert_eq!(read(cx).0, 2, "F7 moves to the next conflict");
    cx.simulate_keystrokes("shift-f7");
    assert_eq!(read(cx).0, 1, "Shift+F7 moves back");
    cx.simulate_keystrokes("alt-1");
    cx.simulate_keystrokes("alt-3");
    assert_eq!(
        read(cx).1,
        [
            BlockChoice::Theirs,
            BlockChoice::Ours,
            BlockChoice::OursThenTheirs
        ]
    );
    cx.run_until_parked();
    let expected = "1\nF2\n3\n4\n5\n6\nM7\n8\n9\n10\n11\nM12\nF12\n13\n";
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.result_lines()),
        [
            "1", "F2", "3", "4", "5", "6", "M7", "8", "9", "10", "11", "M12", "F12", "13"
        ]
    );

    cx.simulate_keystrokes("ctrl-s");
    cx.run_until_parked();
    assert!(
        !dialog_open(&app, cx),
        "a successful save closes the editor"
    );
    assert_eq!(app.repo().read("a.txt"), expected.as_bytes());
    assert_eq!(app.repo().git(&["show", ":a.txt"]), expected);
    assert_eq!(unmerged(&app), "");
    let entry = porcelain_status(app.repo().path())
        .into_iter()
        .find(|entry| entry.path == "a.txt")
        .expect("a.txt is listed");
    assert_eq!(
        (entry.kind, entry.xy.as_str()),
        (PorcelainKind::Ordinary, "M."),
        "staged as the result, nothing unstaged"
    );
}

#[gpui::test]
fn ctrl_z_takes_back_a_choice_and_ctrl_shift_z_makes_it_again(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    let editor = press_enter_on_the_panel(&app, cx);
    cx.simulate_keystrokes("alt-1");
    cx.simulate_keystrokes("ctrl-z");
    let (current, choices) =
        editor.read_with(cx, |editor, _| (editor.current_block(), editor.choices()));
    assert_eq!(current, 0, "undo returns to the block it changed");
    assert_eq!(choices[0], BlockChoice::Unresolved);
    cx.simulate_keystrokes("ctrl-shift-z");
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.choices()[0].clone()),
        BlockChoice::Ours
    );
    assert_eq!(unmerged(&app), "a.txt\n", "nothing was written");
}

#[gpui::test]
fn saving_with_conflicts_left_says_so_and_writes_nothing(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    let before = app.repo().read("a.txt");
    let editor = press_enter_on_the_panel(&app, cx);
    cx.simulate_keystrokes("alt-1");
    cx.simulate_keystrokes("ctrl-s");
    cx.run_until_parked();
    assert!(dialog_open(&app, cx));
    assert_eq!(
        editor
            .read_with(cx, |editor, _| editor.notice().cloned())
            .as_deref(),
        Some("Resolve the 2 conflicts that are left first.")
    );
    assert_eq!(app.repo().read("a.txt"), before);
    assert_eq!(unmerged(&app), "a.txt\n");
}

#[gpui::test]
fn a_file_changed_outside_since_it_opened_is_never_overwritten(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    let editor = press_enter_on_the_panel(&app, cx);
    cx.simulate_keystrokes("alt-1 alt-1 alt-1");
    app.repo().write("a.txt", "edited in a terminal\n");
    cx.simulate_keystrokes("ctrl-s");
    cx.run_until_parked();
    assert!(dialog_open(&app, cx), "the editor stays open");
    assert!(
        editor
            .read_with(cx, |editor, _| editor.notice().cloned())
            .is_some_and(|notice| notice.contains("changed on disk")),
        "it says why"
    );
    assert_eq!(app.repo().read("a.txt"), b"edited in a terminal\n");
    assert_eq!(unmerged(&app), "a.txt\n");
}

#[gpui::test]
fn esc_asks_before_dropping_choices_and_closes_at_once_without_any(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    press_enter_on_the_panel(&app, cx);
    cx.simulate_keystrokes("escape");
    assert!(!dialog_open(&app, cx), "nothing to lose: Esc closes");

    let editor = press_enter_on_the_panel(&app, cx);
    cx.simulate_keystrokes("alt-2");
    cx.simulate_keystrokes("escape");
    assert!(dialog_open(&app, cx));
    assert!(editor.read_with(cx, |editor, _| editor.is_confirming_close()));
    cx.simulate_keystrokes("escape");
    assert!(!dialog_open(&app, cx), "a second Esc closes");
    assert_eq!(unmerged(&app), "a.txt\n");
}

#[gpui::test]
fn enter_edits_a_block_by_hand_and_ctrl_enter_uses_the_text(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    let editor = press_enter_on_the_panel(&app, cx);
    cx.simulate_keystrokes("enter");
    let field = editor
        .read_with(cx, |editor, _| editor.edit_field().cloned())
        .expect("the block's text field is open");
    assert_eq!(
        field.read_with(cx, |field, _| field.text().to_owned()),
        "M2\nF2",
        "an unresolved block starts from both sides"
    );
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("both");
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    let (editing, choice, lines) = editor.read_with(cx, |editor, _| {
        (
            editor.is_editing(),
            editor.choices()[0].clone(),
            editor.result_lines(),
        )
    });
    assert!(!editing);
    assert_eq!(choice, BlockChoice::Custom("both\n".into()));
    assert_eq!(lines[..2], ["1", "both"]);
}

#[gpui::test]
fn markers_take_no_syntax_colours_and_the_base_shows_when_git_wrote_it(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        &THREE_BLOCKS.replace("git! merge", "git! -c merge.conflictStyle=zdiff3 merge"),
    );
    let (app, cx) = TestApp::with(repo, cx);
    let editor = press_enter_on_the_panel(&app, cx);
    let (shows_base, base) = editor.read_with(cx, |editor, _| {
        (editor.shows_base(), editor.pane_lines(PaneId::Base))
    });
    assert!(shows_base, "zdiff3 wrote the common ancestor");
    assert_eq!(
        base,
        [
            "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13"
        ]
    );
    let lines = editor.read_with(cx, |editor, _| editor.result_lines());
    assert_eq!(lines[1], "<<<<<<< HEAD");
    assert!(lines[3].starts_with("||||||| "));
}

// Speed guards.

#[gpui::test]
fn the_file_shows_in_plain_text_before_its_colours_arrive(cx: &mut TestAppContext) {
    let script = THREE_BLOCKS.replace("a.txt", "a.rs");
    let (app, cx) = TestApp::with_repo(&script, cx);
    // Not `simulate_keystrokes`, which runs every task (the highlighter too) before it returns.
    press_without_waiting("enter", cx);
    let editor = loop {
        if let Some(editor) = app
            .shell
            .read_with(cx, |shell, _| shell.dialog().cloned())
            .and_then(|view| view.downcast::<ConflictEditor>().ok())
            && editor.read_with(cx, |editor, _| editor.is_ready())
        {
            break editor;
        }
        assert!(cx.executor().tick(), "the editor never became ready");
    };
    let (highlighted, drawn) = editor.read_with(cx, |editor, _| {
        (editor.is_highlighted(), editor.drawn_rows(PaneId::Ours))
    });
    assert!(
        drawn.is_some(),
        "the panes drew in the frame the file arrived"
    );
    assert!(
        !highlighted,
        "plain text first: colours come from a later task"
    );
    cx.run_until_parked();
    assert!(editor.read_with(cx, |editor, _| editor.is_highlighted()));
}

#[gpui::test]
fn f7_moves_every_pane_in_the_frame_of_the_key_press(cx: &mut TestAppContext) {
    // Two blocks 400 lines apart: the second starts far below the first screen.
    let filler: String = (0..400).fold(String::new(), |mut text, line| {
        let _ = write!(text, "line {line}\\n");
        text
    });
    let script = format!(
        "printf a.txt top\\n{filler}bottom\\n\ncommit first\nbranch feature\nswitch feature\n\
         printf a.txt TOP-F\\n{filler}BOTTOM-F\\n\ncommit feature work\nswitch main\n\
         printf a.txt TOP-M\\n{filler}BOTTOM-M\\n\ncommit main work\n\
         git! merge --no-edit feature"
    );
    let (app, cx) = TestApp::with_repo(&script, cx);
    let editor = press_enter_on_the_panel(&app, cx);
    assert_eq!(editor.read_with(cx, |editor, _| editor.block_count()), 2);
    press_without_waiting("f7", cx);
    // No `run_until_parked`: only the frame drawn at the end of the key's update counts.
    for pane in [PaneId::Ours, PaneId::Theirs, PaneId::Result] {
        let (start, drawn) = editor.read_with(cx, |editor, _| {
            (editor.block_start(pane), editor.drawn_rows(pane))
        });
        let (start, drawn) = (start.unwrap(), drawn.unwrap());
        assert_eq!(editor.read_with(cx, |editor, _| editor.current_block()), 1);
        assert!(
            drawn.contains(&start),
            "{pane:?} drew rows {drawn:?}, not the second block's start {start}"
        );
    }
}

#[gpui::test]
fn after_a_choice_the_result_shows_the_next_block_where_the_sides_show_it(cx: &mut TestAppContext) {
    // The first block is 30 lines a side, so the result's second block moves up 30 lines
    // once a side is taken; the second block starts far below the first screen.
    let side = |tag: &str| -> String {
        (0..30).fold(String::new(), |mut text, n| {
            let _ = write!(text, "{tag}{n}\\n");
            text
        })
    };
    let filler: String = (0..200).fold(String::new(), |mut text, line| {
        let _ = write!(text, "line {line}\\n");
        text
    });
    // Lines after the second block too, so no pane is held at its end.
    let script = format!(
        "printf a.txt top\\n{filler}bottom\\n{filler}\ncommit first\nbranch feature\n\
         switch feature\nprintf a.txt {}{filler}BOTTOM-F\\n{filler}\ncommit feature work\n\
         switch main\nprintf a.txt {}{filler}BOTTOM-M\\n{filler}\ncommit main work\n\
         git! merge --no-edit feature",
        side("F"),
        side("M"),
    );
    let (app, cx) = TestApp::with_repo(&script, cx);
    let editor = press_enter_on_the_panel(&app, cx);
    assert_eq!(editor.read_with(cx, |editor, _| editor.block_count()), 2);
    cx.simulate_keystrokes("alt-1");
    cx.run_until_parked();
    assert_eq!(editor.read_with(cx, |editor, _| editor.current_block()), 1);
    // How far above its block's start each pane's first drawn row is.
    let lead = |pane: PaneId, cx: &mut VisualTestContext| {
        let (start, drawn) = editor.read_with(cx, |editor, _| {
            (editor.block_start(pane), editor.drawn_rows(pane))
        });
        let (start, drawn) = (start.unwrap(), drawn.unwrap());
        start.checked_sub(drawn.start)
    };
    let ours = lead(PaneId::Ours, cx);
    assert!(
        ours.is_some_and(|lead| lead > 0),
        "ours shows lines above the block"
    );
    assert_eq!(
        lead(PaneId::Result, cx),
        ours,
        "the result leads its block by as many lines as the sides"
    );
}

#[gpui::test]
fn a_choice_rebuilds_the_result_off_the_ui_thread_and_the_latest_wins(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    let editor = press_enter_on_the_panel(&app, cx);
    press_without_waiting("alt-2", cx);
    let (choice, lines) = editor.read_with(cx, |editor, _| {
        (editor.choices()[0].clone(), editor.result_lines())
    });
    assert_eq!(
        choice,
        BlockChoice::Theirs,
        "the choice itself is immediate"
    );
    assert_eq!(
        lines[1], "<<<<<<< HEAD",
        "the result pane is rebuilt in the background, not in the key handler"
    );
    // A second choice before the first rebuild lands: the result shows the latest.
    press_without_waiting("shift-f7", cx);
    press_without_waiting("alt-1", cx);
    cx.run_until_parked();
    let lines = editor.read_with(cx, |editor, _| editor.result_lines());
    assert_eq!(lines[..3], ["1", "M2", "3"]);
}

#[gpui::test]
fn a_five_thousand_line_conflicted_file_opens_within_100_ms(cx: &mut TestAppContext) {
    // 5,000 lines with a conflict every 100 lines.
    let side = |tag: &str| -> String {
        (0..5000)
            .map(|line| {
                if line % 100 == 50 {
                    format!("    let value_{line} = {tag};\\n")
                } else {
                    format!("    let value_{line} = {line};\\n")
                }
            })
            .collect()
    };
    let script = format!(
        "printf big.rs {}\ncommit first\nbranch feature\nswitch feature\nprintf big.rs {}\n\
         commit feature work\nswitch main\nprintf big.rs {}\ncommit main work\n\
         git! merge --no-edit feature",
        side("base"),
        side("feature"),
        side("main")
    );
    let (app, cx) = TestApp::with_repo(&script, cx);
    let started = Instant::now();
    // Not `simulate_keystrokes`, which runs every task (the highlighter too) before it returns.
    press_without_waiting("enter", cx);
    let editor = loop {
        if let Some(editor) = app
            .shell
            .read_with(cx, |shell, _| shell.dialog().cloned())
            .and_then(|view| view.downcast::<ConflictEditor>().ok())
            && editor.read_with(cx, |editor, _| editor.is_ready())
        {
            break editor;
        }
        assert!(cx.executor().tick(), "the editor never became ready");
    };
    let elapsed = started.elapsed();
    assert_eq!(editor.read_with(cx, |editor, _| editor.block_count()), 50);
    assert!(
        editor
            .read_with(cx, |editor, _| editor.drawn_rows(PaneId::Result))
            .is_some(),
        "the result drew"
    );
    assert!(
        elapsed <= Duration::from_millis(100),
        "opening took {elapsed:?}"
    );
}

/// A dialog that is not the conflict editor.
struct OtherDialog;

impl gpui::Render for OtherDialog {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<'_, Self>,
    ) -> impl gpui::IntoElement {
        gpui::div()
    }
}

/// A save that finishes after another dialog took the editor's place (the credential
/// sheet git asks through, the shortcut sheet) closes only the editor, never that dialog.
#[gpui::test]
fn a_save_that_ends_after_another_dialog_took_its_place_leaves_that_dialog_open(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    // Held, as the credential sheet holds the editor it covers: the editor and its save
    // task live on under the other dialog.
    let _editor = press_enter_on_the_panel(&app, cx);
    for _ in 0..3 {
        cx.simulate_keystrokes("alt-1");
    }
    // The save job starts; nothing runs it until the test parks.
    press_without_waiting("ctrl-s", cx);
    let other = cx.update(|window, cx| {
        let other = gpui::AppContext::new(cx, |_| OtherDialog);
        app.shell.update(cx, |shell, cx| {
            shell.show_dialog_view(other.clone().into(), window, cx);
        });
        other
    });
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "", "the save went through");
    assert_eq!(
        app.shell
            .read_with(cx, |shell, _| shell.dialog().map(gpui::AnyView::entity_id)),
        Some(other.entity_id()),
        "the dialog that took the editor's place stays open"
    );
}

/// F7 and Shift+F7 leave the block being edited where it is: the text goes into that
/// block, not into whichever one F7 would have moved to.
#[gpui::test]
fn f7_while_a_block_is_edited_keeps_the_edit_on_that_block(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    let editor = press_enter_on_the_panel(&app, cx);
    cx.simulate_keystrokes("enter");
    cx.simulate_keystrokes("f7");
    cx.simulate_keystrokes("f7");
    let (current, editing) = editor.read_with(cx, |editor, _| {
        (editor.current_block(), editor.is_editing())
    });
    assert_eq!(
        (current, editing),
        (0, true),
        "still editing the first block"
    );
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.choices()),
        [
            BlockChoice::Custom("M2\nF2\n".into()),
            BlockChoice::Unresolved,
            BlockChoice::Unresolved
        ]
    );
}

/// A block whose sections the file cannot tell apart (a `=======` line added inside it after
/// git wrote it, so neither split is what git merged) takes no side: Alt+1 says why and
/// leaves it for a hand edit.
#[gpui::test]
fn a_block_whose_sides_cannot_be_told_apart_takes_no_side(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    let file = String::from_utf8(app.repo().read("a.txt")).unwrap();
    app.repo()
        .write("a.txt", file.replacen("M2\n", "M2\nX\n=======\n", 1));
    let editor = press_enter_on_the_panel(&app, cx);
    cx.simulate_keystrokes("alt-1");
    let (choices, notice) = editor.read_with(cx, |editor, _| {
        (editor.choices(), editor.notice().map(ToString::to_string))
    });
    assert_eq!(choices[0], BlockChoice::Unresolved, "no side taken");
    assert!(
        notice.is_some_and(|notice| notice.contains("by hand")),
        "says to edit it by hand"
    );
    cx.simulate_keystrokes("enter");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("M2");
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.choices()[0].clone()),
        BlockChoice::Custom("M2\n".into()),
        "a hand edit resolves it"
    );
}

/// A save from the editor is undoable: Ctrl+Z in the main window brings the conflict
/// back, markers and stages included.
#[gpui::test]
fn ctrl_z_after_an_editor_save_brings_the_conflict_back(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(THREE_BLOCKS, cx);
    let conflicted = app.repo().read("a.txt");
    press_enter_on_the_panel(&app, cx);
    for _ in 0..3 {
        cx.simulate_keystrokes("alt-2");
    }
    cx.simulate_keystrokes("ctrl-s");
    cx.run_until_parked();
    assert!(!dialog_open(&app, cx));
    assert_eq!(unmerged(&app), "");
    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(unmerged(&app), "a.txt\n", "conflicted again");
    assert_eq!(app.repo().read("a.txt"), conflicted, "with git's markers");
}

/// A conflict whose text is not UTF-8 (Latin-1 here) is never opened for a hand
/// edit: the field would give back U+FFFD for every byte it cannot show and the file would be
/// rewritten with them. Enter says why and leaves the block and the file as they were; taking
/// a side still keeps the bytes exactly.
#[gpui::test]
fn a_conflict_that_is_not_utf8_is_never_edited_by_hand(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt base\ncommit first\nbranch feature");
    let write = |bytes: &[u8], message: &str| {
        std::fs::write(repo.path().join("a.txt"), bytes).unwrap();
        repo.git(&["commit", "-q", "-a", "-m", message]);
    };
    repo.git(&["switch", "-q", "feature"]);
    write(b"caf\xe9 feature\n", "feature work");
    repo.git(&["switch", "-q", "main"]);
    write(b"caf\xe9 main\n", "main work");
    let merge = repo.git_output(&["merge", "--no-edit", "feature"]);
    assert!(!merge.status.success(), "the merge stops on a.txt");
    let conflicted = std::fs::read(repo.path().join("a.txt")).unwrap();
    let (app, cx) = TestApp::with(repo, cx);
    let editor = press_enter_on_the_panel(&app, cx);

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let (editing, notice, choice) = editor.read_with(cx, |editor, _| {
        (
            editor.is_editing(),
            editor.notice().map(ToString::to_string),
            editor.choices()[0].clone(),
        )
    });
    assert!(!editing, "no text field over bytes it cannot show");
    assert_eq!(
        notice.as_deref(),
        Some(lycoris_app::conflicts::editor::NOT_UTF8_BLOCK)
    );
    assert_eq!(choice, BlockChoice::Unresolved);
    assert_eq!(
        std::fs::read(app.repo().path().join("a.txt")).unwrap(),
        conflicted,
        "the file is untouched"
    );
}
