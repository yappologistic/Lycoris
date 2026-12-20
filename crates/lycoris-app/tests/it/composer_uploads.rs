//! Attaching files in the composer: with uploads off, or on an Enterprise Server, a
//! paste or drop sends nothing and a hint says why; with uploads on the placeholder is in
//! the text before anything is sent and becomes the Markdown when GitHub answers; a failure
//! takes the placeholder out, keeps the text and offers "Open on GitHub". GitHub answers
//! from `lycoris-github`'s `repo`, `uploads_image` and `uploads_failures` fixtures.

use std::sync::Arc;

use gpui::{
    ClipboardItem, Entity, ExternalPaths, FileDropEvent, Focusable as _, Image, ImageFormat,
    TestAppContext, VisualTestContext,
};
use lycoris_app::conversation::Composer;
use lycoris_git::RemoteRepo;
use lycoris_github::ReplayTransport;
use lycoris_state::{DraftItem, DraftSlot, NoticeAction};
use parking_lot::Mutex;

use crate::drafts::launch_serving;
use crate::support::{Dirs, app_state, notices};

/// A PNG's first bytes: the signature, then the start of an IHDR chunk.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

/// What the fixture's upload answers with.
const ASSET: &str =
    "https://github.com/user-attachments/assets/2f0c6b3e-8d7a-4c1e-9a51-0d6f2b7c4e11";

const UPLOADS_OFF: &str = "Turn on uploads in Settings → Accounts";

/// Exchange `index` of a `lycoris-github` fixture.
fn exchange(name: &str, index: usize) -> String {
    let path = format!(
        "{}/../lycoris-github/tests/fixtures/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let scenario: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    scenario["exchanges"][index].to_string()
}

fn repo(host: &str) -> RemoteRepo {
    RemoteRepo {
        host: host.into(),
        owner: "cli".into(),
        name: "cli".into(),
    }
}

/// The app signed in to github.com with uploads `enabled`, GitHub answering `exchanges`,
/// and a focused composer of pull request 7 of cli/cli on `host`. Every text the composer
/// showed is recorded with the number of requests sent by then.
#[expect(clippy::type_complexity, reason = "a test's tuple of handles")]
fn open<'a>(
    dirs: &Dirs,
    host: &str,
    enabled: bool,
    exchanges: &[String],
    cx: &'a mut TestAppContext,
) -> (
    Entity<Composer>,
    Arc<ReplayTransport>,
    Arc<Mutex<Vec<(String, usize)>>>,
    &'a mut VisualTestContext,
) {
    // The composer is never focused here (the test window is inactive), so it asks nobody
    // who can be mentioned.
    let (_shell, transport, cx) = launch_serving(dirs, None, true, exchanges, cx);
    let settings = app_state(cx, |state, _| state.settings.clone());
    settings.update(cx, |settings, cx| {
        settings.update(|settings| settings.uploads.enabled = enabled, cx);
    });
    let repo = repo(host);
    let (composer, cx) = cx.add_window_view(|window, cx| {
        let mut composer = Composer::new(repo, window, cx);
        composer.keep_drafts(DraftItem::Pull(7), DraftSlot::Comment, window, cx);
        composer
    });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (record, sent) = (seen.clone(), transport.clone());
    cx.update(|_, cx| {
        cx.observe(&composer, move |composer, cx| {
            let text = composer.read(cx).text(cx).to_owned();
            let mut seen = record.lock();
            if seen.last().is_none_or(|(last, _)| *last != text) {
                seen.push((text, sent.requests().len()));
            }
        })
        .detach();
    });
    cx.update(|window, cx| composer.focus_handle(cx).focus(window, cx));
    cx.run_until_parked();
    (composer, transport, seen, cx)
}

/// Drops `paths` on the composer.
fn drop_files(paths: Vec<std::path::PathBuf>, cx: &mut VisualTestContext) {
    let position = cx.debug_bounds("composer").expect("the composer").center();
    cx.simulate_event(FileDropEvent::Entered {
        position,
        paths: ExternalPaths(paths.into()),
    });
    cx.simulate_event(FileDropEvent::Submit { position });
    cx.run_until_parked();
}

/// A PNG named "Screen Shot.png" in a temporary folder.
fn screenshot() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Screen Shot.png");
    std::fs::write(&path, PNG).unwrap();
    (dir, path)
}

fn copy_image(cx: &mut VisualTestContext) {
    cx.write_to_clipboard(ClipboardItem::new_image(&Image {
        format: ImageFormat::Png,
        bytes: PNG.to_vec(),
        id: 1,
    }));
}

fn text(composer: &Entity<Composer>, cx: &mut VisualTestContext) -> String {
    composer.read_with(cx, |composer, cx| composer.text(cx).to_owned())
}

fn hint(composer: &Entity<Composer>, cx: &mut VisualTestContext) -> Option<String> {
    composer.read_with(cx, |composer, _| {
        composer.attachment_hint().map(|hint| hint.to_string())
    })
}

/// Uploads are off by default: a dropped file and a pasted image put nothing in the text,
/// send nothing and say where to turn uploads on; the next edit clears the hint.
#[gpui::test]
fn with_uploads_off_a_drop_or_a_paste_sends_nothing_and_says_where_to_turn_them_on(
    cx: &mut TestAppContext,
) {
    let dirs = Dirs::new();
    let (composer, transport, _, cx) = open(&dirs, "github.com", false, &[], cx);
    let before = transport.requests().len();
    cx.simulate_input("note ");

    let (_dir, path) = screenshot();
    drop_files(vec![path], cx);
    assert_eq!(hint(&composer, cx).as_deref(), Some(UPLOADS_OFF));
    assert!(cx.debug_bounds("composer-upload-hint").is_some());
    assert_eq!(text(&composer, cx), "note ");

    cx.simulate_input("x");
    assert_eq!(hint(&composer, cx), None, "an edit clears the hint");

    copy_image(cx);
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    assert_eq!(hint(&composer, cx).as_deref(), Some(UPLOADS_OFF));
    assert_eq!(text(&composer, cx), "note x");

    assert_eq!(transport.requests().len(), before, "no request while off");
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// With uploads on, a dropped image has its placeholder in the text before any request is
/// sent, and the placeholder becomes the image's Markdown when GitHub answers; what was
/// typed before it stays, and "Comment" waited for it.
#[gpui::test]
fn a_dropped_image_gets_a_placeholder_at_once_and_then_its_markdown(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let exchanges = [exchange("repo", 0), exchange("uploads_image", 0)];
    let (composer, transport, seen, cx) = open(&dirs, "github.com", true, &exchanges, cx);
    cx.simulate_input("see ");
    let before = transport.requests().len();
    seen.lock().clear();

    let (_dir, path) = screenshot();
    drop_files(vec![path], cx);

    let seen = seen.lock().clone();
    assert_eq!(
        seen.first(),
        Some(&("see ![Uploading Screen Shot.png…]()".to_owned(), before)),
        "the placeholder is in the text before the file is read or sent: {seen:?}"
    );
    assert_eq!(text(&composer, cx), format!("see ![Screen Shot]({ASSET})"));
    assert_eq!(hint(&composer, cx), None);
    assert!(!composer.read_with(cx, |composer, _| composer.is_attaching()));
    assert_eq!(
        transport.requests().len(),
        before + 2,
        "the repository's id, then the file"
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
    assert!(notices(cx).read_with(cx, |notices, _| notices.notices().is_empty()));

    // The upload was one edit: undo brings the placeholder back, not half a link.
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(text(&composer, cx), "see ![Uploading Screen Shot.png…]()");
}

/// A pasted image is attached the same way under the name `image.png`; pasted text stays
/// text and asks nothing.
#[gpui::test]
fn a_pasted_image_is_attached_and_pasted_text_is_pasted(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    // The fixture's upload, for the name a pasted image is sent under.
    let upload = exchange("uploads_image", 0).replace("Screen%20Shot.png", "image.png");
    let exchanges = [exchange("repo", 0), upload];
    let (composer, transport, seen, cx) = open(&dirs, "github.com", true, &exchanges, cx);
    let before = transport.requests().len();

    cx.write_to_clipboard(ClipboardItem::new_string("plain words ".to_owned()));
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    assert_eq!(text(&composer, cx), "plain words ");
    assert_eq!(transport.requests().len(), before);
    seen.lock().clear();

    copy_image(cx);
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    assert_eq!(
        seen.lock().first(),
        Some(&("plain words ![Uploading image.png…]()".to_owned(), before)),
    );
    assert_eq!(
        text(&composer, cx),
        format!("plain words ![image]({ASSET})")
    );
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// GitHub refuses the upload: the placeholder goes, the text stays, and a notice says
/// "Couldn't upload … Open on GitHub to attach." with a button that opens the pull request.
#[gpui::test]
fn a_failed_upload_keeps_the_text_and_offers_to_open_github(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let exchanges = [exchange("repo", 0), exchange("uploads_failures", 0)];
    let (composer, transport, seen, cx) = open(&dirs, "github.com", true, &exchanges, cx);
    cx.simulate_input("see ");
    seen.lock().clear();

    let (_dir, path) = screenshot();
    drop_files(vec![path], cx);

    assert_eq!(
        seen.lock().first().map(|(text, _)| text.as_str()),
        Some("see ![Uploading Screen Shot.png…]()")
    );
    assert_eq!(
        text(&composer, cx),
        "see ",
        "the placeholder went, the text stayed"
    );
    assert!(!composer.read_with(cx, |composer, _| composer.is_attaching()));
    assert_eq!(transport.unmatched(), Vec::<String>::new());

    let notice = notices(cx)
        .read_with(cx, |notices, _| notices.notices().first().cloned())
        .expect("a notice");
    assert_eq!(
        notice.title.as_ref(),
        "Couldn't upload Screen Shot.png. Open on GitHub to attach."
    );
    assert_eq!(
        notice.actions,
        [NoticeAction::Custom("Open on GitHub".into())]
    );
    assert_eq!(
        lycoris_app::notices::action_label(&notice.actions[0]).as_ref(),
        "Open on GitHub"
    );

    cx.update(|window, cx| {
        lycoris_app::notices::perform(&notice, &notice.actions[0], window, cx);
    });
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/cli/cli/pull/7")
    );
    assert!(notices(cx).read_with(cx, |notices, _| notices.notices().is_empty()));
}

/// A file GitHub does not take is refused from its name: nothing is read or sent.
#[gpui::test]
fn a_file_of_another_type_is_refused_without_a_request(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let (composer, transport, _, cx) = open(&dirs, "github.com", true, &[], cx);
    let before = transport.requests().len();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "words").unwrap();

    drop_files(vec![path], cx);

    assert_eq!(text(&composer, cx), "");
    assert_eq!(transport.requests().len(), before);
    let notice = notices(cx)
        .read_with(cx, |notices, _| notices.notices().first().cloned())
        .expect("a notice");
    assert_eq!(
        notice.title.as_ref(),
        "Couldn't upload notes.txt. Open on GitHub to attach."
    );
    assert!(
        notice
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("isn't an image or video")),
        "{:?}",
        notice.detail
    );
}

/// On a GitHub Enterprise Server uploads are not available: the hint says so and nothing
/// is sent, even with uploads on.
#[gpui::test]
fn on_an_enterprise_server_the_hint_says_uploads_are_unavailable(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let (composer, transport, _, cx) = open(&dirs, "ghe.example.com", true, &[], cx);
    let before = transport.requests().len();

    copy_image(cx);
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    let (_dir, path) = screenshot();
    drop_files(vec![path], cx);

    assert_eq!(
        hint(&composer, cx).as_deref(),
        Some("Uploads aren't available on GitHub Enterprise Server. Open on GitHub to attach.")
    );
    assert_eq!(text(&composer, cx), "");
    assert_eq!(transport.requests().len(), before);
    assert_eq!(transport.unmatched(), Vec::<String>::new());
}

/// A comment box asks GitHub who can be mentioned only once it takes focus, as
/// the commit box waits until it is used: a page that only shows one asks nothing for it.
#[gpui::test]
fn a_comment_box_asks_for_collaborators_only_once_focused(cx: &mut TestAppContext) {
    let dirs = Dirs::new();
    let collaborators = crate::pull_requests::graphql(
        "AssignableUsers",
        serde_json::json!({ "owner": "cli", "name": "cli", "search": "" }),
        serde_json::json!({ "repository": { "assignableUsers": { "nodes": [] } } }),
    );
    let (_shell, transport, cx) = launch_serving(&dirs, None, true, &[collaborators], cx);
    let asked = |transport: &ReplayTransport| {
        transport
            .requests()
            .iter()
            .filter(|request| {
                String::from_utf8_lossy(request.body_bytes()).contains("\"AssignableUsers\"")
            })
            .count()
    };
    let (composer, cx) =
        cx.add_window_view(|window, cx| Composer::new(repo("github.com"), window, cx));
    cx.run_until_parked();
    assert_eq!(asked(&transport), 0, "shown, never used: nothing asked");

    // The window the user works in is active (the test platform opens windows inactive, and
    // an inactive window sends no focus events).
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert_eq!(asked(&transport), 0, "an active window alone asks nothing");
    cx.update(|window, cx| composer.focus_handle(cx).focus(window, cx));
    cx.run_until_parked();
    assert_eq!(asked(&transport), 1, "the first focus asks once");
}
