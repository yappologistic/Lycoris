//! Renders of a repository whose working tree could not be read: the
//! window shows the repository, and only the file column of Changes says what is missing.

use lycoris_app::{Screen, Shell};
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;

use super::{assert_inked, can_render, count_matching, render_app, save};

/// Changes over a repository with a garbage index, in `theme`, saved as `name`.
fn changes_unread(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt changed");
    std::fs::write(repo.path().join(".git/index"), b"not an index").unwrap();
    let (image, colors) = render_app(theme, Some(&repo), |shell: &mut Shell, window, cx| {
        shell.navigate(Screen::Changes, window, cx);
    });
    save(name, &image);

    // The file column says so centred in it, in the panel's own text colours, with the rest
    // of the column left plain down to the composer: no list, no "No local changes",
    // nothing drawn over the screen.
    assert_inked(
        name,
        "\"Changes couldn't be read\"",
        &image,
        290..490,
        312..336,
        colors.text_primary,
        colors.bg_panel,
        40,
    );
    for (xs, ys) in [(240..540, 56..290), (240..540, 400..640)] {
        let area = xs.len() * ys.len();
        let plain = count_matching(&image, xs, ys, colors.bg_panel);
        assert_eq!(plain, area, "{name}: the column draws something around it");
    }
}

#[test]
fn changes_unread_dark() {
    changes_unread(ThemeSetting::Dark, "changes-unread-dark");
}

#[test]
fn changes_unread_light() {
    changes_unread(ThemeSetting::Light, "changes-unread-light");
}
