//! A release's files in the app: added to the release dialog by drop and with the file
//! chooser, uploaded before the release goes public, retried one by one and left uploading
//! behind a closed dialog; downloaded from the Releases screen with the mouse and the keyboard.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{
    Entity, ExternalPaths, FileDropEvent, Modifiers, TestAppContext, VisualTestContext, px, size,
};
use lycoris_app::Shell;
use lycoris_app::releases::{DownloadFolder, ReleaseEditor};
use lycoris_github::{
    ReplayTransport, Request, Response, Transport, TransportError, UploadProgressFn, UploadSource,
};
use lycoris_testkit::TestRepo;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::blame::{dialog, settle};
use crate::code::{release, releases_page, releases_screen};
use crate::pull_requests::{ORIGIN, exchange};
use crate::release_editor::{RELEASES, bodies, click, drawn, editor, listed, notice_titles, probe};
use crate::repositories::{identity, quiet_inbox, sign_in, viewer};
use crate::support::{Dirs, TestApp, test_services};

const UPLOADS: &str = "https://uploads.github.com/repos/ada/widgets/releases/11/assets";

/// An upload held back: its request, source and length, and where its answer goes.
type Held = (
    Request,
    Box<dyn UploadSource>,
    u64,
    oneshot::Sender<Result<Response, TransportError>>,
);

/// The replay, which holds uploads back after `sent` bytes while `holding` is set.
struct SlowUploads {
    replay: Arc<ReplayTransport>,
    holding: Mutex<Option<u64>>,
    held: Mutex<Vec<Held>>,
}

impl SlowUploads {
    /// Lets the held uploads finish.
    fn go_on(&self) {
        *self.holding.lock() = None;
        for (request, source, length, answer) in std::mem::take(&mut *self.held.lock()) {
            let sending = self
                .replay
                .upload(request, source, length, Box::new(|_| {}));
            let _ = answer.send(sending.now_or_never().expect("the replay answers at once"));
        }
    }
}

impl Transport for SlowUploads {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        self.replay.send(request)
    }

    fn upload(
        &self,
        request: Request,
        source: Box<dyn UploadSource>,
        length: u64,
        mut progress: UploadProgressFn,
    ) -> BoxFuture<'static, Result<Response, TransportError>> {
        let Some(sent) = *self.holding.lock() else {
            return self.replay.upload(request, source, length, progress);
        };
        progress(sent);
        let (answer, answered) = oneshot::channel();
        self.held.lock().push((request, source, length, answer));
        async move {
            answered
                .await
                .unwrap_or_else(|_| Err(TransportError::Other("dropped".into())))
        }
        .boxed()
    }
}

/// The app over a clone of ada/widgets, signed in, on the Releases screen listing `first`,
/// saving downloads in the folder given back.
fn releases_shown(
    first: Vec<Value>,
    exchanges: Vec<String>,
    cx: &mut TestAppContext,
) -> (
    TestApp,
    Arc<SlowUploads>,
    tempfile::TempDir,
    &mut VisualTestContext,
) {
    let repo = TestRepo::script("write a.txt one\ncommit First\ngit tag v1.0.0");
    repo.git(&["remote", "add", "origin", ORIGIN]);
    identity(repo.home());
    let mut all = vec![
        viewer(),
        quiet_inbox(),
        probe("W/\"r1\""),
        releases_page(None, first, None),
    ];
    all.extend(exchanges);
    let replay = Arc::new(
        ReplayTransport::from_json(&format!(r#"{{ "exchanges": [{}] }}"#, all.join(","))).unwrap(),
    );
    let transport = Arc::new(SlowUploads {
        replay,
        holding: Mutex::new(None),
        held: Mutex::new(Vec::new()),
    });
    let (dirs, folder) = (Dirs::new(), tempfile::tempdir().unwrap());
    let (paths, served) = (dirs.paths.clone(), transport.clone());
    cx.update(|cx| {
        let mut services = test_services(Some(paths), Some(repo.home()), cx);
        services.transport = served;
        let now = chrono::Utc::now();
        let id = services.data.add_repo(repo.path(), now).unwrap();
        services.data.mark_opened(id, now).unwrap();
        lycoris_app::init(services, cx);
        cx.set_global(DownloadFolder(folder.path().join("Downloads")));
    });
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.run_until_parked();
    sign_in(cx);
    cx.run_until_parked();
    cx.dispatch_action(lycoris_app::releases::Show);
    settle(cx);
    let app = TestApp {
        dirs,
        repo: Some(repo),
        shell,
    };
    (app, transport, folder, cx)
}

/// What GitHub answers for release 11, v1.1.0.
fn saved(draft: bool) -> Value {
    json!({
        "id": 11, "tag_name": "v1.1.0", "name": "", "draft": draft,
        "html_url": "https://github.com/ada/widgets/releases/tag/v1.1.0"
    })
}

/// v1.1.0 is created as a draft, whatever the form says.
fn created() -> String {
    exchange(
        json!({ "method": "POST", "url": RELEASES,
                "body": { "tag_name": "v1.1.0", "draft": true } }),
        201,
        saved(true),
    )
}

fn published() -> String {
    exchange(
        json!({ "method": "PATCH", "url": format!("{RELEASES}/11"), "body": { "draft": false } }),
        200,
        saved(false),
    )
}

fn asset(id: u64, name: &str, size: usize) -> Value {
    json!({ "id": id, "name": name, "size": size, "state": "uploaded" })
}

/// GitHub's own list of the files of release `release`.
fn assets_of(release: u64, assets: Vec<Value>) -> String {
    exchange(
        json!({ "method": "GET", "url": format!("{RELEASES}/{release}/assets?per_page=100") }),
        200,
        Value::Array(assets),
    )
}

fn upload(name: &str, status: u16, answer: Value) -> String {
    exchange(
        json!({ "method": "POST", "url": format!("{UPLOADS}?name={name}") }),
        status,
        answer,
    )
}

/// The list read again `times`, with v1.1.0 on it.
fn rereads(times: usize) -> Vec<String> {
    (0..times)
        .flat_map(|_| {
            [
                probe("W/\"r2\""),
                releases_page(None, vec![listed("v1.1.0", "", 11, false)], None),
            ]
        })
        .collect()
}

/// A newer read of the list replaces one still on its way, so fewer than offered may go out.
fn allow_fewer_rereads(transport: &SlowUploads) {
    transport
        .replay
        .allow_unused("the list is read again after each write, or once for several");
}

/// Files of `names` in a folder, each holding `contents`.
fn files(names: &[&str], contents: &str) -> (tempfile::TempDir, Vec<PathBuf>) {
    let folder = tempfile::tempdir().unwrap();
    let write = |name: &&str| {
        let path = folder.path().join(name);
        std::fs::write(&path, contents).unwrap();
        path
    };
    let paths = names.iter().map(write).collect();
    (folder, paths)
}

/// Drops `paths` on the release dialog.
fn drop_on_dialog(paths: Vec<PathBuf>, cx: &mut VisualTestContext) {
    let position = cx
        .debug_bounds("release-files")
        .expect("the files part")
        .center();
    cx.simulate_event(FileDropEvent::Entered {
        position,
        paths: ExternalPaths(paths.into()),
    });
    cx.simulate_event(FileDropEvent::Submit { position });
    settle(cx);
}

fn rows(form: &Entity<ReleaseEditor>, cx: &mut VisualTestContext) -> Vec<(String, String)> {
    form.update(cx, |form, cx| form.file_rows(cx))
}

fn row(name: &str, detail: &str) -> (String, String) {
    (name.to_owned(), detail.to_owned())
}

/// Runs the queue's and the progress' timers.
fn work(cx: &mut VisualTestContext) {
    for _ in 0..12 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        settle(cx);
    }
}

/// Opens "New release" and names the tag v1.1.0.
fn new_release(app: &TestApp, cx: &mut VisualTestContext) -> Entity<ReleaseEditor> {
    click("releases-new", cx);
    let form = editor(app, cx);
    cx.simulate_input("v1.1.0");
    settle(cx);
    form
}

fn writes(transport: &SlowUploads) -> Vec<String> {
    let requests = transport.replay.requests();
    requests
        .iter()
        .filter(|request| request.method() != "GET" && !request.url().path().ends_with("graphql"))
        .map(|request| {
            let url = request.url();
            let name = url.query().map_or_else(String::new, |q| format!("?{q}"));
            format!("{} {}{name}", request.method(), url.path())
        })
        .collect()
}

/// Files dropped straight after typing are listed, the ones GitHub would refuse are not and
/// say why, and "Publish release" creates a draft, sends the files, and publishes last.
#[gpui::test]
fn a_release_with_dropped_files_goes_public_after_them(cx: &mut TestAppContext) {
    let whole = vec![asset(1, "app.zip", 4), asset(2, "app.sig", 4)];
    let mut exchanges = vec![
        created(),
        upload("app.zip", 201, whole[0].clone()),
        upload("app.sig", 201, whole[1].clone()),
        assets_of(11, whole),
        published(),
    ];
    exchanges.extend(rereads(3));
    let (app, transport, _folder, cx) = releases_shown(Vec::new(), exchanges, cx);
    allow_fewer_rereads(&transport);
    let form = new_release(&app, cx);
    let (_built, built) = files(&["app.zip", "app.sig"], "PK..");
    let (_empty, empty) = files(&["empty.zip"], "");
    drop_on_dialog([built.clone(), empty].concat(), cx);
    assert_eq!(
        rows(&form, cx),
        [row("app.zip", "4 bytes"), row("app.sig", "4 bytes")]
    );
    form.read_with(cx, |form, _| {
        let refused = form.refused_files();
        assert!(
            refused.len() == 1 && refused[0].contains("empty"),
            "{refused:?}"
        );
    });
    drop_on_dialog(vec![built[0].clone()], cx);
    form.read_with(cx, |form, _| {
        assert_eq!(form.refused_files(), ["app.zip is already in the list."]);
    });
    assert_eq!(
        transport
            .replay
            .requests()
            .iter()
            .filter(|r| r.method() != "GET")
            .count(),
        // The list itself is a GraphQL POST.
        1,
        "nothing is sent before the release is saved"
    );

    click("release-save", cx);
    work(cx);
    assert_eq!(
        writes(&transport),
        [
            "POST /repos/ada/widgets/releases",
            "POST /repos/ada/widgets/releases/11/assets?name=app.zip",
            "POST /repos/ada/widgets/releases/11/assets?name=app.sig",
            "PATCH /repos/ada/widgets/releases/11",
        ]
    );
    let created = bodies(&transport.replay, "POST", RELEASES);
    assert_eq!(
        created[0]["draft"],
        json!(true),
        "never public without them"
    );
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none(), "it closed");
    assert!(
        notice_titles(cx).contains(&"Published v1.1.0".to_owned()),
        "{:?}",
        notice_titles(cx)
    );
}

/// One of two files from the chooser fails: the dialog says the release is still a draft, and
/// that row's Retry sends that file alone, then publishes.
#[gpui::test]
fn a_failed_file_is_retried_from_its_row(cx: &mut TestAppContext) {
    let whole = [asset(1, "app.zip", 4), asset(2, "app.sig", 4)];
    let mut exchanges = vec![
        created(),
        upload("app.zip", 201, whole[0].clone()),
        upload("app.sig", 502, json!({})),
        // Whether the failed one is there after all, then what the release has at the end.
        assets_of(11, vec![whole[0].clone()]),
        upload("app.sig", 201, whole[1].clone()),
        assets_of(11, whole.to_vec()),
        published(),
    ];
    exchanges.extend(rereads(4));
    let (app, transport, _folder, cx) = releases_shown(Vec::new(), exchanges, cx);
    allow_fewer_rereads(&transport);
    let form = new_release(&app, cx);
    let (_built, built) = files(&["app.zip", "app.sig"], "PK..");
    click("release-add-files", cx);
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(move |_| Some(built));
    settle(cx);
    click("release-save", cx);
    work(cx);

    assert_eq!(
        rows(&form, cx),
        [
            row("app.zip", "4 bytes · Uploaded"),
            row(
                "app.sig",
                "GitHub had a problem taking the file. Try again."
            )
        ]
    );
    assert_eq!(
        form.read_with(cx, |form, _| form.error().map(ToString::to_string))
            .as_deref(),
        Some("v1.1.0 is still a draft. 1 of 2 files isn't uploaded. Retry it or remove it.")
    );
    assert!(drawn("release-error", cx));
    assert!(
        !writes(&transport)
            .iter()
            .any(|write| write.starts_with("PATCH"))
    );

    click("release-file-retry-1", cx);
    work(cx);
    assert_eq!(
        writes(&transport)[3..],
        [
            "POST /repos/ada/widgets/releases/11/assets?name=app.sig",
            "PATCH /repos/ada/widgets/releases/11",
        ]
    );
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none(), "it closed");
}

/// A file added and "Save as draft" turned on after one failed: that row's Retry saves what
/// the dialog says, instead of publishing without the new file.
#[gpui::test]
fn a_rows_retry_saves_what_was_changed_since(cx: &mut TestAppContext) {
    let whole = [asset(1, "app.zip", 4), asset(2, "late.zip", 4)];
    let edited = exchange(
        json!({ "method": "PATCH", "url": format!("{RELEASES}/11"),
                "body": { "tag_name": "v1.1.0" } }),
        200,
        saved(true),
    );
    let mut exchanges = vec![
        created(),
        upload("app.zip", 502, json!({})),
        edited,
        assets_of(11, Vec::new()),
        upload("app.zip", 201, whole[0].clone()),
        upload("late.zip", 201, whole[1].clone()),
    ];
    exchanges.extend(rereads(4));
    let (app, transport, _folder, cx) = releases_shown(Vec::new(), exchanges, cx);
    allow_fewer_rereads(&transport);
    let form = new_release(&app, cx);
    let (_built, built) = files(&["app.zip", "late.zip"], "PK..");
    drop_on_dialog(vec![built[0].clone()], cx);
    click("release-save", cx);
    work(cx);
    drop_on_dialog(vec![built[1].clone()], cx);
    form.update(cx, |form, cx| form.set_draft(true, cx));
    settle(cx);

    click("release-file-retry-0", cx);
    work(cx);
    assert_eq!(
        writes(&transport)[2..],
        [
            "PATCH /repos/ada/widgets/releases/11",
            "POST /repos/ada/widgets/releases/11/assets?name=app.zip",
            "POST /repos/ada/widgets/releases/11/assets?name=late.zip",
        ]
    );
    assert!(notice_titles(cx).contains(&"Saved the draft of v1.1.0".to_owned()));
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none(), "it closed");
}

/// The dialog counts the bytes, and closing it does not stop the upload: the release is
/// published once its file is there, and a notice says so.
#[gpui::test]
fn closing_the_dialog_leaves_the_upload_running(cx: &mut TestAppContext) {
    let whole = asset(1, "app.zip", 4);
    let mut exchanges = vec![
        created(),
        upload("app.zip", 201, whole.clone()),
        assets_of(11, vec![whole]),
        published(),
    ];
    exchanges.extend(rereads(3));
    let (app, transport, _folder, cx) = releases_shown(Vec::new(), exchanges, cx);
    allow_fewer_rereads(&transport);
    *transport.holding.lock() = Some(3);
    let form = new_release(&app, cx);
    let (_built, built) = files(&["app.zip"], "PK..");
    drop_on_dialog(built, cx);
    click("release-save", cx);
    work(cx);
    assert_eq!(rows(&form, cx), [row("app.zip", "3 bytes of 4 bytes")]);

    click("release-cancel", cx);
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none());
    assert_eq!(transport.held.lock().len(), 1, "still sending");
    transport.go_on();
    work(cx);
    assert_eq!(
        writes(&transport).last().map(String::as_str),
        Some("PATCH /repos/ada/widgets/releases/11")
    );
    assert!(notice_titles(cx).contains(&"Published v1.1.0".to_owned()));
}

/// A dialog closed before GitHub saved the form: the release is made all the same, and the
/// next new release starts empty.
#[gpui::test]
fn a_form_closed_before_github_saved_it_does_not_come_back(cx: &mut TestAppContext) {
    let whole = asset(1, "app.zip", 4);
    let mut exchanges = vec![
        created(),
        upload("app.zip", 201, whole.clone()),
        assets_of(11, vec![whole]),
        published(),
    ];
    exchanges.extend(rereads(3));
    let (app, transport, _folder, cx) = releases_shown(Vec::new(), exchanges, cx);
    allow_fewer_rereads(&transport);
    let form = new_release(&app, cx);
    let (_built, built) = files(&["app.zip"], "PK..");
    drop_on_dialog(built, cx);
    form.update_in(cx, ReleaseEditor::save);
    drop(form);
    cx.simulate_keystrokes("escape");
    work(cx);
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none());
    assert!(notice_titles(cx).contains(&"Published v1.1.0".to_owned()));

    click("releases-new", cx);
    let again = editor(&app, cx);
    let tag = again.read_with(cx, |form, cx| form.tag_field().read(cx).text().to_owned());
    assert_eq!(tag, "");
}

/// A release with one uploaded file of `size` bytes.
fn with_file(tag: &str, id: u64, name: &str, size: usize) -> Value {
    let mut node = release(
        tag,
        "",
        None,
        json!({ "totalCount": 1, "nodes": [{
            "name": name, "size": size, "downloadCount": 2, "contentType": "application/zip",
            "downloadUrl": format!("https://github.com/ada/widgets/releases/download/{tag}/{name}")
        }] }),
    );
    node["databaseId"] = json!(id);
    node
}

/// A file of the release is replaced by one of its name: refused until the old one is marked,
/// and the old one is deleted before the new one is sent.
#[gpui::test]
fn a_file_of_the_release_is_replaced_by_one_of_its_name(cx: &mut TestAppContext) {
    let old = with_file("v1.1.0", 11, "app.zip", 9);
    let deleted = json!({
        "request": { "method": "DELETE", "url": format!("{RELEASES}/assets/5") },
        "response": { "status": 204 }
    });
    let mut exchanges = vec![
        assets_of(11, vec![asset(5, "app.zip", 9)]),
        deleted.to_string(),
        upload("app.zip", 201, asset(6, "app.zip", 4)),
        assets_of(11, vec![asset(6, "app.zip", 4)]),
        exchange(
            json!({ "method": "PATCH", "url": format!("{RELEASES}/11") }),
            200,
            saved(false),
        ),
    ];
    exchanges.extend(rereads(3));
    let (app, transport, _folder, cx) = releases_shown(vec![old], exchanges, cx);
    allow_fewer_rereads(&transport);
    click("release-edit-0", cx);
    let form = editor(&app, cx);
    let (_built, built) = files(&["app.zip"], "PK..");
    drop_on_dialog(built.clone(), cx);
    form.read_with(cx, |form, _| {
        assert_eq!(
            form.refused_files(),
            [
                "The release already has a file named app.zip. Remove that one first, or rename \
              this file."
            ]
        );
    });
    click("release-file-remove-0", cx);
    drop_on_dialog(built, cx);
    assert_eq!(
        rows(&form, cx),
        [row("app.zip", "Deleted on save"), row("app.zip", "4 bytes")]
    );
    click("release-save", cx);
    work(cx);
    assert_eq!(
        writes(&transport),
        [
            "PATCH /repos/ada/widgets/releases/11",
            "DELETE /repos/ada/widgets/releases/assets/5",
            "POST /repos/ada/widgets/releases/11/assets?name=app.zip",
        ],
        "it was public already, so nothing is published again"
    );
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none(), "it closed");
}

/// GitHub refuses an edit of a draft: its new file is in the list once, and saving again sends
/// it once.
#[gpui::test]
fn a_file_is_sent_once_after_a_refused_edit(cx: &mut TestAppContext) {
    let edit = |status, answer| {
        exchange(
            json!({ "method": "PATCH", "url": format!("{RELEASES}/11"),
                    "body": { "tag_name": "v1.1.0" } }),
            status,
            answer,
        )
    };
    let whole = asset(1, "app.zip", 4);
    let mut exchanges = vec![
        edit(422, json!({ "message": "Validation Failed" })),
        edit(200, saved(true)),
        upload("app.zip", 201, whole.clone()),
        assets_of(11, vec![whole]),
        published(),
    ];
    exchanges.extend(rereads(4));
    let draft = listed("v1.1.0", "", 11, true);
    let (app, transport, _folder, cx) = releases_shown(vec![draft], exchanges, cx);
    allow_fewer_rereads(&transport);
    click("release-edit-0", cx);
    let form = editor(&app, cx);
    form.update(cx, |form, cx| form.set_draft(false, cx));
    let (_built, built) = files(&["app.zip"], "PK..");
    drop_on_dialog(built, cx);
    click("release-save", cx);
    work(cx);
    assert_eq!(rows(&form, cx), [row("app.zip", "Cancelled")]);

    click("release-save", cx);
    work(cx);
    assert_eq!(
        writes(&transport),
        [
            "PATCH /repos/ada/widgets/releases/11",
            "PATCH /repos/ada/widgets/releases/11",
            "POST /repos/ada/widgets/releases/11/assets?name=app.zip",
            "PATCH /repos/ada/widgets/releases/11",
        ]
    );
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none(), "it closed");
}

/// A new release GitHub refuses keeps its files in the form.
#[gpui::test]
fn a_refused_new_release_keeps_its_files(cx: &mut TestAppContext) {
    let refused = exchange(
        json!({ "method": "POST", "url": RELEASES }),
        422,
        json!({ "message": "Validation Failed" }),
    );
    let (app, transport, _folder, cx) = releases_shown(Vec::new(), vec![refused], cx);
    let form = new_release(&app, cx);
    let (_built, built) = files(&["app.zip"], "PK..");
    drop_on_dialog(built, cx);
    click("release-save", cx);
    work(cx);
    assert_eq!(writes(&transport), ["POST /repos/ada/widgets/releases"]);
    assert_eq!(rows(&form, cx), [row("app.zip", "4 bytes")]);
}

/// The job ends without what the form is given while it runs, so nothing is taken then: a
/// release never goes public without a file the dialog listed, or with one it struck out.
#[gpui::test]
fn files_do_not_change_while_a_job_runs(cx: &mut TestAppContext) {
    let new = asset(1, "app.zip", 4);
    let edit = exchange(
        json!({ "method": "PATCH", "url": format!("{RELEASES}/11"),
                "body": { "tag_name": "v1.1.0" } }),
        200,
        saved(false),
    );
    let mut exchanges = vec![edit, upload("app.zip", 201, new)];
    exchanges.extend(rereads(3));
    let first = with_file("v1.1.0", 11, "old.zip", 9);
    let (app, transport, _folder, cx) = releases_shown(vec![first], exchanges, cx);
    allow_fewer_rereads(&transport);
    *transport.holding.lock() = Some(3);
    click("release-edit-0", cx);
    let form = editor(&app, cx);
    let (_built, built) = files(&["app.zip", "late.zip"], "PK..");
    drop_on_dialog(vec![built[0].clone()], cx);
    click("release-save", cx);
    work(cx);
    let running = [
        row("old.zip", "9 bytes"),
        row("app.zip", "3 bytes of 4 bytes"),
    ];
    assert_eq!(rows(&form, cx), running);

    click("release-file-remove-0", cx);
    drop_on_dialog(vec![built[1].clone()], cx);
    assert_eq!(rows(&form, cx), running);
    form.read_with(cx, |form, _| {
        assert_eq!(
            form.refused_files(),
            ["Files can be added once this upload has ended."]
        );
    });
    transport.go_on();
    work(cx);
    assert!(dialog::<ReleaseEditor>(&app, cx).is_none(), "it closed");
}

/// Saving right after a drop waits for the file rather than publishing without it.
#[gpui::test]
fn a_form_is_not_saved_while_its_files_are_read(cx: &mut TestAppContext) {
    let (app, transport, _folder, cx) = releases_shown(Vec::new(), Vec::new(), cx);
    let form = new_release(&app, cx);
    let (_built, built) = files(&["app.zip"], "PK..");
    form.update_in(cx, |form, window, cx| {
        form.add_files(built, cx);
        form.save(window, cx);
        assert_eq!(
            form.error().map(ToString::to_string).as_deref(),
            Some("Still reading the files added. Try again in a moment.")
        );
    });
    work(cx);
    assert_eq!(writes(&transport), Vec::<String>::new());
    assert_eq!(rows(&form, cx), [row("app.zip", "4 bytes")]);
    assert!(form.read_with(cx, |form, _| form.error().is_none()));
}

/// The dialog fits the smallest window with more files than it can show: its buttons stay in
/// view and nothing leaves the window's sides, there and on a very wide one.
#[gpui::test]
fn the_dialog_with_many_files_fits_a_small_and_a_wide_window(cx: &mut TestAppContext) {
    let (app, _transport, _folder, cx) = releases_shown(Vec::new(), Vec::new(), cx);
    let form = new_release(&app, cx);
    let long = format!("{}.zip", "a-very-long-name".repeat(12));
    let names: Vec<String> = (0..20).map(|index| format!("{index}.zip")).collect();
    let mut all: Vec<&str> = vec![&long];
    all.extend(names.iter().map(String::as_str));
    let (_built, built) = files(&all, "PK..");
    drop_on_dialog(built, cx);
    assert_eq!(rows(&form, cx).len(), 21);
    for (width, height) in [(800., 500.), (2560., 1440.)] {
        cx.simulate_resize(size(px(width), px(height)));
        settle(cx);
        let bounds = |selector: &'static str, cx: &mut VisualTestContext| {
            assert!(drawn(selector, cx), "{selector}");
            cx.debug_bounds(selector).unwrap()
        };
        let save = bounds("release-save", cx);
        assert!(save.bottom() <= px(height), "{save:?} at {width}");
        assert!(save.right() <= px(width), "{save:?} at {width}");
        let (list, first) = (bounds("release-files", cx), bounds("release-file-0", cx));
        let remove = bounds("release-file-remove-0", cx);
        assert!(
            remove.right() <= list.right() && remove.left() >= list.left(),
            "the long name leaves room for its button: {remove:?} in {list:?}"
        );
        assert!(first.right() <= px(width));
    }
}

/// `GET` of the bytes of asset `id`, which GitHub sends itself here.
fn stored(id: u64, text: &str) -> String {
    json!({
        "request": { "method": "GET", "url": format!("{RELEASES}/assets/{id}") },
        "response": { "status": 200, "body_text": text }
    })
    .to_string()
}

fn saved_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(folder.join("Downloads")).map_or_default(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect()
        });
    names.sort();
    names
}

/// A click saves a file in the download folder and the row says where; from the keyboard,
/// `D` lists the files of the release under the cursor and Enter saves the one chosen, here
/// under a name of its own as the folder has one like it.
#[gpui::test]
fn a_file_is_downloaded_with_a_click_and_from_the_keyboard(cx: &mut TestAppContext) {
    let first = vec![
        with_file("v1.1.0", 11, "app.zip", 4),
        with_file("v1.0.0", 10, "app.zip", 4),
    ];
    let exchanges = vec![
        assets_of(11, vec![asset(3, "app.zip", 4)]),
        stored(3, "new!"),
        assets_of(10, vec![asset(2, "app.zip", 4)]),
        stored(2, "old!"),
    ];
    let (app, transport, folder, cx) = releases_shown(first, exchanges, cx);
    let screen = releases_screen(&app, cx);
    assert!(!drawn("release-asset-note-0-0", cx));

    click("release-asset-0-0", cx);
    work(cx);
    assert_eq!(saved_in(folder.path()), ["app.zip"]);
    assert!(drawn("release-asset-note-0-0", cx), "it says where it went");
    assert!(!drawn("release-asset-note-1-0", cx), "and only that one");

    cx.update(|window, cx| {
        let focus = gpui::Focusable::focus_handle(screen.read(cx), cx);
        focus.focus(window, cx);
    });
    cx.simulate_keystrokes("j j d");
    settle(cx);
    let highlighted = screen.read_with(cx, |screen, cx| {
        let menu = screen.row_menu().expect("the menu of the files");
        menu.read(cx)
            .entries()
            .map(|entry| entry.label().to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(highlighted, ["app.zip"]);
    cx.simulate_keystrokes("down enter");
    work(cx);
    assert_eq!(saved_in(folder.path()), ["app (1).zip", "app.zip"]);
    let second = folder.path().join("Downloads/app (1).zip");
    assert_eq!(std::fs::read_to_string(second).unwrap(), "old!");
    assert!(drawn("release-asset-note-1-0", cx));
    assert_eq!(transport.replay.unmatched(), Vec::<String>::new());
}

/// "Save as…" in a file's menu asks where, starting in the download folder with the file's
/// name made safe, and closing the save dialog asks GitHub for nothing.
#[gpui::test]
fn a_file_is_saved_where_the_save_dialog_says(cx: &mut TestAppContext) {
    let first = vec![with_file("v1.1.0", 11, "..app.zip", 4)];
    let exchanges = vec![
        assets_of(11, vec![asset(3, "..app.zip", 4)]),
        stored(3, "new!"),
    ];
    let (app, _transport, folder, cx) = releases_shown(first, exchanges, cx);
    let screen = releases_screen(&app, cx);
    let target = folder.path().join("chosen.zip");
    for chosen in [None, Some(target.clone())] {
        assert!(drawn("release-asset-0-0", cx));
        let at = cx.debug_bounds("release-asset-0-0").unwrap().center();
        cx.simulate_mouse_down(at, gpui::MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, gpui::MouseButton::Right, Modifiers::none());
        settle(cx);
        while screen.read_with(cx, |screen, cx| {
            let menu = screen.row_menu().expect("the file's menu").read(cx);
            menu.highlighted_label().as_deref() != Some("Save as…")
        }) {
            cx.simulate_keystrokes("down");
            settle(cx);
        }
        cx.simulate_keystrokes("enter");
        settle(cx);
        let mut starts = None;
        cx.simulate_new_path_selection(|from| {
            starts = Some(from.to_path_buf());
            chosen.clone()
        });
        work(cx);
        assert_eq!(starts, Some(folder.path().join("Downloads")));
        assert_eq!(target.exists(), chosen.is_some());
    }
    assert_eq!(std::fs::read_to_string(target).unwrap(), "new!");
    assert_eq!(saved_in(folder.path()), Vec::<String>::new());
}
