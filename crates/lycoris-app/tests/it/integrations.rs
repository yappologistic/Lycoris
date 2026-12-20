//! Opening a repository elsewhere: the editor, terminal, file manager and the
//! default application are found on the git environment's `PATH` and started through
//! `ToolCommand`. Fixture scripts stand in for them and record the arguments they were started
//! with. The catalog (`editors`, `terminals`) reports which known programs are installed.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use gpui::{TestAppContext, VisualTestContext};
use lycoris_app::integrations::{
    LaunchError, editors, open_in_editor, open_terminal, open_with_default_app,
    reveal_in_file_manager, terminals,
};
use lycoris_git::{GitEnv, Interrupt, ToolCommand};
use tempfile::TempDir;

use crate::repositories::{EnvFor, open_app};

/// A `PATH` directory of fixture programs, and a named pipe they report through.
struct Bin {
    dir: TempDir,
    pipe: PathBuf,
}

impl Bin {
    fn new() -> Bin {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("argv");
        ToolCommand::new("mkfifo")
            .arg(&pipe)
            .run(&Interrupt::new())
            .unwrap()
            .ensure_success()
            .unwrap();
        Bin { dir, pipe }
    }

    /// Installs `name`, a script that writes its arguments (one per line) to `target`.
    fn install(&self, name: &str, target: &Path) {
        let path = self.dir.path().join(name);
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            target.display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Installs `name`, a script that prints `message` to standard error and exits with
    /// `code`.
    fn install_failing(&self, name: &str, message: &str, code: u8) {
        let path = self.dir.path().join(name);
        let script = format!("#!/bin/sh\necho '{message}' >&2\nexit {code}\n");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The arguments the program writing to the pipe got. Opening a pipe blocks until the
    /// other end opens, so the read runs on its own thread: a program that never ran fails the
    /// test with a message instead of hanging it until the runner's timeout.
    fn reported(&self) -> Vec<String> {
        let pipe = self.pipe.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(std::fs::read_to_string(pipe));
        });
        let text = receiver
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the fixture program never ran: the launch did not start it")
            .unwrap();
        text.lines().map(str::to_owned).collect()
    }
}

/// An app with no repository whose `PATH` holds only `bin`'s programs.
fn app<'a>(
    bin: &Bin,
    cx: &'a mut TestAppContext,
) -> (crate::support::TestApp, &'a mut VisualTestContext) {
    let dir = bin.dir.path().to_owned();
    let env: EnvFor = Box::new(move |home| GitEnv::hermetic(home).with_var("PATH", dir));
    let (app, _transport, cx) = open_app(None, &[], Some(env), cx);
    (app, cx)
}

#[gpui::test]
fn the_first_editor_found_opens_the_file_at_its_line(cx: &mut TestAppContext) {
    let bin = Bin::new();
    bin.install("zed", &bin.pipe);
    let (app, cx) = app(&bin, cx);
    let file = app.dirs.home().join("src").join("main.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "fn main() {}\n").unwrap();

    let task = cx.update(|_, cx| open_in_editor(&file, Some(12), cx));
    cx.run_until_parked();

    // The program is started detached; once it is, it reports through the pipe.
    cx.foreground_executor().block_test(task).unwrap();
    assert_eq!(bin.reported(), vec![format!("{}:12", file.display())]);
}

#[gpui::test]
fn the_terminal_opens_in_the_folder(cx: &mut TestAppContext) {
    let bin = Bin::new();
    bin.install("foot", &bin.pipe);
    let (app, cx) = app(&bin, cx);
    let folder = app.dirs.home();

    let task = cx.update(|_, cx| open_terminal(&folder, cx));
    cx.run_until_parked();

    cx.foreground_executor().block_test(task).unwrap();
    assert_eq!(
        bin.reported(),
        vec![format!("--working-directory={}", folder.display())]
    );
}

#[gpui::test]
fn the_file_manager_is_asked_to_show_the_item(cx: &mut TestAppContext) {
    let bin = Bin::new();
    // `gdbus` runs to completion, so it reports through a plain file.
    let report = bin.dir.path().join("gdbus-argv");
    bin.install("gdbus", &report);
    let (app, cx) = app(&bin, cx);
    let item = app.dirs.home().join("a b.txt");
    std::fs::write(&item, "x").unwrap();

    let task = cx.update(|_, cx| reveal_in_file_manager(&item, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();

    let argv = std::fs::read_to_string(&report).unwrap();
    let argv: Vec<&str> = argv.lines().collect();
    assert!(
        argv.contains(&"org.freedesktop.FileManager1.ShowItems"),
        "{argv:?}"
    );
    let uri = format!(
        "['file://{}']",
        item.display().to_string().replace(' ', "%20")
    );
    assert!(argv.contains(&uri.as_str()), "{argv:?}");
}

#[gpui::test]
fn no_editor_installed_is_reported(cx: &mut TestAppContext) {
    let bin = Bin::new();
    let (app, cx) = app(&bin, cx);
    let file = app.dirs.home().join("notes.txt");

    let task = cx.update(|_, cx| open_in_editor(&file, None, cx));
    cx.run_until_parked();

    let result = cx.foreground_executor().block_test(task);
    assert!(matches!(result, Err(LaunchError::NoEditor)), "{result:?}");
    let toast = crate::operations::last_toast(cx).expect("the failure is shown");
    assert_eq!(toast.title, "No editor found");
}

#[gpui::test]
fn the_default_app_opens_the_file_through_xdg_open(cx: &mut TestAppContext) {
    let bin = Bin::new();
    // `xdg-open` runs to completion, so it reports through a plain file.
    let report = bin.dir.path().join("xdg-open-argv");
    bin.install("xdg-open", &report);
    let (app, cx) = app(&bin, cx);
    let file = app.dirs.home().join("-report one.pdf");
    std::fs::write(&file, "%PDF").unwrap();

    let task = cx.update(|_, cx| open_with_default_app(&file, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();

    // One argument, the absolute path: a leading dash in the name cannot read as a flag.
    let argv = std::fs::read_to_string(&report).unwrap();
    assert_eq!(
        argv.lines().collect::<Vec<_>>(),
        [file.display().to_string()]
    );
    let failure = crate::operations::last_toast(cx)
        .filter(|toast| toast.title.as_ref() == "Couldn't open the file");
    assert!(failure.is_none(), "no failure on success");
}

#[gpui::test]
fn a_file_no_application_opens_is_reported_with_xdg_opens_words(cx: &mut TestAppContext) {
    let bin = Bin::new();
    bin.install_failing("xdg-open", "no method available for opening", 3);
    let (app, cx) = app(&bin, cx);
    // A kind that is shown, not run, so no question comes first.
    let file = app.dirs.home().join("photo.heic");
    std::fs::write(&file, "x").unwrap();

    let task = cx.update(|_, cx| open_with_default_app(&file, cx));
    cx.run_until_parked();
    let result = cx.foreground_executor().block_test(task);
    assert!(
        matches!(&result, Err(LaunchError::NoApplication { output }) if output == "no method available for opening"),
        "{result:?}"
    );
    let toast = crate::operations::last_toast(cx).expect("the failure is shown");
    assert_eq!(toast.title, "Couldn't open the file");
}

#[gpui::test]
fn without_xdg_open_the_default_app_is_unavailable(cx: &mut TestAppContext) {
    let bin = Bin::new();
    let (app, cx) = app(&bin, cx);
    let file = app.dirs.home().join("a.txt");

    let task = cx.update(|_, cx| open_with_default_app(&file, cx));
    cx.run_until_parked();
    let result = cx.foreground_executor().block_test(task);
    assert!(matches!(result, Err(LaunchError::NoOpener)), "{result:?}");
}

#[gpui::test]
fn without_a_file_manager_the_folder_opens_with_the_default_app(cx: &mut TestAppContext) {
    let bin = Bin::new();
    let report = bin.dir.path().join("xdg-open-argv");
    bin.install("xdg-open", &report);
    let (app, cx) = app(&bin, cx);
    let item = app.dirs.home().join("notes.txt");
    std::fs::write(&item, "x").unwrap();

    let task = cx.update(|_, cx| reveal_in_file_manager(&item, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();

    let argv = std::fs::read_to_string(&report).unwrap();
    assert_eq!(
        argv.lines().collect::<Vec<_>>(),
        [app.dirs.home().display().to_string()],
        "the item's folder, since nothing can select the item"
    );
}

#[gpui::test]
fn the_catalog_marks_the_installed_programs(cx: &mut TestAppContext) {
    let bin = Bin::new();
    // Helix is found under its second program name.
    for program in ["code", "helix", "kitty"] {
        bin.install(program, &bin.pipe);
    }
    let (_app, cx) = app(&bin, cx);

    let editors = cx.update(|_, cx| editors(cx));
    let terminals = cx.update(|_, cx| terminals(cx));
    cx.run_until_parked();
    let editors = cx.foreground_executor().block_test(editors);
    let terminals = cx.foreground_executor().block_test(terminals);

    let installed = |programs: &[lycoris_app::integrations::Program]| -> Vec<&str> {
        programs
            .iter()
            .filter(|program| program.installed)
            .map(|program| program.id)
            .collect()
    };
    assert_eq!(installed(&editors), ["code", "helix"]);
    assert_eq!(installed(&terminals), ["kitty"]);
    assert_eq!(
        editors.first().map(|editor| editor.id),
        Some("zed"),
        "every known editor is listed, in order"
    );
    let helix = editors.iter().find(|editor| editor.id == "helix").unwrap();
    assert!(helix.runs_in_terminal);
    assert!(terminals.iter().all(|terminal| !terminal.runs_in_terminal));
}

/// Clicks the element drawn with `selector` and lets the app settle.
fn click_drawn(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// A file the desktop may run (an execute bit, a launcher) is handed to `xdg-open`
/// only after the user confirms; Cancel opens nothing. A document opens without a question.
#[gpui::test]
fn a_file_that_may_run_opens_only_after_the_user_confirms(cx: &mut TestAppContext) {
    let bin = Bin::new();
    let report = bin.dir.path().join("xdg-open-argv");
    bin.install("xdg-open", &report);
    let (app, cx) = app(&bin, cx);
    let script = app.dirs.home().join("build");
    std::fs::write(&script, "#!/bin/sh\necho built\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = app.dirs.home().join("game.desktop");
    std::fs::write(&launcher, "[Desktop Entry]\nExec=sh\n").unwrap();
    let document = app.dirs.home().join("notes.pdf");
    std::fs::write(&document, "%PDF").unwrap();

    let task = cx.update(|_, cx| open_with_default_app(&script, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("confirm-dialog").is_some(), "it asks first");
    assert!(!report.exists(), "nothing is opened before the answer");
    click_drawn("confirm-accept", cx);
    cx.foreground_executor().block_test(task).unwrap();
    let argv = std::fs::read_to_string(&report).unwrap();
    assert_eq!(
        argv.lines().collect::<Vec<_>>(),
        [script.display().to_string()]
    );
    std::fs::remove_file(&report).unwrap();

    let task = cx.update(|_, cx| open_with_default_app(&launcher, cx));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("confirm-dialog").is_some(),
        "a launcher asks too"
    );
    click_drawn("confirm-cancel", cx);
    // The closed dialog, and the answer it held, are released at the next update.
    cx.update(|_, _| {});
    cx.run_until_parked();
    cx.foreground_executor().block_test(task).unwrap();
    assert!(!report.exists(), "Cancel opens nothing");

    let task = cx.update(|_, cx| open_with_default_app(&document, cx));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("confirm-dialog").is_none(),
        "a document needs no question"
    );
    cx.foreground_executor().block_test(task).unwrap();
    assert!(report.exists(), "the document is opened");
}
