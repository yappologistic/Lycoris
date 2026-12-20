//! Core invariants, commit-signature verifier isolation, and type-safety proofs for
//! `lycoris-git`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use bstr::ByteSlice as _;
use lycoris_git::{
    BlockChoice, CaptureScope, ConflictText, Discard, Interrupt, Invalidation, LogQuery, LogScope,
    OpKind, RepoLayout, SignatureStatus, classify, parse_progress,
};
use lycoris_testkit::TestRepo;
use proptest::prelude::*;

use crate::support::open;

fn config(default: u32) -> ProptestConfig {
    ProptestConfig::with_cases(default)
}

/// Independent reference implementation of `classify` using `Path::strip_prefix` +
/// `Path::components` + owned `Vec<String>`, matching the pre-optimization logic verbatim.
fn reference_classify(path: &Path, layout: &RepoLayout) -> Invalidation {
    fn git_dir_file(relative: &Path) -> Invalidation {
        let mut components = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy());
        let Some(first) = components.next() else {
            return Invalidation::None;
        };
        if first.ends_with(".lock")
            || relative
                .extension()
                .is_some_and(|ext| ext == std::ffi::OsStr::new("lock"))
        {
            return Invalidation::None;
        }
        match first.as_ref() {
            "HEAD" => Invalidation::Head,
            "index" => Invalidation::Status,
            "MERGE_HEAD" | "CHERRY_PICK_HEAD" | "REVERT_HEAD" | "BISECT_LOG" | "MERGE_MSG"
            | "rebase-merge" | "rebase-apply" | "sequencer" => Invalidation::Operation,
            "ORIG_HEAD" | "FETCH_HEAD" => Invalidation::Refs,
            _ => Invalidation::None,
        }
    }
    fn submodule_file(parts: &[String]) -> Invalidation {
        let Some((last, parents)) = parts.split_last() else {
            return Invalidation::None;
        };
        let Some((_, inside)) = parents.split_first() else {
            return Invalidation::None;
        };
        if inside.iter().any(|p| p == "logs" || p == "objects") {
            return Invalidation::None;
        }
        if matches!(last.as_str(), "HEAD" | "index" | "packed-refs")
            || inside.iter().any(|p| p == "refs")
        {
            Invalidation::Status
        } else {
            Invalidation::None
        }
    }
    fn common_dir_file(relative: &Path) -> Invalidation {
        let parts: Vec<String> = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let Some(first) = parts.first() else {
            return Invalidation::None;
        };
        if parts
            .last()
            .is_some_and(|last| Path::new(last).extension().is_some_and(|ext| ext == "lock"))
        {
            return Invalidation::None;
        }
        match first.as_str() {
            "refs" if parts.get(1).map(String::as_str) == Some("stash") => Invalidation::Stash,
            "refs" | "packed-refs" => Invalidation::Refs,
            "logs" if parts.get(1..) == Some(&["refs".to_owned(), "stash".to_owned()][..]) => {
                Invalidation::Stash
            }
            "config" if parts.len() == 1 => Invalidation::Config,
            "info" if parts.get(1).map(String::as_str) == Some("exclude") => Invalidation::Ignore,
            "shallow" if parts.len() == 1 => Invalidation::Refs,
            "info" if parts.get(1).map(String::as_str) == Some("grafts") => Invalidation::Refs,
            "modules" => submodule_file(parts.get(1..).unwrap_or_default()),
            "worktrees" if parts.len() <= 2 => Invalidation::Refs,
            _ => Invalidation::None,
        }
    }
    fn work_dir_file(relative: &Path) -> Invalidation {
        let mut is_git_dir = false;
        let mut name = None;
        for component in relative.components() {
            let part = component.as_os_str();
            if part == ".git" {
                is_git_dir = true;
            }
            name = Some(part);
        }
        if is_git_dir {
            return Invalidation::None;
        }
        match name {
            Some(name) if name == ".gitignore" => Invalidation::Ignore,
            Some(_) => Invalidation::Status,
            None => Invalidation::None,
        }
    }
    if let Ok(relative) = path.strip_prefix(&layout.git_dir) {
        let own = git_dir_file(relative);
        if own != Invalidation::None {
            return own;
        }
    }
    if let Ok(relative) = path.strip_prefix(&layout.common_dir) {
        return common_dir_file(relative);
    }
    if let Ok(relative) = path.strip_prefix(&layout.work_dir) {
        return work_dir_file(relative);
    }
    Invalidation::None
}

fn path_segment() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("HEAD"),
        Just("HEAD.lock"),
        Just("index"),
        Just("index.lock"),
        Just(".lock"),
        Just("MERGE_HEAD"),
        Just("rebase-merge"),
        Just("sequencer"),
        Just("ORIG_HEAD"),
        Just("FETCH_HEAD"),
        Just("refs"),
        Just("heads"),
        Just("stash"),
        Just("packed-refs"),
        Just("packed-refs.lock"),
        Just("logs"),
        Just("objects"),
        Just("config"),
        Just("info"),
        Just("exclude"),
        Just("grafts"),
        Just("shallow"),
        Just("modules"),
        Just("worktrees"),
        Just("sub"),
        Just("main"),
        Just("topic.lock"),
        Just(".git"),
        Just(".gitignore"),
        Just("src"),
        Just("lib.rs"),
        Just("."),
        Just(".."),
        Just(""),
    ]
}

proptest! {
    #![proptest_config(config(128))]

    /// Byte-based fast-path `classify` matches the independent `Path::components`
    /// reference oracle on every normal and linked-worktree layout and path shape (including
    /// `.lock`, `.git`, `.gitignore`, submodules, `.`, `..`, empty segments), and enforces
    /// `.lock` / outside-repo / nested-`.git` safety invariants.
    #[test]
    fn classify_fast_path_matches_reference_and_enforces_lock_and_boundary_invariants(
        linked_worktree in any::<bool>(),
        root_kind in 0u8..4,
        segments in prop::collection::vec(path_segment(), 0..=6),
    ) {
        let layout = if linked_worktree {
            RepoLayout {
                work_dir: PathBuf::from("/repo-wt"),
                git_dir: PathBuf::from("/repo/.git/worktrees/wt"),
                common_dir: PathBuf::from("/repo/.git"),
            }
        } else {
            RepoLayout {
                work_dir: PathBuf::from("/repo"),
                git_dir: PathBuf::from("/repo/.git"),
                common_dir: PathBuf::from("/repo/.git"),
            }
        };
        let base = match root_kind {
            0 => layout.work_dir.as_path(),
            1 => layout.git_dir.as_path(),
            2 => layout.common_dir.as_path(),
            _ => Path::new("/outside"),
        };
        let mut path_str = base.to_string_lossy().into_owned();
        for seg in &segments {
            path_str.push('/');
            path_str.push_str(seg);
        }
        let path = PathBuf::from(path_str);
        let actual = classify(&path, &layout);
        let expected = reference_classify(&path, &layout);
        prop_assert_eq!(actual, expected, "path={:?} layout={:?}", path, layout);

        // Paths strictly outside all three roots always yield `Invalidation::None`.
        if root_kind == 3 {
            prop_assert_eq!(actual, Invalidation::None);
        }
        // Any `<name>.lock` inside git_dir/common_dir (not work_dir) yields `Invalidation::None`.
        if (root_kind == 1 || root_kind == 2)
            && path.extension().is_some_and(|ext| ext == "lock")
        {
            prop_assert_eq!(actual, Invalidation::None);
        }
        // Nested lock files inside per-worktree operation directories always yield `None`.
        let nested_lock = layout.git_dir.join("rebase-merge").join("todo.lock");
        prop_assert_eq!(classify(&nested_lock, &layout), Invalidation::None);
    }

    /// Type safety: `parse_progress` never panics on arbitrary input, never saturates
    /// non-finite (`inf`, `NaN`), negative, or overflowing (`> u64::MAX`) byte sizes to
    /// `Some(u64::MAX)`, and parses valid git sizes monotonically.
    #[test]
    fn parse_progress_rejects_non_finite_and_overflow_and_is_monotonic(
        a in 0u32..=10_000,
        b in 0u32..=10_000,
        unit in prop_oneof![Just("bytes"), Just("KiB"), Just("MiB"), Just("GiB")],
        hostile in prop_oneof![
            Just("inf TiB"),
            Just("-inf MiB"),
            Just("NaN KiB"),
            Just("-1.50 MiB"),
            Just("1e30 TiB"),
            Just("999999999999999999999999999999 bytes"),
            Just("18446744073709551616 bytes"),
            Just("999999999999999 TiB"),
        ],
    ) {
        let hostile_line = format!("Receiving objects: 50% (1/2), {hostile} | 1.00 MiB/s");
        let parsed_hostile = parse_progress(&hostile_line).unwrap();
        prop_assert_eq!(
            parsed_hostile.bytes,
            None,
            "hostile size {:?} must yield None, not saturated u64",
            hostile
        );

        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let line_lo = format!(
            "Receiving objects: 50% (1/2), {}.{:02} {unit} | 1.00 MiB/s",
            lo / 100,
            lo % 100
        );
        let line_hi = format!(
            "Receiving objects: 50% (1/2), {}.{:02} {unit} | 1.00 MiB/s",
            hi / 100,
            hi % 100
        );
        let b_lo = parse_progress(&line_lo).unwrap().bytes.unwrap();
        let b_hi = parse_progress(&line_hi).unwrap().bytes.unwrap();
        prop_assert!(b_lo <= b_hi, "monotonicity violated: {line_lo} ({b_lo}) > {line_hi} ({b_hi})");
    }

    /// `ConflictText::parse` ∘ `render(Unresolved)` is the byte-for-byte identity across
    /// marker widths 7..=12, LF/CRLF, and optional base sections; resolving every block with
    /// `Ours`, `Theirs`, or `OursThenTheirs` leaves zero conflict blocks when sides contain no
    /// marker lines.
    #[test]
    fn conflict_text_round_trips_and_full_resolution_leaves_zero_blocks(
        marker_size in 7usize..=12,
        crlf in any::<bool>(),
        with_base in any::<bool>(),
        prefix in prop::collection::vec("[a-z0-9 ]{0,16}", 0..=3),
        ours in prop::collection::vec("[a-z0-9 ]{0,16}", 0..=4),
        base in prop::collection::vec("[a-z0-9 ]{0,16}", 0..=3),
        theirs in prop::collection::vec("[a-z0-9 ]{0,16}", 0..=4),
        suffix in prop::collection::vec("[a-z0-9 ]{0,16}", 0..=3),
    ) {
        let nl = if crlf { "\r\n" } else { "\n" };
        let mut raw = Vec::new();
        for l in &prefix {
            raw.extend_from_slice(l.as_bytes());
            raw.extend_from_slice(nl.as_bytes());
        }
        raw.extend_from_slice(format!("{} HEAD{nl}", "<".repeat(marker_size)).as_bytes());
        for l in &ours {
            raw.extend_from_slice(l.as_bytes());
            raw.extend_from_slice(nl.as_bytes());
        }
        if with_base {
            raw.extend_from_slice(format!("{} base{nl}", "|".repeat(marker_size)).as_bytes());
            for l in &base {
                raw.extend_from_slice(l.as_bytes());
                raw.extend_from_slice(nl.as_bytes());
            }
        }
        raw.extend_from_slice(format!("{}{nl}", "=".repeat(marker_size)).as_bytes());
        for l in &theirs {
            raw.extend_from_slice(l.as_bytes());
            raw.extend_from_slice(nl.as_bytes());
        }
        raw.extend_from_slice(format!("{} topic{nl}", ">".repeat(marker_size)).as_bytes());
        for l in &suffix {
            raw.extend_from_slice(l.as_bytes());
            raw.extend_from_slice(nl.as_bytes());
        }

        let parsed = ConflictText::parse(raw.clone(), marker_size);
        prop_assert_eq!(parsed.blocks().len(), 1);
        let unresolved = parsed.render(&[BlockChoice::Unresolved]);
        prop_assert_eq!(unresolved.as_bstr(), raw.as_bstr());
        let reparsed = ConflictText::parse(unresolved, marker_size);
        prop_assert_eq!(reparsed.blocks().len(), 1);
        prop_assert_eq!(&reparsed.blocks()[0].ours, &parsed.blocks()[0].ours);
        prop_assert_eq!(&reparsed.blocks()[0].theirs, &parsed.blocks()[0].theirs);
        prop_assert_eq!(&reparsed.blocks()[0].base, &parsed.blocks()[0].base);

        for choice in [
            BlockChoice::Ours,
            BlockChoice::Theirs,
            BlockChoice::OursThenTheirs,
        ] {
            let resolved = parsed.render(std::slice::from_ref(&choice));
            let after = ConflictText::parse(resolved, marker_size);
            prop_assert!(
                after.blocks().is_empty(),
                "resolved text for {choice:?} still had conflict blocks"
            );
        }
    }
}

/// `GraphTopo` (both with a commit-graph and without one) emits every reachable commit
/// exactly once, strictly child-before-parent, and in the exact order of `git log --topo-order`
/// across a multi-branch merge DAG with tied timestamps.
#[test]
fn graph_topo_matches_git_log_topo_order_with_and_without_commit_graph() {
    let repo = TestRepo::script(
        "write base.txt 0\ncommit root\n\
         branch feat-a\nbranch feat-b\n\
         write a1.txt 1\ncommit main-1\n\
         switch feat-a\nwrite fa1.txt 1\ncommit fa-1\nwrite fa2.txt 2\ncommit fa-2\n\
         switch feat-b\nwrite fb1.txt 1\ncommit fb-1\n\
         switch main\nmerge feat-a\nmerge feat-b\n\
         write end.txt 9\ncommit tip",
    );

    let git_order: Vec<String> = repo
        .git(&["log", "--all", "--topo-order", "--format=%H"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(git_order.len() >= 7);

    // 1. Without a commit-graph.
    let check_walk = |label: &str| {
        let engine = open(&repo);
        let page = engine
            .log(
                &LogQuery {
                    scope: LogScope::All,
                    offset: 0,
                    limit: 100,
                },
                &Interrupt::new(),
            )
            .unwrap();
        let got: Vec<String> = page.commits.iter().map(|c| c.oid.to_string()).collect();
        assert_eq!(
            got, git_order,
            "{label}: order must match git log --topo-order"
        );
        let mut seen = HashSet::new();
        let pos: BTreeMap<_, _> = page
            .commits
            .iter()
            .enumerate()
            .map(|(i, c)| (c.oid, i))
            .collect();
        for (i, commit) in page.commits.iter().enumerate() {
            assert!(
                seen.insert(commit.oid),
                "{label}: duplicate commit {}",
                commit.oid
            );
            for parent in &commit.parents {
                let parent_pos = pos[parent];
                assert!(
                    i < parent_pos,
                    "{label}: child {} at {i} must precede parent {parent} at {parent_pos}",
                    commit.oid
                );
            }
        }
    };

    check_walk("without commit-graph");
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
    check_walk("with commit-graph");
}

/// Oplog capture -> destructive discard -> undo restores HEAD, index, and working-tree
/// files byte-for-byte across staged edits, unstaged edits, and untracked files.
#[test]
fn oplog_capture_discard_undo_round_trip_restores_exact_repo_state() {
    let repo = TestRepo::script(
        "write tracked.txt original\nwrite keep.txt stay\ncommit initial\n\
         write tracked.txt staged-v1",
    );
    repo.git(&["add", "tracked.txt"]);
    std::fs::write(repo.path().join("tracked.txt"), "worktree-v2").unwrap();
    std::fs::write(repo.path().join("untracked.txt"), "hello").unwrap();
    let engine = open(&repo);
    let head_before = repo.git(&["rev-parse", "HEAD"]);
    let status_before = engine.status(&Interrupt::new()).unwrap();
    let tracked_before = std::fs::read(repo.path().join("tracked.txt")).unwrap();
    let untracked_before = std::fs::read(repo.path().join("untracked.txt")).unwrap();

    let scope = CaptureScope::discard(&Discard::All);
    let mut record = engine.capture(OpKind::Discard, &scope).unwrap();

    engine.discard(&Discard::All).unwrap();
    engine.finish_capture(&mut record).unwrap();
    assert_eq!(engine.status(&Interrupt::new()).unwrap().entries.len(), 0);

    let plan = engine.plan_undo(&record).unwrap();
    engine.run_undo(&plan).unwrap();

    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head_before);
    assert_eq!(engine.status(&Interrupt::new()).unwrap(), status_before);
    assert_eq!(
        std::fs::read(repo.path().join("tracked.txt")).unwrap(),
        tracked_before
    );
    assert_eq!(
        std::fs::read(repo.path().join("untracked.txt")).unwrap(),
        untracked_before
    );
}

/// Exhaustive regression: `CommitSignature::repository_verifier_skipped`
/// is `true` if and only if the repository's local config overrides the verifier key matching
/// that signature's format (`gpg.program` for `OpenPGP`, `gpg.ssh.program` for SSH,
/// `gpg.x509.program` for X.509), and a locally configured verifier never executes.
#[test]
fn repository_verifier_skipped_matches_exact_format_key_matrix() {
    use std::os::unix::fs::PermissionsExt as _;

    let formats: [(&str, &str, &str); 3] = [
        (
            "openpgp",
            "-----BEGIN PGP SIGNATURE-----\n \n iQ\n -----END PGP SIGNATURE-----",
            "gpg.program",
        ),
        (
            "ssh",
            "-----BEGIN SSH SIGNATURE-----\n \n U1\n -----END SSH SIGNATURE-----",
            "gpg.ssh.program",
        ),
        (
            "x509",
            "-----BEGIN SIGNED MESSAGE-----\n \n MI\n -----END SIGNED MESSAGE-----",
            "gpg.x509.program",
        ),
    ];
    let config_keys = [
        None,
        Some("gpg.program"),
        Some("gpg.ssh.program"),
        Some("gpg.x509.program"),
    ];

    for (fmt_name, armor, expected_key) in formats {
        for local_key in config_keys {
            let repo = TestRepo::script("write a.txt one\ncommit first");
            let raw = repo.git(&["cat-file", "commit", "HEAD"]);
            let (headers, message) = raw.split_once("\n\n").unwrap();
            let with_sig = format!("{headers}\ngpgsig {armor}\n\n{message}");
            let signed_oid: lycoris_git::Oid = repo
                .git_with_stdin(
                    &["hash-object", "-t", "commit", "-w", "--stdin"],
                    with_sig.as_bytes(),
                )
                .trim()
                .parse()
                .unwrap();

            let marker = repo.home().join("planted-ran");
            let planted = repo.home().join("planted.sh");
            std::fs::write(
                &planted,
                format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
            )
            .unwrap();
            std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();

            // Set a fast failing global verifier so git doesn't invoke real gpg/ssh-keygen.
            let noop = repo.home().join("noop.sh");
            std::fs::write(&noop, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&noop, std::fs::Permissions::from_mode(0o755)).unwrap();
            for key in ["gpg.program", "gpg.ssh.program", "gpg.x509.program"] {
                repo.git(&["config", "--global", key, noop.to_str().unwrap()]);
            }

            if let Some(key) = local_key {
                repo.git(&["config", key, planted.to_str().unwrap()]);
            }

            let engine = open(&repo);
            let read = engine
                .signature_statuses(&[signed_oid], &Interrupt::new())
                .unwrap();
            assert!(
                !marker.exists(),
                "planted local verifier ran for {fmt_name}/{local_key:?}"
            );
            let SignatureStatus::Signed(sig) = &read[&signed_oid] else {
                panic!(
                    "expected Signed for {fmt_name}, got {:?}",
                    read[&signed_oid]
                );
            };
            let should_skip = local_key == Some(expected_key);
            assert_eq!(
                sig.repository_verifier_skipped, should_skip,
                "format={fmt_name} local_key={local_key:?}"
            );
        }
    }
}
