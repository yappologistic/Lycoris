//! The review composer open under lines of a pull request's Files tab,
//! golden in both themes: README.md of #1347 with new lines 2–3 picked, the composer under
//! line 3 ("Suggest change", Cancel, "Add review comment"; "Add single comment" while no
//! review is pending), and the range's attention marks in the gutter.

use std::cell::Cell;
use std::rc::Rc;

use gpui::Window;
use lycoris_app::pull_request_list::DetailTab;
use lycoris_app::pull_request_list::detail::files::PullFilesEvent;
use lycoris_store::ThemeSetting;
use lycoris_ui::LineRef;

use super::golden::assert_golden;
use super::pull_request_detail::{exchanges, render_scene};
use super::{can_render, save};
use crate::line_comments::pending_read;
use crate::pull_files::github_files_tab;

fn the_line_composer(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    // The conversation's reads are `exchanges()`'s; from the Files tab's own reads, only
    // those from its second probe of the pull request on (its listing and viewed marks).
    let tab = github_files_tab();
    let second_probe = tab
        .iter()
        .skip(1)
        .position(|exchange| Some(exchange) == tab.first())
        .map_or(tab.len(), |index| index + 1);
    let mut all = exchanges();
    all.extend(tab.into_iter().skip(second_probe));
    all.push(pending_read(None));
    let image = render_scene(theme, &all, |screen, window: &mut Window, cx| {
        let Some(detail) = screen.read(cx).detail().cloned() else {
            return;
        };
        let files = detail.read(cx).files().clone();
        let opened = Rc::new(Cell::new(false));
        window
            .subscribe(
                &files,
                cx,
                move |files, event: &PullFilesEvent, window, cx| {
                    if let PullFilesEvent::FileShown { path } = event
                        && path == "README.md"
                        && !opened.replace(true)
                    {
                        files.update(cx, |files, cx| {
                            files.open_comment(LineRef::new(2), LineRef::new(3), window, cx);
                        });
                    }
                },
            )
            .detach();
        detail.update(cx, |detail, cx| {
            detail.show_tab(DetailTab::Files, window, cx);
        });
        files.update(cx, |files, cx| files.select("README.md", cx));
    });
    save(name, &image);
    assert_golden(name, &image);
}

#[test]
fn the_line_composer_dark() {
    the_line_composer(ThemeSetting::Dark, "pr-line-comment-dark");
}

#[test]
fn the_line_composer_light() {
    the_line_composer(ThemeSetting::Light, "pr-line-comment-light");
}
