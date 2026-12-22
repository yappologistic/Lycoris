//! "Resolve conflicts" in a pull request's merge box, over the full app and real git: the head
//! checked out at its latest commit, the latest base merged into it, the conflict editor, and
//! the push that is offered and never made by itself.
//!
//! octocat/Hello-World is a local bare repository reached through `url.<bare>.insteadOf` in the
//! test home's git configuration, so the remotes still name GitHub. #1347 comes from its branch
//! `fetch-scheduler`; `refs/pull/1347/head` is kept as GitHub keeps it. What the app then holds
//! is compared with git's own answers in the clone and in the bare repository.

use std::sync::Arc;

use gpui::{Entity, TestAppContext, VisualTestContext};
use lycoris_app::conflicts::ConflictEditor;
use lycoris_app::pull_requests::{PUSH_ACTION, ResolveConflicts, SWITCH_BACK_ACTION};
use lycoris_state::{Notice, NoticeAction, RefreshScope, RepositoryModel};
use lycoris_testkit::TestRepo;
use serde_json::Value;

use crate::operations::{all_notices, banners, dialog, press};
use crate::pull_merge::{
    Gate, allow_only_reads, click, conflicting, drawn, open_merge_box, opened, redraw,
    scroll_to_box,
};
use crate::pull_request_list::{REVIEW_SEARCH, search};
use crate::support::{TestApp, active_model, app_state};

const HELLO_WORLD: &str = "https://github.com/octocat/Hello-World.git";
const BUTTON: &str = "pull-merge-resolve-conflicts";

/// GitHub's repository, and the clone of whoever works on the pull request.
struct Hosted {
    bare: TestRepo,
    author: TestRepo,
}

impl Hosted {
    /// `main` and `fetch-scheduler` from one commit; `base` and `head` are scripts run on
    /// each before pushing.
    fn new(base: &str, head: &str) -> Hosted {
        let bare = TestRepo::new_bare();
        let author = TestRepo::clone_of(&bare);
        author.run("write a.txt start\nwrite b.txt start\ncommit Start\nswitch -c fetch-scheduler");
        author.run(head);
        author.run("switch main");
        author.run(base);
        let hosted = Hosted { bare, author };
        hosted.push();
        hosted
    }

    /// Both sides change a.txt.
    fn conflicting() -> Hosted {
        Hosted::new(
            "write a.txt base\ncommit Base work",
            "write a.txt head\ncommit Head work",
        )
    }

    /// The author pushes both branches; GitHub moves the pull request's head ref with them.
    fn push(&self) {
        self.author.git(&[
            "push",
            "-q",
            "origin",
            "main",
            "fetch-scheduler",
            "fetch-scheduler:refs/pull/1347/head",
        ]);
    }

    fn head(&self) -> String {
        self.bare.rev_parse("fetch-scheduler")
    }

    /// Adds it to `repo` as the remote `upstream`, not fetched yet.
    fn reach_from(&self, repo: &TestRepo) {
        let rewrite = format!("url.{}.insteadOf", self.bare.path().display());
        repo.git(&["config", "--global", "--add", &rewrite, HELLO_WORLD]);
        repo.git(&["remote", "add", "upstream", HELLO_WORLD]);
    }
}

/// The app with #1347 open and conflicting (its answer changed by `edit`), over a clone that
/// has `hosted` as a remote and was prepared with `prepare`.
fn open<'a>(
    hosted: &Hosted,
    edit: &dyn Fn(&mut Value),
    prepare: impl FnOnce(&TestRepo),
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<Gate>, &'a mut VisualTestContext) {
    open_serving(hosted, edit, Vec::new(), prepare, cx)
}

/// [`open`], with `more` served after what opening the pull request asks.
fn open_serving<'a>(
    hosted: &Hosted,
    edit: &dyn Fn(&mut Value),
    more: Vec<String>,
    prepare: impl FnOnce(&TestRepo),
    cx: &'a mut TestAppContext,
) -> (TestApp, Arc<Gate>, &'a mut VisualTestContext) {
    let mut rest = opened(&|repository| {
        conflicting(repository);
        edit(repository);
    });
    rest.extend(more);
    let (app, gate, cx) = open_merge_box(rest, cx);
    hosted.reach_from(app.repo());
    prepare(app.repo());
    read_again(cx);
    scroll_to_box(&app, cx);
    (app, gate, cx)
}

/// Makes the app read the active repository again (tests have no file watcher).
fn read_again(cx: &mut VisualTestContext) {
    let model = active_model(cx).expect("a repository is active");
    model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
    cx.run_until_parked();
    redraw(cx);
}

fn current(repo: &TestRepo) -> String {
    repo.git(&["branch", "--show-current"]).trim().to_owned()
}

fn merging(repo: &TestRepo) -> bool {
    repo.git_output(&["rev-parse", "-q", "--verify", "MERGE_HEAD"])
        .status
        .success()
}

/// Whether `repo`'s `HEAD` is a merge of exactly `ours` and `theirs`.
fn assert_merge_of(repo: &TestRepo, ours: &str, theirs: &str) {
    assert_eq!(repo.rev_parse("HEAD^1"), ours, "first the head");
    assert_eq!(repo.rev_parse("HEAD^2"), theirs, "then the base");
}

fn titled(words: &str, cx: &mut VisualTestContext) -> Notice {
    let notices = all_notices(cx);
    notices
        .iter()
        .find(|notice| notice.title.contains(words))
        .cloned()
        .unwrap_or_else(|| {
            let titles: Vec<_> = notices.iter().map(|notice| &notice.title).collect();
            panic!("no notice says `{words}`: {titles:?}")
        })
}

fn push_offered(cx: &mut VisualTestContext) -> Option<Notice> {
    let push = NoticeAction::Custom(PUSH_ACTION.into());
    banners(cx)
        .into_iter()
        .find(|notice| notice.primary_action() == Some(&push))
}

fn editor(app: &TestApp, cx: &mut VisualTestContext) -> Option<Entity<ConflictEditor>> {
    dialog::<ConflictEditor>(app, cx)
}

/// Once `fetch-scheduler` is checked out the title bar reads its pull request, checks and rules,
/// and a repository made active lists its pull requests. The commits are the app's own merges,
/// so the tests cannot name them; nothing else may be asked, and nothing written.
fn follows_the_checkout(gate: &Gate) {
    const HEAD: &str = "GET https://api.github.com/repos/octocat/Hello-World";
    allow_only_reads(
        gate,
        &[
            &format!("{HEAD}/pulls?head=octocat%3Afetch-scheduler"),
            &format!("{HEAD}/commits/"),
            &format!("{HEAD}/rules/branches/fetch-scheduler"),
            "GET https://api.github.com/repos/ada/widgets/pulls?state=all",
        ],
        "what follows a checkout is read for commits the app makes",
    );
}

/// One click: the latest head checked out, the latest base merged in, the conflicted file in
/// the editor. Concluding the merge offers the push and pushes nothing; pressing the button
/// moves exactly the pull request's branch, and the offer is gone.
#[gpui::test]
fn one_click_reaches_the_conflicts_and_the_push_waits_to_be_asked(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let (head, base) = (hosted.head(), hosted.bare.rev_parse("main"));
    let (app, gate, cx) = open(&hosted, &|_| {}, |_| {}, cx);
    click(BUTTON, cx);
    let repo = app.repo();
    assert_eq!(current(repo), "fetch-scheduler");
    assert_eq!(repo.rev_parse("HEAD"), head);
    assert_eq!(repo.rev_parse("MERGE_HEAD"), base);
    let shown = editor(&app, cx).expect("the conflict editor is open");
    assert_eq!(
        shown.read_with(cx, |editor, _| editor.path().to_owned()),
        "a.txt"
    );
    assert_eq!(cx.opened_url(), None, "not the browser");
    assert!(push_offered(cx).is_none(), "nothing to push yet");

    repo.write("a.txt", "both\n");
    repo.git(&["commit", "-qam", "Merge main"]);
    read_again(cx);
    assert_merge_of(repo, &head, &base);
    assert_eq!(hosted.head(), head, "nothing was pushed by itself");
    let offer = push_offered(cx).expect("the push is offered");
    assert!(offer.title.contains("#1347"), "{}", offer.title);

    press(&offer, &NoticeAction::Custom(PUSH_ACTION.into()), cx);
    assert_eq!(hosted.head(), repo.rev_parse("HEAD"), "now it is");
    assert_eq!(hosted.bare.rev_parse("main"), base, "only the head moved");
    read_again(cx);
    assert!(push_offered(cx).is_none(), "nothing is left to push");
    follows_the_checkout(&gate);
}

/// The local branch is behind the head on GitHub: it is brought up to date before the merge,
/// so the result is on top of the author's latest commit. The base merges cleanly after all,
/// which is said with the push offered, also by the merge box itself.
#[gpui::test]
fn a_branch_left_behind_is_updated_and_a_clean_merge_offers_the_push(cx: &mut TestAppContext) {
    let hosted = Hosted::new(
        "write b.txt base\ncommit Base work",
        "write a.txt head\ncommit Head work",
    );
    let (app, gate, cx) = open(
        &hosted,
        &|_| {},
        |repo| {
            repo.git(&["fetch", "-q", "upstream"]);
            repo.git(&[
                "branch",
                "-q",
                "fetch-scheduler",
                "upstream/fetch-scheduler",
            ]);
            hosted.author.run(
                "switch fetch-scheduler\nwrite a.txt head twice\ncommit More head work\nswitch main",
            );
            hosted.push();
        },
        cx,
    );
    let (head, base) = (hosted.head(), hosted.bare.rev_parse("main"));
    click(BUTTON, cx);
    let repo = app.repo();
    assert_eq!(current(repo), "fetch-scheduler");
    assert_merge_of(repo, &head, &base);
    assert_eq!(repo.read("a.txt"), b"head twice\n");
    assert_eq!(repo.read("b.txt"), b"base\n");
    assert!(editor(&app, cx).is_none(), "nothing to resolve");
    titled("without conflicts", cx);
    assert_eq!(hosted.head(), head, "nothing was pushed by itself");
    assert!(push_offered(cx).is_some());

    cx.simulate_keystrokes("ctrl-3");
    redraw(cx);
    scroll_to_box(&app, cx);
    click("pull-merge-push-resolution", cx);
    assert_eq!(hosted.head(), repo.rev_parse("HEAD"));
    follows_the_checkout(&gate);
}

/// My own commits on the local branch and the author's on GitHub: a merge on top of mine could
/// not be pushed, so the branch is checked out, nothing is merged and "Pull" is offered.
#[gpui::test]
fn a_diverged_branch_is_not_merged_into(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let (app, gate, cx) = open(
        &hosted,
        &|_| {},
        |repo| {
            repo.git(&["fetch", "-q", "upstream"]);
            repo.git(&["switch", "-q", "-c", "fetch-scheduler", "upstream/main~1"]);
            repo.git(&["branch", "-q", "--set-upstream-to=upstream/fetch-scheduler"]);
            repo.run("write mine.txt mine\ncommit My tweak\nswitch main");
        },
        cx,
    );
    let mine = app.repo().rev_parse("fetch-scheduler");
    click(BUTTON, cx);
    assert_eq!(current(app.repo()), "fetch-scheduler");
    assert_eq!(app.repo().rev_parse("HEAD"), mine, "my commit is kept");
    assert!(!merging(app.repo()));
    let notice = titled("have diverged", cx);
    assert_eq!(
        notice.primary_action(),
        Some(&NoticeAction::Custom("Pull".into()))
    );
    assert!(push_offered(cx).is_none());
    follows_the_checkout(&gate);
}

/// Uncommitted changes are stashed only once the user says so: Cancel leaves the file and the
/// branch, accepting goes all the way to the conflicts with the change in a stash.
#[gpui::test]
fn uncommitted_changes_are_stashed_only_after_asking(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let (app, gate, cx) = open(
        &hosted,
        &|_| {},
        |repo| repo.write("a.txt", "unsaved work\n"),
        cx,
    );
    let repo = app.repo();
    click(BUTTON, cx);
    click("resolve-stash-cancel", cx);
    assert_eq!(current(repo), "main");
    assert_eq!(repo.read("a.txt"), b"unsaved work\n");
    assert_eq!(repo.git(&["stash", "list"]), "");
    assert!(drawn(BUTTON, cx), "it can be asked again");

    click(BUTTON, cx);
    click("resolve-stash-accept", cx);
    assert_eq!(current(repo), "fetch-scheduler");
    assert!(merging(repo));
    assert!(editor(&app, cx).is_some());
    assert_eq!(
        repo.git(&["show", "stash@{0}:a.txt"]),
        "unsaved work\n",
        "the change is in the stash"
    );
    follows_the_checkout(&gate);
}

/// The changes are on the head branch itself, so no return to another branch would offer them
/// back: they are offered once the merge is done, and are in the working tree again then.
#[gpui::test]
fn changes_on_the_head_branch_come_back_after_the_merge(cx: &mut TestAppContext) {
    let hosted = Hosted::new(
        "write b.txt base\ncommit Base work",
        "write a.txt head\ncommit Head work",
    );
    let (app, gate, cx) = open(
        &hosted,
        &|_| {},
        |repo| {
            repo.git(&["fetch", "-q", "upstream"]);
            repo.git(&["switch", "-q", "--track", "upstream/fetch-scheduler"]);
            repo.write("a.txt", "unsaved work\n");
        },
        cx,
    );
    let (head, base) = (hosted.head(), hosted.bare.rev_parse("main"));
    click(BUTTON, cx);
    click("resolve-stash-accept", cx);
    let repo = app.repo();
    assert_merge_of(repo, &head, &base);
    assert_eq!(repo.read("a.txt"), b"head\n", "merged in a clean tree");
    let back = titled("Your changes on fetch-scheduler are in a stash", cx);
    let restore = back
        .actions
        .first()
        .cloned()
        .expect("a way to restore them");
    press(&back, &restore, cx);
    assert_eq!(repo.read("a.txt"), b"unsaved work\n");
    assert_eq!(repo.git(&["stash", "list"]), "");
    follows_the_checkout(&gate);
}

/// The head branch is checked out in another worktree: the merge happens there, and that
/// worktree is the active repository.
#[gpui::test]
fn a_branch_in_another_worktree_is_resolved_there(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let folder = tempfile::tempdir().unwrap();
    let tree = folder.path().join("scheduler");
    let (app, gate, cx) = open(
        &hosted,
        &|_| {},
        |repo| {
            repo.git(&["fetch", "-q", "upstream"]);
            repo.git(&[
                "worktree",
                "add",
                "-q",
                "--track",
                "-b",
                "fetch-scheduler",
                tree.to_str().unwrap(),
                "upstream/fetch-scheduler",
            ]);
        },
        cx,
    );
    click(BUTTON, cx);
    let active = active_model(cx).unwrap();
    let active = active.read_with(cx, |model, _| model.path().to_owned());
    assert_eq!(
        active.canonicalize().unwrap(),
        tree.canonicalize().unwrap(),
        "the worktree is shown"
    );
    assert_eq!(current(app.repo()), "main");
    assert!(!merging(app.repo()), "nothing happened in the first one");
    let there = app
        .repo()
        .git(&["-C", tree.to_str().unwrap(), "rev-parse", "MERGE_HEAD"]);
    assert_eq!(there.trim(), hosted.bare.rev_parse("main"));
    assert!(editor(&app, cx).is_some());
    follows_the_checkout(&gate);
}

/// Another merge is in progress: it is said, and nothing starts.
#[gpui::test]
fn another_operation_in_progress_is_left_alone(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let (app, _gate, cx) = open(
        &hosted,
        &|_| {},
        |repo| {
            repo.run(
                "switch -c side\nwrite a.txt side\ncommit Side\nswitch main\nwrite a.txt main\ncommit Main",
            );
            assert!(!repo.git_output(&["merge", "-q", "side"]).status.success());
        },
        cx,
    );
    let theirs = app.repo().rev_parse("MERGE_HEAD");
    click(BUTTON, cx);
    titled("Finish the operation in progress first", cx);
    assert_eq!(current(app.repo()), "main");
    assert_eq!(app.repo().rev_parse("MERGE_HEAD"), theirs);
    assert!(editor(&app, cx).is_none());
}

/// A fork whose author takes no edits: a resolution could never reach the pull request, so
/// nothing is fetched and the reason is given with the way to GitHub.
#[gpui::test]
fn a_fork_that_takes_no_edits_is_said_before_anything_starts(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let fork = |repository: &mut Value| {
        let pull = &mut repository["pullRequest"];
        pull["headRepository"]["owner"]["login"] = "hubot".into();
        pull["headRepositoryOwner"]["login"] = "hubot".into();
        pull["isCrossRepository"] = true.into();
        pull["maintainerCanModify"] = false.into();
    };
    let (app, _gate, cx) = open(&hosted, &fork, |_| {}, cx);
    click(BUTTON, cx);
    let notice = titled("You can't push to #1347's branch", cx);
    assert_eq!(
        notice.detail.as_deref(),
        Some("Its author did not allow edits from maintainers.")
    );
    assert_eq!(current(app.repo()), "main");
    assert_eq!(app.repo().git(&["branch", "-r"]), "", "nothing was fetched");
}

/// Aborting the merge says that the pull request still conflicts and leads back to the branch
/// the user was on; the push is never offered.
#[gpui::test]
fn an_aborted_resolution_leads_back(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let (app, gate, cx) = open(&hosted, &|_| {}, |_| {}, cx);
    click(BUTTON, cx);
    assert!(merging(app.repo()));
    app.repo().git(&["merge", "--abort"]);
    read_again(cx);
    let notice = titled("#1347 still conflicts with upstream/main", cx);
    assert!(push_offered(cx).is_none());
    press(
        &notice,
        &NoticeAction::Custom(SWITCH_BACK_ACTION.into()),
        cx,
    );
    assert_eq!(current(app.repo()), "main");
    assert_eq!(app.repo().rev_parse("fetch-scheduler"), hosted.head());
    follows_the_checkout(&gate);
}

/// A tag is called like the base's remote-tracking branch: git takes the tag for the short
/// name, and the pull request must get the base all the same.
#[gpui::test]
fn a_tag_named_like_the_base_is_not_merged_instead(cx: &mut TestAppContext) {
    let hosted = Hosted::new(
        "write b.txt base\ncommit Base work",
        "write a.txt head\ncommit Head work",
    );
    let (head, base) = (hosted.head(), hosted.bare.rev_parse("main"));
    let (app, gate, cx) = open(
        &hosted,
        &|_| {},
        |repo| {
            repo.git(&["fetch", "-q", "upstream"]);
            repo.git(&["switch", "-q", "-c", "side", "upstream/main~1"]);
            repo.run("write wrong.txt wrong\ncommit Not the base");
            repo.git(&["tag", "upstream/main"]);
            repo.git(&["switch", "-q", "main"]);
        },
        cx,
    );
    click(BUTTON, cx);
    assert_merge_of(app.repo(), &head, &base);
    follows_the_checkout(&gate);
}

/// The merge is aborted and the branch left in a terminal before the app looks again: the
/// changes stashed for it are still offered back.
#[gpui::test]
fn a_resolution_left_from_a_terminal_still_offers_the_stash(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let (app, gate, cx) = open(
        &hosted,
        &|_| {},
        |repo| {
            repo.git(&["fetch", "-q", "upstream"]);
            repo.git(&["switch", "-q", "--track", "upstream/fetch-scheduler"]);
            repo.write("b.txt", "unsaved work\n");
        },
        cx,
    );
    click(BUTTON, cx);
    click("resolve-stash-accept", cx);
    assert!(merging(app.repo()));
    app.repo().git(&["merge", "--abort"]);
    app.repo().git(&["switch", "-q", "main"]);
    read_again(cx);
    titled("Your changes on fetch-scheduler are in a stash", cx);
    follows_the_checkout(&gate);
}

/// GitHub cannot be reached: no branch is made and no file changes, and the button is there
/// to try again.
#[gpui::test]
fn a_failed_fetch_changes_nothing(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let (app, _gate, cx) = open(&hosted, &|_| {}, |_| {}, cx);
    let before = app.repo().git(&["for-each-ref"]);
    std::fs::remove_dir_all(hosted.bare.path()).unwrap();
    click(BUTTON, cx);
    assert_eq!(app.repo().git(&["for-each-ref"]), before);
    assert_eq!(current(app.repo()), "main");
    assert_eq!(app.repo().git(&["status", "--porcelain"]), "");
    assert!(!all_notices(cx).is_empty(), "the failure is reported");
    assert!(drawn(BUTTON, cx));
}

/// A remote that keeps only `main`: the fetched head has no remote-tracking branch, and a
/// local branch must not be made from whatever is checked out instead.
#[gpui::test]
fn a_head_git_did_not_keep_makes_no_branch(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let (app, _gate, cx) = open(
        &hosted,
        &|_| {},
        |repo| {
            repo.git(&[
                "config",
                "remote.upstream.fetch",
                "+refs/heads/main:refs/remotes/upstream/main",
            ]);
        },
        cx,
    );
    click(BUTTON, cx);
    assert_eq!(current(app.repo()), "main");
    assert_eq!(
        app.repo().git(&["branch", "--format=%(refname:short)"]),
        "main\n"
    );
    assert!(!merging(app.repo()));
    let said = all_notices(cx).iter().any(|notice| {
        let detail = notice.detail.as_deref().unwrap_or_default();
        format!("{} {detail}", notice.title).contains("upstream/fetch-scheduler")
    });
    assert!(said, "the missing branch is named: {:?}", all_notices(cx));
}

/// The user goes on to another repository while the fetch runs: the merge still happens where
/// it was asked for, and the other repository keeps the screen, with a word on where the
/// conflicts are.
#[gpui::test]
fn switching_repositories_meanwhile_keeps_the_other_one_shown(cx: &mut TestAppContext) {
    let hosted = Hosted::conflicting();
    let other = TestRepo::script("write other.txt one\ncommit Other");
    // Coming back to the first repository counts the reviews that wait for the viewer again.
    let reviews = vec![search(REVIEW_SEARCH, Vec::new())];
    let (app, gate, cx) = open_serving(&hosted, &|_| {}, reviews, |_| {}, cx);
    let workspace = app_state(cx, |state, _| state.workspace.clone());
    let path = other.path().to_owned();
    let first: Entity<RepositoryModel> = active_model(cx).unwrap();
    workspace
        .update(cx, |workspace, cx| workspace.add(path, cx))
        .detach();
    cx.run_until_parked();
    let first_id = first.read_with(cx, |model, _| model.id);
    let other_id = workspace.read_with(cx, |workspace, cx| {
        workspace
            .repositories()
            .iter()
            .map(|model| model.read(cx).id)
            .find(|id| *id != first_id)
            .expect("the other repository was added")
    });
    workspace.update(cx, |workspace, cx| workspace.activate(first_id, cx));
    cx.run_until_parked();
    redraw(cx);
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(ResolveConflicts), cx);
    });
    workspace.update(cx, |workspace, cx| workspace.activate(other_id, cx));
    cx.run_until_parked();

    assert!(merging(app.repo()), "merged where it was asked for");
    assert_eq!(
        active_model(cx).unwrap().read_with(cx, |m, _| m.id),
        other_id
    );
    assert!(
        editor(&app, cx).is_none(),
        "no editor over another repository"
    );
    titled("The conflicts of #1347 are waiting in", cx);
    follows_the_checkout(&gate);
}
