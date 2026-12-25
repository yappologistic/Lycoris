//! `Repository::log` and `Repository::commit` against `git log`.

use std::fmt::Write as _;

use lycoris_git::{GitError, Interrupt, LogQuery, LogScope, Oid, RefKind, RefLabel};
use lycoris_testkit::TestRepo;

use crate::support::open;

/// A `git fast-import` stream: `main` with `count` commits, where every tenth commit merges a
/// three-commit side branch forked five commits earlier, plus a `topic` branch, a remote-style
/// ref and tags. Builds thousands of commits in a fraction of a second.
///
/// Side commits are dated just after their fork point, older than the main commits they are
/// merged past, so commit-date order interleaves them while topological order keeps each side
/// branch together: a date-ordered walk cannot pass for a topological one.
fn history_stream(count: usize) -> String {
    let mut stream = String::new();
    let mut time = 1_700_000_000u64;
    let mut mark = 0usize;
    let mut main_marks = Vec::new();
    let mut commit = |stream: &mut String,
                      branch: &str,
                      parents: &[usize],
                      message: &str,
                      dated: Option<u64>| {
        mark += 1;
        time += 60;
        let time = dated.unwrap_or(time);
        let file = format!("{branch}-{mark}");
        writeln!(stream, "commit refs/heads/{branch}\nmark :{mark}").unwrap();
        writeln!(stream, "author Ann <ann@example.com> {time} +0100").unwrap();
        writeln!(stream, "committer Ann <ann@example.com> {time} +0100").unwrap();
        writeln!(stream, "data {}\n{message}", message.len()).unwrap();
        for (index, parent) in parents.iter().enumerate() {
            let keyword = if index == 0 { "from" } else { "merge" };
            writeln!(stream, "{keyword} :{parent}").unwrap();
        }
        writeln!(stream, "M 100644 inline {file}\ndata 2\n{}\n", mark % 10).unwrap();
        (mark, time)
    };
    let mut main_times = Vec::new();
    for index in 0..count {
        let parents: Vec<usize> = main_marks.last().copied().into_iter().collect();
        let (merged, at) = if index % 10 == 9 && main_marks.len() > 5 {
            let fork = main_marks.len() - 5;
            let mut side = main_marks[fork];
            for (step, message) in ["side one", "side two", "side three"].iter().enumerate() {
                let dated = main_times[fork] + 10 * (step as u64 + 1);
                side = commit(&mut stream, "side", &[side], message, Some(dated)).0;
            }
            commit(&mut stream, "main", &[parents[0], side], "Merge side", None)
        } else {
            let message = format!("change {index}\n\nBody of change {index}.");
            commit(&mut stream, "main", &parents, &message, None)
        };
        main_marks.push(merged);
        main_times.push(at);
    }
    let topic_base = main_marks[count / 2];
    let (topic, _) = commit(&mut stream, "topic", &[topic_base], "topic work", None);
    writeln!(
        stream,
        "reset refs/remotes/origin/main\nfrom :{}\n",
        main_marks[count - 3]
    )
    .unwrap();
    writeln!(stream, "reset refs/tags/v1\nfrom :{}\n", main_marks[10]).unwrap();
    writeln!(stream, "reset refs/lycoris/oplog/1\nfrom :{topic}\n").unwrap();
    stream
}

fn fixture(count: usize) -> TestRepo {
    let repo = TestRepo::new();
    repo.git_with_stdin(
        &["fast-import", "--quiet"],
        history_stream(count).as_bytes(),
    );
    repo.git(&["reset", "-q", "--hard", "main"]);
    repo.git(&["tag", "-a", "-m", "annotated", "v2", "main~20"]);
    repo.git(&["commit-graph", "write", "--reachable"]);
    repo
}

/// git's decoration string for one commit, as `%D` prints it with only branches, remote
/// branches and tags.
fn decoration(labels: &[RefLabel]) -> String {
    let mut parts: Vec<String> = labels
        .iter()
        .map(|label| match label.kind {
            RefKind::DetachedHead => "HEAD".to_owned(),
            RefKind::CurrentBranch => format!("HEAD -> {}", label.name),
            RefKind::Branch | RefKind::RemoteBranch => label.name.to_string(),
            RefKind::Tag => format!("tag: {}", label.name),
        })
        .collect();
    parts.sort();
    parts.join(", ")
}

fn git_log(repo: &TestRepo, revs: &[&str]) -> Vec<(String, String, String)> {
    let mut args = vec![
        "log",
        "--topo-order",
        "--format=%H%x00%P%x00%D",
        "--decorate-refs=HEAD",
        "--decorate-refs=refs/heads",
        "--decorate-refs=refs/remotes",
        "--decorate-refs=refs/tags",
    ];
    args.extend_from_slice(revs);
    repo.git(&args)
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split('\0').collect();
            let mut decorations: Vec<&str> =
                fields[2].split(", ").filter(|d| !d.is_empty()).collect();
            decorations.sort_unstable();
            (
                fields[0].to_owned(),
                fields[1].to_owned(),
                decorations.join(", "),
            )
        })
        .collect()
}

fn our_log(repo: &TestRepo, scope: &LogScope, page_size: usize) -> Vec<(String, String, String)> {
    let opened = open(repo);
    let mut rows = Vec::new();
    let mut offset = 0;
    loop {
        let page = opened
            .log(
                &LogQuery {
                    scope: scope.clone(),
                    offset,
                    limit: page_size,
                },
                &Interrupt::new(),
            )
            .unwrap();
        assert!(page.commits.len() <= page_size);
        offset += page.commits.len();
        rows.extend(page.commits.iter().map(|commit| {
            let parents: Vec<String> = commit.parents.iter().map(ToString::to_string).collect();
            (
                commit.oid.to_string(),
                parents.join(" "),
                decoration(&commit.refs),
            )
        }));
        if !page.has_more {
            break;
        }
    }
    rows
}

#[test]
fn pages_of_a_thousand_commits_match_git_log_topo_order() {
    let repo = fixture(1200);
    let expected = git_log(&repo, &["HEAD"]);
    assert!(expected.len() > 1200, "{}", expected.len());
    assert!(
        expected.iter().any(|(_, parents, _)| parents.contains(' ')),
        "has merges"
    );
    let actual = our_log(&repo, &LogScope::Head, 1000);
    assert_eq!(actual.len(), expected.len());
    assert_eq!(actual, expected);
}

#[test]
fn all_refs_match_git_and_skip_hidden_namespaces() {
    let repo = fixture(300);
    let expected = git_log(&repo, &["HEAD", "--branches", "--remotes", "--tags"]);
    let actual = our_log(&repo, &LogScope::All, 1000);
    assert_eq!(actual, expected);
    // The oplog ref points at `topic`'s tip, which is visible anyway, but never as a label.
    let oplog = repo.rev_parse("refs/lycoris/oplog/1");
    let row = actual.iter().find(|(oid, _, _)| *oid == oplog).unwrap();
    assert_eq!(row.2, "topic");
}

#[test]
fn local_branches_scope_matches_git() {
    let repo = fixture(120);
    let expected = git_log(&repo, &["HEAD", "--branches"]);
    assert_eq!(our_log(&repo, &LogScope::LocalBranches, 37), expected);
}

#[test]
fn a_detached_head_is_decorated_and_walked() {
    let repo = fixture(40);
    repo.git(&["switch", "-q", "--detach", "main~3"]);
    let expected = git_log(&repo, &["HEAD"]);
    let actual = our_log(&repo, &LogScope::Head, 1000);
    assert_eq!(actual, expected);
    assert!(actual[0].2.starts_with("HEAD"), "{:?}", actual[0]);
}

#[test]
fn an_unborn_branch_has_no_history() {
    let repo = TestRepo::new();
    let page = open(&repo)
        .log(
            &LogQuery {
                scope: LogScope::Head,
                offset: 0,
                limit: 50,
            },
            &Interrupt::new(),
        )
        .unwrap();
    assert!(page.commits.is_empty() && !page.has_more);
}

#[test]
fn summaries_authors_and_mailmap_match_git() {
    let repo = TestRepo::script(
        "
        write .mailmap Real Name <real@example.com> <test@lycoris.invalid>
        commit subject line\\nwrapped onto two lines\\n\\nThe body.\\n\\nSecond paragraph.
        ",
    );
    let oid: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let opened = open(&repo);
    let page = opened
        .log(
            &LogQuery {
                scope: LogScope::Head,
                offset: 0,
                limit: 1,
            },
            &Interrupt::new(),
        )
        .unwrap();
    let summary = &page.commits[0];
    assert_eq!(
        summary.summary.to_string(),
        repo.git(&["log", "-1", "--format=%s"]).trim_end()
    );
    assert_eq!(
        format!(
            "{} <{}> {}",
            summary.author.name, summary.author.email, summary.author.time
        ),
        repo.git(&["log", "-1", "--format=%aN <%aE> %at"])
            .trim_end()
    );

    let detail = opened.commit(oid).unwrap();
    assert_eq!(detail.summary, summary.summary);
    assert_eq!(
        detail.body.to_string(),
        repo.git(&["log", "-1", "--format=%b"]).trim()
    );
    assert_eq!(
        detail.message.to_string(),
        repo.git(&["log", "-1", "--format=%B"])
            .trim_end()
            .to_owned()
            + "\n"
    );
    assert_eq!(
        format!(
            "{} <{}> {}",
            detail.committer.name, detail.committer.email, detail.committer.time
        ),
        repo.git(&["log", "-1", "--format=%cN <%cE> %ct"])
            .trim_end()
    );
}

/// Reading a commit lists no ref. A packed-refs file git cannot read makes
/// every ref listing fail, yet the commit still reads.
#[test]
fn reading_a_commit_lists_no_refs() {
    let repo = fixture(30);
    let oid: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let opened = open(&repo);
    std::fs::write(
        repo.path().join(".git/packed-refs"),
        "# pack-refs with: peeled fully-peeled sorted\nnot a ref line\n",
    )
    .unwrap();
    let opened_after = open(&repo);
    assert!(
        opened_after.log_refs().is_err(),
        "precondition: listing refs fails in this repository"
    );
    let detail = opened_after.commit(oid).unwrap();
    assert_eq!(detail.oid, oid);
    assert_eq!(opened.commit(oid).unwrap().summary, detail.summary);
}

#[test]
fn commit_details_report_parents_and_reject_non_commits() {
    let repo = fixture(30);
    let merge: Oid = repo.rev_parse(":/Merge side").parse().unwrap();
    let detail = open(&repo).commit(merge).unwrap();
    let expected: Vec<String> = repo
        .git(&["log", "-1", "--format=%P", &merge.to_string()])
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let parents: Vec<String> = detail.parents.iter().map(ToString::to_string).collect();
    assert_eq!(parents, expected);

    let tree: Oid = repo.rev_parse("HEAD^{tree}").parse().unwrap();
    assert!(matches!(
        open(&repo).commit(tree),
        Err(GitError::NotFound { .. })
    ));
    let missing: Oid = "1111111111111111111111111111111111111111".parse().unwrap();
    assert!(matches!(
        open(&repo).commit(missing),
        Err(GitError::NotFound { .. })
    ));
}

#[test]
fn an_interrupted_walk_is_cancelled() {
    let repo = fixture(50);
    let interrupt = Interrupt::new();
    interrupt.interrupt();
    // Past the end too: skipping the earlier pages is part of the walk.
    for offset in [0, 1000] {
        let result = open(&repo).log(
            &LogQuery {
                scope: LogScope::Head,
                offset,
                limit: 10,
            },
            &interrupt,
        );
        assert!(
            matches!(result, Err(GitError::Cancelled { .. })),
            "offset {offset}: {result:?}"
        );
    }
}

/// Every commit of `scope` through one resumed walk, `page_size` at a time.
fn walked_log(
    repo: &TestRepo,
    scope: &LogScope,
    page_size: usize,
) -> Vec<(String, String, String)> {
    let mut walk = open(repo).log_walk(scope).unwrap();
    let mut rows = Vec::new();
    loop {
        assert_eq!(walk.position(), rows.len());
        let page = walk.next_page(page_size, &Interrupt::new()).unwrap();
        rows.extend(page.commits.iter().map(|commit| {
            let parents: Vec<String> = commit.parents.iter().map(ToString::to_string).collect();
            (
                commit.oid.to_string(),
                parents.join(" "),
                decoration(&commit.refs),
            )
        }));
        if !page.has_more {
            return rows;
        }
    }
}

#[test]
fn a_resumed_walk_matches_git_with_and_without_a_commit_graph() {
    let repo = fixture(1200);
    let expected = git_log(&repo, &["--all"]);

    assert_eq!(walked_log(&repo, &LogScope::All, 97), expected);

    // Without a commit-graph the walk takes another path through gix (indegrees computed up
    // front instead of by generation number); the order must not change.
    std::fs::remove_file(repo.path().join(".git/objects/info/commit-graph")).unwrap();
    assert_eq!(walked_log(&repo, &LogScope::All, 97), expected);
    assert_eq!(
        our_log(&repo, &LogScope::Head, 250),
        git_log(&repo, &["HEAD"])
    );
}

#[test]
fn a_walk_skips_forward_and_stops_at_the_end() {
    let repo = fixture(100);
    let expected = git_log(&repo, &["HEAD"]);
    let mut walk = open(&repo).log_walk(&LogScope::Head).unwrap();

    walk.skip_to(30, &Interrupt::new()).unwrap();
    let page = walk.next_page(5, &Interrupt::new()).unwrap();
    let oids: Vec<String> = page.commits.iter().map(|c| c.oid.to_string()).collect();
    let wanted: Vec<String> = expected[30..35].iter().map(|row| row.0.clone()).collect();
    assert_eq!(oids, wanted);
    assert!(page.has_more);

    // A walk never moves back.
    walk.skip_to(0, &Interrupt::new()).unwrap();
    assert_eq!(walk.position(), 35);

    walk.skip_to(usize::MAX, &Interrupt::new()).unwrap();
    assert_eq!(walk.position(), expected.len());
    let last = walk.next_page(5, &Interrupt::new()).unwrap();
    assert!(last.commits.is_empty() && !last.has_more);
}

#[test]
fn a_page_ending_exactly_at_the_last_commit_has_no_more() {
    let repo = fixture(40);
    let total = git_log(&repo, &["HEAD"]).len();
    let mut walk = open(&repo).log_walk(&LogScope::Head).unwrap();

    let page = walk.next_page(total, &Interrupt::new()).unwrap();

    assert_eq!(page.commits.len(), total);
    assert!(!page.has_more);
}

#[test]
fn a_shallow_clone_ends_at_its_boundary_like_git() {
    let origin = fixture(60);
    let clone = TestRepo::new();
    clone.git(&[
        "fetch",
        "-q",
        "--depth=7",
        &format!("file://{}", origin.path().display()),
        "main:refs/remotes/origin/main",
    ]);
    clone.git(&["reset", "-q", "--hard", "origin/main"]);
    assert!(clone.path().join(".git/shallow").exists());

    let expected = git_log(&clone, &["HEAD"]);
    assert!(expected.len() < 60, "{}", expected.len());
    // git shows boundary commits without parents.
    let ours: Vec<(String, String)> = walked_log(&clone, &LogScope::Head, 10)
        .into_iter()
        .map(|(oid, parents, _)| (oid, parents))
        .collect();
    let theirs: Vec<(String, String)> = expected
        .into_iter()
        .map(|(oid, parents, _)| (oid, parents))
        .collect();
    assert_eq!(ours, theirs);
}

#[test]
fn a_walk_can_move_to_a_background_thread() {
    fn assert_send<T: Send + 'static>() {}
    assert_send::<lycoris_git::LogWalk>();
}

/// Every commit of `scope` through one resumed walk, and whether the walk ran over the
/// commit-graph.
fn walked_log_and_path(
    repo: &TestRepo,
    scope: &LogScope,
    page_size: usize,
) -> (Vec<(String, String, String)>, bool) {
    let uses_graph = open(repo).log_walk(scope).unwrap().uses_commit_graph();
    (walked_log(repo, scope, page_size), uses_graph)
}

/// `fixture(count)` plus a `skewed` branch forked at `main~150` whose first twelve commits
/// are dated backwards (each 1 h older than its parent, all older than the fork), topped by a
/// commit dated like `main~5`. Commit time and generation then disagree: ordering the
/// in-degree walk by commit time would show the fork point (reached first along `main`)
/// before the backdated commits above it, which corrected commit dates prevent.
fn skewed_fixture(count: usize) -> TestRepo {
    let repo = fixture(count);
    let fork = repo.rev_parse("main~150");
    let top_time = repo.git(&["log", "-1", "--format=%ct", "main~5"]);
    let mut stream = String::new();
    let mut time = 1_600_000_000u64;
    let mut parent = fork;
    for step in 0..12 {
        time -= 3600;
        writeln!(stream, "commit refs/heads/skewed\nmark :{}", step + 1).unwrap();
        writeln!(stream, "committer Ann <ann@example.com> {time} +0000").unwrap();
        writeln!(stream, "data 6\nskewed\nfrom {parent}").unwrap();
        writeln!(
            stream,
            "M 100644 inline skew-{step}\ndata 2\n{}\n",
            step % 10
        )
        .unwrap();
        parent = format!(":{}", step + 1);
    }
    writeln!(stream, "commit refs/heads/skewed\nmark :13").unwrap();
    writeln!(
        stream,
        "committer Ann <ann@example.com> {} +0000",
        top_time.trim()
    )
    .unwrap();
    writeln!(stream, "data 3\ntop\nfrom :12\n").unwrap();
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    repo.git(&["commit-graph", "write", "--reachable"]);
    repo
}

#[test]
fn the_commit_graph_walk_equals_git_and_the_object_walk() {
    let repo = skewed_fixture(600);
    let graph_file = repo.path().join(".git/objects/info/commit-graph");
    let scopes = [
        (LogScope::Head, vec!["HEAD"]),
        (LogScope::LocalBranches, vec!["HEAD", "--branches"]),
        (LogScope::All, vec!["--all"]),
    ];
    for (scope, revs) in &scopes {
        let expected = git_log(&repo, revs);
        let (with_graph, uses_graph) = walked_log_and_path(&repo, scope, 61);
        assert!(uses_graph, "{scope:?} should walk the commit-graph");
        assert_eq!(with_graph, expected, "{scope:?} over the graph");
    }

    // Topological levels (generation numbers v1) instead of corrected commit dates.
    repo.git(&[
        "-c",
        "commitGraph.generationVersion=1",
        "commit-graph",
        "write",
        "--reachable",
    ]);
    for (scope, revs) in &scopes {
        let (with_levels, uses_graph) = walked_log_and_path(&repo, scope, 61);
        assert!(uses_graph);
        assert_eq!(
            with_levels,
            git_log(&repo, revs),
            "{scope:?} over v1 levels"
        );
    }

    std::fs::remove_file(&graph_file).unwrap();
    for (scope, revs) in &scopes {
        let (without_graph, uses_graph) = walked_log_and_path(&repo, scope, 61);
        assert!(!uses_graph, "{scope:?} has no graph to walk");
        assert_eq!(
            without_graph,
            git_log(&repo, revs),
            "{scope:?} over objects"
        );
    }
}

#[test]
fn a_tip_newer_than_the_commit_graph_falls_back_to_reading_objects() {
    let repo = fixture(300);
    repo.write("new.txt", "after the graph\n");
    repo.git(&["add", "new.txt"]);
    repo.git(&["commit", "-q", "-m", "after the graph"]);

    let (rows, uses_graph) = walked_log_and_path(&repo, &LogScope::All, 50);

    assert!(!uses_graph);
    assert_eq!(rows, git_log(&repo, &["--all"]));
    // The rest of the history still comes from the graph, so no notice is due.
    let mut walk = open(&repo).log_walk(&LogScope::All).unwrap();
    walk.next_page(50, &Interrupt::new()).unwrap();
    assert!(!walk.needs_commit_graph());
}

#[test]
fn a_walk_from_given_refs_ignores_refs_that_moved_since() {
    let repo = fixture(200);
    let opened = open(&repo);
    let before = opened.log_refs().unwrap();
    let expected = git_log(&repo, &["--all"]);

    // Refs move on disk after the snapshot was taken.
    repo.git(&["switch", "-q", "-c", "later"]);
    repo.write("later.txt", "later\n");
    repo.git(&["add", "later.txt"]);
    repo.git(&["commit", "-q", "-m", "later"]);
    repo.git(&["tag", "v9", "HEAD~5"]);

    let mut walk = opened.log_walk_with(&LogScope::All, before).unwrap();
    let page = walk.next_page(10_000, &Interrupt::new()).unwrap();
    let rows: Vec<(String, String, String)> = page
        .commits
        .iter()
        .map(|commit| {
            let parents: Vec<String> = commit.parents.iter().map(ToString::to_string).collect();
            (
                commit.oid.to_string(),
                parents.join(" "),
                decoration(&commit.refs),
            )
        })
        .collect();
    assert_eq!(rows, expected);
}

#[test]
fn refs_built_from_a_snapshot_equal_the_refs_read_from_disk() {
    let repo = fixture(120);
    repo.git(&["branch", "other", "main~3"]);
    let opened = open(&repo);
    let from_snapshot = lycoris_git::LogRefs::new(
        &opened.head().unwrap(),
        &opened.branches().unwrap(),
        &opened.tags().unwrap(),
    );
    assert_eq!(from_snapshot, opened.log_refs().unwrap());

    repo.git(&["switch", "-q", "--detach", "main~7"]);
    let opened = open(&repo);
    let from_snapshot = lycoris_git::LogRefs::new(
        &opened.head().unwrap(),
        &opened.branches().unwrap(),
        &opened.tags().unwrap(),
    );
    assert_eq!(from_snapshot, opened.log_refs().unwrap());
}

/// A repository whose `main` is a straight line of `count` commits that all edit one file
/// (trees stay one entry, so tens of thousands of commits import in about a second).
fn linear_fixture(count: usize) -> TestRepo {
    let mut stream = String::new();
    for index in 0..count {
        let time = 1_700_000_000 + 60 * index;
        writeln!(stream, "commit refs/heads/main\nmark :{}", index + 1).unwrap();
        writeln!(stream, "committer Ann <ann@example.com> {time} +0000").unwrap();
        writeln!(stream, "data 1\nc").unwrap();
        if index > 0 {
            writeln!(stream, "from :{index}").unwrap();
        }
        writeln!(stream, "M 100644 inline f\ndata 2\n{}\n", index % 10).unwrap();
    }
    let repo = TestRepo::new();
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    repo.git(&["reset", "-q", "--hard", "main"]);
    repo
}

#[test]
fn a_large_history_without_a_commit_graph_asks_for_one() {
    let first_page = |repo: &TestRepo| {
        let mut walk = open(repo).log_walk(&LogScope::Head).unwrap();
        walk.next_page(100, &Interrupt::new()).unwrap();
        walk
    };
    let large = linear_fixture(lycoris_git::LARGE_HISTORY_COMMITS + 100);
    let walk = first_page(&large);
    assert!(!walk.uses_commit_graph());
    assert!(walk.needs_commit_graph(), "without a graph");

    large.git(&["commit-graph", "write", "--reachable"]);
    assert!(!first_page(&large).needs_commit_graph(), "with a graph");

    let small = linear_fixture(500);
    assert!(!first_page(&small).needs_commit_graph(), "a small history");
}

/// Without a commit-graph the first walk reads the whole history, and nothing reads it twice:
/// with the old commits' objects gone, later walks of the same repository (another scope, a
/// new commit, a reopened handle) still list all of it.
#[test]
fn without_a_commit_graph_only_new_commits_are_read_again() {
    let repo = fixture(400);
    std::fs::remove_file(repo.path().join(".git/objects/info/commit-graph")).unwrap();
    repo.git(&["repack", "-q", "-a", "-d"]);
    let opened = open(&repo);
    let count = |repository: &lycoris_git::Repository, scope: &LogScope, refs| {
        let mut walk = repository.log_walk_with(scope, refs).unwrap();
        assert!(!walk.uses_commit_graph());
        walk.skip_to(usize::MAX, &Interrupt::new()).unwrap();
        walk.position()
    };
    let before = opened.log_refs().unwrap();
    let all = count(&opened, &LogScope::All, before.clone());
    assert_eq!(all, git_log(&repo, &["--all"]).len());
    let head = git_log(&repo, &["HEAD"]).len();

    repo.write("new.txt", "new\n");
    repo.git(&["add", "new.txt"]);
    repo.git(&["commit", "-q", "-m", "new"]);
    let after = opened.log_refs().unwrap();
    // A handle opened from here on finds only the new commit's loose objects.
    let reopened = opened.reopen().unwrap();
    std::fs::rename(
        repo.path().join(".git/objects/pack"),
        repo.path().join(".git/objects/pack-away"),
    )
    .unwrap();

    let fresh = open(&repo).log_walk_with(&LogScope::Head, before.clone());
    assert!(fresh.is_err(), "the old commits can no longer be read");
    assert_eq!(count(&reopened, &LogScope::Head, before), head);
    assert_eq!(count(&reopened, &LogScope::All, after.clone()), all + 1);
    assert_eq!(count(&reopened, &LogScope::Head, after), head + 1);
}

/// One open repository without a commit-graph while its history grows at random (commits on
/// branches made anywhere, merges of up to four, branches moved back, dates that tie and run
/// backwards): after every step each scope lists what git lists.
#[test]
fn a_history_that_grows_under_an_open_repository_is_listed_like_git() {
    let repo = fixture(30);
    std::fs::remove_file(repo.path().join(".git/objects/info/commit-graph")).unwrap();
    let opened = open(&repo);
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % below as u64).unwrap()
    };
    let mut commits: Vec<String> = repo
        .git(&["rev-list", "--all"])
        .lines()
        .map(str::to_owned)
        .collect();
    let mut merges = 0;
    for step in 0..60 {
        let mut parents: Vec<&String> = Vec::new();
        for _ in 0..[1, 1, 2, 2, 3, 4][random(6)] {
            let parent = &commits[commits.len() - 1 - random(commits.len().min(12))];
            if !parents.contains(&parent) {
                parents.push(parent);
            }
        }
        merges += usize::from(parents.len() > 1);
        let time = [1_700_000_000_u64, 1_700_000_060, 1_600_000_000, 0][random(4)];
        let branch = format!("refs/heads/grown-{}", random(5));
        let tree = repo.rev_parse("HEAD^{tree}");
        let mut object = format!("tree {tree}\n");
        for parent in &parents {
            writeln!(object, "parent {parent}").unwrap();
        }
        writeln!(object, "author Ann <ann@example.com> {time} +0000").unwrap();
        writeln!(object, "committer Ann <ann@example.com> {time} +0000").unwrap();
        writeln!(object, "\ngrown {step}").unwrap();
        let id = repo.git_with_stdin(
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            object.as_bytes(),
        );
        let id = id.trim().to_owned();
        repo.git(&["update-ref", &branch, &id]);
        commits.push(id);

        for (scope, revs) in [
            (LogScope::All, vec!["--all"]),
            (LogScope::LocalBranches, vec!["HEAD", "--branches"]),
            (LogScope::Head, vec!["HEAD"]),
        ] {
            let mut walk = opened.log_walk(&scope).unwrap();
            let page = walk.next_page(10_000, &Interrupt::new()).unwrap();
            let ours: Vec<(String, String)> = page
                .commits
                .iter()
                .map(|commit| {
                    let parents: Vec<String> =
                        commit.parents.iter().map(ToString::to_string).collect();
                    (commit.oid.to_string(), parents.join(" "))
                })
                .collect();
            let git: Vec<(String, String)> = git_log(&repo, &revs)
                .into_iter()
                .map(|(oid, parents, _)| (oid, parents))
                .collect();
            assert_eq!(ours, git, "step {step}, {scope:?}");
        }
    }
    assert!(merges > 10, "{merges} merges");
}

/// Fetching more history into a shallow clone moves the boundary: commits read as roots
/// before have parents now, also for a repository that was open all along.
#[test]
fn a_shallow_clone_deepened_while_open_is_listed_like_git() {
    let origin = fixture(60);
    let clone = TestRepo::new();
    let url = format!("file://{}", origin.path().display());
    clone.git(&["remote", "add", "origin", &url]);
    clone.git(&["fetch", "-q", "--depth=5", "origin", "main"]);
    clone.git(&["reset", "-q", "--hard", "FETCH_HEAD"]);
    let opened = open(&clone);
    let mut lengths = Vec::new();
    for deepen in ["", "--deepen=8", "--deepen=3", "--unshallow"] {
        if !deepen.is_empty() {
            clone.git(&["fetch", "-q", deepen, "origin", "main"]);
        }
        let mut walk = opened.log_walk(&LogScope::Head).unwrap();
        let page = walk.next_page(10_000, &Interrupt::new()).unwrap();
        let ours: Vec<String> = page.commits.iter().map(|c| c.oid.to_string()).collect();
        let git: Vec<String> = git_log(&clone, &["HEAD"])
            .into_iter()
            .map(|(oid, _, _)| oid)
            .collect();
        assert_eq!(ours, git, "after fetch {deepen}");
        lengths.push(ours.len());
    }
    assert!(lengths.is_sorted_by(|a, b| a < b), "{lengths:?}");
}

/// A commit-graph file that was cut short or garbled (a full disk, a crash) is ignored, as
/// git ignores it: History still lists everything.
#[test]
fn a_damaged_commit_graph_does_not_stop_history() {
    let repo = fixture(120);
    let expected = git_log(&repo, &["--all"]);
    let path = repo.path().join(".git/objects/info/commit-graph");
    let whole = std::fs::read(&path).unwrap();
    let garbled = vec![0x5a; whole.len()];
    for (label, bytes) in [
        ("cut in half", &whole[..whole.len() / 2]),
        ("without its last byte", &whole[..whole.len() - 1]),
        ("empty", &[]),
        ("garbled", &garbled),
    ] {
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(walked_log(&repo, &LogScope::All, 50), expected, "{label}");
    }
}

/// Repeated tips (a branch and its tags on one commit, given again) start
/// one walk over the commit-graph, each commit once, in git's order.
#[test]
fn repeated_tips_walk_each_commit_once_like_git() {
    let repo = fixture(40);
    let topic: Oid = repo.rev_parse("topic").parse().unwrap();
    let main: Oid = repo.rev_parse("main").parse().unwrap();
    let mut walk = open(&repo)
        .log_walk(&LogScope::Tips(vec![topic, main, topic, main, topic]))
        .unwrap();
    assert!(walk.uses_commit_graph());
    let page = walk.next_page(10_000, &Interrupt::new()).unwrap();
    let ours: Vec<String> = page
        .commits
        .iter()
        .map(|commit| commit.oid.to_string())
        .collect();
    let git: Vec<String> = git_log(&repo, &["topic", "main"])
        .into_iter()
        .map(|(oid, _, _)| oid)
        .collect();
    assert_eq!(ours, git);
}
