//! Regression tests for dialogs opened over the prompt sheet: the question is never
//! stranded, and the other dialog shows after the answer.

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::Shell;
use lycoris_app::accounts::PromptSheet;
use lycoris_app::branches::CreateBranchDialog;
use lycoris_app::shortcuts::ShortcutSheet;
use lycoris_git::credential::{Prompt, Reply};

use crate::support::{TestApp, app_state};

fn dialog<V: 'static>(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Option<Entity<V>> {
    shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| view.downcast::<V>().ok())
}

fn waiting_prompts(cx: &mut VisualTestContext) -> usize {
    app_state(cx, |state, cx| state.session.read(cx).prompts().len())
}

/// A global key opens another dialog while git waits on the prompt
/// sheet. `Shell::set_dialog` drops the sheet; the prompt stays queued with nobody showing
/// it, so git (and the repository's write queue behind it) waits until the user finds the
/// job in the task centre. After the other dialog closes, the question must be on screen
/// again (or have been answered "no").
#[gpui::test]
fn a_dialog_opened_over_the_prompt_sheet_does_not_strand_the_question(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let access = app_state(cx, |state, cx| state.session.read(cx).git_access());
    let reply = cx.executor().spawn(access.ask(Prompt::Passphrase {
        key: "/home/user/.ssh/id_ed25519".to_owned(),
    }));
    cx.run_until_parked();
    assert!(dialog::<PromptSheet>(&app.shell, cx).is_some());

    // Ctrl+/ is bound in the "Workspace" context, which the dialog layer sits inside.
    cx.simulate_keystrokes("ctrl-/");
    cx.run_until_parked();
    let replaced = dialog::<ShortcutSheet>(&app.shell, cx).is_some();

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let sheet_back = dialog::<PromptSheet>(&app.shell, cx).is_some();
    let answered = waiting_prompts(cx) == 0;
    assert!(
        sheet_back || answered,
        "shortcut sheet replaced the prompt sheet: {replaced}; after closing it the prompt \
         sheet is gone and {} question(s) wait with nothing on screen",
        waiting_prompts(cx)
    );
    if answered {
        assert_eq!(cx.foreground_executor().block_test(reply), Reply::Cancel);
    }
}

/// The fix: the dialog opened over the asking sheet waits behind it, the
/// typed answer still reaches git, and the dialog shows once the question is answered.
#[gpui::test]
fn a_dialog_opened_over_the_prompt_sheet_shows_after_the_answer(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    let access = app_state(cx, |state, cx| state.session.read(cx).git_access());
    let reply = cx.executor().spawn(access.ask(Prompt::Passphrase {
        key: "/home/user/.ssh/id_ed25519".to_owned(),
    }));
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-/");
    cx.run_until_parked();
    assert!(
        dialog::<PromptSheet>(&app.shell, cx).is_some(),
        "the question stays on screen"
    );
    cx.simulate_input("hunter2");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        matches!(cx.foreground_executor().block_test(reply), Reply::Text(_)),
        "the passphrase typed after Ctrl+/ reached git"
    );
    assert!(
        dialog::<ShortcutSheet>(&app.shell, cx).is_some(),
        "the shortcut sheet shows once the question is answered"
    );
}

/// A sheet made after its questions were withdrawn closes nothing else,
/// and Escape closes it, bringing back the dialog it covered.
#[gpui::test]
fn a_sheet_with_nothing_to_ask_closes_on_escape_and_keeps_the_other_dialog(
    cx: &mut TestAppContext,
) {
    let (app, cx) = TestApp::new(cx);
    cx.simulate_keystrokes("ctrl-/");
    cx.run_until_parked();
    let other = dialog::<ShortcutSheet>(&app.shell, cx).expect("the shortcut sheet is open");
    let session = app_state(cx, |state, _| state.session.clone());
    cx.update(|window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            PromptSheet::new(session, Some(other.into()), window, cx)
        });
    });
    cx.run_until_parked();
    assert_eq!(waiting_prompts(cx), 0);

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        dialog::<PromptSheet>(&app.shell, cx).is_none(),
        "Escape closes the empty sheet"
    );
    assert!(
        dialog::<ShortcutSheet>(&app.shell, cx).is_some(),
        "the dialog it covered comes back"
    );
}

/// A branch is made while git asks a question for another repository. The dialog it was made
/// in is done; the question, which git waits for, stays on screen.
#[gpui::test]
fn a_dialog_that_ends_behind_the_question_leaves_the_question(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    cx.simulate_keystrokes("ctrl-shift-n");
    cx.run_until_parked();
    let create = dialog::<CreateBranchDialog>(&app.shell, cx).expect("Create branch is open");
    cx.simulate_input("topic");
    let access = app_state(cx, |state, cx| state.session.read(cx).git_access());
    let reply = cx.executor().spawn(access.ask(Prompt::Passphrase {
        key: "/home/user/.ssh/id_ed25519".to_owned(),
    }));
    create.update_in(cx, CreateBranchDialog::create);
    cx.run_until_parked();
    assert_eq!(app.repo().git(&["branch", "--show-current"]), "topic\n");

    assert_eq!(waiting_prompts(cx), 1);
    assert!(
        dialog::<PromptSheet>(&app.shell, cx).is_some(),
        "the question is still asked"
    );
    cx.simulate_input("hunter2");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(matches!(
        cx.foreground_executor().block_test(reply),
        Reply::Text(_)
    ));
    assert!(
        app.shell.read_with(cx, |shell, _| shell.dialog().is_none()),
        "the dialog that is done does not come back"
    );
}
