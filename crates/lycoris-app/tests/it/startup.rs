//! Startup never fails: an invalid settings file and an unwritable log directory both
//! leave a working app. Startup milestones and the measurement flags.

use std::cell::RefCell;
use std::ffi::OsString;
use std::rc::Rc;
use std::time::Duration;

use gpui::{TestAppContext, px};
use lycoris_app::{Measurement, Shell, Startup, Timeline, milestone};
use lycoris_testkit::TestRepo;
use lycoris_theme::ActiveTheme as _;

use crate::support::{Dirs, open_shell, test_services};

#[test]
fn log_file_is_rotated_and_opened() {
    let dirs = Dirs::new();
    std::fs::create_dir_all(dirs.paths.log_dir()).unwrap();
    std::fs::write(dirs.paths.log_dir().join("lycoris.log"), "previous run\n").unwrap();

    let startup = Startup::prepare(Ok(dirs.paths.clone()));
    assert!(startup.problems().is_empty(), "{:?}", startup.problems());
    assert!(startup.log_file.is_some());
    let previous = std::fs::read_to_string(dirs.paths.log_dir().join("lycoris.log.1")).unwrap();
    assert_eq!(previous, "previous run\n");
}

#[test]
fn unwritable_log_directory_falls_back_to_stderr() {
    let dirs = Dirs::new();
    // A file where the log directory should be: nothing can be created inside it.
    let log_dir = dirs.paths.log_dir();
    std::fs::create_dir_all(log_dir.parent().unwrap()).unwrap();
    std::fs::write(&log_dir, "not a directory").unwrap();

    let startup = Startup::prepare(Ok(dirs.paths));
    assert!(startup.log_file.is_none());
    assert_eq!(startup.problems().len(), 1);
    assert!(
        startup.problems()[0].contains("logging to stderr only"),
        "{:?}",
        startup.problems()
    );
    assert!(
        startup.paths.is_some(),
        "settings still load from the config directory"
    );
}

#[gpui::test]
fn invalid_settings_file_starts_with_defaults(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    dirs.write_settings("version = 1\n[appearance\nui_size = ");
    let (_shell, cx) = open_shell(Some(dirs.paths.clone()), cx);
    assert_eq!(cx.update(|_, cx| cx.theme().typography.md().size), px(13.));
    let backups = std::fs::read_dir(dirs.paths.settings_file().parent().unwrap())
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("settings.toml.bad-")
        })
        .count();
    assert_eq!(
        backups, 1,
        "the invalid file is kept as a backup by the store"
    );
}

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

#[test]
fn measurement_flags_are_read_from_the_arguments() {
    assert_eq!(Measurement::from_args(&args(&[])), Ok(Measurement::None));
    assert_eq!(
        Measurement::from_args(&args(&["--exit-after-first-frame"])),
        Ok(Measurement::ExitAfterFirstFrame)
    );
    assert_eq!(
        Measurement::from_args(&args(&["--measure-idle", "60"])),
        Ok(Measurement::MeasureIdle(Duration::from_secs(60)))
    );
    for bad in [
        &["--measure-idle"][..],
        &["--measure-idle", "0"],
        &["--measure-idle", "soon"],
    ] {
        assert!(Measurement::from_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn the_timeline_keeps_each_milestone_once_in_order() {
    let timeline = Timeline::start();
    timeline.mark(milestone::GPUI_INIT);
    timeline.mark(milestone::FIRST_WINDOW);
    timeline.mark(milestone::GPUI_INIT);

    let report = timeline.report();
    let names: Vec<&str> = report
        .split(" → ")
        .map(|part| part.split(' ').next().unwrap())
        .collect();
    assert_eq!(names, ["process_start", "gpui_init", "first_window"]);
    assert!(report.starts_with("process_start 0.0 ms"), "{report}");
    assert!(timeline.has(milestone::FIRST_WINDOW));
    assert!(!timeline.has(milestone::FIRST_FRAME));
}

/// Starts the app like `main` with `--exit-after-first-frame` over `repo` (listed and active
/// when given) and returns the report handed to the caller, if startup finished. With
/// `settle_first` the app finishes loading before the watch starts. Marked as test code: a
/// helper outside `#[test]` functions.
#[cfg(test)]
fn exit_after_first_frame(
    repo: Option<&TestRepo>,
    settle_first: bool,
    cx: &mut TestAppContext,
) -> Option<String> {
    let (_dirs, _timeline, report) = watch_exit_after_first_frame(repo, settle_first, cx);
    cx.run_until_parked();
    report.take()
}

/// [`exit_after_first_frame`] up to the watch, with nothing run after it: the test decides
/// how far opening gets. Returns the timeline and where the report will land.
#[cfg(test)]
fn watch_exit_after_first_frame(
    repo: Option<&TestRepo>,
    settle_first: bool,
    cx: &mut TestAppContext,
) -> (Dirs, Timeline, Rc<RefCell<Option<String>>>) {
    let dirs = Dirs::new();
    let timeline = Timeline::start();
    let home = repo.map_or_else(|| dirs.home(), |repo| repo.home().to_owned());
    cx.update(|cx| {
        let services = test_services(Some(dirs.paths.clone()), Some(&home), cx);
        if let Some(repo) = repo {
            let id = services
                .data
                .add_repo(repo.path(), chrono::Utc::now())
                .unwrap();
            services.data.mark_opened(id, chrono::Utc::now()).unwrap();
        }
        lycoris_app::init(services, cx);
    });
    timeline.mark(milestone::GPUI_INIT);
    let window = cx.add_window(Shell::new);
    timeline.mark(milestone::FIRST_WINDOW);
    // The test platform draws no frames; mark it as the frame callback would.
    timeline.mark(milestone::FIRST_FRAME);
    if settle_first {
        cx.run_until_parked();
    }
    let report = Rc::new(RefCell::new(None));
    let sink = Rc::clone(&report);
    cx.update(|cx| {
        lycoris_app::watch_startup(
            &window,
            &timeline,
            Measurement::ExitAfterFirstFrame,
            move |text| *sink.borrow_mut() = Some(text),
            cx,
        );
    });
    (dirs, timeline, report)
}

fn milestones(report: &str) -> Vec<&str> {
    report
        .split(" → ")
        .map(|part| part.split(' ').next().unwrap_or(part))
        .collect()
}

#[gpui::test]
fn exit_after_first_frame_reports_every_milestone_once_the_repository_is_ready(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script("write a.txt one\ncommit first");

    let report = exit_after_first_frame(Some(&repo), false, cx).expect("a report");

    assert_eq!(
        milestones(&report),
        [
            "process_start",
            "gpui_init",
            "first_window",
            "first_frame",
            "repo_ready",
            "status_ready"
        ]
    );
}

/// The first snapshot is published before the working tree is read (a cold one takes
/// seconds). It is `repo_ready` and no more: the measurement keeps waiting, so "start →
/// status shown" is never reported for a window that still says "Reading changes…".
#[gpui::test]
fn the_first_snapshot_is_not_status_ready_and_does_not_end_the_measurement(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two");
    let (_dirs, timeline, report) = watch_exit_after_first_frame(Some(&repo), false, cx);

    // One task at a time, up to the first snapshot: the working tree is merged by a later
    // task.
    while !timeline.has(milestone::REPO_READY) {
        assert!(cx.executor().tick(), "the repository never opened");
    }
    assert!(!timeline.has(milestone::STATUS_READY), "no status yet");
    assert_eq!(
        *report.borrow(),
        None,
        "the measurement waits for the status"
    );

    cx.run_until_parked();
    assert!(timeline.has(milestone::STATUS_READY));
    let report = report.take().expect("a report once the status is in");
    assert_eq!(
        milestones(&report)[4..],
        ["repo_ready", "status_ready"],
        "{report}"
    );
}

/// A working tree that cannot be read ends the wait without the milestone: the report must
/// not claim a status was shown, and must not hang until the timeout either.
#[gpui::test]
fn a_working_tree_that_cannot_be_read_is_reported_without_status_ready(cx: &mut TestAppContext) {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    // The current branch names an object the repository does not have: it opens (unborn on
    // that branch), and neither git nor the engine can say what is staged.
    let branch = repo.git(&["symbolic-ref", "HEAD"]);
    repo.write(
        &format!(".git/{}", branch.trim()),
        "1111111111111111111111111111111111111111\n",
    );

    let report = exit_after_first_frame(Some(&repo), false, cx).expect("a report");

    assert_eq!(
        milestones(&report),
        [
            "process_start",
            "gpui_init",
            "first_window",
            "first_frame",
            "repo_ready"
        ]
    );
}

#[gpui::test]
fn exit_after_first_frame_without_a_repository_reports_after_the_first_frame(
    cx: &mut TestAppContext,
) {
    let report = exit_after_first_frame(None, false, cx).expect("a report without waiting");

    assert_eq!(
        milestones(&report),
        ["process_start", "gpui_init", "first_window", "first_frame"]
    );
}

#[gpui::test]
fn exit_after_first_frame_reports_a_repository_that_was_ready_before_the_watch_began(
    cx: &mut TestAppContext,
) {
    let repo = TestRepo::script("write a.txt one\ncommit first");

    // Nothing is left to happen once the watch starts: it must look for itself.
    let report = exit_after_first_frame(Some(&repo), true, cx).expect("a report");

    assert_eq!(
        milestones(&report),
        [
            "process_start",
            "gpui_init",
            "first_window",
            "first_frame",
            "repo_ready",
            "status_ready"
        ]
    );
}
