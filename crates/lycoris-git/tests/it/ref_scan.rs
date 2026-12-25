//! Branches, tags and history decorations resolved through the commit-graph,
//! against git as the oracle, on every repository shape that changes whether the graph may
//! answer: a current graph, none, a stale one (commits after it was written), replace refs
//! (git and gix then ignore the graph), a grafts file, and a ref to a commit the graph lists
//! but the object database lost.
//!
//! Each fixture holds every kind of ref the listings meet: local and remote-tracking branches,
//! a symbolic `origin/HEAD`, lightweight, annotated and nested (tag-of-tag) tags, a tag of a
//! tree, and a branch whose ref names an annotated tag object, some packed and some loose.

use std::collections::BTreeMap;

use lycoris_git::{LogRefs, LogScope, Repository};
use lycoris_testkit::TestRepo;

use crate::support::open;

/// The repository every fixture starts from (module docs), with all refs packed.
fn base() -> TestRepo {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        tag light-first
        branch feature
        write b.txt two
        commit second
        switch -q feature
        write c.txt three
        commit on feature
        switch -q main
        merge feature
        write d.txt four
        commit after merge
        ",
    );
    repo.git(&["tag", "-a", "-m", "Release one", "v1.0", "HEAD~1"]);
    repo.git(&["tag", "-a", "-m", "Nested", "nested", "v1.0"]);
    repo.git(&["tag", "tree-tag", "HEAD^{tree}"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD~1"]);
    repo.git(&["update-ref", "refs/remotes/origin/feature", "feature"]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ]);
    repo.git(&["pack-refs", "--all"]);
    // git refuses to point a branch at a tag object, but a ref file can; the listings peel it.
    let tag_object = repo.rev_parse("v1.0");
    repo.write(".git/refs/heads/at-tag", format!("{tag_object}\n"));
    repo
}

/// Writes a commit-graph of every reachable commit, as `git gc` or `git maintenance` does.
fn write_graph(repo: &TestRepo) {
    repo.git(&["commit-graph", "write", "--reachable"]);
}

/// Adds commits, a branch and two tags after the graph was written, all loose.
fn grow_past_graph(repo: &TestRepo) {
    repo.run(
        "
        write e.txt five
        commit newer than the graph
        branch fresh
        tag light-fresh
        ",
    );
    repo.git(&["tag", "-a", "-m", "Fresh release", "v2.0"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
}

/// Whether gix (and so the engine) may use the repository's commit-graph.
fn graph_in_use(repo: &TestRepo) -> bool {
    let repo = gix::open(repo.path()).unwrap();
    repo.commit_graph_if_enabled().unwrap().is_some()
}

/// git's view of one ref after peeling: (full name, peeled oid, object type, committer time
/// of a commit or 0).
type GitRef = (String, String, String, i64);

/// Every non-symbolic ref under `refs/heads`, `refs/remotes` and `refs/tags` that resolves,
/// peeled with `^{}`.
fn git_refs(repo: &TestRepo) -> Vec<GitRef> {
    repo.git(&[
        "for-each-ref",
        "--format=%(refname)%00%(symref)",
        "refs/heads",
        "refs/remotes",
        "refs/tags",
    ])
    .lines()
    .filter_map(|line| {
        let (name, symref) = line.split_once('\0').unwrap();
        symref.is_empty().then(|| name.to_owned())
    })
    .filter_map(|name| {
        // A ref whose object is missing does not peel; git ignores such a broken ref.
        let output = repo.git_output(&["rev-parse", "--verify", "-q", &format!("{name}^{{}}")]);
        if !output.status.success() {
            return None;
        }
        let peeled = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        let kind = repo.git(&["cat-file", "-t", &peeled]).trim().to_owned();
        let time = if kind == "commit" {
            repo.git(&["show", "-s", "--format=%ct", &peeled])
                .trim()
                .parse()
                .unwrap()
        } else {
            0
        };
        Some((name, peeled, kind, time))
    })
    .collect()
}

/// Asserts that branches, tags and decorations equal git's view, and returns the engine's
/// full listings for comparing configurations.
fn assert_matches_git(repo: &TestRepo, label: &str) -> Listings {
    let engine = open(repo);
    let git = git_refs(repo);

    let branches = engine.list_branches().unwrap();
    let expected: Vec<(String, String, i64)> = git
        .iter()
        .filter(|(name, ..)| !name.starts_with("refs/tags/"))
        .map(|(name, oid, _, time)| (name.clone(), oid.clone(), *time))
        .collect();
    let ours: Vec<(String, String, i64)> = branches
        .items
        .iter()
        .map(|branch| {
            (
                branch.full_name.to_string(),
                branch.oid.to_string(),
                branch.last_commit_time,
            )
        })
        .collect();
    assert_eq!(
        ours, expected,
        "{label}: branches (name, tip, committer time)"
    );

    let tags = engine.list_tags().unwrap();
    let expected: Vec<(String, String, bool)> = git
        .iter()
        .filter(|(name, _, kind, _)| name.starts_with("refs/tags/") && kind == "commit")
        .map(|(name, oid, ..)| {
            let annotated = repo.git(&["cat-file", "-t", name]).trim() == "tag";
            (
                name["refs/tags/".len()..].to_owned(),
                oid.clone(),
                annotated,
            )
        })
        .collect();
    let ours: Vec<(String, String, bool)> = tags
        .items
        .iter()
        .map(|tag| {
            (
                tag.name.to_string(),
                tag.target.to_string(),
                tag.annotation.is_some(),
            )
        })
        .collect();
    assert_eq!(
        ours, expected,
        "{label}: tags (name, peeled target, annotated)"
    );

    let decorations = engine.log_refs().unwrap();
    let head = engine.head().unwrap();
    assert_eq!(
        decorations,
        LogRefs::new(&head, &branches.items, &tags.items),
        "{label}: decorations"
    );
    let listings = Listings::read(&engine);
    // Without a graph the commits a history walk read answer in its place from then on.
    engine.log_walk(&LogScope::All).unwrap();
    assert_eq!(
        Listings::read(&engine),
        listings,
        "{label}: after a history walk"
    );
    listings
}

/// Everything the three listings return, for comparing one repository read two ways.
#[derive(Debug, PartialEq)]
struct Listings {
    branches: lycoris_git::Listed<lycoris_git::Branch>,
    tags: lycoris_git::Listed<lycoris_git::Tag>,
    decorations: LogRefs,
}

impl Listings {
    fn read(engine: &Repository) -> Listings {
        Listings {
            branches: engine.list_branches().unwrap(),
            tags: engine.list_tags().unwrap(),
            decorations: engine.log_refs().unwrap(),
        }
    }
}

/// Asserts the listings with the graph equal the listings read through objects alone
/// (`core.commitGraph=false`, which is the path every ref took before WP1).
fn assert_same_without_graph(repo: &TestRepo, with_graph: &Listings, label: &str) {
    repo.git(&["config", "core.commitGraph", "false"]);
    assert!(!graph_in_use(repo));
    let without = Listings::read(&open(repo));
    repo.git(&["config", "--unset", "core.commitGraph"]);
    assert_eq!(
        *with_graph, without,
        "{label}: graph and object reads differ"
    );
}

#[test]
fn listings_match_git_with_a_current_commit_graph() {
    let repo = base();
    write_graph(&repo);
    assert!(graph_in_use(&repo));
    let listings = assert_matches_git(&repo, "graph");
    assert_same_without_graph(&repo, &listings, "graph");
}

#[test]
fn listings_match_git_without_a_commit_graph() {
    let repo = base();
    grow_past_graph(&repo);
    assert!(!graph_in_use(&repo));
    assert_matches_git(&repo, "no graph");
}

#[test]
fn listings_match_git_with_commits_newer_than_the_graph() {
    let repo = base();
    write_graph(&repo);
    grow_past_graph(&repo);
    assert!(graph_in_use(&repo));
    let listings = assert_matches_git(&repo, "stale graph");
    assert_same_without_graph(&repo, &listings, "stale graph");
}

#[test]
fn listings_match_git_with_replace_refs() {
    let repo = base();
    write_graph(&repo);
    // Replace the first commit with the second: reading `light-first` now reads the second
    // commit's content (its committer time included), and the graph no longer applies.
    let first = repo.rev_parse("light-first");
    let second = repo.rev_parse("main~2");
    repo.git(&["replace", &first, &second]);
    assert!(!graph_in_use(&repo), "replace refs disable the graph");
    let listings = assert_matches_git(&repo, "replace");
    let light_first = listings
        .tags
        .items
        .iter()
        .find(|tag| tag.name == "light-first")
        .unwrap();
    assert_eq!(
        light_first.target.to_string(),
        first,
        "ids are never replaced"
    );
}

#[test]
fn listings_match_git_with_a_grafts_file() {
    let repo = base();
    write_graph(&repo);
    // Graft `main` onto the root alone: parents change, refs and committer times do not.
    let head = repo.rev_parse("main");
    let root = repo.rev_parse("light-first");
    repo.write(".git/info/grafts", format!("{head} {root}\n"));
    let listings = assert_matches_git(&repo, "grafts");
    assert_same_without_graph(&repo, &listings, "grafts");
}

#[test]
fn a_ref_to_a_commit_the_graph_lists_but_the_objects_lost_is_unreadable() {
    let repo = base();
    repo.run(
        "
        switch -q -c doomed
        write lost.txt lost
        commit about to be pruned
        switch -q main
        ",
    );
    // A repository without a graph whose commits were all read before one was lost.
    let walked = open(&repo);
    walked.log_walk(&LogScope::All).unwrap();
    write_graph(&repo);
    let lost = repo.rev_parse("doomed");
    std::fs::remove_file(
        repo.path()
            .join(".git/objects")
            .join(&lost[..2])
            .join(&lost[2..]),
    )
    .unwrap();
    assert!(graph_in_use(&repo));

    // git skips the broken ref ("ignoring broken ref"); so does every listing.
    assert_matches_git(&repo, "pruned");
    repo.git(&["config", "core.commitGraph", "false"]);
    for engine in [open(&repo), walked.reopen().unwrap()] {
        let branches = engine.list_branches().unwrap();
        let unreadable: Vec<String> = branches
            .unreadable
            .iter()
            .map(|broken| broken.name.to_string())
            .collect();
        assert_eq!(unreadable, ["refs/heads/doomed"]);
    }
    repo.git(&["config", "--unset", "core.commitGraph"]);
    let branches = open(&repo).list_branches().unwrap();
    assert_eq!(branches.unreadable.len(), 1);
}

#[test]
fn branch_times_come_from_the_commit_for_refs_outside_the_graph() {
    // A stale graph splits the refs: some resolve from the graph, some through objects; both
    // must report the commit's own committer time, which differs per commit here.
    let repo = base();
    write_graph(&repo);
    grow_past_graph(&repo);
    let branches = open(&repo).list_branches().unwrap().items;
    let times: BTreeMap<String, i64> = branches
        .iter()
        .map(|branch| (branch.name.to_string(), branch.last_commit_time))
        .collect();
    assert!(times["fresh"] > times["feature"], "{times:?}");
    assert_eq!(times["fresh"], times["origin/main"]);
}

/// `git pack-refs` (which `git gc` runs in the background) moves refs from files into
/// `packed-refs`. A listing that overlaps it reads the packed refs before and the files after,
/// and so could miss a ref in both or fail on a file that is gone.
#[test]
fn refs_packed_while_they_are_listed_are_all_listed() {
    use std::sync::atomic::{AtomicBool, Ordering};

    const EACH: usize = 150;
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let id = repo.rev_parse("HEAD");
    let names: Vec<String> = (0..EACH)
        .flat_map(|n| [format!("refs/heads/b{n:03}"), format!("refs/tags/t{n:03}")])
        .collect();
    let git_dir = repo.path().join(".git");
    // As git writes a ref: a finished file, renamed into place.
    let make_loose = || {
        for name in &names {
            let written = git_dir.join("ref-being-written");
            std::fs::write(&written, format!("{id}\n")).unwrap();
            std::fs::rename(&written, git_dir.join(name)).unwrap();
        }
    };
    make_loose();
    let engine = open(&repo);
    let expected = Listings::read(&engine);
    assert_eq!(expected.branches.items.len(), EACH + 1);
    assert_eq!(expected.tags.items.len(), EACH);

    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let packer = scope.spawn(|| {
            let mut rounds = 0;
            while !done.load(Ordering::Relaxed) {
                repo.git(&["pack-refs", "--all"]);
                make_loose();
                rounds += 1;
            }
            rounds
        });
        let mut wrong = Vec::new();
        for read in 0..300 {
            let listed = [
                engine.list_branches().map(|b| b.items.len()),
                engine.list_tags().map(|t| t.items.len()),
                engine
                    .log_refs()
                    .map(|refs| usize::from(refs != expected.decorations)),
            ];
            let whole = matches!(listed, [Ok(b), Ok(t), Ok(0)] if b == EACH + 1 && t == EACH);
            if !whole {
                wrong.push(format!("read {read}: {listed:?}"));
            }
        }
        done.store(true, Ordering::Relaxed);
        assert!(packer.join().unwrap() > 1, "the refs were never packed");
        assert!(
            wrong.is_empty(),
            "{} of 300 reads: {:?}",
            wrong.len(),
            wrong.first()
        );
    });
}
