//! `SettingsModel`: live updates, background saves that keep the user's file, failures and
//! load warnings as notices, and reloading a hand-edited file.

use std::cell::Cell;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::rc::Rc;

use gpui::{AppContext as _, Entity, Subscription, TestAppContext};
use lycoris_state::{NoticeCenter, Placement, SettingsModel, Severity};
use lycoris_store::{Paths, Settings, ThemeSetting, load_settings};

use crate::support::temp_paths;

fn model(
    paths: Option<Paths>,
    cx: &mut TestAppContext,
) -> (Entity<SettingsModel>, Entity<NoticeCenter>) {
    let notices = cx.new(|_| NoticeCenter::new());
    let handle = notices.clone();
    let model = cx.new(|cx| SettingsModel::load(paths, handle, cx));
    (model, notices)
}

/// Counts how often observers of `model` are notified.
fn count_notifications(
    model: &Entity<SettingsModel>,
    cx: &mut TestAppContext,
) -> (Rc<Cell<usize>>, Subscription) {
    let count = Rc::new(Cell::new(0));
    let counter = count.clone();
    let subscription =
        cx.update(|cx| cx.observe(model, move |_, _| counter.set(counter.get() + 1)));
    (count, subscription)
}

fn write_file(paths: &Paths, text: &str) {
    fs::create_dir_all(&paths.config).unwrap();
    fs::write(paths.settings_file(), text).unwrap();
}

#[gpui::test]
fn a_change_notifies_observers_at_once_and_is_saved_in_the_background(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let (model, _) = model(Some(paths.clone()), cx);
    let (notified, _subscription) = count_notifications(&model, cx);

    model.update(cx, |model, cx| {
        model.update(
            |settings| settings.appearance.theme = ThemeSetting::Dark,
            cx,
        );
    });

    assert_eq!(notified.get(), 1);
    assert_eq!(
        model.read_with(cx, |model, _| model.settings().appearance.theme),
        ThemeSetting::Dark
    );
    assert!(model.read_with(cx, |model, _| model.is_saving()));
    assert!(
        !paths.settings_file().exists(),
        "nothing is written on the UI thread"
    );

    cx.run_until_parked();
    assert!(!model.read_with(cx, |model, _| model.is_saving()));
    assert_eq!(load_settings(&paths).0.appearance.theme, ThemeSetting::Dark);
}

#[gpui::test]
fn a_change_that_changes_nothing_neither_notifies_nor_saves(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let (model, _) = model(Some(paths.clone()), cx);
    let (notified, _subscription) = count_notifications(&model, cx);

    model.update(cx, |model, cx| {
        model.update(
            |settings| settings.appearance.theme = ThemeSetting::System,
            cx,
        );
    });
    cx.run_until_parked();

    assert_eq!(notified.get(), 0);
    assert!(!paths.settings_file().exists());
}

#[gpui::test]
fn numbers_are_kept_inside_their_ranges(cx: &mut TestAppContext) {
    let (model, _) = model(None, cx);

    model.update(cx, |model, cx| {
        model.update(
            |settings| {
                settings.appearance.ui_size = 40.0;
                settings.appearance.code_size = f32::NAN;
                settings.diff.tab_width = 0;
            },
            cx,
        );
    });

    model.read_with(cx, |model, _| {
        let settings = model.settings();
        assert_eq!(settings.appearance.ui_size, 16.0);
        assert_eq!(
            settings.appearance.code_size,
            Settings::default().appearance.code_size
        );
        assert_eq!(settings.diff.tab_width, 1);
    });
}

/// Changes made while a save runs are written by one more save after it, so the file ends
/// with the latest value and saves never overlap.
#[gpui::test]
fn rapid_changes_end_with_the_latest_value_on_disk(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let (model, _) = model(Some(paths.clone()), cx);

    for size in [14.0, 15.0, 16.0, 12.0] {
        model.update(cx, |model, cx| {
            model.update(|settings| settings.appearance.ui_size = size, cx);
        });
        cx.run_until_parked();
    }
    for size in [13.5, 14.5, 15.5] {
        model.update(cx, |model, cx| {
            model.update(|settings| settings.appearance.ui_size = size, cx);
        });
    }
    cx.run_until_parked();

    assert!(!model.read_with(cx, |model, _| model.is_saving()));
    assert_eq!(load_settings(&paths).0.appearance.ui_size, 15.5);
}

#[gpui::test]
fn saving_keeps_the_comments_and_layout_of_a_hand_written_file(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    let text = "# mine\n[diff]\ntab_width = 2  # narrow\n\n[appearance]\ntheme = 'dark' # night\n";
    write_file(&paths, text);
    let (model, _) = model(Some(paths.clone()), cx);

    model.update(cx, |model, cx| {
        model.update(|settings| settings.diff.tab_width = 3, cx);
    });
    cx.run_until_parked();

    assert_eq!(
        fs::read_to_string(paths.settings_file()).unwrap(),
        text.replace("tab_width = 2", "tab_width = 3")
    );
}

#[gpui::test]
fn a_failed_save_keeps_the_value_and_posts_one_error(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    write_file(&paths, "version = 1\n");
    fs::set_permissions(&paths.config, Permissions::from_mode(0o555)).unwrap();
    if fs::write(paths.config.join("probe"), "").is_ok() {
        // Running as root: permissions cannot make the save fail.
        fs::set_permissions(&paths.config, Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let (model, notices) = model(Some(paths.clone()), cx);

    for theme in [ThemeSetting::Dark, ThemeSetting::Light] {
        model.update(cx, |model, cx| {
            model.update(|settings| settings.appearance.theme = theme, cx);
        });
        cx.run_until_parked();
    }
    fs::set_permissions(&paths.config, Permissions::from_mode(0o755)).unwrap();

    assert_eq!(
        model.read_with(cx, |model, _| model.settings().appearance.theme),
        ThemeSetting::Light
    );
    notices.read_with(cx, |notices, _| {
        let [notice] = notices.notices() else {
            panic!("expected one notice, got {:?}", notices.notices());
        };
        assert_eq!(notice.severity, Severity::Error);
        assert_eq!(notice.title.as_ref(), "Couldn't save settings");
        assert_eq!(
            notice.repeats, 2,
            "the second failure repeats the first notice"
        );
        assert!(notice.detail.is_some());
    });
}

#[gpui::test]
fn values_that_could_not_be_used_become_one_banner(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    write_file(
        &paths,
        "accent = \"azure\"\n[appearance]\ntheme = \"purple\"\nui_size = 40.0\n",
    );

    let (model, notices) = model(Some(paths), cx);

    assert_eq!(
        model.read_with(cx, |model, _| model.settings().appearance.ui_size),
        16.0
    );
    notices.read_with(cx, |notices, _| {
        let [notice] = notices.notices() else {
            panic!("expected one notice, got {:?}", notices.notices());
        };
        assert_eq!(notice.placement, Placement::Banner);
        let detail = notice.detail.as_deref().unwrap();
        assert!(detail.contains("appearance.theme"), "{detail}");
        assert!(detail.contains("appearance.ui_size"), "{detail}");
        assert!(
            !detail.contains("accent"),
            "unknown keys are only logged: {detail}"
        );
    });
}

#[gpui::test]
fn unknown_keys_alone_post_nothing(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    write_file(&paths, "accent = \"azure\"\n");

    let (_model, notices) = model(Some(paths), cx);

    assert!(notices.read_with(cx, |notices, _| notices.notices().is_empty()));
}

#[gpui::test]
fn reload_applies_a_hand_edit_and_ignores_an_unchanged_file(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    write_file(&paths, "[appearance]\ntheme = \"dark\"\n");
    let (model, _) = model(Some(paths.clone()), cx);
    let (notified, _subscription) = count_notifications(&model, cx);

    model.update(cx, SettingsModel::reload);
    cx.run_until_parked();
    assert_eq!(notified.get(), 0, "same file, nothing to apply");

    write_file(&paths, "[appearance]\ntheme = \"light\"\n");
    model.update(cx, SettingsModel::reload);
    cx.run_until_parked();

    assert_eq!(notified.get(), 1);
    assert_eq!(
        model.read_with(cx, |model, _| model.settings().appearance.theme),
        ThemeSetting::Light
    );
}

/// A reload reads the file in the background; a change made meanwhile is saved and must not
/// be undone by the older file the reload read, whichever finishes first.
#[gpui::test(iterations = 30)]
fn a_reload_racing_a_change_never_undoes_it(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    write_file(&paths, "[appearance]\ntheme = \"dark\"\n");
    let (model, _) = model(Some(paths.clone()), cx);

    model.update(cx, SettingsModel::reload);
    model.update(cx, |model, cx| {
        model.update(
            |settings| settings.appearance.theme = ThemeSetting::Light,
            cx,
        );
    });
    cx.run_until_parked();

    assert_eq!(
        model.read_with(cx, |model, _| model.settings().appearance.theme),
        ThemeSetting::Light
    );
    let on_disk = fs::read_to_string(paths.settings_file()).unwrap();
    assert!(on_disk.contains("theme = \"light\""), "{on_disk}");
}

/// The user edits `settings.toml` while the app runs and saves it with a typo. The reload that
/// follows keeps the settings in use (no flash to the defaults) and leaves the user's file
/// where it is, open in their editor; one banner says what is wrong, also after the window
/// regains focus again, and the fixed file applies.
#[gpui::test]
fn a_hand_edit_with_a_typo_keeps_the_settings_and_the_file(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    write_file(&paths, "[appearance]\ntheme = \"light\"\nui_size = 15.0\n");
    let (model, notices) = model(Some(paths.clone()), cx);
    let typo = "[appearance]\ntheme = light\nui_size = 15.0\n";
    write_file(&paths, typo);

    model.update(cx, SettingsModel::reload);
    cx.run_until_parked();
    model.update(cx, SettingsModel::reload);
    cx.run_until_parked();

    model.read_with(cx, |model, _| {
        assert_eq!(model.settings().appearance.theme, ThemeSetting::Light);
        assert_eq!(model.settings().appearance.ui_size, 15.0);
    });
    assert_eq!(fs::read_to_string(paths.settings_file()).unwrap(), typo);
    let moved_aside: Vec<_> = fs::read_dir(&paths.config)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name != "settings.toml")
        .collect();
    assert_eq!(moved_aside, Vec::<String>::new());
    notices.read_with(cx, |notices, _| {
        let [notice] = notices.notices() else {
            panic!("expected one notice, got {:?}", notices.notices());
        };
        assert_eq!(notice.placement, Placement::Banner);
        assert_eq!(
            notice.repeats, 1,
            "posted once, not again on the second reload"
        );
        let detail = notice.detail.as_deref().unwrap();
        assert!(detail.contains("current settings"), "{detail}");
    });

    write_file(&paths, "[appearance]\ntheme = \"dark\"\nui_size = 15.0\n");
    model.update(cx, SettingsModel::reload);
    cx.run_until_parked();
    assert_eq!(
        model.read_with(cx, |model, _| model.settings().appearance.theme),
        ThemeSetting::Dark
    );
    assert!(
        notices.read_with(cx, |notices, _| notices.notices().is_empty()),
        "the banner goes once the file is fixed"
    );
}

/// What the settings folder holds.
fn names(paths: &Paths) -> Vec<String> {
    fs::read_dir(&paths.config)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

fn set_tab_width(model: &Entity<SettingsModel>, width: u32, cx: &mut TestAppContext) {
    model.update(cx, |model, cx| {
        model.update(|settings| settings.diff.tab_width = width, cx);
    });
    cx.run_until_parked();
}

/// The user's `settings.toml` is a link into their dotfiles and has a typo. Changing settings
/// in the app touches neither the link nor the file; once the user has fixed the typo, the
/// file holds what they wrote plus what they changed in the app.
#[gpui::test]
fn a_file_with_a_typo_survives_changes_made_in_the_app(cx: &mut TestAppContext) {
    // The app starts with the broken file, or it breaks while the app runs.
    for broken_at_start in [true, false] {
        let (root, paths) = temp_paths();
        let good = "# mine\n[appearance]\ntheme = \"dark\"\n\n[diff]\ntab_width = 2 # narrow\n";
        let typo = good.replace("\"dark\"", "dark");
        let kept = root.path().join("dotfiles.toml");
        fs::write(&kept, if broken_at_start { &typo } else { good }).unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        std::os::unix::fs::symlink(&kept, paths.settings_file()).unwrap();
        let (model, notices) = model(Some(paths.clone()), cx);
        fs::write(&kept, &typo).unwrap();

        // The second change finds the problem already known.
        for width in [6, 7] {
            set_tab_width(&model, width, cx);
        }
        assert_eq!(fs::read_to_string(&kept).unwrap(), typo);
        assert!(
            fs::symlink_metadata(paths.settings_file())
                .unwrap()
                .is_symlink()
        );
        assert_eq!(names(&paths), ["settings.toml"]);
        notices.read_with(cx, |notices, _| {
            let titles: Vec<&str> = notices
                .notices()
                .iter()
                .map(|notice| notice.title.as_ref())
                .collect();
            assert_eq!(titles, ["settings.toml could not be used"], "said once");
        });

        // Fixed, with one more edit by hand; the app notices when it reads the file again, or
        // when the next setting changes, whichever is first.
        let fixed = good.replace("# mine", "# mine, fixed");
        fs::write(&kept, &fixed).unwrap();
        if broken_at_start {
            model.update(cx, SettingsModel::reload);
            cx.run_until_parked();
        } else {
            set_tab_width(&model, 5, cx);
        }
        let width = if broken_at_start { "7" } else { "5" };
        assert_eq!(
            fs::read_to_string(&kept).unwrap(),
            fixed.replace("tab_width = 2", &format!("tab_width = {width}"))
        );
        model.read_with(cx, |model, _| {
            assert_eq!(model.settings().appearance.theme, ThemeSetting::Dark);
        });
        assert!(notices.read_with(cx, |notices, _| notices.notices().is_empty()));

        // And saving works as before.
        set_tab_width(&model, 3, cx);
        assert_eq!(load_settings(&paths).0.diff.tab_width, 3);
    }
}

/// A banner about single values goes too once the file has them right, also when that changes
/// no setting (the bad value had already fallen back to the default the user then wrote).
#[gpui::test]
fn the_banner_about_bad_values_goes_once_they_are_fixed(cx: &mut TestAppContext) {
    let (_root, paths) = temp_paths();
    write_file(&paths, "[appearance]\ntheme = \"purple\"\n");
    let (model, notices) = model(Some(paths.clone()), cx);
    assert_eq!(
        notices.read_with(cx, |notices, _| notices.notices().len()),
        1
    );

    write_file(&paths, "[appearance]\ntheme = \"system\"\n");
    model.update(cx, SettingsModel::reload);
    cx.run_until_parked();
    assert!(notices.read_with(cx, |notices, _| notices.notices().is_empty()));
}
