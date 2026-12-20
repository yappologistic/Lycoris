//! Renders of the branches feature: the Branches screen in both themes
//! (golden), the switcher on its Branches and Tags tabs, the sync button in each of its states,
//! and the refused-push banner.

use gpui::Action as _;
use image::{GenericImageView as _, RgbaImage};
use lycoris_app::Screen;
use lycoris_app::branches::Switch;
use lycoris_app::sync::Push;
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;

use super::golden::at_golden_now;
use super::{
    HEIGHT, WIDTH, assert_band, assert_color, assert_golden, assert_inked, assert_tab_selected,
    can_render, render_app, save,
};

/// The rows of the switcher popover's tab strip where the selected tab's underline lies.
const TAB_UNDERLINE: std::ops::Range<u16> = 76..86;

/// Columns through the switcher's tab labels: Branches, then Tags.
const BRANCHES_TAB: u16 = 266;
const TAGS_TAB: u16 = 331;

/// A bare remote with `main`, `release-0.3`, `fix/auth-refresh` and tags, and a clone on
/// `fetch-scheduler`, two commits ahead of its upstream; `feature/diff-pane` was never
/// published and `old-experiment`'s upstream is gone.
pub(super) fn project() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run(
        "write README.md # lycoris
        write src/lib.rs pub fn run() {}
        commit Initial commit
        tag v0.1.0
        write src/fetch.rs pub fn fetch() {}
        commit Add the fetch loop
        git tag -a v0.2.0 -m 'Fetch loop'
        git push -q origin HEAD --tags
        git push -q origin HEAD:release-0.3
        branch fix/auth-refresh
        switch fix/auth-refresh
        write src/auth.rs pub fn refresh() {}
        commit Refresh tokens before they expire
        git push -q origin fix/auth-refresh
        switch main",
    );
    let repo = TestRepo::clone_of(&origin);
    repo.run(
        "branch old-experiment
        git push -q -u origin old-experiment
        git push -q origin --delete old-experiment
        git fetch -q --prune
        branch feature/diff-pane
        switch feature/diff-pane
        write src/diff.rs pub struct DiffPane;
        commit Split the diff pane out
        switch main
        branch fetch-scheduler
        switch fetch-scheduler
        git push -q -u origin fetch-scheduler
        write src/scheduler.rs pub fn schedule() {}
        commit Schedule fetches on an interval
        write src/scheduler.rs pub fn schedule() { backoff() }
        commit Back off after a failed fetch",
    );
    (origin, repo)
}

#[test]
fn branches_in_both_themes() {
    if !can_render() {
        return;
    }
    let (_origin, repo) = project();
    for (theme, name) in [
        (ThemeSetting::Dark, "branches-dark"),
        (ThemeSetting::Light, "branches-light"),
    ] {
        // Seen at the golden moment, so the branch ages read the same on every run.
        let (image, colors) = at_golden_now(|| {
            render_app(theme, Some(&repo), |shell, window, cx| {
                shell.navigate(Screen::Branches, window, cx);
            })
        });
        save(name, &image);
        super::assert_sheet_corners(name, &image, &colors);
        assert_golden(name, &image);
    }
}

#[test]
fn the_switcher_on_both_tabs() {
    if !can_render() {
        return;
    }
    let (_origin, repo) = project();
    let (image, colors) = render_app(ThemeSetting::Dark, Some(&repo), |_, window, cx| {
        window.dispatch_action(Switch.boxed_clone(), cx);
    });
    save("switcher-branches-dark", &image);
    check_switcher(
        "switcher-branches-dark",
        &image,
        &colors,
        BRANCHES_TAB,
        TAGS_TAB,
    );

    let (image, colors) = render_app(ThemeSetting::Light, Some(&repo), |_, window, cx| {
        window.dispatch_action(Switch.boxed_clone(), cx);
        // The popover opens once the switch action has run; the tab key goes to it after.
        cx.spawn_in(window, async move |_, cx| {
            cx.update(|window, cx| {
                if let Ok(next) = cx.build_action("branch_switcher::NextTab", None) {
                    window.dispatch_action(next, cx);
                }
            })
            .ok();
        })
        .detach();
    });
    save("switcher-tags-light", &image);
    check_switcher(
        "switcher-tags-light",
        &image,
        &colors,
        TAGS_TAB,
        BRANCHES_TAB,
    );
}

/// The switcher popover is open on the tab over column `selected` (not the one over `other`),
/// and its list highlights one row: the current branch, or the newest tag.
fn check_switcher(
    name: &str,
    image: &RgbaImage,
    colors: &lycoris_theme::Colors,
    selected: u16,
    other: u16,
) {
    assert_tab_selected(name, image, TAB_UNDERLINE, selected, &[other], colors);
    // Right of every label in the popover (x 224 to 634), below the filter field.
    assert_band(
        name,
        "highlighted row",
        image,
        500,
        116..340,
        colors.accent_subtle_raised,
        24..=32,
    );
}

/// The title-bar strip holding the branch switcher and the sync button.
const STRIP: (u32, u32, u32, u32) = (STRIP_X, 0, STRIP_WIDTH, STRIP_HEIGHT);
const STRIP_X: u32 = 224;
const STRIP_WIDTH: u32 = 320;
const STRIP_HEIGHT: u32 = 44;

/// The repositories behind each state of the sync button, in the order the design lists them.
fn sync_states() -> Vec<(TestRepo, Option<TestRepo>)> {
    // No remote: Publish repository.
    let unpublished = TestRepo::script("write README.md hello\ncommit Initial commit");

    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write README.md hello\ncommit Initial commit\ngit push -q origin HEAD");

    // A branch without upstream: Publish branch.
    let local = TestRepo::clone_of(&origin);
    local.run("branch fetch-scheduler\nswitch fetch-scheduler\nwrite a.txt a\ncommit Local work");

    // Two commits ahead: ↑ 2 Push.
    let ahead = TestRepo::clone_of(&origin);
    ahead.run("write a.txt a\ncommit One\nwrite a.txt b\ncommit Two");

    // In step: Fetch.
    let in_step = TestRepo::clone_of(&origin);

    // Three behind (and one ahead): ↓ 3 ↑ 1 Pull.
    let behind = TestRepo::clone_of(&origin);
    seed.run(
        "write b.txt 1\ncommit Remote one\nwrite b.txt 2\ncommit Remote two\n\
         write b.txt 3\ncommit Remote three\ngit push -q origin HEAD",
    );
    behind.run("write c.txt mine\ncommit Mine\ngit fetch -q");

    vec![
        (unpublished, None),
        (local, None),
        (ahead, None),
        (in_step, None),
        (behind, Some(seed)),
    ]
}

#[test]
fn the_sync_button_in_every_state() {
    if !can_render() {
        return;
    }
    let states = sync_states();
    let mut strips = Vec::new();
    let mut row = RgbaImage::new(
        STRIP_WIDTH * u32::try_from(states.len()).unwrap(),
        STRIP_HEIGHT,
    );
    for (index, (repo, _keep)) in states.iter().enumerate() {
        let (image, _) = render_app(ThemeSetting::Dark, Some(repo), |_, _, _| {});
        let (x, y, width, height) = STRIP;
        let strip = image.view(x, y, width, height).to_image();
        image::imageops::replace(
            &mut row,
            &strip,
            i64::from(STRIP_WIDTH) * i64::try_from(index).unwrap(),
            0,
        );
        strips.push(strip);
    }
    save("sync-button-states-dark", &row);
    // Each repository state shows its own button: no two strips are alike. (The first four
    // states share the branch name `main`, so only the button tells them apart.)
    for (a, first) in strips.iter().enumerate() {
        for (b, second) in strips.iter().enumerate().skip(a + 1) {
            let differing = first
                .pixels()
                .zip(second.pixels())
                .filter(|(p, q)| p.0.iter().zip(q.0).any(|(&x, y)| x.abs_diff(y) > 24))
                .count();
            assert!(
                differing > 100,
                "sync-button-states-dark: states {a} and {b} draw the same button \
                 ({differing} pixels differ)"
            );
        }
    }
}

#[test]
fn a_refused_push() {
    if !can_render() {
        return;
    }
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write README.md hello\ncommit Initial commit\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    repo.run("write src/fetch.rs pub fn fetch() {}\ncommit Add the fetch loop");
    seed.run(
        "write src/lib.rs pub fn run() {}\ncommit Someone else's work\ngit push -q origin HEAD",
    );
    // The Branches screen hosts the repository's banners.
    let (image, colors) = render_app(ThemeSetting::Light, Some(&repo), |shell, window, cx| {
        shell.navigate(Screen::Branches, window, cx);
        window.dispatch_action(Push.boxed_clone(), cx);
    });
    let name = "push-rejected-light";
    save(name, &image);
    // A danger banner spans the sheet's top, 40 px high, with Pull as its filled primary
    // button at the right end, before the close button.
    assert_color(
        name,
        "banner",
        &image,
        (WIDTH / 2 + 200, 40 + 20),
        colors.danger_subtle,
    );
    assert_inked(
        name,
        "the Pull button",
        &image,
        WIDTH - 140..WIDTH - 40,
        44..76,
        colors.primary_bg,
        colors.danger_subtle,
        400,
    );
    // Below the banner the sheet is plain again.
    assert_color(
        name,
        "sheet",
        &image,
        (WIDTH - 100, HEIGHT / 2),
        colors.bg_panel,
    );
}
