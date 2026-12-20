//! Renders of the Stashes screen: a list with the newest stash selected and its
//! diff in both themes, and the empty list.

use lycoris_app::Screen;
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;

use super::golden::at_golden_now;
use super::{assert_golden, assert_inked, can_render, count_matching, render_app, save};

/// Three stashes on two branches; the newest changes two files.
pub(super) const STASHES: &str = "write README.md base
write src/parser.rs fn parse() {}
commit Initial commit
write src/parser.rs fn parse() { todo }
git stash push -m 'half-done parser'
branch feature/tokens
switch feature/tokens
write src/tokens.rs pub enum Token { Word, Number }
add src/tokens.rs
git stash push -m 'Token kinds'
switch main
write README.md base\\nwith usage notes
write src/parser.rs fn parse(input: &str) {}
git stash push";

#[test]
fn stashes_in_both_themes() {
    if !can_render() {
        return;
    }
    let repo = TestRepo::script(STASHES);
    for (theme, name) in [
        (ThemeSetting::Dark, "stashes-dark"),
        (ThemeSetting::Light, "stashes-light"),
    ] {
        let (image, _) = at_golden_now(|| {
            render_app(theme, Some(&repo), |shell, window, cx| {
                shell.navigate(Screen::Stashes, window, cx);
            })
        });
        save(name, &image);
        assert_golden(name, &image);
    }
}

#[test]
fn no_stashes() {
    if !can_render() {
        return;
    }
    let repo = TestRepo::script("write README.md base\ncommit Initial commit");
    let (image, colors) = render_app(ThemeSetting::Dark, Some(&repo), |shell, window, cx| {
        shell.navigate(Screen::Stashes, window, cx);
    });
    let name = "stashes-empty-dark";
    save(name, &image);
    // The sheet holds only the empty state's heading and hint, centred in it: no list, no
    // divider, no detail pane on either side of them.
    assert_inked(
        name,
        "the empty heading",
        &image,
        760..900,
        416..440,
        colors.text_primary,
        colors.bg_panel,
        40,
    );
    for (xs, ys) in [
        (240..700, 60..860),
        (960..1420, 60..860),
        (240..1420, 60..400),
    ] {
        let area = xs.len() * ys.len();
        let plain = count_matching(&image, xs, ys, colors.bg_panel);
        assert_eq!(
            plain, area,
            "{name}: the sheet draws more than the empty state"
        );
    }
}
