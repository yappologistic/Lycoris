//! Renders of "Split commit…": its files, their diff and the two messages, in the reference
//! window and in the smallest one.

use lycoris_app::AppState;
use lycoris_app::history::SplitCommitSheet;
use lycoris_store::ThemeSetting;
use lycoris_testkit::TestRepo;

use super::{can_render, count_matching, render_app_sized, save};

/// A commit that does two things in one file and adds another.
const TWO_THINGS: &str = "
    printf src/parser.rs fn\\x20parse()\\x20{\\n\\x20\\x20\\x20\\x20one();\\n}\\n\\n\\n\\n\\n\\n\\n\\nfn\\x20done()\\x20{\\n\\x20\\x20\\x20\\x20old();\\n}\\n
    commit Add the parser
    printf src/parser.rs fn\\x20parse()\\x20{\\n\\x20\\x20\\x20\\x20one();\\n\\x20\\x20\\x20\\x20two();\\n}\\n\\n\\n\\n\\n\\n\\n\\nfn\\x20done()\\x20{\\n\\x20\\x20\\x20\\x20new();\\n}\\n
    write src/tokens.rs pub struct Token;
    commit Parse two things and rename the end";

#[test]
fn split_commit_sheet() {
    if !can_render() {
        return;
    }
    let repo = TestRepo::script(TWO_THINGS);
    let commit = repo.rev_parse("HEAD").parse().unwrap();
    for (name, theme, (width, height)) in [
        ("split-commit-dark", ThemeSetting::Dark, (1440, 900)),
        ("split-commit-light-800", ThemeSetting::Light, (800, 500)),
    ] {
        let (image, colors) =
            render_app_sized(theme, Some(&repo), &[], (width, height), |_, window, cx| {
                let workspace = AppState::global(cx).workspace.clone();
                let model = workspace.read(cx).active(cx).cloned().unwrap();
                SplitCommitSheet::open(&model, commit, window, cx);
            });
        save(name, &image);
        // The first file's added lines are drawn in the diff beside the file list.
        let added = count_matching(&image, width / 2..width, 0..height, colors.diff_add_bg);
        assert!(added > 1000, "{name}: {added} pixels of added lines");
    }
}
