//! The command palette: opening, filtering, running, closing, and its shortcuts.

use gpui::{Entity, Focusable as _, SharedString, TestAppContext, VisualTestContext, px};
use lycoris_app::{Shell, SidebarMode, keymap};
use lycoris_theme::ActiveTheme as _;

use crate::support::{Dirs, open_shell};

fn titles(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Vec<SharedString> {
    shell.read_with(cx, |shell, cx| {
        shell
            .palette()
            .map_or_else(Vec::new, |palette| palette.read(cx).titles(cx))
    })
}

fn is_open(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> bool {
    shell.read_with(cx, |shell, _| shell.palette().is_some())
}

#[gpui::test]
fn ctrl_k_opens_the_palette_with_focus_in_its_input(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    cx.simulate_keystrokes("ctrl-k");
    assert!(is_open(&shell, cx));
    let input_focused = cx.update(|window, cx| {
        let palette = shell.read(cx).palette().cloned().unwrap();
        palette.read(cx).focus_handle(cx).is_focused(window)
    });
    assert!(input_focused);
    let palette = cx.debug_bounds("palette").unwrap();
    assert_eq!(palette.size.width, px(640.));
    assert_eq!(palette.origin.y, px(88.));
    assert_eq!(
        cx.debug_bounds("palette-input").unwrap().size.height,
        px(48.)
    );

    // The alias opens it too, and the shortcut closes it again.
    cx.simulate_keystrokes("ctrl-k");
    assert!(!is_open(&shell, cx));
    cx.simulate_keystrokes("ctrl-shift-p");
    assert!(is_open(&shell, cx));
}

#[gpui::test]
fn typing_filters_the_commands(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    cx.simulate_keystrokes("ctrl-k");
    let all = titles(&shell, cx);
    assert!(all.iter().any(|title| title == "Quit Lycoris"), "{all:?}");
    assert_eq!(
        all.iter().take(4).map(AsRef::as_ref).collect::<Vec<&str>>(),
        [
            "Clone repository…",
            "Add local repository…",
            "New repository…",
            "Sign in to GitHub"
        ],
        "with no repository the list leads with adding one, under the menus' names"
    );
    assert!(
        all.iter().any(|title| title == "Toggle sidebar"),
        "available for the focused screen"
    );

    cx.simulate_input("zoom");
    let filtered = titles(&shell, cx);
    assert_eq!(filtered, ["Zoom in", "Zoom out", "Reset zoom"]);

    cx.simulate_input("xq");
    assert_eq!(titles(&shell, cx), Vec::<SharedString>::new());
}

#[gpui::test]
fn enter_runs_the_selected_command_and_restores_focus(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    let before = cx.update(|window, cx| window.focused(cx));
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("zoom in");
    cx.simulate_keystrokes("enter");
    assert!(!is_open(&shell, cx));
    assert_eq!(cx.update(|_, cx| cx.theme().typography.md().size), px(14.));
    assert_eq!(cx.update(|window, cx| window.focused(cx)), before);

    // The command that ran is listed first next time, under "Recent".
    cx.simulate_keystrokes("ctrl-k");
    assert_eq!(
        titles(&shell, cx).first().map(SharedString::as_ref),
        Some("Zoom in")
    );
}

#[gpui::test]
fn arrows_move_the_selection(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("sidebar");
    assert_eq!(titles(&shell, cx), ["Toggle sidebar"]);
    cx.simulate_keystrokes("down up enter");
    assert_eq!(
        shell.read_with(cx, |shell, _| shell.sidebar_mode()),
        SidebarMode::Rail
    );

    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("zoom");
    cx.simulate_keystrokes("down");
    let selected = shell.read_with(cx, |shell, cx| shell.palette().unwrap().read(cx).selected());
    assert_eq!(selected, 1);
    cx.simulate_keystrokes("up up");
    let selected = shell.read_with(cx, |shell, cx| shell.palette().unwrap().read(cx).selected());
    assert_eq!(
        selected, 2,
        "moving up from the first row wraps to the last"
    );
}

#[gpui::test]
fn escape_closes_and_restores_focus(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    let before = cx.update(|window, cx| window.focused(cx));
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("zo");
    cx.simulate_keystrokes("escape");
    assert!(!is_open(&shell, cx));
    assert_eq!(cx.update(|window, cx| window.focused(cx)), before);
    assert_eq!(
        cx.update(|_, cx| cx.theme().typography.md().size),
        px(13.),
        "nothing ran"
    );
}

#[gpui::test]
fn clicking_the_title_bar_trigger_toggles_the_palette(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    let before = cx.update(|window, cx| window.focused(cx));
    let trigger = cx.debug_bounds("palette-trigger").unwrap();
    cx.simulate_click(trigger.center(), gpui::Modifiers::none());
    assert!(is_open(&shell, cx));

    // A second click on the trigger closes it, rather than closing it as a press outside the
    // palette and opening it again on release.
    cx.simulate_click(trigger.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(!is_open(&shell, cx));
    assert_eq!(cx.update(|window, cx| window.focused(cx)), before);
}

#[gpui::test]
fn clicking_outside_closes_the_palette(cx: &mut TestAppContext) {
    let (shell, cx) = open_shell(None, cx);
    cx.simulate_keystrokes("ctrl-k");
    let sheet = cx.debug_bounds("sheet").unwrap();
    cx.simulate_click(
        sheet.bottom_right() - gpui::point(px(40.), px(40.)),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(!is_open(&shell, cx));
}

#[gpui::test]
fn user_rebinding_of_the_palette_takes_effect_after_reload(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let (shell, cx) = open_shell(Some(dirs.paths.clone()), cx);
    let shown = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            keymap::shown_binding(&lycoris_app::TogglePalette, None, window, cx)
                .map(|binding| keymap::keycap_labels(&binding))
        })
    };
    assert_eq!(shown(cx), Some(vec!["Ctrl".into(), "K".into()]));

    dirs.write_keymap(
        "[[binding]]\nkeys = \"ctrl-shift-space\"\naction = \"palette::Toggle\"\ncontext = \"Workspace\"\n",
    );
    cx.update(|_, cx| keymap::reload_user_keymap(cx));
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-k");
    assert!(!is_open(&shell, cx), "the default binding was replaced");
    cx.simulate_keystrokes("ctrl-shift-space");
    assert!(is_open(&shell, cx));
    cx.simulate_keystrokes("escape");
    assert_eq!(
        shown(cx),
        Some(vec!["Ctrl".into(), "Shift".into(), "Space".into()])
    );
}

/// Actions that are deliberately not palette commands, and why. Every other action of an app
/// namespace must be one (one action registry behind palette, menus and keymap).
const NOT_IN_THE_PALETTE: &[(&str, &str)] = &[
    (
        "browse::OpenCode",
        "code-only: carries a repository, a revision, a path and a line; links and other screens send it",
    ),
    (
        "history::ShowCommit",
        "code-only: carries a commit id; go to anything runs it",
    ),
    (
        "compare::CompareWith",
        "code-only: carries a name; \"Compare with…\" asks for it",
    ),
    (
        "palette::GoToLine",
        "code-only: carries a line; `:42` in the palette runs it",
    ),
    (
        "custom_commands::RunCustomCommand",
        "one command per `[[commands]]` entry of the user's settings",
    ),
    ("palette::Toggle", "opens the palette itself"),
    (
        "palette::SecondaryActions",
        "list-local: Tab inside the palette",
    ),
    (
        "branches::CreateBranch",
        "code-only: carries a start commit",
    ),
    (
        "pull_requests::OpenPullRequest",
        "code-only: carries a repository and a number",
    ),
    (
        "pull_requests::OpenPullCommit",
        "code-only: carries a repository, a number and a commit",
    ),
    (
        "actions::OpenRun",
        "code-only: carries a repository, a run and a job",
    ),
    (
        "issues::OpenIssue",
        "code-only: carries a repository and a number",
    ),
    // A tagged commit's menu in History.
    (
        "tags::CopyTagName",
        "code-only: carries a tag name; a tagged commit's menu in History sends it",
    ),
    (
        "tags::DeleteTag",
        "code-only: carries a tag name; a tagged commit's menu in History sends it",
    ),
];

/// List-local actions, by namespace: keys that move a focused list's selection or act on
/// its rows, meaningful only inside that list or editor (their keys work there).
const LIST_LOCAL: &[(&str, &[&str], &str)] = &[
    (
        "branch_switcher",
        &["Checkout", "NextTab", "CheckoutPullRequest"],
        "the branch switcher's list and tabs",
    ),
    (
        "changes",
        &[
            "ToggleStage",
            "FocusDiff",
            "SelectAll",
            "ExtendNext",
            "ExtendPrevious",
            "Discard",
            "RecallMessage",
        ],
        "the file list's selection, its diff and the empty summary",
    ),
    (
        "split_commit",
        &["ToggleSplitFile", "PreviewSplitFile", "BackToFiles"],
        "the split editor's file list and diff",
    ),
    (
        "history",
        &[
            "SelectNext",
            "SelectPrevious",
            "ExtendNext",
            "ExtendPrevious",
            "OpenFiles",
            "Back",
        ],
        "moving in the commit list and between it and the commit's files",
    ),
    (
        "inbox",
        &["ToggleSelect", "ExtendNext", "ExtendPrevious"],
        "picking notifications for a bulk action in the Inbox list",
    ),
    (
        "rebase_editor",
        &[
            "Pick", "Reword", "Edit", "Squash", "Fixup", "Drop", "MoveUp", "MoveDown", "Start",
            "Cancel",
        ],
        "the history editor's rows and its own Start and Cancel",
    ),
    (
        "pull_requests",
        &[
            "ShowConversation",
            "ShowCommits",
            "EditTitle",
            "Back",
            "AcceptCompletion",
            "NextTab",
            "PreviousTab",
        ],
        "the pull request detail's tabs, its title and the way back to the list; the list's \
         filter completions and its tabs",
    ),
    (
        "conversation",
        &[
            "Submit",
            "NextCompletion",
            "PreviousCompletion",
            "AcceptCompletion",
            "DismissCompletion",
        ],
        "the comment composer and its @/# completion list",
    ),
    (
        "log_view",
        &["Find", "NextError"],
        "the focused log viewer's find field and its jump to the next error",
    ),
    (
        "issues",
        &["AcceptCompletion", "SubmitIssue", "Back", "EditTitle"],
        "the issue list's filter completions, the new-issue sheet's Ctrl+Enter, the way \
         back from an issue or the sheet to the list and F2 on an issue's title",
    ),
    (
        "drag",
        &["Cancel"],
        "Esc while rows are dragged over a list",
    ),
    (
        "repositories",
        &["MoveRepositoryUp", "MoveRepositoryDown"],
        "Alt+Up and Alt+Down on the repository switcher's highlighted row",
    ),
    (
        "conversation",
        &[
            "Bold",
            "Italic",
            "InsertLink",
            "Code",
            "ContinueList",
            "IndentListItem",
            "OutdentListItem",
            "InsertSavedReply",
        ],
        "the composer's Markdown writing aids: Ctrl+B, Ctrl+I, Ctrl+K, Ctrl+E, and Enter, Tab \
         and Shift+Tab in a list item; Ctrl+. for its saved replies",
    ),
    (
        "conversation",
        &["FindNext", "FindPrevious", "CloseFind"],
        "the find bar of a conversation: Enter or F3, Shift+Enter or Shift+F3, and Esc",
    ),
    (
        "search",
        &["Confirm", "AcceptCompletion"],
        "the Search screen's field: Enter opens the highlighted result and Tab takes the \
         highlighted completion",
    ),
    (
        "file_history",
        &[
            "SelectNext",
            "SelectPrevious",
            "SelectFirst",
            "SelectLast",
            "PickNext",
            "PickPrevious",
        ],
        "moving in the file history's commit list and in the file picker's matches",
    ),
    (
        "compare",
        &[
            "SelectNext",
            "SelectPrevious",
            "SelectFirst",
            "SelectLast",
            "NextTab",
            "PreviousTab",
        ],
        "moving in a comparison's commit lists and between its tabs",
    ),
    (
        "browse",
        &[
            "SelectNext",
            "SelectPrevious",
            "Expand",
            "Collapse",
            "Open",
            "Back",
            "CopyPermalink",
            "OpenInEditor",
            "Blame",
            "FileHistory",
            "TogglePreview",
            "NextResult",
            "PreviousResult",
            "ToggleRegex",
            "ToggleCase",
        ],
        "moving in the Code screen's tree, pickers and search results, and the buttons of its open file",
    ),
];

/// Every action [`NOT_IN_THE_PALETTE`] and [`LIST_LOCAL`] name.
fn documented_actions() -> Vec<String> {
    NOT_IN_THE_PALETTE
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .chain(LIST_LOCAL.iter().flat_map(|(namespace, actions, _)| {
            actions
                .iter()
                .map(move |action| format!("{namespace}::{action}"))
        }))
        .collect()
}

/// Namespaces of the UI components' list-local actions (moving in a menu, editing text,
/// confirming a dialog) and GPUI's own.
const COMPONENT_NAMESPACES: &[&str] = &["menu", "text_input", "dialog", "diff", "zed"];

#[gpui::test]
fn every_app_action_is_a_command_or_documented(cx: &mut TestAppContext) {
    let (_shell, cx) = open_shell(None, cx);
    let (names, commands) = cx.update(|_, cx| {
        let names: Vec<&'static str> = cx.all_action_names().to_vec();
        let commands: Vec<String> = cx
            .try_global::<lycoris_app::CommandRegistry>()
            .expect("init installs the command registry")
            .commands()
            .iter()
            .map(|command| command.action.name().to_owned())
            .collect();
        (names, commands)
    });
    let documented_actions = documented_actions();
    let documented = |name: &str| documented_actions.iter().any(|listed| listed == name);
    let missing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| {
            let namespace = name.split("::").next().unwrap_or_default();
            !COMPONENT_NAMESPACES.contains(&namespace)
        })
        .filter(|name| !commands.iter().any(|command| command == name))
        .filter(|name| !documented(name))
        .collect();
    assert_eq!(
        missing,
        Vec::<&str>::new(),
        "neither a command nor documented"
    );

    // The list stays true: each entry is a registered action that is not a command.
    for name in &documented_actions {
        assert!(names.contains(&name.as_str()), "{name} is not an action");
        assert!(
            !commands.iter().any(|command| command == name),
            "{name} is a command"
        );
    }
}

#[gpui::test]
fn an_unavailable_command_shows_only_when_its_title_is_typed(cx: &mut TestAppContext) {
    // Without a state directory there is no log folder, so "Show logs" can't run.
    let (shell, cx) = open_shell(None, cx);
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("show lo");
    assert!(!titles(&shell, cx).iter().any(|title| title == "Show logs"));

    cx.simulate_input("gs");
    assert_eq!(titles(&shell, cx), ["Show logs"]);
    let reasons = shell.read_with(cx, |shell, cx| {
        shell.palette().unwrap().read(cx).disabled_reasons()
    });
    assert_eq!(
        reasons,
        [Some("Lycoris has no log folder in this session".into())]
    );
    // Enter on a disabled row runs nothing and keeps the palette open.
    cx.simulate_keystrokes("enter");
    assert!(is_open(&shell, cx));
}

#[gpui::test]
fn prefixes_limit_the_search(cx: &mut TestAppContext) {
    let (app, cx) = crate::support::TestApp::with_repo(
        "write a.txt one\ncommit first\nbranch feature\ntag v1",
        cx,
    );
    let groups = |cx: &mut VisualTestContext| {
        app.shell
            .read_with(cx, |shell, cx| shell.palette().unwrap().read(cx).groups())
    };
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("@");
    assert_eq!(titles(&app.shell, cx), ["main", "feature"]);
    assert_eq!(groups(cx), ["Branches"]);

    cx.simulate_keystrokes("ctrl-a backspace");
    cx.simulate_input(":12");
    assert_eq!(titles(&app.shell, cx), ["Go to line 12"]);
    let reasons = app.shell.read_with(cx, |shell, cx| {
        shell.palette().unwrap().read(cx).disabled_reasons()
    });
    assert_eq!(reasons, [Some("Focus a diff to go to a line".into())]);

    cx.simulate_keystrokes("ctrl-a backspace");
    cx.simulate_input("#");
    assert_eq!(
        titles(&app.shell, cx),
        Vec::<SharedString>::new(),
        "no pull requests cached"
    );

    // In go to anything, `>` lists commands.
    cx.simulate_keystrokes("escape ctrl-p");
    cx.simulate_input(">zoom in");
    assert_eq!(
        titles(&app.shell, cx).first().map(SharedString::as_ref),
        Some("Zoom in")
    );
}

#[gpui::test]
fn tab_lists_a_branchs_secondary_actions(cx: &mut TestAppContext) {
    let (app, cx) =
        crate::support::TestApp::with_repo("write a.txt one\ncommit first\nbranch feature", cx);
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("@feature");
    cx.simulate_keystrokes("tab");
    assert_eq!(
        titles(&app.shell, cx),
        [
            "Switch to branch",
            "Merge into current branch",
            "Rebase current branch onto it",
            "Delete branch…",
            "Copy branch name",
        ]
    );
    // The checked-out branch offers a pull request instead of switching to itself.
    cx.simulate_keystrokes("escape ctrl-a backspace");
    cx.simulate_input("@main");
    cx.simulate_keystrokes("tab");
    assert_eq!(
        titles(&app.shell, cx),
        ["Create pull request…", "Copy branch name"]
    );

    // Running one: copy the name.
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(!is_open(&app.shell, cx));
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("main")
    );
}
