//! `Repository::compare`, `Repository::contains` and the shallow-clone fetches against git.

use std::fmt::Write as _;

use lycoris_git::{
    COMPARE_LIMIT, CONTAINED_LIMIT, DeepenOutcome, GitEnv, Interrupt, Oid, Repository,
    RepositoryOptions,
};
use lycoris_testkit::TestRepo;

use crate::support::{env, open};

fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

/// Two branches that forked and each went on, one of them through a merge.
fn diverged() -> TestRepo {
    TestRepo::script(
        "write a.txt one\ncommit base\n\
         branch topic\n\
         write a.txt two\ncommit main-1\n\
         write b.txt b\ncommit main-2\n\
         switch topic\n\
         write t.txt t1\ncommit topic-1\n\
         branch side\nswitch side\nwrite s.txt s\ncommit side-1\n\
         switch topic\nwrite t.txt t2\ncommit topic-2\n\
         merge side\n\
         write t.txt t3\ncommit topic-3\n\
         switch main",
    )
}

#[test]
fn a_comparison_lists_what_git_log_lists_in_each_direction() {
    let repo = diverged();
    let opened = open(&repo);
    let (main, topic) = (oid(&repo, "main"), oid(&repo, "topic"));
    let compared = opened
        .compare(main, topic, opened.log_refs().unwrap(), &Interrupt::new())
        .unwrap();
    let listed = |commits: &[lycoris_git::CommitSummary]| -> Vec<String> {
        commits
            .iter()
            .map(|commit| commit.oid.to_string())
            .collect()
    };
    assert_eq!(
        listed(&compared.ahead.commits),
        lines(&repo.git(&["log", "--topo-order", "--format=%H", "topic..main"]))
    );
    assert_eq!(
        listed(&compared.behind.commits),
        lines(&repo.git(&["log", "--topo-order", "--format=%H", "main..topic"]))
    );
    let counts = repo.git(&["rev-list", "--left-right", "--count", "main...topic"]);
    let counts: Vec<usize> = counts
        .split_whitespace()
        .map(|count| count.parse().unwrap())
        .collect();
    assert_eq!(
        [compared.ahead.total(), compared.behind.total()],
        counts[..]
    );
    assert_eq!((compared.ahead.more, compared.behind.more), (0, 0));
    assert_eq!(
        compared.merge_base,
        Some(oid(
            &repo,
            repo.git(&["merge-base", "main", "topic"]).trim()
        ))
    );
    // The rows are whole: subjects, parents (a merge has two) and the branch labels.
    let behind = &compared.behind.commits;
    assert_eq!(behind[0].summary, "topic-3");
    assert!(
        behind[0].refs.iter().any(|label| label.name == "topic"),
        "{:?}",
        behind[0].refs
    );
    assert_eq!(
        behind
            .iter()
            .filter(|commit| commit.parents.len() == 2)
            .count(),
        1
    );
    // Compared with itself, or with an ancestor, a side is empty.
    let same = opened
        .compare(main, main, opened.log_refs().unwrap(), &Interrupt::new())
        .unwrap();
    assert_eq!(
        (same.ahead.total(), same.behind.total(), same.merge_base),
        (0, 0, Some(main))
    );
    let base = oid(&repo, "main~2");
    let ancestor = opened
        .compare(main, base, opened.log_refs().unwrap(), &Interrupt::new())
        .unwrap();
    assert_eq!((ancestor.ahead.total(), ancestor.behind.total()), (2, 0));
}

#[test]
fn unrelated_histories_have_no_merge_base_and_everything_on_each_side() {
    let repo = TestRepo::script("write a.txt one\ncommit one\nwrite a.txt two\ncommit two");
    repo.git(&["checkout", "-q", "--orphan", "other"]);
    repo.write("o.txt", "o");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-q", "-m", "other root"]);
    let opened = open(&repo);
    let compared = opened
        .compare(
            oid(&repo, "main"),
            oid(&repo, "other"),
            opened.log_refs().unwrap(),
            &Interrupt::new(),
        )
        .unwrap();
    assert_eq!(compared.merge_base, None);
    assert_eq!((compared.ahead.total(), compared.behind.total()), (2, 1));
}

#[test]
fn a_long_side_keeps_its_first_commits_and_counts_the_rest() {
    let extra = 50;
    let mut stream = String::new();
    for mark in 1..=COMPARE_LIMIT + extra + 1 {
        writeln!(stream, "commit refs/heads/main\nmark :{mark}").unwrap();
        writeln!(
            stream,
            "committer A <a@example.com> {} +0000",
            1_700_000_000 + mark
        )
        .unwrap();
        writeln!(stream, "data 1\nc").unwrap();
        if mark > 1 {
            writeln!(stream, "from :{}", mark - 1).unwrap();
        }
        writeln!(stream).unwrap();
    }
    let repo = TestRepo::new();
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    let opened = open(&repo);
    let root = oid(
        &repo,
        repo.git(&["rev-list", "--max-parents=0", "main"]).trim(),
    );
    let compared = opened
        .compare(
            oid(&repo, "main"),
            root,
            opened.log_refs().unwrap(),
            &Interrupt::new(),
        )
        .unwrap();
    assert_eq!(compared.ahead.commits.len(), COMPARE_LIMIT);
    assert_eq!(compared.ahead.more, extra);
    assert_eq!(compared.ahead.commits[0].oid, oid(&repo, "main"));
    assert_eq!(compared.behind.total(), 0);
    // Every kept row, in order (rows are read on several threads and joined), and the same
    // again when the list comes from the commit-graph.
    let expected: Vec<String> = lines(&repo.git(&["rev-list", "--topo-order", "main"]))
        .into_iter()
        .take(COMPARE_LIMIT)
        .collect();
    assert_eq!(ids(&compared.ahead.commits), expected);
    repo.git(&["commit-graph", "write", "--reachable"]);
    let opened = open(&repo);
    let from_graph = opened
        .compare(
            oid(&repo, "main"),
            root,
            opened.log_refs().unwrap(),
            &Interrupt::new(),
        )
        .unwrap();
    assert_eq!(from_graph, compared);
}

#[test]
fn containment_is_gits_branch_and_tag_contains() {
    let repo = diverged();
    repo.git(&["tag", "v1", "topic~1"]);
    repo.git(&["tag", "-a", "-m", "release", "v2", "main"]);
    repo.git(&["update-ref", "refs/remotes/origin/topic", "topic"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "main"]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ]);
    repo.git(&["update-ref", "refs/lycoris/oplog/1", "topic"]);
    let opened = open(&repo);
    let names =
        |list: &[bstr::BString]| -> Vec<String> { list.iter().map(ToString::to_string).collect() };
    for rev in ["main~2", "main", "topic~3", "side", "topic"] {
        let commit = oid(&repo, rev);
        let contained = opened.contains(commit, &Interrupt::new()).unwrap();
        let branches: Vec<String> = lines(&repo.git(&[
            "branch",
            "--format=%(refname:short)",
            "--contains",
            &commit.to_string(),
        ]));
        let remotes: Vec<String> = lines(&repo.git(&["branch", "-r", "--format=%(refname:short)", "--contains", &commit.to_string()]))
            .into_iter()
            // `origin/HEAD` prints as `origin`: a symbolic ref, not a branch of its own.
            .filter(|name| name != "origin")
            .collect();
        let tags = lines(&repo.git(&["tag", "--contains", &commit.to_string()]));
        assert_eq!(names(&contained.branches), branches, "{rev}");
        assert_eq!(names(&contained.remote_branches), remotes, "{rev}");
        assert_eq!(names(&contained.tags), tags, "{rev}");
        assert!(!contained.truncated);
    }
    let base = opened
        .contains(oid(&repo, "main~2"), &Interrupt::new())
        .unwrap();
    assert_eq!(names(&base.branches), ["main", "side", "topic"]);
    assert_eq!(
        names(&base.remote_branches),
        ["origin/main", "origin/topic"]
    );
    assert_eq!(names(&base.tags), ["v1", "v2"]);
}

#[test]
fn a_long_list_of_containing_refs_is_cut_and_says_so() {
    let repo = TestRepo::script("write a.txt one\ncommit one");
    for index in 0..CONTAINED_LIMIT + 10 {
        repo.git(&["tag", &format!("t{index:03}"), "main"]);
    }
    let opened = open(&repo);
    let contained = opened
        .contains(oid(&repo, "main"), &Interrupt::new())
        .unwrap();
    assert_eq!(contained.tags.len(), CONTAINED_LIMIT);
    assert_eq!(contained.tags[0], "t000");
    assert!(contained.truncated);
    assert_eq!(contained.branches.len(), 1);
}

/// A clone of a 12-commit history with the last five commits only.
fn shallow_clone() -> (TestRepo, tempfile::TempDir, Repository, GitEnv) {
    let mut script = String::new();
    for n in 1..=12 {
        writeln!(script, "write a.txt {n}\ncommit c{n}").unwrap();
    }
    let origin = TestRepo::script(script.trim_end());
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("clone");
    let net = env(&origin);
    lycoris_testkit::git_in(
        scratch.path(),
        &[
            "clone",
            "-q",
            "--depth",
            "5",
            &format!("file://{}", origin.path().display()),
            "clone",
        ],
    );
    let repository = Repository::discover_with(
        &dest,
        RepositoryOptions {
            env: net.clone(),
            ..RepositoryOptions::default()
        },
    )
    .unwrap();
    (origin, scratch, repository, net)
}

fn is_shallow(repository: &Repository) -> String {
    lycoris_testkit::git_in(
        repository.work_dir(),
        &["rev-parse", "--is-shallow-repository"],
    )
    .trim()
    .to_owned()
}

fn count(repository: &Repository) -> usize {
    lycoris_testkit::git_in(repository.work_dir(), &["rev-list", "--count", "HEAD"])
        .trim()
        .parse()
        .unwrap()
}

#[test]
fn a_shallow_clone_grows_by_deepening_and_ends_complete() {
    let (_origin, _scratch, repository, net) = shallow_clone();
    assert_eq!(
        (is_shallow(&repository).as_str(), count(&repository)),
        ("true", 5)
    );
    assert!(repository.is_shallow());
    assert!(
        repository
            .log_walk(&lycoris_git::LogScope::Head)
            .unwrap()
            .is_shallow()
    );
    let outcome = repository
        .deepen("origin", 3, &net, |_| {}, &Interrupt::new())
        .unwrap();
    assert_eq!(outcome, DeepenOutcome::StillShallow);
    assert_eq!(
        (is_shallow(&repository).as_str(), count(&repository)),
        ("true", 8)
    );
    // Deepening past the root completes the history.
    let outcome = repository
        .deepen("origin", 500, &net, |_| {}, &Interrupt::new())
        .unwrap();
    assert_eq!(outcome, DeepenOutcome::Complete);
    assert_eq!(
        (is_shallow(&repository).as_str(), count(&repository)),
        ("false", 12)
    );
    assert!(!repository.is_shallow());
    // Nothing more to fetch: neither call runs git on a complete clone.
    assert_eq!(
        repository
            .deepen("origin", 500, &net, |_| {}, &Interrupt::new())
            .unwrap(),
        DeepenOutcome::Complete
    );
    assert_eq!(
        repository
            .unshallow("origin", &net, |_| {}, &Interrupt::new())
            .unwrap(),
        DeepenOutcome::Complete
    );
}

#[test]
fn unshallow_fetches_the_whole_history_at_once() {
    let (_origin, _scratch, repository, net) = shallow_clone();
    let mut progress = 0;
    let outcome = repository
        .unshallow("origin", &net, |_| progress += 1, &Interrupt::new())
        .unwrap();
    assert_eq!(outcome, DeepenOutcome::Complete);
    assert_eq!(
        (is_shallow(&repository).as_str(), count(&repository)),
        ("false", 12)
    );
    assert!(
        !repository
            .log_walk(&lycoris_git::LogScope::Head)
            .unwrap()
            .is_shallow()
    );
    // A remote that does not exist is an error, and the clone stays as it was.
    let (_origin, _scratch, repository, net) = shallow_clone();
    assert!(
        repository
            .unshallow("nowhere", &net, |_| {}, &Interrupt::new())
            .is_err()
    );
    assert_eq!(
        (is_shallow(&repository).as_str(), count(&repository)),
        ("true", 5)
    );
}

#[test]
fn a_runs_files_and_counts_are_git_diffs_between_its_ends() {
    let repo = TestRepo::script(
        "write a.txt one\\ntwo\\n\nwrite gone.txt x\ncommit c0\n\
         write a.txt one\\ntwo\\nthree\\n\nwrite new.txt n\ncommit c1\n\
         mv a.txt b.txt\nrm gone.txt\ncommit c2\n\
         write new.txt n\\nm\\n\ncommit c3",
    );
    let opened = open(&repo);
    let interrupt = Interrupt::new();
    let names = |from: Oid, to: Oid| -> Vec<String> {
        opened
            .range_files(from, to, &interrupt)
            .unwrap()
            .iter()
            .map(|file| format!("{:?} {}", file.status, file.path()))
            .collect()
    };
    // The run c1..c3 read as one change: `git diff c1^ c3`.
    let base = opened.diff_base(oid(&repo, "HEAD~2")).unwrap();
    assert_eq!(base, oid(&repo, "HEAD~3"));
    let head = oid(&repo, "HEAD");
    let git = lines(&repo.git(&["diff", "--name-status", "--find-renames", "HEAD~3", "HEAD"]));
    assert_eq!(git.len(), 3, "{git:?}");
    assert_eq!(
        names(base, head),
        ["Renamed b.txt", "Deleted gone.txt", "Added new.txt"]
    );
    let counts = opened.range_line_counts(base, head, &interrupt).unwrap();
    let numstat = lines(&repo.git(&["diff", "--numstat", "--find-renames", "HEAD~3", "HEAD"]));
    let total = |column: usize| -> u64 {
        numstat
            .iter()
            .map(|line| {
                line.split_whitespace()
                    .nth(column)
                    .unwrap()
                    .parse::<u64>()
                    .unwrap()
            })
            .sum()
    };
    let (mut added, mut removed) = (0, 0);
    for file in &counts {
        if let lycoris_git::LineCounts::Text {
            added: plus,
            removed: minus,
        } = file.counts
        {
            added += plus;
            removed += minus;
        }
    }
    assert_eq!((added, removed), (total(0), total(1)));
    // `write` ends a file with a newline of its own, so the escaped ones leave a blank line.
    assert_eq!((added, removed), (4, 1));
    // A run that starts at the first commit diffs against the empty tree.
    let root = oid(&repo, "HEAD~3");
    let empty = opened.diff_base(root).unwrap();
    assert_eq!(
        empty.to_string(),
        "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
    );
    assert_eq!(names(empty, root), ["Added a.txt", "Added gone.txt"]);
}

// ---------------------------------------------------------------------------------------
// The in-process walk over the commit-graph, and git when it cannot be used.

/// How a fixture's commit-graph relates to its history.
#[derive(Clone, Copy, Debug)]
enum GraphState {
    /// Written after the last commit.
    Current,
    /// None at all.
    Missing,
    /// Written, then each side got commits (one of them a merge) the graph does not list.
    Stale,
}

/// Merges on both sides of a fork, a criss-cross between them, and an unrelated root on its
/// own branch, with the commit-graph in `state`.
fn merges_on_both_sides(state: GraphState) -> TestRepo {
    let repo = TestRepo::script(
        "write a.txt base\ncommit base\n\
         branch left\nbranch right\n\
         switch left\nwrite l.txt l1\ncommit left-1\n\
         branch left-side\nswitch left-side\nwrite ls.txt s1\ncommit left-side-1\n\
         write ls.txt s2\ncommit left-side-2\n\
         switch left\nwrite l.txt l2\ncommit left-2\nmerge left-side\n\
         switch right\nwrite r.txt r1\ncommit right-1\n\
         branch right-side\nswitch right-side\nwrite rs.txt s1\ncommit right-side-1\n\
         switch right\nwrite r.txt r2\ncommit right-2\nmerge right-side\n\
         write r.txt r3\ncommit right-3\n\
         git merge -q --no-edit left~1\n\
         switch left\ngit merge -q --no-edit right~3\n\
         write l.txt l3\ncommit left-3\n\
         git switch -q --orphan lonely\nwrite z.txt z\ncommit lonely root\n\
         switch left",
    );
    match state {
        GraphState::Current => {
            repo.git(&["commit-graph", "write", "--reachable"]);
        }
        GraphState::Missing => {}
        GraphState::Stale => {
            repo.git(&["commit-graph", "write", "--reachable"]);
            repo.run(
                "write l.txt l4\ncommit left-4 after the graph\n\
                 switch right\nbranch right-late\nswitch right-late\n\
                 write rl.txt late\ncommit right-late-1\n\
                 switch right\nwrite r.txt r4\ncommit right-4\nmerge right-late\n\
                 switch left",
            );
        }
    }
    repo
}

/// The ids of `commits`, as text.
fn ids(commits: &[lycoris_git::CommitSummary]) -> Vec<String> {
    commits
        .iter()
        .map(|commit| commit.oid.to_string())
        .collect()
}

/// Asserts both sides of `compare(a, b)` and the merge base equal git's, set and order.
fn assert_compare_matches_git(repo: &TestRepo, a: &str, b: &str, label: &str) {
    let opened = open(repo);
    let compared = opened
        .compare(
            oid(repo, a),
            oid(repo, b),
            opened.log_refs().unwrap(),
            &Interrupt::new(),
        )
        .unwrap();
    let range = |without: &str, tip: &str| {
        lines(&repo.git(&[
            "rev-list",
            "--topo-order",
            &format!("{}..{}", repo.rev_parse(without), repo.rev_parse(tip)),
        ]))
    };
    assert_eq!(
        ids(&compared.ahead.commits),
        range(b, a),
        "{label}: {b}..{a}"
    );
    assert_eq!(
        ids(&compared.behind.commits),
        range(a, b),
        "{label}: {a}..{b}"
    );
    let git_base = repo.git_output(&["merge-base", a, b]);
    let expected_base = git_base
        .status
        .success()
        .then(|| String::from_utf8_lossy(&git_base.stdout).trim().to_owned());
    assert_eq!(
        compared.merge_base.map(|base| base.to_string()),
        expected_base,
        "{label}: merge base of {a} and {b}"
    );
}

/// The pairs every graph state is compared on: merges on both sides, one side an ancestor of
/// the other, the same commit twice, and histories with no common commit.
const PAIRS: &[(&str, &str)] = &[
    ("left", "right"),
    ("right", "left"),
    ("left", "left-side"),
    ("left-side", "left"),
    ("right~1", "left~2"),
    ("left", "left"),
    ("left", "lonely"),
    ("lonely", "right"),
];

#[test]
fn comparisons_match_git_with_a_current_commit_graph() {
    let repo = merges_on_both_sides(GraphState::Current);
    for (a, b) in PAIRS {
        assert_compare_matches_git(&repo, a, b, "current graph");
    }
}

#[test]
fn comparisons_match_git_without_a_commit_graph() {
    let repo = merges_on_both_sides(GraphState::Missing);
    for (a, b) in PAIRS {
        assert_compare_matches_git(&repo, a, b, "no graph");
    }
}

#[test]
fn comparisons_match_git_with_tips_newer_than_the_graph() {
    let repo = merges_on_both_sides(GraphState::Stale);
    for (a, b) in PAIRS {
        assert_compare_matches_git(&repo, a, b, "stale graph");
    }
    // One end listed in the graph and one not, both ways.
    assert_compare_matches_git(&repo, "left", "right~1", "stale graph, one end newer");
    assert_compare_matches_git(&repo, "right~1", "left", "stale graph, one end newer");
}

#[test]
fn comparisons_match_git_with_grafts_and_with_the_graph_turned_off() {
    let repo = merges_on_both_sides(GraphState::Current);
    // Graft `right` onto the base alone: git ignores the graph, whose parents are now wrong.
    let right = repo.rev_parse("right");
    let base = repo.rev_parse("left-side~2");
    repo.write(".git/info/grafts", format!("{right} {base}\n"));
    for (a, b) in PAIRS {
        assert_compare_matches_git(&repo, a, b, "grafts");
    }
    std::fs::remove_file(repo.path().join(".git/info/grafts")).unwrap();
    repo.git(&["config", "core.commitGraph", "false"]);
    for (a, b) in PAIRS {
        assert_compare_matches_git(&repo, a, b, "core.commitGraph=false");
    }
}

// ---------------------------------------------------------------------------------------
// PERF (a, b, c): hybrid stale-graph compare, in-process merge_bases, lazy paging,
// and property tests over random commit DAGs (including criss-cross merges & skewed dates).

#[test]
fn stale_graph_compare_and_merge_bases_spawn_zero_git_processes() {
    let repo = merges_on_both_sides(GraphState::Stale);
    let opened = open(&repo);
    let refs = opened.log_refs().unwrap();
    let before = lycoris_git::command_log().recorded();
    for (a, b) in PAIRS {
        let (a_oid, b_oid) = (oid(&repo, a), oid(&repo, b));
        let compared = opened
            .compare(a_oid, b_oid, refs.clone(), &Interrupt::new())
            .unwrap();
        let bases = opened.merge_bases(a_oid, b_oid).unwrap();
        assert_eq!(compared.merge_base, bases.first().copied(), "{a} vs {b}");
    }
    let spawned = lycoris_git::command_log().recorded() - before;
    assert_eq!(
        spawned, 0,
        "stale-graph compare and merge_bases must run completely in process"
    );
    // And verify the exact results against git after the zero-spawn check.
    for (a, b) in PAIRS {
        assert_compare_matches_git(&repo, a, b, "stale zero-spawn");
    }
}

#[test]
fn merge_bases_matches_git_all_on_criss_cross_distinct_and_equal_times() {
    use std::fmt::Write as _;

    let repo = TestRepo::new();
    // Build both a distinct-timestamp criss-cross (c1/c2 over b1@100, b2@200) and an
    // equal-timestamp criss-cross (d1/d2 over e1@100, e2@100) via fast-import.
    let mut stream = String::new();
    let specs: &[(&str, &str, i64, &[usize])] = &[
        ("root", "root", 1_700_000_050, &[]),
        ("b1", "b1", 1_700_000_100, &[1]),
        ("b2", "b2", 1_700_000_200, &[1]),
        ("c1", "c1", 1_700_000_300, &[2, 3]),
        ("c2", "c2", 1_700_000_300, &[3, 2]),
        ("e1", "e1", 1_700_000_100, &[1]),
        ("e2", "e2", 1_700_000_100, &[1]),
        ("d1", "d1", 1_700_000_300, &[6, 7]),
        ("d2", "d2", 1_700_000_300, &[7, 6]),
    ];
    for (idx, (branch, msg, time, parents)) in specs.iter().enumerate() {
        let mark = idx + 1;
        writeln!(stream, "commit refs/heads/{branch}\nmark :{mark}").unwrap();
        writeln!(stream, "author T <t@e> {time} +0000").unwrap();
        writeln!(stream, "committer T <t@e> {time} +0000").unwrap();
        writeln!(stream, "data {}\n{msg}", msg.len()).unwrap();
        for (p_idx, p_mark) in parents.iter().enumerate() {
            let kw = if p_idx == 0 { "from" } else { "merge" };
            writeln!(stream, "{kw} :{p_mark}").unwrap();
        }
        writeln!(stream).unwrap();
    }
    repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    let c1 = repo.rev_parse("refs/heads/c1");
    let c2 = repo.rev_parse("refs/heads/c2");
    let d1 = repo.rev_parse("refs/heads/d1");
    let d2 = repo.rev_parse("refs/heads/d2");

    // `in_process`: with a commit-graph the walk is in process; without one git answers
    // (gix's merge_bases_many returned redundant bases there).
    let check = |label: &str, in_process: bool| {
        let opened = open(&repo);
        let before = lycoris_git::command_log().recorded();
        for (x, y) in [(&c1, &c2), (&c2, &c1), (&d1, &d2), (&d2, &d1)] {
            let (xo, yo): (Oid, Oid) = (x.parse().unwrap(), y.parse().unwrap());
            let got_all: Vec<String> = opened
                .merge_bases(xo, yo)
                .unwrap()
                .into_iter()
                .map(|o| o.to_string())
                .collect();
            let got_one = opened.merge_base(xo, yo).unwrap().map(|o| o.to_string());
            let git_all = lines(&repo.git(&["merge-base", "--all", x, y]));
            let git_one = repo.git(&["merge-base", x, y]).trim().to_owned();
            assert_eq!(got_all, git_all, "{label}: merge-base --all {x} {y}");
            assert_eq!(got_one, Some(git_one), "{label}: merge-base {x} {y}");
        }
        if in_process {
            assert_eq!(
                lycoris_git::command_log().recorded() - before,
                0,
                "{label}: zero git spawns"
            );
        }
    };

    // No graph.
    check("no graph", false);
    // Current v2 graph.
    repo.git(&["commit-graph", "write", "--reachable"]);
    check("v2 graph", true);
    // Current v1 graph.
    repo.git(&[
        "-c",
        "commitGraph.generationVersion=1",
        "commit-graph",
        "write",
        "--reachable",
    ]);
    check("v1 graph", true);
    // Stale graph: add commits above c1/c2 without rewriting the graph.
    let mut stale_stream = String::new();
    for (branch, parent) in [("c1_new", &c1), ("c2_new", &c2)] {
        writeln!(stale_stream, "commit refs/heads/{branch}").unwrap();
        writeln!(stale_stream, "author T <t@e> 1700000400 +0000").unwrap();
        writeln!(stale_stream, "committer T <t@e> 1700000400 +0000").unwrap();
        writeln!(stale_stream, "data {}\n{branch}", branch.len()).unwrap();
        writeln!(stale_stream, "from {parent}\n").unwrap();
    }
    repo.git_with_stdin(&["fast-import", "--quiet"], stale_stream.as_bytes());
    let c1_new = repo.rev_parse("refs/heads/c1_new");
    let c2_new = repo.rev_parse("refs/heads/c2_new");
    let opened = open(&repo);
    let git_all = lines(&repo.git(&["merge-base", "--all", &c1_new, &c2_new]));
    let got_all: Vec<String> = opened
        .merge_bases(c1_new.parse().unwrap(), c2_new.parse().unwrap())
        .unwrap()
        .into_iter()
        .map(|o| o.to_string())
        .collect();
    assert_eq!(got_all, git_all, "stale graph criss-cross");
}

#[test]
fn merge_base_handles_tags_grafts_shallow_and_non_commits() {
    let repo = merges_on_both_sides(GraphState::Current);
    repo.git(&["tag", "-a", "-m", "annotated", "ann-left", "left"]);
    let opened = open(&repo);
    let tag_oid = oid(&repo, "ann-left");
    let right_oid = oid(&repo, "right");
    let git_mb = repo
        .git(&["merge-base", "ann-left", "right"])
        .trim()
        .to_owned();
    assert_eq!(
        opened
            .merge_base(tag_oid, right_oid)
            .unwrap()
            .map(|o| o.to_string()),
        Some(git_mb)
    );
    // A tree is not a commit: error like git merge-base.
    let tree_oid = oid(&repo, "HEAD^{tree}");
    assert!(opened.merge_base(tree_oid, right_oid).is_err());
    // Missing OID: error.
    let bogus: Oid = "1111111111111111111111111111111111111111".parse().unwrap();
    assert!(opened.merge_base(bogus, right_oid).is_err());
    // Shallow clone matches git.
    let (_origin, _scratch, shallow_repo, _net) = shallow_clone();
    let s_head: Oid = lycoris_testkit::git_in(shallow_repo.work_dir(), &["rev-parse", "HEAD"])
        .trim()
        .parse()
        .unwrap();
    let s_prev: Oid = lycoris_testkit::git_in(shallow_repo.work_dir(), &["rev-parse", "HEAD~2"])
        .trim()
        .parse()
        .unwrap();
    assert_eq!(
        shallow_repo.merge_base(s_head, s_prev).unwrap(),
        Some(s_prev)
    );
}

#[test]
fn compare_ids_and_paged_summaries_match_eager_compare() {
    let repo = merges_on_both_sides(GraphState::Stale);
    let opened = open(&repo);
    let refs = opened.log_refs().unwrap();
    for (a, b) in PAIRS {
        let (a_oid, b_oid) = (oid(&repo, a), oid(&repo, b));
        let eager = opened
            .compare(a_oid, b_oid, refs.clone(), &Interrupt::new())
            .unwrap();
        let paged = opened.compare_ids(a_oid, b_oid, &Interrupt::new()).unwrap();
        assert_eq!(paged.merge_base, eager.merge_base);
        assert_eq!(paged.ahead.total(), eager.ahead.total());
        assert_eq!(paged.behind.total(), eager.behind.total());
        assert_eq!(paged.ahead.more, eager.ahead.more);
        assert_eq!(paged.behind.more, eager.behind.more);
        // Read pages of size 2 and verify concatenation equals eager summaries exactly.
        let mut ahead_rows = Vec::new();
        let mut offset = 0;
        while offset < paged.ahead.len() {
            let slice = paged.ahead.page(offset, 2);
            ahead_rows.extend(opened.commit_summaries(slice, &refs).unwrap());
            offset += 2;
        }
        assert_eq!(ahead_rows, eager.ahead.commits);
        // Past-the-end slice is empty.
        assert_eq!(paged.ahead.page(10_000, 10), []);
        assert_eq!(
            opened.commit_summaries(&[], &refs).unwrap(),
            [] as [lycoris_git::CommitSummary; 0]
        );
    }
}

mod proptest_hybrid_graph {
    use super::*;
    use proptest::prelude::*;

    /// A generated commit in a DAG of `N` nodes: 0, 1, or 2 parents (all strictly earlier
    /// indices so the graph is acyclic) and a timestamp offset (can go backwards to test
    /// skewed clocks!).
    #[derive(Clone, Debug)]
    struct GenCommit {
        parents: Vec<usize>,
        time_delta: i64,
    }

    fn dag_strategy() -> impl Strategy<Value = (Vec<GenCommit>, usize, usize, usize, u8)> {
        // 4..16 commits, graph cut point, pair (a, b), graph mode (0=v2, 1=v1, 2=none).
        (4usize..16).prop_flat_map(|n| {
            let commits: Vec<_> = (0..n)
                .map(|i| {
                    if i == 0 {
                        Just(GenCommit {
                            parents: Vec::new(),
                            time_delta: 0,
                        })
                        .boxed()
                    } else {
                        (
                            prop_oneof![
                                // 0 parents (orphan root)
                                1 => Just(Vec::new()),
                                // 1 parent
                                6 => (0..i).prop_map(|p| vec![p]),
                                // 2 parents (merge, distinct)
                                5 => (0..i, 0..i).prop_map(|(p1, p2)| {
                                    if p1 == p2 { vec![p1] } else { vec![p1, p2] }
                                }),
                            ],
                            // Allow skewed clocks (-300..+600) AND identical timestamps (0)!
                            prop_oneof![
                                3 => Just(0_i64),
                                5 => -300_i64..600_i64,
                            ],
                        )
                            .prop_map(|(parents, time_delta)| GenCommit {
                                parents,
                                time_delta,
                            })
                            .boxed()
                    }
                })
                .collect();
            (commits, 1..=n, 0..n, 0..n, 0_u8..3)
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 24,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        /// For ANY random acyclic commit DAG (including orphan roots, criss-cross merges,
        /// skewed/equal timestamps), ANY stale commit-graph cut point, and v2 / v1 / no graph:
        /// - `compare_ids` matches `git rev-list --topo-order` (both directions, exact order)
        /// - `merge_bases` matches `git merge-base --all` (exact set and order)
        /// - `merge_base` matches `git merge-base` (exact choice)
        #[test]
        fn hybrid_compare_and_merge_bases_match_git_for_any_dag(
            (commits, graph_cut, a_idx, b_idx, mode) in dag_strategy()
        ) {
            let repo = TestRepo::new();
            let mut stream = String::new();
            let base_time = 1_700_000_000_i64;
            let mut times = vec![base_time; commits.len()];
            for (i, c) in commits.iter().enumerate() {
                let t = if i == 0 {
                    base_time
                } else {
                    (times[i - 1] + c.time_delta).max(1_600_000_000)
                };
                times[i] = t;
                let mark = i + 1;
                writeln!(stream, "commit refs/heads/n{i}\nmark :{mark}").unwrap();
                writeln!(stream, "committer A <a@e> {t} +0000").unwrap();
                let msg = format!("c{i}");
                writeln!(stream, "data {}\n{msg}", msg.len()).unwrap();
                for (pi, &p) in c.parents.iter().enumerate() {
                    let kw = if pi == 0 { "from" } else { "merge" };
                    writeln!(stream, "{kw} :{}", p + 1).unwrap();
                }
                writeln!(stream).unwrap();
            }
            repo.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
            let oids: Vec<String> = (0..commits.len())
                .map(|i| repo.rev_parse(&format!("refs/heads/n{i}")))
                .collect();

            // Write commit-graph covering only `0..graph_cut` (so `graph_cut..` are stale!).
            if mode < 2 {
                let mut covered = String::new();
                for o in &oids[..graph_cut] {
                    writeln!(covered, "{o}").unwrap();
                }
                let args: &[&str] = if mode == 0 {
                    &["commit-graph", "write", "--stdin-commits"]
                } else {
                    &[
                        "-c",
                        "commitGraph.generationVersion=1",
                        "commit-graph",
                        "write",
                        "--stdin-commits",
                    ]
                };
                repo.git_with_stdin(args, covered.as_bytes());
            }

            let opened = open(&repo);
            let a: Oid = oids[a_idx].parse().unwrap();
            let b: Oid = oids[b_idx].parse().unwrap();

            let compared = opened.compare_ids(a, b, &Interrupt::new()).unwrap();
            let git_ahead = lines(&repo.git(&[
                "rev-list",
                "--topo-order",
                &format!("{}..{}", oids[b_idx], oids[a_idx]),
            ]));
            let git_behind = lines(&repo.git(&[
                "rev-list",
                "--topo-order",
                &format!("{}..{}", oids[a_idx], oids[b_idx]),
            ]));
            let got_ahead: Vec<String> =
                compared.ahead.oids.iter().map(ToString::to_string).collect();
            let got_behind: Vec<String> =
                compared.behind.oids.iter().map(ToString::to_string).collect();
            prop_assert_eq!(got_ahead, git_ahead, "ahead mismatch (mode={}, cut={})", mode, graph_cut);
            prop_assert_eq!(got_behind, git_behind, "behind mismatch (mode={}, cut={})", mode, graph_cut);

            let git_mb_out = repo.git_output(&["merge-base", "--all", &oids[a_idx], &oids[b_idx]]);
            let git_mbs = if git_mb_out.status.success() {
                lines(&String::from_utf8_lossy(&git_mb_out.stdout))
            } else {
                Vec::new()
            };
            let got_mbs: Vec<String> = opened
                .merge_bases(a, b)
                .unwrap()
                .into_iter()
                .map(|o| o.to_string())
                .collect();
            prop_assert_eq!(&got_mbs, &git_mbs, "merge-base --all mismatch");
            prop_assert_eq!(
                compared.merge_base.map(|o| o.to_string()),
                git_mbs.first().cloned(),
                "compare merge_base mismatch"
            );
            prop_assert_eq!(
                opened.merge_base(a, b).unwrap().map(|o| o.to_string()),
                git_mbs.first().cloned(),
                "merge_base mismatch"
            );
        }
    }
}

#[test]
fn contains_and_any_on_remote_match_git_with_graph_stale_and_grafts_and_spawn_zero_git() {
    let repo = merges_on_both_sides(GraphState::Stale);
    repo.git(&["tag", "v1", "left~1"]);
    repo.git(&["tag", "-a", "-m", "annotated", "v2", "right"]);
    repo.git(&["tag", "tree-tag", "HEAD^{tree}"]);
    repo.git(&["update-ref", "refs/remotes/origin/left", "left~1"]);
    repo.git(&["update-ref", "refs/remotes/origin/right", "right~1"]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/left",
    ]);
    let opened = open(&repo);
    let names =
        |list: &[bstr::BString]| -> Vec<String> { list.iter().map(ToString::to_string).collect() };

    let before = lycoris_git::command_log().recorded();
    let revs = ["left", "left~1", "right", "right~1", "lonely"];
    let mut results = Vec::new();
    for rev in revs {
        let c = oid(&repo, rev);
        let contained = opened.contains(c, &Interrupt::new()).unwrap();
        let on_rem = opened.any_on_remote(&[c]).unwrap();
        results.push((rev, c, contained, on_rem));
    }
    assert_eq!(
        lycoris_git::command_log().recorded() - before,
        0,
        "contains() and any_on_remote() must spawn zero git processes on stale commit-graph"
    );

    for (rev, c, contained, on_rem) in results {
        let branches = lines(&repo.git(&[
            "branch",
            "--format=%(refname:short)",
            "--contains",
            &c.to_string(),
        ]));
        let remotes: Vec<String> = lines(&repo.git(&[
            "branch",
            "-r",
            "--format=%(refname:short)",
            "--contains",
            &c.to_string(),
        ]))
        .into_iter()
        .filter(|name| name != "origin")
        .collect();
        let tags = lines(&repo.git(&["tag", "--contains", &c.to_string()]));
        assert_eq!(names(&contained.branches), branches, "branches {rev}");
        assert_eq!(names(&contained.remote_branches), remotes, "remotes {rev}");
        assert_eq!(names(&contained.tags), tags, "tags {rev}");
        let git_any_remote = !repo
            .git(&[
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                "--contains",
                &c.to_string(),
                "refs/remotes/",
            ])
            .trim()
            .is_empty();
        assert_eq!(on_rem, git_any_remote, "any_on_remote {rev}");
    }

    // With grafts: falls back to git and still matches git.
    let left = repo.rev_parse("left");
    let base = repo.rev_parse("lonely");
    repo.write(".git/info/grafts", format!("{left} {base}\n"));
    let grafted = open(&repo);
    assert!(
        grafted
            .contains(oid(&repo, "lonely"), &Interrupt::new())
            .unwrap()
            .branches
            .iter()
            .any(|b| b == "left")
    );
}
