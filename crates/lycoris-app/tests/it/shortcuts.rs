//! The shortcut sheet (Ctrl+/): the keymap grouped by context and searchable, the user's
//! own bindings marked, the `IBus` note for Ctrl+Shift+U, and shortcuts shown where they follow
//! the user's keymap. Keys are pressed, never dispatched.

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::keymap;
use lycoris_app::shortcuts::{IBUS_NOTE, ShortcutRow, ShortcutSheet, group_name};

use crate::operations::dialog;
use crate::support::{Dirs, TestApp, open_shell};

fn sheet(app: &TestApp, cx: &mut VisualTestContext) -> Entity<ShortcutSheet> {
    dialog::<ShortcutSheet>(app, cx).expect("the shortcut sheet is open")
}

/// The sheet's rows for its search, as (context, title, keys, custom).
fn rows(
    sheet: &Entity<ShortcutSheet>,
    cx: &mut VisualTestContext,
) -> Vec<(String, String, Vec<String>, bool)> {
    rows_with(sheet, cx, |row| row.title.to_string())
}

/// The sheet's rows for its search, naming each row with `name`.
fn rows_with(
    sheet: &Entity<ShortcutSheet>,
    cx: &mut VisualTestContext,
    name: impl Fn(&ShortcutRow) -> String,
) -> Vec<(String, String, Vec<String>, bool)> {
    sheet.read_with(cx, |sheet, cx| {
        sheet
            .shown(cx)
            .into_iter()
            .flat_map(|group| {
                let context = group.context.to_string();
                let name = &name;
                group.rows.into_iter().map(move |row| {
                    (
                        context.clone(),
                        name(&row),
                        row.keys
                            .iter()
                            .map(|keys| {
                                keys.iter()
                                    .map(|chord| chord.join("+"))
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .collect(),
                        row.custom,
                    )
                })
            })
            .collect()
    })
}

/// `?` opens the sheet too, as on GitHub, except in a text field, where it is typed.
#[gpui::test]
fn a_question_mark_opens_the_sheet_outside_text_fields(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    cx.simulate_keystrokes("?");
    cx.run_until_parked();
    sheet(&app, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(dialog::<ShortcutSheet>(&app, cx).is_none(), "Esc closes it");

    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    cx.simulate_keystrokes("?");
    cx.run_until_parked();
    assert!(
        dialog::<ShortcutSheet>(&app, cx).is_none(),
        "typed into the palette's field instead"
    );
}

#[gpui::test]
fn ctrl_slash_lists_the_keymap_grouped_and_searchable(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    cx.simulate_keystrokes("ctrl-/");
    cx.run_until_parked();
    let sheet = sheet(&app, cx);
    let all = rows_with(&sheet, cx, |row| row.action.to_string());
    assert_eq!(
        all.first().map(|row| row.0.as_str()),
        Some("Workspace"),
        "the workspace group comes first"
    );
    assert!(
        all.contains(&(
            "Workspace".to_owned(),
            "palette::Toggle".to_owned(),
            vec!["Ctrl+K".to_owned(), "Ctrl+Shift+P".to_owned()],
            false
        )),
        "one row per action, its keys in keymap order: {all:?}"
    );
    assert!(all.contains(&(
        "Palette".to_owned(),
        "palette::SecondaryActions".to_owned(),
        vec!["Tab".to_owned()],
        false
    )));

    // A bound action that is not a command still reads as what it does.
    let titled = rows(&sheet, cx);
    assert!(
        titled
            .iter()
            .any(|row| row.1 == "Show commands" && row.2.contains(&"Ctrl+K".to_owned())),
        "{titled:?}"
    );

    cx.simulate_input("go to anything");
    let found = rows(&sheet, cx);
    assert_eq!(
        found
            .iter()
            .map(|row| (row.1.as_str(), row.2.clone()))
            .collect::<Vec<_>>(),
        [("Go to anything", vec!["Ctrl+P".to_owned()])]
    );

    cx.simulate_keystrokes("escape");
    assert!(dialog::<ShortcutSheet>(&app, cx).is_none());
}

#[gpui::test]
fn user_bindings_are_marked_and_ctrl_shift_u_gets_its_note(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    dirs.write_keymap(
        "[[binding]]\nkeys = \"ctrl-shift-u\"\naction = \"goto::Toggle\"\ncontext = \"Workspace\"\n",
    );
    let (shell, cx) = open_shell(Some(dirs.paths), cx);
    cx.simulate_keystrokes("ctrl-/");
    cx.run_until_parked();
    let sheet = shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| view.downcast::<ShortcutSheet>().ok())
        .expect("the shortcut sheet is open");
    assert!(sheet.read_with(cx, |sheet, _| sheet.shows_ibus_note()));
    assert!(cx.debug_bounds("shortcuts-ibus-note").is_some());
    assert!(IBUS_NOTE.contains("Ctrl+Shift+U"));

    cx.simulate_input("go to anything");
    assert_eq!(
        rows(&sheet, cx),
        [(
            "Workspace".to_owned(),
            "Go to anything".to_owned(),
            vec!["Ctrl+Shift+U".to_owned()],
            true
        )]
    );
}

#[gpui::test]
fn the_shortcuts_shown_follow_the_users_keymap(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    dirs.write_keymap(
        "[[binding]]\nkeys = \"ctrl-alt-p\"\naction = \"goto::Toggle\"\ncontext = \"Workspace\"\n",
    );
    let (shell, cx) = open_shell(Some(dirs.paths), cx);
    let shown = cx.update(|window, cx| {
        keymap::shown_binding(&lycoris_app::goto::Toggle, None, window, cx)
            .map(|binding| keymap::keycap_labels(&binding))
    });
    assert_eq!(shown, Some(vec!["Ctrl".into(), "Alt".into(), "P".into()]));
    cx.simulate_keystrokes("ctrl-p");
    assert!(shell.read_with(cx, |shell, _| shell.palette().is_none()));
    cx.simulate_keystrokes("ctrl-alt-p");
    assert!(shell.read_with(cx, |shell, _| shell.palette().is_some()));
}

/// The keys that work only outside text fields and menus (J and K, the G sequences, R) and a
/// screen's own Ctrl+Shift+G are listed with that screen's other keys, under its plain name;
/// no group is named by a "not while typing" clause.
#[gpui::test]
fn screen_keys_are_listed_under_their_screen(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::new(cx);
    cx.simulate_keystrokes("ctrl-/");
    cx.run_until_parked();
    let sheet = sheet(&app, cx);
    let all = rows_with(&sheet, cx, |row| row.action.to_string());
    let keys_of = |context: &str, action: &str| -> Vec<String> {
        all.iter()
            .find(|row| row.0 == context && row.1 == action)
            .map_or_else(Vec::new, |row| row.2.clone())
    };
    for (context, action, key) in [
        ("Workspace", "screens::PullRequests", "G P"),
        ("Workspace", "browse::Show", "G C"),
        ("InboxList", "menu::SelectNext", "J"),
        ("PullRequestList", "menu::SelectPrevious", "K"),
        ("HistoryList", "history::SelectNext", "J"),
        ("PullRequestDetail", "review::OpenReview", "R"),
        (
            "PullRequestDetail",
            "pull_requests::OpenOnGitHub",
            "Ctrl+Shift+G",
        ),
        (
            "PullRequestList",
            "pull_requests::OpenOnGitHub",
            "Ctrl+Shift+G",
        ),
        ("RunList", "actions::OpenOnGitHub", "Ctrl+Shift+G"),
        ("IssueDetail", "issues::OpenOnGitHub", "Ctrl+Shift+G"),
        ("Code", "browse::OpenOnGitHub", "Ctrl+Shift+G"),
        ("Releases", "releases::OpenOnGitHub", "Ctrl+Shift+G"),
        ("CodeFile", "browse::Find", "Ctrl+F"),
        ("CodeFile", "browse::GoToLine", "Ctrl+G"),
        ("CodeFile", "diff::NextMatch", "F3"),
    ] {
        assert!(
            keys_of(context, action).contains(&key.to_owned()),
            "{key} for {action} under {context}: {:?}",
            keys_of(context, action)
        );
    }
    let contexts: Vec<&str> = all.iter().map(|row| row.0.as_str()).collect();
    assert!(
        contexts.iter().all(|context| !context.contains('!')),
        "{contexts:?}"
    );
    let titled = rows(&sheet, cx);
    assert!(
        titled.contains(&(
            "Code".to_owned(),
            "Open file on GitHub".to_owned(),
            vec!["Ctrl+Shift+G".to_owned()],
            false
        )),
        "{titled:?}"
    );
}

/// A context's group name drops the negated clauses and lists alternatives by name.
#[test]
fn group_names_drop_the_clauses_that_only_keep_a_key_out_of_the_way() {
    let name = |context: &str| -> String {
        gpui::KeyBindingContextPredicate::parse(context).map_or_else(
            |error| format!("unparsed: {error}"),
            |p| group_name(&p).to_string(),
        )
    };
    assert_eq!(name("Workspace"), "Workspace");
    assert_eq!(name("Changes > Diff"), "Changes > Diff");
    assert_eq!(
        name("InboxList && !TextInput && !(InboxList > Menu)"),
        "InboxList"
    );
    assert_eq!(
        name("Workspace && !TextArea && !TextInput && !Menu"),
        "Workspace"
    );
    assert_eq!(
        name("InboxList && !(InboxList > Menu) || IssueList && !(IssueList > Menu) || RunList"),
        "InboxList, IssueList, RunList"
    );
    assert_eq!(name("!TextInput && !Menu"), "!TextInput && !Menu");
}
