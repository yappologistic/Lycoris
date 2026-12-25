//! The user's arrangement in the app: pinning, the manual order (Alt+↑/↓ and drag) and
//! aliases in the repository switcher, all read from memory when the
//! switcher opens and kept across a restart (a fresh app over the same data directory).

use gpui::{
    Entity, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, px,
};
use lycoris_app::repositories::{AliasDialog, SwitcherPopover, main_switcher};
use lycoris_app::{AppState, Shell};
use lycoris_store::Paths;
use lycoris_testkit::TestRepo;

use crate::support::{Dirs, test_services};

/// Opens an app over `paths` with git configured by `home`. On the first run (`repos` not
/// empty) the repositories are listed first, the last one opened (so it is active and first).
fn open_app<'a>(
    paths: &Paths,
    repos: &[&TestRepo],
    home: &std::path::Path,
    cx: &'a mut TestAppContext,
) -> (Entity<Shell>, &'a mut VisualTestContext) {
    let paths = paths.clone();
    cx.update(|cx| {
        let services = test_services(Some(paths), Some(home), cx);
        for repo in repos {
            services
                .data
                .add_repo(repo.path(), chrono::Utc::now())
                .unwrap();
        }
        if let Some(last) = repos.last() {
            let listed = services.data.repos().unwrap();
            let id = listed
                .iter()
                .find(|entry| entry.path == last.path())
                .unwrap()
                .id;
            services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        }
        lycoris_app::init(services, cx);
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    (shell, cx)
}

/// The open dialog, if it is a `V`.
fn dialog<V: 'static>(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Option<Entity<V>> {
    shell
        .read_with(cx, |shell, _| shell.dialog().cloned())
        .and_then(|view| view.downcast::<V>().ok())
}

fn folder(repo: &TestRepo) -> String {
    repo.path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// Opens the switcher (Ctrl+T) and returns its popover.
fn open_switcher(cx: &mut VisualTestContext) -> Entity<SwitcherPopover> {
    cx.simulate_keystrokes("ctrl-t");
    cx.run_until_parked();
    cx.update(|_, cx| main_switcher(cx))
        .and_then(|switcher| switcher.read_with(cx, |switcher, _| switcher.popover().cloned()))
        .expect("Ctrl+T opens the switcher")
}

fn listed(popover: &Entity<SwitcherPopover>, cx: &mut VisualTestContext) -> Vec<String> {
    popover.read_with(cx, |popover, _| popover.listed())
}

/// Right-clicks line `line` of the switcher and picks `label` in its menu from the keyboard.
fn menu_choose(
    popover: &Entity<SwitcherPopover>,
    line: usize,
    label: &str,
    cx: &mut VisualTestContext,
) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let selector: &'static str = Box::leak(format!("switcher-line-{line}").into_boxed_str());
    let bounds = cx.debug_bounds(selector).expect("the line is drawn");
    cx.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    for _ in 0..12 {
        let highlighted = popover.read_with(cx, |popover, cx| {
            popover
                .context_menu()
                .and_then(|menu| menu.read(cx).highlighted_label())
        });
        if highlighted.as_deref() == Some(label) {
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            return;
        }
        cx.simulate_keystrokes("down");
    }
    panic!("the menu has no `{label}`");
}

/// The top of line `line` of the switcher's list: compact headers are 24 px, rows 28 px.
fn line_point(
    lines: &[bool],
    line: usize,
    fraction: f32,
    cx: &mut VisualTestContext,
) -> Point<Pixels> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let list = cx
        .debug_bounds("repository-switcher-list")
        .expect("the list is drawn");
    let height = |header: bool| if header { 24. } else { 28. };
    let top: f32 = lines[..line].iter().map(|&header| height(header)).sum();
    point(
        list.center().x,
        list.top() + px(top + height(lines[line]) * fraction),
    )
}

#[gpui::test]
fn pins_order_and_aliases_arrange_the_switcher_and_survive_a_restart(
    cx_a: &mut TestAppContext,
    cx_b: &mut TestAppContext,
) {
    let [a, b, c] = [(); 3].map(|()| TestRepo::script("write a.txt one\ncommit first"));
    let home = a.home().to_owned();
    // Kept for the whole test: both apps use its data directory.
    let dirs = Dirs::new();
    let (shell, cx) = open_app(&dirs.paths, &[&a, &b, &c], &home, cx_a);
    let (a_name, b_name, c_name) = (folder(&a), folder(&b), folder(&c));

    let popover = open_switcher(cx);
    assert_eq!(
        listed(&popover, cx),
        ["# Local", &c_name, &a_name, &b_name],
        "the opened one first, then as added"
    );

    // Pin b from its menu: a group on top.
    menu_choose(&popover, 3, "Pin to top", cx);
    assert_eq!(
        listed(&popover, cx),
        ["# Pinned", &b_name, "# Local", &c_name, &a_name]
    );

    // Alt+Up moves a above c, within its group.
    cx.simulate_keystrokes("down down");
    assert_eq!(
        popover.read_with(cx, |popover, _| popover
            .highlighted()
            .map(|row| row.path.clone())),
        Some(a.path().to_owned())
    );
    cx.simulate_keystrokes("alt-up");
    cx.run_until_parked();
    assert_eq!(
        listed(&popover, cx),
        ["# Pinned", &b_name, "# Local", &a_name, &c_name]
    );
    // It stops at the top of its group (the pinned group is another).
    cx.simulate_keystrokes("alt-up");
    cx.run_until_parked();
    assert_eq!(
        listed(&popover, cx),
        ["# Pinned", &b_name, "# Local", &a_name, &c_name]
    );

    // A drag of c above a puts it back.
    let lines = [true, false, true, false, false];
    let from = line_point(&lines, 4, 0.5, cx);
    let to = line_point(&lines, 3, 0.2, cx);
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from - point(px(0.), px(6.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("drag-drop-line").is_some(),
        "the drop line shows"
    );
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        listed(&popover, cx),
        ["# Pinned", &b_name, "# Local", &c_name, &a_name]
    );

    // An alias for c from its menu.
    menu_choose(&popover, 3, "Set alias…", cx);
    let alias = dialog::<AliasDialog>(&shell, cx).expect("Set alias… opens its dialog");
    cx.simulate_input("  web app  ");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        dialog::<AliasDialog>(&shell, cx).is_none(),
        "saved and closed"
    );
    drop(alias);
    let popover = open_switcher(cx);
    assert_eq!(
        listed(&popover, cx),
        ["# Pinned", &b_name, "# Local", "web app", &a_name]
    );
    let title = cx.update(|_, cx| {
        let workspace = AppState::global(cx).workspace.read(cx);
        workspace
            .active(cx)
            .map(|model| workspace.display_name(model.read(cx)))
    });
    assert_eq!(title.as_deref(), Some("web app"), "the title bar's name");
    // The filter matches the alias and still the folder name.
    cx.simulate_input("web");
    cx.run_until_parked();
    assert_eq!(listed(&popover, cx), ["# Local", "web app"]);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // A fresh app over the same data directory: the switcher shows it all in its first
    // frame, from memory.
    let (_shell_b, cx) = open_app(&dirs.paths, &[], &home, cx_b);
    let popover = cx.update(|window, cx| {
        let switcher = main_switcher(cx).expect("the switcher is installed");
        switcher.update(cx, |switcher, cx| switcher.toggle(window, cx));
        switcher.read(cx).popover().cloned()
    });
    let popover = popover.expect("the popover opened");
    assert_eq!(
        listed(&popover, cx),
        ["# Pinned", &b_name, "# Local", "web app", &a_name]
    );
}

/// The Branches screen, shown.
fn branches_screen(
    shell: &Entity<Shell>,
    cx: &mut VisualTestContext,
) -> Entity<lycoris_app::branches::BranchesScreen> {
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.navigate(lycoris_app::Screen::Branches, window, cx);
        });
    });
    cx.run_until_parked();
    shell
        .read_with(cx, |shell, _| {
            shell.screen_view(lycoris_app::Screen::Branches)
        })
        .and_then(|view| view.downcast().ok())
        .expect("the Branches screen")
}

fn outline(
    screen: &Entity<lycoris_app::branches::BranchesScreen>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    screen.read_with(cx, |screen, _| screen.outline())
}

/// A pinned branch leads the list in a Pinned section, the order by date puts the
/// newest commit first, a rename takes the pin along, and all of it survives a restart.
#[gpui::test]
fn branch_pins_and_order_change_the_list_and_survive_a_restart(
    cx_a: &mut TestAppContext,
    cx_b: &mut TestAppContext,
) {
    // alpha at the first commit (older), zeta at the second (newer), main checked out.
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\nbranch alpha\nwrite b.txt two\ncommit second\nbranch zeta\nbranch mid",
    );
    let home = repo.home().to_owned();
    let dirs = Dirs::new();
    let (shell, cx) = open_app(&dirs.paths, &[&repo], &home, cx_a);
    let screen = branches_screen(&shell, cx);
    assert_eq!(
        outline(&screen, cx),
        ["# Current", "main", "# Local", "alpha", "mid", "zeta"]
    );

    let id = cx.update(|_, cx| {
        let workspace = AppState::global(cx).workspace.read(cx);
        workspace.active(cx).map(|model| model.read(cx).id).unwrap()
    });
    let workspace = cx.update(|_, cx| AppState::global(cx).workspace.clone());
    cx.update(|_, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace
                .set_branch_pinned(id, "refs/heads/zeta", true, cx)
                .detach();
            workspace
                .set_branch_sort(id, lycoris_state::BranchSort::Date, cx)
                .detach();
        });
    });
    cx.run_until_parked();
    assert_eq!(
        outline(&screen, cx),
        [
            "# Current",
            "main",
            "# Pinned",
            "zeta",
            "# Local",
            "mid",
            "alpha"
        ],
        "pinned first; the rest newest commit first (mid is at the newer commit)"
    );

    // Renaming the pinned branch in the app keeps the pin.
    let model = cx.update(|_, cx| AppState::global(cx).workspace.read(cx).active(cx).cloned());
    let model = model.expect("an active repository");
    let rename = cx.update(|window, cx| {
        Shell::open_dialog(window, cx, |window, cx| {
            lycoris_app::branches::RenameBranchDialog::new(model, "zeta".to_owned(), window, cx)
        })
        .expect("the shell is open")
    });
    cx.run_until_parked();
    let field = rename.read_with(cx, |dialog, _| dialog.name_field().clone());
    field.update(cx, |field, cx| field.set_text("omega", cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        repo.git(&["branch", "--format=%(refname:short)"])
            .lines()
            .collect::<Vec<_>>(),
        ["alpha", "main", "mid", "omega"]
    );
    assert_eq!(
        outline(&screen, cx)[2..4],
        ["# Pinned", "omega"],
        "the pin follows the rename"
    );

    // A fresh app over the same data directory.
    let (shell_b, cx) = open_app(&dirs.paths, &[], &home, cx_b);
    let screen = branches_screen(&shell_b, cx);
    assert_eq!(
        outline(&screen, cx),
        [
            "# Current",
            "main",
            "# Pinned",
            "omega",
            "# Local",
            "mid",
            "alpha"
        ]
    );
}

/// A row's menu copies the name the row shows and, for a GitHub repository, the URL that
/// clones it.
#[gpui::test]
fn a_rows_menu_copies_its_name_and_clone_url(cx: &mut TestAppContext) {
    let hosted = TestRepo::script(
        "write a.txt one\ncommit first\ngit remote add origin https://github.com/ada/widgets.git",
    );
    let local = TestRepo::script("write a.txt one\ncommit first");
    let home = local.home().to_owned();
    let dirs = Dirs::new();
    let (_shell, cx) = open_app(&dirs.paths, &[&hosted, &local], &home, cx);
    let hosted_name = folder(&hosted);
    let clipboard =
        |cx: &mut VisualTestContext| cx.read_from_clipboard().and_then(|item| item.text());

    let popover = open_switcher(cx);
    let lines = listed(&popover, cx);
    let line = lines
        .iter()
        .position(|line| *line == hosted_name)
        .expect("the hosted repository is listed");
    menu_choose(&popover, line, "Copy clone URL", cx);
    assert_eq!(
        clipboard(cx).as_deref(),
        Some("https://github.com/ada/widgets.git")
    );

    menu_choose(&popover, line, "Copy name", cx);
    assert_eq!(clipboard(cx), Some(hosted_name));
}

/// Clicks the element drawn with debug selector `selector`, after a fresh frame.
fn click_drawn(selector: &'static str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// "Move to trash…" asks first and Cancel keeps everything. Confirmed, the folder
/// moves into the trash next to the data directory, with the record a file manager restores
/// it from, and leaves the list.
#[gpui::test]
fn moving_a_repository_to_the_trash_asks_then_moves_its_folder(cx: &mut TestAppContext) {
    let doomed = TestRepo::script("write a.txt doomed\ncommit first");
    let kept = TestRepo::script("write a.txt kept\ncommit first");
    let home = kept.home().to_owned();
    let dirs = Dirs::new();
    // `kept` is opened last, so the repository trashed is not the active one.
    let (shell, cx) = open_app(&dirs.paths, &[&doomed, &kept], &home, cx);
    // Both fixture folders are called `repo`: an alias tells the rows apart.
    cx.update(|_, cx| {
        let workspace = AppState::global(cx).workspace.clone();
        let id = workspace
            .read(cx)
            .repositories()
            .iter()
            .find(|model| model.read(cx).path() == kept.path())
            .map(|model| model.read(cx).id)
            .expect("kept is listed");
        workspace
            .update(cx, |workspace, cx| workspace.set_alias(id, "kept", cx))
            .detach();
    });
    cx.run_until_parked();
    let name = folder(&doomed);
    let trash = dirs.paths.data.parent().unwrap().join("Trash");
    let line_of = |popover: &Entity<SwitcherPopover>, cx: &mut VisualTestContext| {
        listed(popover, cx).iter().position(|line| *line == name)
    };
    let has_dialog =
        |cx: &mut VisualTestContext| shell.read_with(cx, |shell, _| shell.dialog().is_some());

    let popover = open_switcher(cx);
    let line = line_of(&popover, cx).expect("the repository is listed");
    menu_choose(&popover, line, "Move to trash…", cx);
    assert!(has_dialog(cx), "the move asks first");
    click_drawn("confirm-cancel", cx);
    assert!(!has_dialog(cx));
    assert!(
        doomed.path().join("a.txt").is_file(),
        "Cancel keeps the folder"
    );
    assert!(!trash.exists(), "Cancel puts nothing in the trash");

    let popover = open_switcher(cx);
    let line = line_of(&popover, cx).expect("Cancel keeps it listed");
    menu_choose(&popover, line, "Move to trash…", cx);
    assert!(has_dialog(cx), "asked again");
    click_drawn("confirm-accept", cx);

    let notices: Vec<String> = cx.update(|_, cx| {
        AppState::global(cx)
            .notices
            .read(cx)
            .notices()
            .iter()
            .map(|notice| format!("{} / {:?}", notice.title, notice.detail))
            .collect()
    });
    assert!(
        !doomed.path().exists(),
        "the folder left its place; notices {notices:?}, trash {:?}",
        std::fs::read_dir(trash.join("files")).map(|entries| entries
            .flatten()
            .map(|entry| entry.path())
            .collect::<Vec<_>>())
    );
    let moved = trash.join("files").join(&name);
    assert_eq!(
        std::fs::read_to_string(moved.join("a.txt")).unwrap(),
        "doomed\n"
    );
    assert!(kept.path().join("a.txt").is_file(), "the other one stays");
    assert!(moved.join(".git").is_dir(), "history and all");
    let record = std::fs::read_to_string(trash.join("info").join(format!("{name}.trashinfo")))
        .expect("the trash records where it came from");
    assert!(
        record.starts_with("[Trash Info]\nPath=/") && record.contains("\nDeletionDate="),
        "{record}"
    );
    let popover = open_switcher(cx);
    assert_eq!(line_of(&popover, cx), None, "it left the list");
    assert!(listed(&popover, cx).contains(&"kept".to_owned()));
}

/// A folder moved from under a running commit or rebase would leave the work half done.
#[gpui::test]
fn a_repository_with_work_running_is_not_moved_to_the_trash(cx: &mut TestAppContext) {
    let doomed = TestRepo::script("write a.txt doomed\ncommit first");
    let home = doomed.home().to_owned();
    let dirs = Dirs::new();
    let (shell, cx) = open_app(&dirs.paths, &[&doomed], &home, cx);
    let popover = open_switcher(cx);
    let line = listed(&popover, cx)
        .iter()
        .position(|line| *line == folder(&doomed))
        .expect("the repository is listed");
    menu_choose(&popover, line, "Move to trash…", cx);
    assert!(shell.read_with(cx, |shell, _| shell.dialog().is_some()));

    // The job is queued and the question answered before the job had a chance to run.
    cx.update(|window, cx| {
        let workspace = AppState::global(cx).workspace.clone();
        let model = workspace.read(cx).repositories()[0].clone();
        let job = lycoris_state::Job::local("Creating branch topic", |job| {
            job.repository().create_branch("topic", None)
        });
        model
            .update(cx, |model, cx| model.enqueue(job, cx))
            .detach();
        window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    });
    cx.run_until_parked();
    assert!(doomed.path().join("a.txt").is_file(), "the folder stays");
    let said = cx.update(|_, cx| {
        AppState::global(cx)
            .notices
            .read(cx)
            .notices()
            .iter()
            .filter_map(|notice| notice.detail.clone())
            .any(|detail| detail.contains("Creating branch topic"))
    });
    assert!(said, "why it stayed is said");
}

/// Work in a linked worktree writes into the main repository's folder: moving that one would
/// leave it half done too.
#[gpui::test]
fn a_repository_whose_worktree_is_worked_in_is_not_moved_to_the_trash(cx: &mut TestAppContext) {
    let doomed = TestRepo::script(
        "write a.txt doomed\ncommit first\ngit worktree add -q -b topic ../doomed-topic",
    );
    let home = doomed.home().to_owned();
    let linked = std::fs::canonicalize(doomed.path().join("../doomed-topic")).unwrap();
    let dirs = Dirs::new();
    let (_shell, cx) = open_app(&dirs.paths, &[&doomed], &home, cx);
    cx.update(|_, cx| lycoris_app::repositories::add_folder(linked.clone(), cx));
    cx.run_until_parked();
    let popover = open_switcher(cx);
    let line = listed(&popover, cx)
        .iter()
        .position(|line| *line == folder(&doomed))
        .expect("the repository is listed");
    menu_choose(&popover, line, "Move to trash…", cx);
    cx.update(|window, cx| {
        let workspace = AppState::global(cx).workspace.clone();
        let model = workspace
            .read(cx)
            .repositories()
            .iter()
            .find(|model| model.read(cx).path() == linked)
            .expect("the worktree is listed")
            .clone();
        let job = lycoris_state::Job::local("Creating branch other", |job| {
            job.repository().create_branch("other", None)
        });
        model
            .update(cx, |model, cx| model.enqueue(job, cx))
            .detach();
        window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    });
    cx.run_until_parked();
    assert!(doomed.path().join("a.txt").is_file(), "the folder stays");
}

/// The window's title names the active repository by the name the app shows for it, and
/// follows an alias: taskbars, Alt+Tab and window rules read it.
#[gpui::test]
fn the_window_title_names_the_active_repository(cx: &mut TestAppContext) {
    let (_app, cx) = crate::support::TestApp::with_repo("write a.txt one\ncommit first", cx);
    assert_eq!(cx.window_title().as_deref(), Some("repo — Lycoris"));

    cx.update(|_, cx| {
        let workspace = AppState::global(cx).workspace.clone();
        let id = workspace
            .read(cx)
            .active(cx)
            .map(|model| model.read(cx).id)
            .expect("the repository is active");
        workspace
            .update(cx, |workspace, cx| workspace.set_alias(id, "Widgets", cx))
            .detach();
    });
    cx.run_until_parked();
    assert_eq!(cx.window_title().as_deref(), Some("Widgets — Lycoris"));
}

/// Without a repository the title is the app's name alone.
#[gpui::test]
fn the_window_title_is_the_apps_name_without_a_repository(cx: &mut TestAppContext) {
    let (_app, cx) = crate::support::TestApp::new(cx);
    assert_eq!(cx.window_title().as_deref(), Some("Lycoris"));
}

/// The switcher's list follows the highlight: past the last row that fits, ↓ scrolls.
#[gpui::test]
fn the_switcher_scrolls_to_the_highlighted_repository(cx: &mut TestAppContext) {
    let repos: Vec<TestRepo> = (0..18)
        .map(|_| TestRepo::script("write a.txt one\ncommit first"))
        .collect();
    let home = repos[0].home().to_owned();
    let dirs = Dirs::new();
    let listed_repos: Vec<&TestRepo> = repos.iter().collect();
    let (_shell, cx) = open_app(&dirs.paths, &listed_repos, &home, cx);
    let popover = open_switcher(cx);
    let last = listed(&popover, cx).len() - 1;
    let last: &'static str = Box::leak(format!("switcher-line-{last}").into_boxed_str());
    let in_view = |line: &'static str, cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let list = cx
            .debug_bounds("repository-switcher-list")
            .expect("the list is drawn");
        let line = cx.debug_bounds(line).expect("the line is laid out");
        line.top() >= list.top() && line.bottom() <= list.bottom()
    };
    assert!(!in_view(last, cx), "the list is longer than its popover");
    for _ in 0..40 {
        cx.simulate_keystrokes("down");
    }
    assert!(in_view(last, cx), "the highlighted repository is seen");
}
