//! Security behaviour of the app's views.
//!
//! A file or diff whose text holds bidirectional formatting characters (the
//! "Trojan Source" characters, U+202A–U+202E and U+2066–U+2069) can read differently from
//! how a compiler reads it, so the Code screen and the diff pane warn about it above the
//! text, as github.com does. Ordinary text, right-to-left text with its marks included, gets
//! no warning. git is the oracle for what the fixture's files hold.

use bstr::BString;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use lycoris_app::Screen;
use lycoris_app::browse::OpenCode;
use lycoris_app::code::CodeScreen;
use lycoris_app::{DiffFile, DiffPane, DiffSource};

use crate::blame::settle;
use crate::support::{TestApp, active_model};

/// A file whose comment hides code behind a right-to-left override and isolates (the
/// "commenting out" example of the Trojan Source paper), a Persian comment that needs only
/// a zero-width non-joiner and a mark, and a plain file; then the plain file gains a line
/// with an isolate, left unstaged.
const FILES: &str = r"printf trojan.js var\x20isAdmin\x20=\x20false;\n/*\x20\xe2\x80\xae\x20}\x20\xe2\x81\xa6if\x20(isAdmin)\xe2\x81\xa9\x20\xe2\x81\xa6\x20begin\x20admins\x20only\x20*/\n
printf persian.txt \xd9\x86\xd8\xa7\xd9\x85\xe2\x80\x8c\xd9\x87\xd8\xa7\x20\xe2\x80\x8f!\n
printf plain.rs fn\x20main()\x20{}\n
commit files
printf plain.rs fn\x20main()\x20{}\n//\x20\xe2\x81\xa7reordered\xe2\x81\xa9\n";

fn code_screen(app: &TestApp, cx: &mut VisualTestContext) -> Entity<CodeScreen> {
    app.shell
        .read_with(cx, |shell, _| shell.screen_view(Screen::Code))
        .and_then(|view| view.downcast::<CodeScreen>().ok())
        .expect("the Code screen was built")
}

/// Opens `path` at `HEAD` in the Code screen and says whether its viewer warns, checking the
/// warning banner is on screen exactly then.
fn code_warns(app: &TestApp, path: &str, cx: &mut VisualTestContext) -> bool {
    cx.dispatch_action(OpenCode {
        repo_path: app.repo().path().to_owned(),
        rev: Some("HEAD".to_owned()),
        path: BString::from(path),
        line: None,
    });
    settle(cx);
    let screen = code_screen(app, cx);
    let warns = screen.read_with(cx, |screen, cx| screen.viewer().read(cx).warns_of_bidi());
    assert_eq!(
        cx.debug_bounds("code-bidi-warning").is_some(),
        warns,
        "the banner is drawn exactly when the viewer warns ({path})"
    );
    warns
}

/// Shows `file` in a diff pane in the app's window and says whether it warns.
fn diff_warns(file: DiffFile, cx: &mut VisualTestContext) -> bool {
    let model = active_model(cx).expect("a repository is active");
    let pane = cx.update(|window, cx| cx.new(|cx| DiffPane::new(window, cx)));
    pane.update(cx, |pane, cx| pane.show(&model, file, cx));
    cx.run_until_parked();
    pane.read_with(cx, |pane, cx| {
        assert!(pane.diff(cx).is_some(), "the diff was read");
        pane.warns_of_bidi(cx)
    })
}

#[gpui::test]
fn the_code_screen_warns_about_bidirectional_text_and_only_about_it(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FILES, cx);
    let committed = app.repo().git(&["show", "HEAD:trojan.js"]);
    assert!(committed.contains('\u{202E}') && committed.contains('\u{2066}'));

    assert!(
        code_warns(&app, "trojan.js", cx),
        "the override is announced"
    );
    assert!(
        !code_warns(&app, "persian.txt", cx),
        "right-to-left text with its marks is ordinary text"
    );
    assert!(!code_warns(&app, "plain.rs", cx));
    assert!(
        code_warns(&app, "trojan.js", cx),
        "the warning follows the file shown, back and forth"
    );
}

#[gpui::test]
fn the_diff_pane_warns_about_bidirectional_text_in_a_change(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo(FILES, cx);
    let unstaged = app.repo().git(&["diff", "--", "plain.rs"]);
    assert!(
        unstaged.contains("+// \u{2067}reordered\u{2069}"),
        "{unstaged}"
    );

    assert!(diff_warns(
        DiffFile::new(DiffSource::Unstaged, "plain.rs"),
        cx
    ));
    let head = app.repo().rev_parse("HEAD").trim().parse().unwrap();
    assert!(diff_warns(
        DiffFile::new(DiffSource::Commit(head), "trojan.js"),
        cx
    ));
    assert!(!diff_warns(
        DiffFile::new(DiffSource::Commit(head), "persian.txt"),
        cx
    ));
}
