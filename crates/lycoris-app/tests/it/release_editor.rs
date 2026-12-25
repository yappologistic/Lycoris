//! Creating, editing and deleting releases from the Releases screen: what the dialog
//! sends, what it shows when GitHub refuses, and that the list is read again after each
//! confirmed write. Every exchange is strict: each write's body is asserted whole.

use gpui::{Entity, Focusable as _, Modifiers, TestAppContext, VisualTestContext};
use lycoris_app::releases::{ReleaseEditor, SaveKind};
use lycoris_github::ReplayTransport;
use lycoris_testkit::TestRepo;
use serde_json::{Value, json};

use crate::blame::{dialog, settle};
use crate::code::{release, releases_page};
use crate::pull_requests::{ORIGIN, exchange};
use crate::repositories::{open_app, sign_in, viewer};
use crate::support::{TestApp, notices};

pub(crate) const RELEASES: &str = "https://api.github.com/repos/ada/widgets/releases";

/// The conditional probe of the newest release ([`ReleasesScope`]'s), answering `etag`.
pub(crate) fn probe(etag: &str) -> String {
    let mut answer = json!({ "response": {
        "status": 200, "headers": { "etag": etag }, "body": [{ "id": 1 }]
    } });
    answer["request"] = json!({ "method": "GET", "url": format!("{RELEASES}?per_page=1") });
    answer.to_string()
}

/// A release node of the list with its REST id.
pub(crate) fn listed(tag: &str, name: &str, id: u64, draft: bool) -> Value {
    let mut node = release(
        tag,
        name,
        Some("Notes."),
        json!({ "totalCount": 0, "nodes": [] }),
    );
    node["databaseId"] = json!(id);
    node["isDraft"] = json!(draft);
    node
}

/// The app over a clone of ada/widgets with tag `v1.0.0`, signed in, on the Releases screen,
/// serving `exchanges` after the list's first read.
fn releases_shown(
    first: Vec<Value>,
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (
    TestApp,
    std::sync::Arc<ReplayTransport>,
    &mut VisualTestContext,
) {
    let repo = TestRepo::script("write a.txt one\ncommit First\ngit tag v1.0.0");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    let mut all = vec![
        viewer(),
        probe("W/\"r1\""),
        releases_page(None, first, None),
    ];
    all.extend(exchanges);
    let (app, transport, cx) = open_app(Some(repo), &all, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    (app, transport, cx)
}

pub(crate) fn click(selector: &'static str, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    settle(cx);
}

pub(crate) fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector).is_some()
}

pub(crate) fn editor(app: &TestApp, cx: &mut VisualTestContext) -> Entity<ReleaseEditor> {
    dialog::<ReleaseEditor>(app, cx).expect("the release dialog is open")
}

/// The whole JSON body of every `method` request to `url`.
pub(crate) fn bodies(transport: &ReplayTransport, method: &str, url: &str) -> Vec<Value> {
    transport
        .requests()
        .iter()
        .filter(|request| request.method().as_str() == method && request.url().as_str() == url)
        .map(|request| serde_json::from_slice(request.body_bytes()).unwrap_or(Value::Null))
        .collect()
}

pub(crate) fn notice_titles(cx: &mut VisualTestContext) -> Vec<String> {
    let center = notices(cx);
    center.read_with(cx, |center, _| {
        center
            .notices()
            .iter()
            .map(|notice| notice.title.to_string())
            .collect()
    })
}

#[gpui::test]
fn a_new_release_on_a_new_tag_is_published_with_generated_notes(cx: &mut TestAppContext) {
    let old = listed("v1.0.0", "Widgets 1.0", 10, false);
    let generated = "## What's Changed\n* Spin faster by @ada in #7";
    let created = json!({
        "id": 11, "tag_name": "v1.1.0", "name": "Widgets 1.1", "draft": false,
        "prerelease": true, "html_url": "https://github.com/ada/widgets/releases/tag/v1.1.0"
    });
    let (app, transport, cx) = releases_shown(
        vec![old.clone()],
        vec![
            exchange(
                json!({ "method": "POST", "url": format!("{RELEASES}/generate-notes"),
                        "body": { "tag_name": "v1.1.0" } }),
                200,
                json!({ "name": "v1.1.0", "body": generated }),
            ),
            exchange(
                json!({ "method": "POST", "url": RELEASES, "body": { "tag_name": "v1.1.0" } }),
                201,
                created,
            ),
            // The confirmed write reads the list again.
            probe("W/\"r2\""),
            releases_page(
                None,
                vec![listed("v1.1.0", "Widgets 1.1", 11, false), old],
                None,
            ),
        ],
        cx,
    );

    click("releases-new", cx);
    let form = editor(&app, cx);
    assert!(!form.read_with(cx, |form, _| form.is_editing()));
    // The tag field has the keyboard.
    cx.simulate_input("v1.1.0");
    settle(cx);
    assert!(
        drawn("release-target", cx),
        "a tag the clone lacks asks where to make it"
    );
    let target = form.read_with(cx, |form, _| form.target_field().clone());
    target.update(cx, |field, cx| field.set_text("main", cx));

    click("release-generate-notes", cx);
    let (title, notes) = form.read_with(cx, |form, cx| {
        (
            form.title_field().read(cx).text().to_owned(),
            form.notes_field().read(cx).text().to_owned(),
        )
    });
    assert_eq!(
        (title.as_str(), notes.as_str()),
        ("v1.1.0", generated),
        "GitHub's notes fill the empty title and notes"
    );
    assert_eq!(
        bodies(&transport, "POST", &format!("{RELEASES}/generate-notes")),
        [json!({ "tag_name": "v1.1.0", "target_commitish": "main" })]
    );

    let title_field = form.read_with(cx, |form, _| form.title_field().clone());
    title_field.update(cx, |field, cx| field.set_text("Widgets 1.1", cx));
    click("release-prerelease", cx);
    assert_eq!(
        form.read_with(cx, |form, _| form.save_kind()),
        SaveKind::Publish
    );
    click("release-save", cx);

    assert_eq!(
        bodies(&transport, "POST", RELEASES),
        [json!({
            "tag_name": "v1.1.0", "target_commitish": "main", "name": "Widgets 1.1",
            "body": generated, "draft": false, "prerelease": true
        })]
    );
    assert!(
        dialog::<ReleaseEditor>(&app, cx).is_none(),
        "saved: the dialog closed"
    );
    assert!(
        notice_titles(cx).contains(&"Published v1.1.0".to_owned()),
        "{:?}",
        notice_titles(cx)
    );
    let screen = app
        .shell
        .read_with(cx, |shell, _| {
            shell.screen_view(lycoris_app::Screen::Releases)
        })
        .and_then(|view| {
            view.downcast::<lycoris_app::releases::ReleasesScreen>()
                .ok()
        })
        .expect("the Releases screen");
    let tags: Vec<String> = screen.read_with(cx, |screen, cx| {
        screen
            .releases(cx)
            .into_iter()
            .map(|release| release.tag)
            .collect()
    });
    assert_eq!(tags, ["v1.1.0", "v1.0.0"], "the list was read again");
}

#[gpui::test]
fn a_tag_that_already_has_a_release_is_refused_in_words_and_the_form_stays(
    cx: &mut TestAppContext,
) {
    let (app, transport, cx) = releases_shown(
        Vec::new(),
        vec![exchange(
            json!({ "method": "POST", "url": RELEASES, "body": { "tag_name": "v1.0.0" } }),
            422,
            json!({
                "message": "Validation Failed",
                "errors": [{ "resource": "Release", "code": "already_exists", "field": "tag_name" }]
            }),
        )],
        cx,
    );
    click("releases-new", cx);
    let form = editor(&app, cx);
    cx.simulate_input("v1.0.0");
    settle(cx);
    assert!(
        !drawn("release-target", cx),
        "the clone's own tag needs no target: its commit is sent"
    );
    click("release-save", cx);

    let commit = app.repo().rev_parse("v1.0.0");
    assert_eq!(
        bodies(&transport, "POST", RELEASES),
        [json!({
            "tag_name": "v1.0.0", "target_commitish": commit, "name": "", "body": "",
            "draft": false, "prerelease": false
        })]
    );
    assert_eq!(
        form.read_with(cx, |form, _| form.error().map(ToString::to_string)),
        Some(
            "This tag already has a release. Edit that release, or choose another tag.".to_owned()
        )
    );
    assert!(drawn("release-error", cx));
    assert!(
        dialog::<ReleaseEditor>(&app, cx).is_some(),
        "refused: the form stays to be fixed"
    );
}

/// Editing a release whose tag the clone has too (the usual case) sends what the form shows
/// and no target: the edit used to send the clone's commit of that tag, which moved where a
/// draft's tag would be made and could be refused for a commit GitHub lacks, with no target
/// field in the form to fix it.
#[gpui::test]
fn editing_a_release_whose_tag_the_clone_has_sends_no_target(cx: &mut TestAppContext) {
    let first = listed("v1.0.0", "Widgets 1.0", 10, false);
    let renamed = listed("v1.0.0", "Widgets 1.0 (stable)", 10, false);
    let (app, transport, cx) = releases_shown(
        vec![first],
        vec![
            exchange(
                json!({ "method": "PATCH", "url": format!("{RELEASES}/10"),
                        "body": { "tag_name": "v1.0.0" } }),
                200,
                json!({
                    "id": 10, "tag_name": "v1.0.0", "name": "Widgets 1.0 (stable)",
                    "draft": false,
                    "html_url": "https://github.com/ada/widgets/releases/tag/v1.0.0"
                }),
            ),
            probe("W/\"r2\""),
            releases_page(None, vec![renamed], None),
        ],
        cx,
    );

    click("release-edit-0", cx);
    let form = editor(&app, cx);
    assert!(form.read_with(cx, |form, _| form.is_editing()));
    assert!(
        !drawn("release-target", cx),
        "its own tag: nothing asks where to make it"
    );
    assert_eq!(
        form.read_with(cx, |form, _| form.save_kind()),
        SaveKind::Update
    );
    let title = form.read_with(cx, |form, _| form.title_field().clone());
    title.update(cx, |field, cx| field.set_text("Widgets 1.0 (stable)", cx));
    click("release-save", cx);

    assert_eq!(
        bodies(&transport, "PATCH", &format!("{RELEASES}/10")),
        [json!({ "tag_name": "v1.0.0", "name": "Widgets 1.0 (stable)" })],
        "the clone has v1.0.0, and still no target is sent; only the title changed, so the \
         notes, draft and pre-release are not sent (a change made on GitHub meanwhile stays)"
    );
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none());
    assert!(
        notice_titles(cx).contains(&"Updated v1.0.0".to_owned()),
        "{:?}",
        notice_titles(cx)
    );
}

#[gpui::test]
fn editing_a_draft_publishes_it_and_deleting_asks_first(cx: &mut TestAppContext) {
    let draft = listed("v2.0.0", "Widgets 2", 7, true);
    let published = listed("v2.0.0", "Widgets 2.0", 7, false);
    let (app, transport, cx) = releases_shown(
        vec![draft],
        vec![
            exchange(
                json!({ "method": "PATCH", "url": format!("{RELEASES}/7"),
                        "body": { "tag_name": "v2.0.0" } }),
                200,
                json!({
                    "id": 7, "tag_name": "v2.0.0", "name": "Widgets 2.0", "draft": false,
                    "html_url": "https://github.com/ada/widgets/releases/tag/v2.0.0"
                }),
            ),
            probe("W/\"r2\""),
            releases_page(None, vec![published], None),
            exchange(
                json!({ "method": "DELETE", "url": format!("{RELEASES}/7") }),
                204,
                Value::Null,
            ),
            probe("W/\"r3\""),
            releases_page(None, Vec::new(), None),
        ],
        cx,
    );

    click("release-edit-0", cx);
    let form = editor(&app, cx);
    assert!(form.read_with(cx, |form, _| form.is_editing()));
    assert_eq!(
        form.read_with(cx, |form, cx| form.title_field().read(cx).text().to_owned()),
        "Widgets 2"
    );
    assert_eq!(
        form.read_with(cx, |form, _| form.save_kind()),
        SaveKind::SaveDraft
    );
    click("release-draft", cx);
    assert_eq!(
        form.read_with(cx, |form, _| form.save_kind()),
        SaveKind::Publish,
        "a draft turned off is published"
    );
    let title = form.read_with(cx, |form, _| form.title_field().clone());
    title.update(cx, |field, cx| field.set_text("Widgets 2.0", cx));
    // The keyboard saves too: Ctrl+Enter from the title field the dialog focused.
    cx.simulate_keystrokes("ctrl-enter");
    settle(cx);
    assert_eq!(
        bodies(&transport, "PATCH", &format!("{RELEASES}/7")),
        [json!({ "tag_name": "v2.0.0", "name": "Widgets 2.0", "draft": false })],
        "its own tag: no target; only the fields changed"
    );
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none());
    assert!(notice_titles(cx).contains(&"Published v2.0.0".to_owned()));

    // Delete from the editor: it asks first, and only agreeing sends anything.
    click("release-edit-0", cx);
    click("release-delete", cx);
    assert!(drawn("confirm-dialog", cx), "deleting asks first");
    assert_eq!(
        bodies(&transport, "DELETE", &format!("{RELEASES}/7")).len(),
        0
    );
    click("confirm-accept", cx);
    assert_eq!(
        bodies(&transport, "DELETE", &format!("{RELEASES}/7")).len(),
        1
    );
    assert!(
        notice_titles(cx).contains(&"Deleted release v2.0.0".to_owned()),
        "{:?}",
        notice_titles(cx)
    );
    assert!(drawn("releases-empty", cx), "the list was read again");
}

/// A release's menu acts on the release it was opened on, even when a poll while it is open
/// puts a new release in that row: "Edit release…" opens the editor on the same
/// release, not on its new neighbour.
#[gpui::test]
fn a_release_menu_edits_its_own_release_after_a_refresh_moves_the_rows(cx: &mut TestAppContext) {
    let older = listed("v1.0.0", "Widgets 1", 7, false);
    let newer = listed("v1.1.0", "Widgets 1.1", 9, false);
    // The poll's conditional probe finds a newer release; the CI badge polls meanwhile.
    let poll = std::time::Duration::from_secs(10 * 60 + 1);
    let published = json!({
        "request": { "method": "GET", "url": format!("{RELEASES}?per_page=1"),
                     "headers": { "if-none-match": "W/\"r1\"" } },
        "response": { "status": 200, "headers": { "etag": "W/\"r2\"" }, "body": [{ "id": 9 }] }
    });
    let mut exchanges = vec![
        published.to_string(),
        releases_page(None, vec![newer, older.clone()], None),
    ];
    exchanges.extend(crate::code::badge_polls(poll));
    let (app, transport, cx) = releases_shown(vec![older], exchanges, cx);

    cx.update(|window, _| window.refresh());
    settle(cx);
    let head = cx
        .debug_bounds("release-head-0")
        .expect("the release is drawn");
    cx.simulate_mouse_down(head.center(), gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(head.center(), gpui::MouseButton::Right, Modifiers::none());
    settle(cx);
    let screen = crate::code::releases_screen(&app, cx);
    assert!(
        screen.read_with(cx, |screen, _| screen.row_menu().is_some()),
        "the menu is open"
    );

    // A new release arrives while the menu is open (the list's ten-minute poll): row 0 is
    // now v1.1.0.
    cx.executor().advance_clock(poll);
    settle(cx);
    assert_eq!(
        screen.read_with(cx, |screen, cx| screen
            .releases(cx)
            .iter()
            .map(|release| release.tag.clone())
            .collect::<Vec<_>>()),
        ["v1.1.0", "v1.0.0"],
        "the poll brought the new release first; unanswered requests: {:?}",
        transport.unmatched()
    );
    assert!(
        screen.read_with(cx, |screen, _| screen.row_menu().is_some()),
        "the poll leaves the menu open"
    );

    let mut chose = false;
    for _ in 0..8 {
        let at = screen.read_with(cx, |screen, cx| {
            screen
                .row_menu()
                .and_then(|menu| menu.read(cx).highlighted_label())
        });
        if at.as_deref() == Some(lycoris_app::releases::EDIT_RELEASE) {
            cx.simulate_keystrokes("enter");
            settle(cx);
            chose = true;
            break;
        }
        cx.simulate_keystrokes("down");
        settle(cx);
    }
    assert!(
        chose,
        "the menu offers {:?}",
        lycoris_app::releases::EDIT_RELEASE
    );
    let form = editor(&app, cx);
    assert_eq!(
        form.read_with(cx, |form, cx| form.title_field().read(cx).text().to_owned()),
        "Widgets 1",
        "the editor is on the release the menu was opened on"
    );
}

/// The ten-minute poll's probe finding a newer release than etag `seen` (the list is read
/// again after it).
fn newer_release_probe(seen: &str) -> String {
    json!({
        "request": { "method": "GET", "url": format!("{RELEASES}?per_page=1"),
                     "headers": { "if-none-match": seen } },
        "response": { "status": 200, "headers": { "etag": "W/\"r2\"" }, "body": [{ "id": 9 }] }
    })
    .to_string()
}

/// The tags of the releases listed, in order.
pub(crate) fn listed_tags(app: &TestApp, cx: &mut VisualTestContext) -> Vec<String> {
    let screen = crate::code::releases_screen(app, cx);
    screen.read_with(cx, |screen, cx| {
        screen
            .releases(cx)
            .iter()
            .map(|release| release.tag.clone())
            .collect()
    })
}

/// The keyboard's cursor stays on its release when a poll puts a new release above it:
/// `Ctrl+Shift+G` (like Enter and the palette's edit and delete) acts on the release the
/// cursor was put on, not on the one that moved into its row.
#[gpui::test]
fn the_cursor_stays_on_its_release_when_a_refresh_moves_the_rows(cx: &mut TestAppContext) {
    let older = listed("v1.0.0", "Widgets 1", 7, false);
    let newer = listed("v1.1.0", "Widgets 1.1", 9, false);
    let poll = std::time::Duration::from_secs(10 * 60 + 1);
    let mut exchanges = vec![
        newer_release_probe("W/\"r1\""),
        releases_page(None, vec![newer, older.clone()], None),
    ];
    exchanges.extend(crate::code::badge_polls(poll));
    let (app, transport, cx) = releases_shown(vec![older], exchanges, cx);
    let screen = crate::code::releases_screen(&app, cx);
    let cursor = |cx: &mut VisualTestContext| screen.read_with(cx, |screen, _| screen.cursor());

    cx.simulate_keystrokes("down");
    settle(cx);
    assert_eq!(cursor(cx), Some(0), "the cursor is on v1.0.0");

    cx.executor().advance_clock(poll);
    settle(cx);
    assert_eq!(
        listed_tags(&app, cx),
        ["v1.1.0", "v1.0.0"],
        "the poll brought the new release first; unanswered requests: {:?}",
        transport.unmatched()
    );
    assert_eq!(
        cursor(cx),
        Some(1),
        "the cursor moved down with its release"
    );
    cx.simulate_keystrokes("ctrl-shift-g");
    settle(cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/ada/widgets/releases/tag/v1.0.0")
    );
}

/// Older pages continue the first page from the release that ended it. When a refresh ends
/// the first page with another release (here v1.1.0 was deleted on GitHub, so v0.9.0, the
/// first older release, moved up into the first page), they are dropped instead of listing
/// v0.9.0 twice, and "Show older releases" reads on from the new first page.
#[gpui::test]
fn older_releases_are_dropped_when_a_refresh_moves_the_end_of_the_first_page(
    cx: &mut TestAppContext,
) {
    let (newest, middle, oldest) = (
        listed("v1.1.0", "Widgets 1.1", 9, false),
        listed("v1.0.0", "Widgets 1", 7, false),
        listed("v0.9.0", "Widgets 0.9", 5, false),
    );
    let poll = std::time::Duration::from_secs(10 * 60 + 1);
    let repo = TestRepo::script("write a.txt one\ncommit First\ngit tag v1.0.0");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    let mut exchanges = vec![
        viewer(),
        probe("W/\"r1\""),
        releases_page(None, vec![newest, middle.clone()], Some("C1")),
        releases_page(Some("C1"), vec![oldest.clone()], None),
        newer_release_probe("W/\"r1\""),
        releases_page(None, vec![middle, oldest], Some("C2")),
    ];
    exchanges.extend(crate::code::badge_polls(poll));
    let (app, transport, cx) = open_app(Some(repo), &exchanges, None, cx);
    sign_in(cx);
    cx.run_until_parked();
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);

    click("releases-older", cx);
    assert_eq!(listed_tags(&app, cx), ["v1.1.0", "v1.0.0", "v0.9.0"]);

    cx.executor().advance_clock(poll);
    settle(cx);
    assert_eq!(
        listed_tags(&app, cx),
        ["v1.0.0", "v0.9.0"],
        "each release is listed once; unanswered requests: {:?}",
        transport.unmatched()
    );
    let screen = crate::code::releases_screen(&app, cx);
    assert!(
        screen.read_with(cx, lycoris_app::releases::ReleasesScreen::has_older),
        "older releases can be read again, after the new first page"
    );
}

/// Esc in the release form threw away the notes typed. They are kept as the other forms keep
/// theirs, per release, and "Discard" brings the release's own text back.
#[gpui::test]
fn a_release_form_closed_by_mistake_comes_back_as_typed(cx: &mut TestAppContext) {
    let first = listed("v1.0.0", "Widgets 1.0", 10, false);
    let (app, _transport, cx) = releases_shown(vec![first], Vec::new(), cx);
    let texts = |form: &Entity<ReleaseEditor>, cx: &mut VisualTestContext| {
        form.read_with(cx, |form, cx| {
            (
                form.title_field().read(cx).text().to_owned(),
                form.notes_field().read(cx).text().to_owned(),
            )
        })
    };

    click("release-edit-0", cx);
    let form = editor(&app, cx);
    let own = texts(&form, cx);
    assert!(!drawn("release-discard", cx), "nothing typed yet");
    let notes = form.read_with(cx, |form, _| form.notes_field().clone());
    notes.update_in(cx, |area, window, cx| {
        area.focus_handle(cx).focus(window, cx);
    });
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("An hour of writing");
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none());

    cx.dispatch_action(lycoris_app::releases::NewRelease);
    settle(cx);
    let new = editor(&app, cx);
    assert_eq!(
        texts(&new, cx),
        (String::new(), String::new()),
        "a new release is another form"
    );
    cx.simulate_keystrokes("escape");
    settle(cx);

    click("release-edit-0", cx);
    let form = editor(&app, cx);
    assert_eq!(
        texts(&form, cx),
        (own.0.clone(), "An hour of writing".to_owned())
    );
    click("release-discard", cx);
    assert_eq!(texts(&form, cx), own);
    assert!(!drawn("release-discard", cx));
    cx.simulate_keystrokes("escape");
    settle(cx);
    click("release-edit-0", cx);
    let form = editor(&app, cx);
    assert_eq!(texts(&form, cx), own, "discarded for good");
}

/// A release GitHub refused after its form was closed says so, and the form still has it.
#[gpui::test]
fn a_release_refused_after_its_form_closed_is_said_and_kept(cx: &mut TestAppContext) {
    let (app, _transport, cx) = releases_shown(
        vec![],
        vec![exchange(
            json!({ "method": "POST", "url": RELEASES }),
            422,
            json!({
                "message": "Validation Failed",
                "errors": [{ "resource": "Release", "code": "already_exists",
                             "field": "tag_name" }]
            }),
        )],
        cx,
    );
    cx.dispatch_action(lycoris_app::releases::NewRelease);
    settle(cx);
    let form = editor(&app, cx);
    let tag = form.read_with(cx, |form, _| form.tag_field().clone());
    tag.update_in(cx, |field, window, cx| {
        field.focus_handle(cx).focus(window, cx);
    });
    cx.simulate_input("v1.0.0");
    form.update_in(cx, ReleaseEditor::save);
    drop(form);
    cx.simulate_keystrokes("escape");
    settle(cx);

    assert!(dialog::<ReleaseEditor>(&app, cx).is_none());
    assert!(
        notice_titles(cx).contains(&"v1.0.0 was not saved".to_owned()),
        "{:?}",
        notice_titles(cx)
    );
    cx.dispatch_action(lycoris_app::releases::NewRelease);
    settle(cx);
    let again = editor(&app, cx);
    let tag = again.read_with(cx, |form, cx| form.tag_field().read(cx).text().to_owned());
    assert_eq!(tag, "v1.0.0");
}

/// A form typed in before the release was published and rewritten on GitHub brings back the
/// title typed, not the old notes and not "Save as draft", and says that the title changed.
#[gpui::test]
fn a_kept_form_sends_back_nothing_that_was_not_typed(cx: &mut TestAppContext) {
    let draft = listed("v2.0.0", "Widgets 2", 7, true);
    let mut published = listed("v2.0.0", "Widgets 2.0", 7, false);
    published["description"] = json!("Rewritten.");
    let poll = std::time::Duration::from_secs(10 * 60 + 1);
    let changed = json!({
        "request": { "method": "GET", "url": format!("{RELEASES}?per_page=1"),
                     "headers": { "if-none-match": "W/\"r1\"" } },
        "response": { "status": 200, "headers": { "etag": "W/\"r2\"" }, "body": [{ "id": 7 }] }
    });
    let mut exchanges = vec![
        changed.to_string(),
        releases_page(None, vec![published.clone()], None),
        exchange(
            json!({ "method": "PATCH", "url": format!("{RELEASES}/7"),
                    "body": { "tag_name": "v2.0.0" } }),
            200,
            json!({
                "id": 7, "tag_name": "v2.0.0", "name": "Widgets Two", "draft": false,
                "html_url": "https://github.com/ada/widgets/releases/tag/v2.0.0"
            }),
        ),
        probe("W/\"r3\""),
        releases_page(None, vec![published], None),
    ];
    exchanges.extend(crate::code::badge_polls(poll));
    let (app, transport, cx) = releases_shown(vec![draft], exchanges, cx);

    click("release-edit-0", cx);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Widgets Two");
    cx.simulate_keystrokes("escape");
    settle(cx);
    cx.executor().advance_clock(poll);
    settle(cx);

    click("release-edit-0", cx);
    let form = editor(&app, cx);
    form.read_with(cx, |form, cx| {
        assert_eq!(form.title_field().read(cx).text(), "Widgets Two");
        assert_eq!(form.notes_field().read(cx).text(), "Rewritten.");
        assert_eq!(form.save_kind(), SaveKind::Update);
    });
    assert!(cx.debug_bounds("release-conflict").is_some());
    click("release-save", cx);
    assert_eq!(
        bodies(&transport, "PATCH", &format!("{RELEASES}/7")),
        [json!({ "tag_name": "v2.0.0", "name": "Widgets Two" })]
    );
}

/// Notes GitHub generated are kept like typed ones.
#[gpui::test]
fn generated_notes_are_there_when_the_form_opens_again(cx: &mut TestAppContext) {
    let (app, _transport, cx) = releases_shown(
        vec![],
        vec![exchange(
            json!({ "method": "POST", "url": format!("{RELEASES}/generate-notes"),
                    "body": { "tag_name": "v1.1.0" } }),
            200,
            json!({ "name": "Widgets 1.1", "body": "Spin faster" }),
        )],
        cx,
    );
    cx.dispatch_action(lycoris_app::releases::NewRelease);
    settle(cx);
    cx.simulate_input("v1.1.0");
    settle(cx);
    click("release-generate-notes", cx);
    cx.simulate_keystrokes("escape");
    settle(cx);

    cx.dispatch_action(lycoris_app::releases::NewRelease);
    settle(cx);
    let form = editor(&app, cx);
    form.read_with(cx, |form, cx| {
        assert_eq!(form.title_field().read(cx).text(), "Widgets 1.1");
        assert_eq!(form.notes_field().read(cx).text(), "Spin faster");
    });
}
