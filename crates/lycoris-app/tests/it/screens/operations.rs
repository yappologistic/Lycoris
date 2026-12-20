//! Renders of the operation banner, the Changes screen with conflicts, the rebase editor and
//! the merge picker.

use std::fmt::Write as _;

use gpui::{Action as _, Entity};
use lycoris_app::operations::MergeIntoCurrent;
use lycoris_app::rebase_editor::RebaseEditor;
use lycoris_app::{AppState, Screen};
use lycoris_git::Verb;
use lycoris_state::Placement;
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;

use super::{
    HEIGHT, WIDTH, assert_band, assert_color, assert_inked, can_render, matches, pixel, render_app,
    save,
};

/// The point in the sheet's top banner where its tint shows, clear of its text and buttons.
const BANNER: (u16, u16) = (WIDTH / 2 + 200, 40 + 20);

/// A merge of `feature` into `main` stopped on two files, started outside the app.
const MERGE_STOPPED: &str = "write README.md base
write src/lib.rs base
write src/parser.rs base
commit Initial commit
branch feature
switch feature
write src/lib.rs feature
write src/parser.rs feature
commit Parse quoted strings
switch main
write src/lib.rs main
write src/parser.rs main
commit Handle empty input
git! merge --no-edit feature";

/// A branch with five commits above `main`, one of them a `fixup!`.
const HISTORY: &str = "git config rebase.autoSquash true
write README.md base
commit Initial commit
branch feature
switch feature
write src/parser.rs one
commit Add the tokenizer
write src/parser.rs two
commit Parse quoted strings
write src/tokens.rs three
commit Name the token kinds
write src/parser.rs two fixed
commit fixup! Add the tokenizer
write src/errors.rs four
commit Report errors with spans
write src/scratch.rs five
commit WIP debugging output";

/// Branches to merge: `feature` diverged from `main`, plus a few more.
const BRANCHES: &str = "write README.md base
commit Initial commit
branch feature/quoted-strings
branch fix/empty-input
branch release/0.2
switch feature/quoted-strings
write src/parser.rs feature
commit Parse quoted strings
write src/tokens.rs feature
commit Name the token kinds
switch main
write CHANGELOG.md main
commit Update the changelog";

/// The active repository's model.
fn active_model(cx: &gpui::App) -> Entity<lycoris_state::RepositoryModel> {
    AppState::global(cx)
        .workspace
        .read(cx)
        .active(cx)
        .cloned()
        .unwrap()
}

#[test]
fn operation_banner_and_conflicts() {
    if !can_render() {
        return;
    }
    let repo = TestRepo::script(MERGE_STOPPED);
    for (name, theme) in [
        ("operation-banner-dark", ThemeSetting::Dark),
        ("operation-banner-light", ThemeSetting::Light),
    ] {
        let (image, colors) = render_app(theme, Some(&repo), |shell, window, cx| {
            let banner = AppState::global(cx)
                .notices
                .read(cx)
                .notices()
                .iter()
                .find(|notice| notice.placement == Placement::Banner)
                .map(|notice| notice.title.to_string());
            assert_eq!(
                banner.as_deref(),
                Some("Merging feature into main: 2 files have conflicts")
            );
            shell.navigate(Screen::Stashes, window, cx);
        });
        save(name, &image);
        // The banner shows on another screen too, in the warning tint, with "Resolve
        // conflicts" as its filled primary button before "Abort merge".
        assert_color(name, "banner", &image, BANNER, colors.warning_subtle);
        assert_inked(
            name,
            "the Resolve conflicts button",
            &image,
            1150..1300,
            44..76,
            colors.primary_bg,
            colors.warning_subtle,
            1_000,
        );
    }
}

/// The Changes screen of a merge that stopped on two files, as the app shows it after
/// "Resolve conflicts": the conflict panel above the list, the first file selected and its
/// diff beside it, against main with the markers and feature's lines added.
#[test]
fn conflicted_changes_in_both_themes() {
    if !can_render() {
        return;
    }
    let repo = TestRepo::script(MERGE_STOPPED);
    for (name, theme) in [
        ("conflicts-dark", ThemeSetting::Dark),
        ("conflicts-light", ThemeSetting::Light),
    ] {
        let (image, colors) = render_app(theme, Some(&repo), |shell, window, cx| {
            shell.navigate(Screen::Changes, window, cx);
        });
        save(name, &image);
        // The operation's banner tops the sheet, and the list column (x 225 to 553) marks
        // each conflicted file in the danger colour.
        assert_color(name, "banner", &image, BANNER, colors.warning_subtle);
        assert_inked(
            name,
            "the conflict marks",
            &image,
            230..550,
            130..260,
            colors.danger,
            colors.bg_panel,
            15,
        );
        // The diff is a two-way one: the `=======` marker (the third line, under the hunk
        // header) is an added line, not raw combined-diff text.
        assert_color(
            name,
            "the added separator line",
            &image,
            (1000, 206),
            colors.diff_add_bg,
        );
    }
}

/// Thirty conflicted files from a stash beside one changed file: the conflicts panel takes at
/// most half the column and scrolls its rows, so the file list and the composer keep their
/// room.
#[test]
fn many_conflicts_in_both_themes() {
    if !can_render() {
        return;
    }
    let mut script = String::new();
    for i in 0..30 {
        writeln!(script, "write src/f{i:02}.rs base").unwrap();
    }
    script.push_str("commit Initial commit\n");
    for i in 0..30 {
        writeln!(script, "write src/f{i:02}.rs stashed").unwrap();
    }
    script.push_str("git stash push\n");
    for i in 0..30 {
        writeln!(script, "write src/f{i:02}.rs committed").unwrap();
    }
    script.push_str("commit Second commit\ngit! stash apply\nwrite notes.txt notes");
    let repo = TestRepo::script(&script);
    for (name, theme) in [
        ("conflicts-many-dark", ThemeSetting::Dark),
        ("conflicts-many-light", ThemeSetting::Light),
    ] {
        let (image, colors) = render_app(theme, Some(&repo), |shell, window, cx| {
            shell.navigate(Screen::Changes, window, cx);
        });
        save(name, &image);
        // The list column runs from x 225 to 553: the conflict marks fill the panel at its
        // top, and none show in the lower half, which the file list and composer keep.
        assert_inked(
            name,
            "the conflict marks",
            &image,
            230..550,
            100..450,
            colors.danger,
            colors.bg_panel,
            60,
        );
        let below = super::inked(&image, 230..550, 500..860, colors.danger, colors.bg_panel);
        assert_eq!(below, 0, "{name}: no conflict row below half the column");
        // The rows overflow, so the scrollbar's thumb stays drawn at their right edge while
        // the pointer is elsewhere.
        let thumb = super::count_matching(&image, 532..548, 100..450, colors.border_strong);
        assert!(
            thumb > 300,
            "{name}: the conflicts scrollbar's thumb shows ({thumb} pixels)"
        );
    }
}

#[test]
fn rebase_editor_in_both_themes() {
    if !can_render() {
        return;
    }
    let repo = TestRepo::script(HISTORY);
    let base = repo.rev_parse("main");
    for (name, theme) in [
        ("rebase-editor-dark", ThemeSetting::Dark),
        ("rebase-editor-light", ThemeSetting::Light),
    ] {
        let base = base.clone();
        let (image, colors) = render_app(theme, Some(&repo), move |_, window, cx| {
            let model = active_model(cx);
            let repository = model.read(cx).repository().cloned().unwrap();
            let mut plan = repository
                .history_plan(Some(base.parse().unwrap()))
                .unwrap();
            // Rows: tokenizer, its fixup, quoted strings, token kinds, errors, WIP.
            plan.items[2].verb = Verb::Reword("Parse quoted and escaped strings".to_owned());
            plan.items[3].verb = Verb::Squash;
            plan.items[5].verb = Verb::Drop;
            window.defer(cx, move |window, cx| {
                RebaseEditor::open(model, "feature".into(), plan, window, cx);
            });
        });
        save(name, &image);
        check_dialog(name, &image, &colors, (700, 530));
        // The plan's first row has the keyboard highlight (sampled right of its subject),
        // and the dropped commit's verb, the last row's, is in the danger colour.
        assert_band(
            name,
            "highlighted row",
            &image,
            745,
            340..520,
            colors.accent_subtle_raised,
            24..=32,
        );
        assert_inked(
            name,
            "the drop verb",
            &image,
            385..425,
            494..510,
            colors.danger,
            colors.bg_raised,
            30,
        );
    }
}

/// A dialog is open: raised at `inside` (a point clear of its text), with the scrim dimming
/// the sheet.
fn check_dialog(
    name: &str,
    image: &image::RgbaImage,
    colors: &lycoris_theme::Colors,
    inside: (u16, u16),
) {
    assert_color(name, "dialog", image, inside, colors.bg_raised);
    let corner = pixel(image, WIDTH - 60, HEIGHT - 60);
    assert!(
        !matches(corner, colors.bg_panel),
        "{name}: the scrim does not cover the sheet ({corner:?})"
    );
}

#[test]
fn merge_picker_light() {
    if !can_render() {
        return;
    }
    let repo = TestRepo::script(BRANCHES);
    let (image, colors) = render_app(ThemeSetting::Light, Some(&repo), |_, window, cx| {
        let action = MergeIntoCurrent {
            branch: Some("feature/quoted-strings".to_owned()),
        };
        window.dispatch_action(action.boxed_clone(), cx);
    });
    let name = "merge-picker-light";
    save(name, &image);
    check_dialog(name, &image, &colors, (900, 500));
    // The branch the action named is preselected: the first row of the list is highlighted
    // and the merge button is enabled, filled as the primary action.
    let (top, _) = assert_band(
        name,
        "highlighted branch",
        &image,
        900,
        376..476,
        colors.accent_subtle_raised,
        24..=32,
    );
    assert!(
        top < 390,
        "{name}: the highlighted branch (y {top}) is not the first"
    );
    assert_inked(
        name,
        "the merge button",
        &image,
        700..990,
        558..588,
        colors.primary_bg,
        colors.bg_raised,
        3_000,
    );
}
