//! Tags over real repositories and a local bare remote, with git as the oracle: the create
//! dialog (annotated tags, a failed signature shown in place), checkout and branch from a tag,
//! pushing one or all, deleting locally with Undo, and deleting on the remote after
//! confirming (checked with `git ls-remote --tags`).

use gpui::{TestAppContext, VisualTestContext};
use lycoris_app::branches::CreateBranchDialog;
use lycoris_app::tags::{self, CreateTag, CreateTagDialog, DeleteRemoteTagDialog};
use lycoris_git::Tag;
use lycoris_testkit::TestRepo;

use crate::operations::{dialog, last_toast};
use crate::support::{TestApp, active_model};

fn local_tags(repo: &TestRepo) -> Vec<String> {
    repo.git(&["tag", "-l"])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn remote_tags(origin: &TestRepo) -> String {
    origin.git(&["ls-remote", "--tags", "."])
}

/// The tag `name` as the app read it.
fn tag(name: &str, cx: &mut VisualTestContext) -> Tag {
    let model = active_model(cx).expect("a repository is open");
    model.read_with(cx, |model, _| {
        model
            .snapshot()
            .and_then(|snapshot| snapshot.tags.iter().find(|tag| tag.name == name).cloned())
            .expect("the tag is listed")
    })
}

/// A bare remote with one commit on `main`, and a clone with the tags `v1.0` and `v1.1`.
fn remote_and_tagged_clone() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::clone_of(&origin);
    seed.run("write a.txt one\ncommit first\ngit push -q origin HEAD");
    let repo = TestRepo::clone_of(&origin);
    repo.run("tag v1.0\nwrite a.txt two\ncommit second\ntag v1.1");
    (origin, repo)
}

fn open_create(app: &TestApp, cx: &mut VisualTestContext) -> gpui::Entity<CreateTagDialog> {
    cx.dispatch_action(CreateTag { target: None });
    cx.run_until_parked();
    dialog::<CreateTagDialog>(app, cx).expect("the create tag dialog opens")
}

#[gpui::test]
fn a_tag_with_a_message_is_annotated(cx: &mut TestAppContext) {
    let (app, cx) = TestApp::with_repo("write a.txt one\ncommit first", cx);
    let create = open_create(&app, cx);
    let (name, message) = create.read_with(cx, |dialog, _| {
        (dialog.name_field().clone(), dialog.message_field().clone())
    });
    name.update(cx, |field, cx| field.set_text("v1.0", cx));
    message.update(cx, |field, cx| field.set_text("First release", cx));
    create.update_in(cx, CreateTagDialog::create);
    cx.run_until_parked();

    assert_eq!(app.repo().git(&["cat-file", "-t", "v1.0"]), "tag\n");
    assert_eq!(
        app.repo()
            .git(&["tag", "-l", "--format=%(contents:subject)", "v1.0"]),
        "First release\n"
    );
    assert!(dialog::<CreateTagDialog>(&app, cx).is_none());
}

#[gpui::test]
fn a_failed_signature_shows_in_the_dialog_and_creates_nothing(cx: &mut TestAppContext) {
    let repo = TestRepo::script(
        "write a.txt one
        commit first
        write .git/gpg.sh #!/bin/sh\\necho 'gpg: signing failed: No pinentry' >&2\\nexit 2
        chmod +x .git/gpg.sh
        git config tag.gpgSign true",
    );
    let script = repo.path().join(".git/gpg.sh");
    repo.git(&["config", "gpg.program", &script.to_string_lossy()]);
    let (app, cx) = TestApp::with(repo, cx);
    let create = open_create(&app, cx);
    let (name, message) = create.read_with(cx, |dialog, _| {
        (dialog.name_field().clone(), dialog.message_field().clone())
    });
    name.update(cx, |field, cx| field.set_text("v1.0", cx));
    message.update(cx, |field, cx| field.set_text("Signed release", cx));
    create.update_in(cx, CreateTagDialog::create);
    cx.run_until_parked();

    let error = create.read_with(cx, |dialog, _| dialog.signing_error().cloned());
    assert!(
        error
            .as_ref()
            .is_some_and(|error| error.contains("No pinentry")),
        "{error:?}"
    );
    assert_eq!(local_tags(app.repo()), Vec::<String>::new());
    assert!(
        dialog::<CreateTagDialog>(&app, cx).is_some(),
        "the dialog stays"
    );
}

#[gpui::test]
fn checking_out_a_tag_detaches_and_a_branch_can_start_there(cx: &mut TestAppContext) {
    let (_origin, repo) = remote_and_tagged_clone();
    let (app, cx) = TestApp::with(repo, cx);
    let v1 = app.repo().rev_parse("v1.0");

    let model = active_model(cx).unwrap();
    let old = tag("v1.0", cx);
    cx.update(|_, cx| tags::checkout(&model, &old, cx));
    cx.run_until_parked();
    assert_eq!(app.repo().rev_parse("HEAD"), v1);
    assert_eq!(
        app.repo().git(&["branch", "--show-current"]),
        "",
        "detached"
    );

    cx.update(|_, cx| tags::branch_from(&model, &old, cx));
    cx.run_until_parked();
    let create = dialog::<CreateBranchDialog>(&app, cx).expect("the create branch dialog opens");
    let field = create.read_with(cx, |dialog, _| dialog.name_field().clone());
    field.update(cx, |field, cx| field.set_text("hotfix", cx));
    create.update_in(cx, CreateBranchDialog::create);
    cx.run_until_parked();
    assert_eq!(app.repo().rev_parse("hotfix"), v1);
}

#[gpui::test]
fn pushing_tags_and_deleting_one_on_the_remote(cx: &mut TestAppContext) {
    let (origin, repo) = remote_and_tagged_clone();
    let (app, cx) = TestApp::with(repo, cx);
    let model = active_model(cx).unwrap();

    let first = tag("v1.0", cx);
    cx.update(|_, cx| tags::push_one(&model, &first, cx));
    cx.run_until_parked();
    let refs = remote_tags(&origin);
    assert!(refs.contains("refs/tags/v1.0"), "{refs}");
    assert!(!refs.contains("refs/tags/v1.1"), "{refs}");

    cx.update(|_, cx| tags::push_all(&model, cx));
    cx.run_until_parked();
    assert!(remote_tags(&origin).contains("refs/tags/v1.1"));
    let toast = last_toast(cx).expect("pushing all tags says how many");
    assert!(
        toast.title.contains('1'),
        "only v1.1 was new: {}",
        toast.title
    );

    cx.update(|_, cx| tags::confirm_delete_on_remote(&model, &first, cx));
    cx.run_until_parked();
    assert!(
        dialog::<DeleteRemoteTagDialog>(&app, cx).is_some(),
        "deleting on the remote asks"
    );
    assert!(
        remote_tags(&origin).contains("refs/tags/v1.0"),
        "nothing before confirming"
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let refs = remote_tags(&origin);
    assert!(!refs.contains("refs/tags/v1.0"), "{refs}");
    assert!(refs.contains("refs/tags/v1.1"), "{refs}");
    assert_eq!(
        local_tags(app.repo()),
        ["v1.0", "v1.1"],
        "the local tag stays"
    );
}

#[gpui::test]
fn deleting_a_local_tag_can_be_undone(cx: &mut TestAppContext) {
    let (_origin, repo) = remote_and_tagged_clone();
    let (app, cx) = TestApp::with(repo, cx);
    let model = active_model(cx).unwrap();
    let before = app.repo().rev_parse("v1.1");

    let doomed = tag("v1.1", cx);
    cx.update(|_, cx| tags::delete_local(&model, &doomed, cx));
    cx.run_until_parked();
    assert_eq!(local_tags(app.repo()), ["v1.0"]);
    assert!(last_toast(cx).is_some_and(|toast| toast.undo.is_some()));

    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(app.repo().rev_parse("v1.1"), before);
}
