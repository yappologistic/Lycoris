//! The lane layout checked against real repositories, with git as the oracle.
//!
//! Each fixture is a generated history (a `git fast-import` stream) shaped like a busy team's:
//! two dozen branches open at once that fork and merge back at different times, long-lived
//! branches merged repeatedly, branches merged into each other, octopus and criss-cross
//! merges, unrelated histories, committer dates that disagree with the topology and a long
//! linear tail. The walk is read page by page exactly as the list reads it, laid out by
//! [`HistoryLog`], and then checked row by row:
//!
//! - the rows are `git log --topo-order` for the same revisions, parents included;
//! - every line leaves the bottom of a row and enters the top of the next one in the same
//!   column and colour, so lines never start or stop between rows;
//! - every parent of every commit gets exactly one line, and following that line down ends
//!   in the parent's dot; no line runs through a commit it does not lead to, and no column
//!   carries lines towards two different commits;
//! - a first parent never moves right, so `HEAD`'s first-parent line stays in column 0 in
//!   every scope that walks from `HEAD`, and `HEAD`'s dot has the current branch's colour;
//! - columns are reused: the graph is never wider than the most lines open at once, plus
//!   the dot of a branch tip;
//! - the result does not depend on where pages end, nor on whether a page resumes the walk
//!   or starts a new one at its offset;
//! - each stored row holds exactly the row's own lines of its full layout, and the lanes
//!   passing by that [`HistoryLog::passing`] rebuilds from the checkpoints are exactly the
//!   full layout's (the checks above run on the full layouts, which the list does not keep);
//! - drawn in lists of several widths, scrolled sideways to several places, no line is
//!   dropped: every line with an end in a shown lane, or crossing the shown lanes between
//!   lanes clipped on opposite sides, is drawn; lines stay continuous: in the shown lanes
//!   every line leaving a row's bottom enters the next row's top, every line between a
//!   shown lane and a clipped one is drawn to the edge on the clipped lane's side, a commit
//!   on a clipped lane draws its faded dot in that side's fade slot, and nothing else is
//!   drawn there;
//! - the gutter is sized for the lanes the rows around the viewport need, never clips rows
//!   whose lanes fit its share of the list, never takes more than that share, and changes
//!   only a few times per hundred rows of scrolling.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use gpui::px;
use lycoris_git::{
    GitEnv, Interrupt, LogPage, LogQuery, LogScope, Oid, Repository, RepositoryOptions,
};
use lycoris_testkit::TestRepo;
use lycoris_theme::metrics;

use super::super::graph::{Drawing, End, GraphCell, GraphSpacing, Side, rows_around};
use super::super::list::AllBranches;
use super::super::log::{HistoryLog, LogContext, WIDTH_BLOCK};
use super::{CURRENT_COLOR, Edge, EdgeKind, GraphRow, LaneId};

/// A small deterministic generator (`SplitMix64`), so every fixture is the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(bound).unwrap()).unwrap()
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// Writes a `git fast-import` stream. Every commit is written to the scratch ref
/// `refs/heads/_work` from scratch (`reset` first), so its parents are exactly the ones given
/// and a commit without parents is a root; named refs are set at the end.
struct Stream {
    text: String,
    marks: usize,
    clock: u64,
}

impl Stream {
    fn new() -> Self {
        Self {
            text: String::new(),
            marks: 0,
            clock: 1_600_000_000,
        }
    }

    /// A commit on `parents` (marks, first parent first). `skew` dates it that many minutes
    /// before the clock instead of after it: older than commits it descends from.
    fn commit(&mut self, label: &str, parents: &[usize], skew: Option<u64>) -> usize {
        self.marks += 1;
        self.clock += 60;
        let time = skew.map_or(self.clock, |minutes| self.clock - minutes * 60);
        let mark = self.marks;
        let text = &mut self.text;
        let message = format!("{label} {mark}");
        writeln!(text, "reset refs/heads/_work").unwrap();
        writeln!(text, "commit refs/heads/_work\nmark :{mark}").unwrap();
        writeln!(text, "author Ann <ann@example.invalid> {time} +0000").unwrap();
        writeln!(text, "committer Ann <ann@example.invalid> {time} +0000").unwrap();
        writeln!(text, "data {}\n{message}", message.len()).unwrap();
        for (index, parent) in parents.iter().enumerate() {
            let keyword = if index == 0 { "from" } else { "merge" };
            writeln!(text, "{keyword} :{parent}").unwrap();
        }
        writeln!(text).unwrap();
        mark
    }

    fn set_ref(&mut self, name: &str, mark: usize) {
        writeln!(self.text, "reset {name}\nfrom :{mark}\n").unwrap();
    }

    /// Imports the stream into a new repository whose `HEAD` is `refs/heads/{head}`.
    fn import(self, head: &str, commit_graph: bool) -> TestRepo {
        let repo = TestRepo::new();
        repo.git_with_stdin(&["fast-import", "--quiet"], self.text.as_bytes());
        repo.git(&["update-ref", "-d", "refs/heads/_work"]);
        repo.git(&["symbolic-ref", "HEAD", &format!("refs/heads/{head}")]);
        if commit_graph {
            repo.git(&["commit-graph", "write", "--reachable"]);
        }
        repo
    }
}

/// A branch of the team fixture while it is generated.
struct Branch {
    name: String,
    tip: usize,
}

/// The team fixture for `seed`: a long linear tail, an unrelated history merged in and one
/// left apart, then `steps` rounds of a team keeping about `active` branches open.
fn team(seed: u64, steps: usize, active: usize, tail: usize) -> (TestRepo, String) {
    let mut rng = Rng(seed);
    let mut s = Stream::new();
    let skew = |rng: &mut Rng| rng.chance(12).then(|| 1 + rng.next() % 5_000);

    // The long linear tail, the oldest part of the history.
    let mut main = s.commit("root", &[], None);
    for _ in 0..tail {
        main = s.commit("tail", &[main], None);
    }
    // Unrelated histories: `docs` starts from its own root and is merged into main; `pages`
    // has its own root and is never merged.
    let mut docs = s.commit("docs root", &[], None);
    for _ in 0..12 {
        docs = s.commit("docs", &[docs], skew(&mut rng));
    }
    main = s.commit("merge docs", &[main, docs], None);
    let mut pages = s.commit("pages root", &[], None);
    for _ in 0..8 {
        pages = s.commit("pages", &[pages], None);
    }
    s.set_ref("refs/heads/pages", pages);

    let mut history = vec![main];
    let mut open: Vec<Branch> = Vec::new();
    let mut kept: Vec<Branch> = Vec::new();
    let mut made = 0usize;
    for _ in 0..steps {
        let roll = rng.below(100);
        if open.len() < active && (open.len() < 2 || rng.chance(30)) || roll < 6 {
            // Fork a new branch: from main's tip, from an older main commit, or from
            // another branch.
            made += 1;
            let base = if !open.is_empty() && rng.chance(20) {
                open[rng.below(open.len())].tip
            } else if rng.chance(25) {
                history[history.len() - 1 - rng.below(history.len().min(40))]
            } else {
                main
            };
            let tip = s.commit("start", &[base], skew(&mut rng));
            open.push(Branch {
                name: format!("feature-{made:02}"),
                tip,
            });
        } else if roll < 45 && !open.is_empty() {
            let index = rng.below(open.len());
            let tip = open[index].tip;
            open[index].tip = s.commit("work", &[tip], skew(&mut rng));
        } else if roll < 60 {
            main = s.commit("main", &[main], skew(&mut rng));
            history.push(main);
        } else if roll < 74 && !open.is_empty() {
            // Merge a branch into main; a long-lived one stays open and is merged again.
            let index = rng.below(open.len());
            main = s.commit("merge", &[main, open[index].tip], None);
            history.push(main);
            if rng.chance(55) {
                let branch = open.swap_remove(index);
                if rng.chance(30) {
                    kept.push(branch);
                }
            }
        } else if roll < 78 && open.len() >= 3 {
            // An octopus merge of three or four branches into main.
            let count = 3 + rng.below(2).min(open.len() - 3);
            let mut parents = vec![main];
            for _ in 0..count {
                let branch = open.swap_remove(rng.below(open.len()));
                parents.push(branch.tip);
            }
            main = s.commit("octopus", &parents, None);
            history.push(main);
        } else if roll < 84 && open.len() >= 2 {
            // One branch merged into another.
            let from = rng.below(open.len());
            let mut into = rng.below(open.len());
            if into == from {
                into = (into + 1) % open.len();
            }
            let tip = s.commit("merge branch", &[open[into].tip, open[from].tip], None);
            open[into].tip = tip;
        } else if roll < 90 && !open.is_empty() {
            // Main merged into a branch to bring it up to date.
            let index = rng.below(open.len());
            open[index].tip = s.commit("sync", &[open[index].tip, main], skew(&mut rng));
        } else if roll < 93 && open.len() >= 2 {
            // Criss-cross: each of two branches merges the other's current tip.
            let a = rng.below(open.len());
            let b = (a + 1 + rng.below(open.len() - 1)) % open.len();
            let (tip_a, tip_b) = (open[a].tip, open[b].tip);
            open[a].tip = s.commit("criss", &[tip_a, tip_b], None);
            open[b].tip = s.commit("cross", &[tip_b, tip_a], None);
        } else {
            main = s.commit("main", &[main], None);
            history.push(main);
        }
    }

    s.set_ref("refs/heads/main", main);
    s.set_ref("refs/remotes/origin/main", history[history.len() / 2]);
    s.set_ref("refs/tags/v1", history[history.len() / 3]);
    for (index, branch) in open.iter().chain(&kept).enumerate() {
        if index % 3 == 2 {
            s.set_ref(&format!("refs/remotes/origin/{}", branch.name), branch.tip);
        } else {
            s.set_ref(&format!("refs/heads/{}", branch.name), branch.tip);
        }
    }
    // Every other seed checks out a feature branch, so `HEAD` is not the default branch and
    // is usually neither the newest tip nor the first commit of the walk.
    let head = match open.first() {
        Some(branch) if seed % 2 == 1 => {
            s.set_ref(&format!("refs/heads/{}", branch.name), branch.tip);
            branch.name.clone()
        }
        _ => "main".to_owned(),
    };
    (s.import(&head, !seed.is_multiple_of(3)), head)
}

fn open(repo: &TestRepo) -> Repository {
    Repository::discover_with(
        repo.path(),
        RepositoryOptions {
            env: GitEnv::hermetic(repo.home()),
            ..RepositoryOptions::default()
        },
    )
    .unwrap()
}

/// The revisions git walks for `scope`.
fn revisions(scope: &LogScope) -> Vec<String> {
    let revs: &[&str] = match scope {
        LogScope::Head => &["HEAD"],
        LogScope::LocalBranches => &["HEAD", "--branches"],
        LogScope::All => &["HEAD", "--branches", "--remotes", "--tags"],
        LogScope::Tips(tips) => return tips.iter().map(ToString::to_string).collect(),
    };
    revs.iter().map(|rev| (*rev).to_owned()).collect()
}

/// `git log --topo-order` for `scope`: each commit with its parents.
fn git_order(repo: &TestRepo, scope: &LogScope) -> Vec<(Oid, Vec<Oid>)> {
    let mut args = vec![
        "log".to_owned(),
        "--topo-order".to_owned(),
        "--format=%H %P".to_owned(),
    ];
    args.extend(revisions(scope));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    repo.git(&args)
        .lines()
        .map(|line| {
            let mut oids = line.split(' ').filter(|word| !word.is_empty());
            let oid = oids.next().unwrap().parse().unwrap();
            (oid, oids.map(|parent| parent.parse().unwrap()).collect())
        })
        .collect()
}

/// How the pages are read.
#[derive(Clone, Copy, Debug)]
enum Paging {
    /// One walk resumed page after page, as the model does.
    Resumed(usize),
    /// A new walk for every page, skipping to its offset, as after the cached walk is gone.
    Rewalked(usize),
}

/// Whether the list keeps column 0 for `HEAD` in `scope`: every scope but one other
/// branch, which is a single tip ("All branches" without the remote-only ones walks
/// several, `HEAD` first).
fn head_in_walk(scope: &LogScope) -> bool {
    !matches!(scope, LogScope::Tips(tips) if tips.len() == 1)
}

/// The history of `scope` read in pages and laid out as the list lays it out.
fn layout(
    repository: &Repository,
    scope: &LogScope,
    head: Option<Oid>,
    paging: Paging,
) -> HistoryLog {
    let mut log = HistoryLog::new(LogContext {
        head,
        upstream: None,
        head_in_walk: head_in_walk(scope),
    });
    let interrupt = Interrupt::new();
    let mut walk = repository.log_walk(scope).unwrap();
    loop {
        let page: LogPage = match paging {
            Paging::Resumed(limit) => walk.next_page(limit, &interrupt).unwrap(),
            Paging::Rewalked(limit) => repository
                .log(
                    &LogQuery {
                        scope: scope.clone(),
                        offset: log.len(),
                        limit,
                    },
                    &interrupt,
                )
                .unwrap(),
        };
        log.append(&page);
        if !page.has_more {
            return log;
        }
    }
}

/// The rows around `at` drawn as text, for failure messages: one line per row with the dot
/// as `*`, a line straight through as `|`, and the edges listed.
fn sketch(log: &HistoryLog, at: usize) -> String {
    let rows = log.rows().iter().zip(log.layouts());
    let mut text = String::new();
    let first = at.saturating_sub(6);
    for (index, (row, graph)) in rows.enumerate().skip(first).take(at + 4 - first) {
        let width = usize::from(graph.width());
        let mut cells = vec![' '; width];
        for edge in &graph.edges {
            if edge.kind == EdgeKind::Through {
                cells[usize::from(edge.from)] = '|';
            }
        }
        cells[usize::from(graph.column)] = '*';
        let edges: Vec<String> = graph
            .edges
            .iter()
            .map(|edge| format!("{:?}{}>{}#{}", edge.kind, edge.from, edge.to, edge.lane))
            .collect();
        let marker = if index == at { ">" } else { " " };
        let cells: String = cells.into_iter().collect();
        let oid = row.commit.oid.to_string();
        writeln!(
            text,
            "{marker}{index:5} {cells:<12} {} {}",
            &oid[..8],
            edges.join(" ")
        )
        .unwrap();
    }
    text
}

/// Checks every invariant of the module docs over a complete layout. `head_leftmost` asks
/// for `HEAD`'s first-parent line in column 0.
fn check(log: &HistoryLog, head: Option<Oid>, head_leftmost: bool) {
    let rows = log.rows();
    // The lines crossing the boundary above the current row: column → (commit, lane).
    let mut open: BTreeMap<u16, (Oid, LaneId)> = BTreeMap::new();
    let mut peak = 0usize;
    let mut head_line = head.filter(|_| head_leftmost);
    let mut previous_downs: Vec<u16> = Vec::new();
    assert_eq!(rows.len(), log.layouts().len(), "a layout per row");
    for (index, (row, graph)) in rows.iter().zip(log.layouts()).enumerate() {
        let commit = &row.commit;
        let fail = |message: String| -> ! {
            panic!(
                "row {index} ({}): {message}\n{}",
                commit.oid,
                sketch(log, index)
            )
        };

        // What enters the row from above, column by column.
        let mut top: BTreeMap<u16, LaneId> = BTreeMap::new();
        let mut incoming = BTreeSet::new();
        for edge in &graph.edges {
            let enters = match edge.kind {
                EdgeKind::Up => {
                    if edge.to != graph.column {
                        fail(format!("a line from above ends beside the dot: {edge:?}"));
                    }
                    incoming.insert(edge.from);
                    Some(edge.from)
                }
                EdgeKind::Through => {
                    if edge.from != edge.to || edge.from == graph.column {
                        fail(format!("a line passes through the dot or bends: {edge:?}"));
                    }
                    Some(edge.from)
                }
                EdgeKind::Down => {
                    if edge.from != graph.column {
                        fail(format!(
                            "a line to a parent leaves beside the dot: {edge:?}"
                        ));
                    }
                    None
                }
            };
            if let Some(column) = enters
                && top.insert(column, edge.lane).is_some()
            {
                fail(format!("two lines enter column {column}"));
            }
        }
        let expected: BTreeMap<u16, LaneId> = open
            .iter()
            .map(|(&column, &(_, lane))| (column, lane))
            .collect();
        if top != expected {
            fail(format!(
                "lines entering {top:?}, lines left above {expected:?}"
            ));
        }
        let waiting: BTreeSet<u16> = open
            .iter()
            .filter(|(_, (oid, _))| *oid == commit.oid)
            .map(|(&column, _)| column)
            .collect();
        if incoming != waiting {
            fail(format!(
                "lines into the dot from {incoming:?}, lines leading here {waiting:?}"
            ));
        }
        if waiting.first().is_some_and(|&first| graph.column > first) {
            fail("the dot is right of the leftmost line leading to it".to_owned());
        }

        // What leaves the row downwards: the lines passing by, then one line per parent.
        let mut bottom: BTreeMap<u16, (Oid, LaneId)> = open
            .iter()
            .filter(|(_, (oid, _))| *oid != commit.oid)
            .map(|(&column, &line)| (column, line))
            .collect();
        let downs: Vec<_> = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Down)
            .collect();
        if downs.len() != commit.parents.len() {
            fail(format!(
                "{} lines down for {} parents",
                downs.len(),
                commit.parents.len()
            ));
        }
        for (edge, &parent) in downs.iter().zip(&commit.parents) {
            match bottom.insert(edge.to, (parent, edge.lane)) {
                Some(line) if line != (parent, edge.lane) => fail(format!(
                    "column {} leads to {} and to parent {parent}",
                    edge.to, line.0
                )),
                _ => {}
            }
        }
        if let Some(first) = downs.first()
            && first.to > graph.column
        {
            fail(format!("the first parent's line moves right: {first:?}"));
        }
        if head_line == Some(commit.oid) {
            if graph.column != 0 {
                fail("HEAD's first-parent line left column 0".to_owned());
            }
            head_line = commit.parents.first().copied();
        }
        if Some(commit.oid) == head
            && head_leftmost
            && log.lane_color(graph.lane) != usize::from(CURRENT_COLOR)
        {
            fail("HEAD's dot is not in the current branch's colour".to_owned());
        }
        // The link to the row above: the column the row above sent a line down into that
        // leads here.
        let expected_link = previous_downs
            .iter()
            .copied()
            .find(|column| incoming.contains(column));
        if graph.link.map(|link| link.column) != expected_link {
            fail(format!(
                "linked to the row above through {:?}, expected {expected_link:?}",
                graph.link
            ));
        }
        if let Some(link) = graph.link
            && open.get(&link.column).map(|&(_, lane)| lane) != Some(link.lane)
        {
            fail(format!("the link {link:?} has another lane than its line"));
        }
        if let Some(link) = graph.link
            && link.column < graph.column
        {
            fail(format!("the link {link:?} is left of the dot"));
        }
        previous_downs = downs.iter().map(|edge| edge.to).collect();
        peak = peak.max(bottom.len());
        open = bottom;
    }
    assert!(
        open.is_empty(),
        "lines lead to commits never shown: {open:?}"
    );
    assert!(
        usize::from(log.graph_width()) <= peak + 1,
        "columns are not reused: {} columns for at most {peak} lines at once",
        log.graph_width()
    );
    for spacing in spacings(log.graph_width()) {
        check_drawing(log, spacing);
    }
    check_gutter_widths(log);
}

/// The list's default width.
const DEFAULT_LIST: f32 = 432.;
/// The list's widest.
const WIDEST_LIST: f32 = 720.;
/// List widths the drawings are checked at: the narrowest list, its default, its widest,
/// and one wide enough for every lane.
const LIST_WIDTHS: [f32; 4] = [320., DEFAULT_LIST, WIDEST_LIST, 4_000.];

/// The gutters a history `needed` columns wide is drawn in: at each of [`LIST_WIDTHS`],
/// scrolled to the start, a few columns in, the middle and the end.
fn spacings(needed: u16) -> Vec<GraphSpacing> {
    let mut spacings = Vec::new();
    for list in LIST_WIDTHS {
        let start = GraphSpacing::fit(needed, px(list), 0);
        let last = start.last_first();
        for first in [0, 1, 3, last / 2, last] {
            let spacing = GraphSpacing::fit(needed, px(list), first);
            if !spacings.contains(&spacing) {
                spacings.push(spacing);
            }
        }
    }
    spacings
}

/// The shown lanes a drawing's lines cross at the top and at the bottom of its row.
fn crossings(drawing: &Drawing) -> (BTreeSet<u16>, BTreeSet<u16>) {
    let (mut top, mut bottom) = (BTreeSet::new(), BTreeSet::new());
    for &(kind, from, to) in &drawing.lines {
        match (kind, from, to) {
            (EdgeKind::Up, End::Lane(column), _) => {
                top.insert(column);
            }
            (EdgeKind::Down, _, End::Lane(column)) => {
                bottom.insert(column);
            }
            (EdgeKind::Through, End::Lane(column), _) => {
                top.insert(column);
                bottom.insert(column);
            }
            _ => {}
        }
    }
    (top, bottom)
}

/// Checks what every row draws in a gutter spaced by `spacing`, against its full layout:
/// the memory rule (the stored row and the rebuilt lanes passing by draw the same), the
/// rule that no line reaching the shown lanes is dropped, the clip rule and the continuity
/// of lines across rows and across clipped lanes.
fn check_drawing(log: &HistoryLog, spacing: GraphSpacing) {
    let side = |column: u16| spacing.side(column);
    let full_row = |graph: &super::RowLayout| GraphRow {
        column: graph.column,
        lane: graph.lane,
        edges: graph.edges.clone().into(),
        link: graph.link,
    };
    let passing = log.passing(0..log.len(), spacing.shown());
    let mut above: Option<BTreeSet<u16>> = None;
    let mut joined_below = false;
    // The sides the row above sent a line from elsewhere towards (to that side's edge).
    let mut heads_for: BTreeSet<Side> = BTreeSet::new();
    for (index, (row, graph)) in log.rows().iter().zip(log.layouts()).enumerate() {
        let fail = |message: String| -> ! {
            panic!(
                "{spacing:?}, row {index} ({}): {message}\n{}",
                row.commit.oid,
                sketch(log, index)
            )
        };
        let full = full_row(graph);
        let next_full = log.layouts().get(index + 1).map(full_row);
        let next_stored = log.row(index + 1).map(|next| &next.graph);
        let drawing = GraphCell::drawing(&full, &[], next_full.as_ref(), spacing);
        let stored = GraphCell::drawing(&row.graph, passing.row(index), next_stored, spacing);
        if stored != drawing {
            fail(format!(
                "the stored row draws {stored:?}, its full layout {drawing:?}"
            ));
        }

        // Never drop a line: every line of the full layout with an end in a shown lane, or
        // with its ends clipped on opposite sides (crossing the shown lanes), is drawn;
        // only lines with both ends clipped on one side are left out.
        let expected_lines = graph
            .edges
            .iter()
            .filter(|edge| {
                let (a, b) = (side(edge.from), side(edge.to));
                a.is_none() || b.is_none() || a != b
            })
            .count();
        if drawing.lines.len() != expected_lines {
            fail(format!(
                "{} lines drawn, {expected_lines} reach the shown lanes",
                drawing.lines.len()
            ));
        }

        // The dot: in its own lane, or faded in its side's fade slot when clipped.
        let expected_dot = side(graph.column).map_or(End::Lane(graph.column), End::ClippedDot);
        if drawing.dot != expected_dot {
            fail(format!("the dot is drawn at {:?}", drawing.dot));
        }

        // Every line from a clipped lane to the dot (or from the dot to one) runs to the
        // edge of the clipped lane's side, unless both are clipped on that side; nothing
        // else touches an edge, and only the row's own lines meet a faded dot.
        let mut to_edge = Vec::new();
        for edge in &graph.edges {
            let (outer, dot) = match edge.kind {
                EdgeKind::Up => (edge.from, edge.to),
                EdgeKind::Down => (edge.to, edge.from),
                EdgeKind::Through => continue,
            };
            let (Some(outer_side), dot_side) = (side(outer), side(dot)) else {
                continue;
            };
            if dot_side == Some(outer_side) {
                continue;
            }
            let at_dot = dot_side.map_or(End::Lane(dot), End::ClippedDot);
            to_edge.push(match edge.kind {
                EdgeKind::Up => (EdgeKind::Up, End::Edge(outer_side), at_dot),
                _ => (EdgeKind::Down, at_dot, End::Edge(outer_side)),
            });
        }
        to_edge.sort_unstable();
        let drawn_to_edge: Vec<_> = drawing
            .lines
            .iter()
            .copied()
            .filter(|&(_, from, to)| matches!(from, End::Edge(_)) || matches!(to, End::Edge(_)))
            .collect();
        if drawn_to_edge != to_edge {
            fail(format!(
                "lines drawn to an edge {drawn_to_edge:?}, lines to clipped lanes {to_edge:?}"
            ));
        }
        for &(kind, from, to) in &drawing.lines {
            if kind == EdgeKind::Through && (!matches!(from, End::Lane(_)) || from != to) {
                fail(format!("a lane passing by is drawn at {from:?} to {to:?}"));
            }
            for end in [from, to] {
                if matches!(end, End::ClippedDot(_)) && end != drawing.dot {
                    fail(format!(
                        "a line meets a faded dot the row does not have: {kind:?} {end:?}"
                    ));
                }
            }
        }

        // Clipped dots join the rows around exactly where their commits are joined by a
        // line clipped on the same side, and a join leaving one row enters the next.
        let next = log.layouts().get(index + 1);
        let dot_side = side(graph.column);
        let clipped_with = |column: u16| dot_side.is_some() && side(column) == dot_side;
        let expected_joins = (
            graph.link.is_some_and(|link| clipped_with(link.column)),
            next.is_some_and(|next| {
                clipped_with(next.column) && next.link.is_some_and(|link| clipped_with(link.column))
            }),
        );
        if drawing.joins != expected_joins {
            fail(format!(
                "joins {:?}, expected {expected_joins:?}",
                drawing.joins
            ));
        }
        // A join enters from above where one leaves the row above, or where the row above
        // sent a line from elsewhere to this side's edge (towards this clipped dot).
        if joined_below && !drawing.joins.0 {
            fail("a join leaves the row above but does not enter this one".to_owned());
        }
        if drawing.joins.0
            && !joined_below
            && !dot_side.is_some_and(|dot_side| heads_for.contains(&dot_side))
        {
            fail("a join enters from above where nothing leaves the row above".to_owned());
        }
        joined_below = drawing.joins.1;
        heads_for = drawing
            .lines
            .iter()
            .filter_map(|&(kind, from, to)| match (kind, to) {
                (EdgeKind::Down, End::Edge(side)) if from != End::ClippedDot(side) => Some(side),
                _ => None,
            })
            .collect();

        // In the shown lanes, every line leaving the row above enters this one.
        let (top, bottom) = crossings(&drawing);
        if let Some(above) = above.as_ref()
            && *above != top
        {
            fail(format!(
                "lines leave the row above in lanes {above:?} but enter this one in {top:?}"
            ));
        }
        above = Some(bottom);
    }
    if let Some(bottom) = above
        && !bottom.is_empty()
    {
        panic!("{spacing:?}: lines leave the last row in lanes {bottom:?}");
    }
}

/// Checks the gutter's width while the list scrolls a row at a time through a 28-row
/// viewport in lists of several widths, as `CommitList::graph_spacing_for` spaces it.
fn check_gutter_widths(log: &HistoryLog) {
    const VIEWPORT: usize = 28;
    let widths: Vec<u16> = log.layouts().iter().map(super::RowLayout::width).collect();
    for list in LIST_WIDTHS {
        let mut changes = 0;
        let mut last: Option<u16> = None;
        let starts = log.len().saturating_sub(VIEWPORT) + 1;
        for start in 0..starts {
            let visible = start..(start + VIEWPORT).min(log.len());
            let around = rows_around(visible.clone());
            let needed = log.graph_width_in(around.clone());
            let spacing = GraphSpacing::fit(needed, px(list), 0);
            let most = around
                .clone()
                .filter_map(|row| widths.get(row).copied())
                .max()
                .unwrap_or(1);
            assert!(
                needed >= most,
                "rows {around:?} need {most} columns, the gutter was sized for {needed}"
            );
            // Sized per block: no wider than the rows of the blocks it touches.
            let blocks = (around.start / WIDTH_BLOCK * WIDTH_BLOCK)
                ..(around.end.div_ceil(WIDTH_BLOCK) * WIDTH_BLOCK).min(widths.len());
            let block_most = widths.get(blocks).unwrap_or_default().iter().copied().max();
            assert_eq!(
                needed,
                block_most.unwrap_or(1).max(1),
                "rows {around:?}: sized for {needed} columns"
            );
            assert!(
                spacing.width() <= GraphSpacing::room(px(list)),
                "the gutter takes more than its share of a {list} px list"
            );
            if !spacing.scrolls() {
                let passing = log.passing(visible.clone(), spacing.shown());
                for row in visible {
                    let next = log.row(row + 1).map(|next| &next.graph);
                    let drawing =
                        GraphCell::drawing(&log.rows()[row].graph, passing.row(row), next, spacing);
                    assert!(
                        drawing.lines.iter().all(|&(_, from, to)| matches!(
                            (from, to),
                            (End::Lane(_), End::Lane(_))
                        )) && matches!(drawing.dot, End::Lane(_)),
                        "row {row} is clipped although its {needed} columns fit a {list} px list"
                    );
                }
            }
            if last.is_some_and(|last| last != needed) {
                changes += 1;
            }
            last = Some(needed);
        }
        // The columns it is sized for (and so its width) change at most twice per 32 rows:
        // a block boundary entering the rows around the viewport at the bottom and one
        // leaving at the top.
        let allowed = 2 * starts.div_ceil(32) + 2;
        assert!(
            changes <= allowed,
            "the gutter changed width {changes} times over {starts} scroll steps (at most {allowed})"
        );
    }
}

/// Lays the rows of `log` out again as the list does outside the tests, building only the
/// rows' own lines, and checks each row is stored exactly as from its full layout, is as
/// wide, and that no lane passing by was built.
fn check_pruned(log: &HistoryLog, head: Option<Oid>) {
    let mut pruned = super::LaneLayout::new(head);
    for (index, (row, full)) in log.rows().iter().zip(log.layouts()).enumerate() {
        let layout = pruned.push(&row.commit);
        assert_eq!(
            GraphRow::from(&layout),
            row.graph,
            "row {index}: the pruned layout stores another row"
        );
        assert_eq!(layout.width(), full.width(), "row {index}: width");
        assert!(
            layout
                .edges
                .iter()
                .all(|edge| edge.kind != EdgeKind::Through),
            "row {index}: a lane passing by was built"
        );
    }
    // The lanes passing by, rebuilt in every column, are exactly the full layout's.
    let passing = log.passing(0..log.len(), 0..u16::MAX);
    for (index, full) in log.layouts().iter().enumerate() {
        let expected: Vec<(u16, LaneId)> = full
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Through)
            .map(|edge| (edge.from, edge.lane))
            .collect();
        assert_eq!(
            passing.row(index),
            expected.as_slice(),
            "row {index}: the lanes passing by are rebuilt wrong"
        );
    }
}

/// Lays out `scope` of `repo` and checks it against git and the invariants, with pages of
/// several sizes, resumed and re-walked; returns the layout of the first paging.
fn verify(repo: &TestRepo, scope: &LogScope) -> HistoryLog {
    let repository = open(repo);
    let head = Some(repo.rev_parse("HEAD").parse().unwrap());
    let head_leftmost = head_in_walk(scope);
    let expected = git_order(repo, scope);
    let pagings = [
        Paging::Resumed(500),
        Paging::Resumed(1),
        Paging::Resumed(37),
        Paging::Rewalked(211),
    ];
    let mut reference: Option<HistoryLog> = None;
    for paging in pagings {
        let log = layout(&repository, scope, head, paging);
        let order: Vec<(Oid, Vec<Oid>)> = log
            .rows()
            .iter()
            .map(|row| (row.commit.oid, row.commit.parents.clone()))
            .collect();
        assert_eq!(
            order.len(),
            expected.len(),
            "{scope:?} {paging:?}: row count"
        );
        if let Some(index) = order.iter().zip(&expected).position(|(a, b)| a != b) {
            panic!("{scope:?} {paging:?}: row {index} differs from git log --topo-order");
        }
        check(&log, head, head_leftmost);
        check_pruned(&log, head.filter(|_| head_leftmost));
        match &reference {
            None => reference = Some(log),
            Some(first) => {
                for (index, (a, b)) in first.rows().iter().zip(log.rows()).enumerate() {
                    assert_eq!(
                        a.graph, b.graph,
                        "{scope:?} {paging:?}: row {index} is drawn differently"
                    );
                    assert_eq!(
                        first.lane_color(a.graph.lane),
                        log.lane_color(b.graph.lane),
                        "{scope:?} {paging:?}: row {index} has another colour"
                    );
                }
            }
        }
    }
    reference.unwrap()
}

#[test]
fn busy_team_histories_match_git_and_draw_every_parent_line() {
    for seed in 1..=4 {
        let (repo, _head) = team(seed, 900, 24, 300);
        for scope in [LogScope::All, LogScope::LocalBranches, LogScope::Head] {
            verify(&repo, &scope);
        }
        // One other branch, as the scope menu shows it: no column is kept for HEAD.
        let other = repo.git(&[
            "for-each-ref",
            "--count=1",
            "--format=%(objectname)",
            "refs/heads/feature-*",
        ]);
        let tip = other.trim().parse().unwrap();
        verify(&repo, &LogScope::Tips(vec![tip]));
    }
}

/// "All branches" without the remote-only branches, as the list walks it in a repository
/// with too many of them: the tips [`AllBranches`] picks from the repository's refs.
fn all_branches(repository: &Repository) -> AllBranches {
    let head = repository.head().unwrap().oid();
    AllBranches::read(
        head,
        &repository.branches().unwrap(),
        &repository.tags().unwrap(),
    )
}

#[test]
fn all_branches_leave_out_only_the_remote_only_ones() {
    for seed in [2, 3] {
        let (repo, _head) = team(seed, 600, 24, 50);
        // One remote-only branch gets a local branch of the same name, another becomes the
        // upstream of a differently named local branch: both are kept.
        let remote_only: Vec<String> = repo
            .git(&[
                "for-each-ref",
                "--format=%(refname:short)",
                "refs/remotes/origin/feature-*",
            ])
            .lines()
            .map(str::to_owned)
            .collect();
        assert!(remote_only.len() >= 4, "{remote_only:?}");
        let same_name = remote_only[0].trim_start_matches("origin/").to_owned();
        repo.git(&["branch", &same_name, &remote_only[0]]);
        repo.git(&[
            "config",
            "remote.origin.url",
            "https://example.invalid/team.git",
        ]);
        repo.git(&[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ]);
        repo.git(&["branch", "--track", "tracking-it", &remote_only[1]]);
        let repository = open(&repo);
        let all = all_branches(&repository);
        assert_eq!(all.remote_only, remote_only.len() - 2);
        let tip = |name: &str| -> Oid { repo.rev_parse(name).parse().unwrap() };
        assert_eq!(all.tips.first(), Some(&tip("HEAD")), "HEAD comes first");
        for kept in [
            "main",
            "origin/main",
            "v1",
            "tracking-it",
            &remote_only[0],
            &remote_only[1],
        ] {
            assert!(all.tips.contains(&tip(kept)), "{kept} is left out");
        }
        for left_out in &remote_only[2..] {
            let oid = tip(left_out);
            let elsewhere = repo
                .git(&[
                    "for-each-ref",
                    "--points-at",
                    &oid.to_string(),
                    "--format=%(refname)",
                ])
                .lines()
                .any(|name| !name.starts_with("refs/remotes/origin/feature-"));
            assert!(
                elsewhere || !all.tips.contains(&oid),
                "{left_out} is walked"
            );
        }
        let mut unique = all.tips.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), all.tips.len(), "a tip is listed twice");
        verify(&repo, &LogScope::Tips(all.tips));
    }
}

#[test]
fn twenty_branches_open_at_once_keep_their_lanes_apart() {
    let (repo, _head) = team(7, 400, 40, 10);
    let log = verify(&repo, &LogScope::All);
    assert!(
        log.graph_width() >= 20,
        "the fixture keeps at least 20 lanes open: {}",
        log.graph_width()
    );
}

/// `count` feature branches forked from consecutive commits of main and merged into main
/// one after another, their branches kept: how work done in parallel lands. Every
/// branch's line runs from its merge down to its own fork point, so `count` lines run side
/// by side through the merges.
fn parallel_features(count: usize) -> TestRepo {
    let mut s = Stream::new();
    let mut main = s.commit("root", &[], None);
    for _ in 0..3 {
        main = s.commit("main", &[main], None);
    }
    let mut forks = Vec::new();
    for _ in 0..count {
        main = s.commit("main", &[main], None);
        forks.push(main);
    }
    let tips: Vec<usize> = forks
        .iter()
        .map(|&fork| {
            let first = s.commit("work", &[fork], None);
            s.commit("work", &[first], None)
        })
        .collect();
    for (index, &tip) in tips.iter().enumerate() {
        main = s.commit("merge", &[main, tip], None);
        s.set_ref(&format!("refs/heads/feature-{:02}", index + 1), tip);
    }
    s.set_ref("refs/heads/main", main);
    s.import("main", true)
}

#[test]
fn twenty_five_features_merged_into_main_draw_every_lane() {
    let repo = parallel_features(25);
    for scope in [LogScope::Head, LogScope::All] {
        // `verify` draws every row at every list width, scrolled to several places, and
        // fails on any line that reaches the shown lanes but is not drawn.
        let log = verify(&repo, &scope);
        let width = log.graph_width();
        assert!(
            width >= 26,
            "{scope:?}: 25 branch lines and main's: {width}"
        );
        // The widest list shows every lane at once, closer together.
        let wide = GraphSpacing::fit(width, px(WIDEST_LIST), 0);
        assert!(!wide.scrolls(), "{wide:?}");
        assert_eq!(wide.shown(), 0..width);
        assert!(wide.pitch() < metrics::GRAPH_LANE_PITCH);
        // The default list scrolls the graph sideways; scrolling reaches every lane, and
        // every commit's lane can be brought into view.
        let list = px(DEFAULT_LIST);
        let start = GraphSpacing::fit(width, list, 0);
        assert!(start.scrolls(), "{start:?}");
        assert!(
            start.shown().len() >= 16,
            "most lanes fit at once: {start:?}"
        );
        let mut seen = BTreeSet::new();
        for first in 0..=start.last_first() {
            seen.extend(GraphSpacing::fit(width, list, first).shown());
        }
        assert_eq!(seen, (0..width).collect(), "a lane is never shown");
        for (index, row) in log.rows().iter().enumerate() {
            let column = row.graph.column;
            let revealed = GraphSpacing::fit(width, list, start.reveal(column));
            assert!(revealed.shows(column), "row {index}: {revealed:?}");
        }
    }
}

#[test]
fn a_long_linear_tail_stays_in_one_column() {
    let (repo, _head) = team(8, 60, 6, 4_000);
    let log = verify(&repo, &LogScope::All);
    let tail = log.rows().iter().rev().take_while(|row| {
        row.commit.summary.starts_with(b"tail") || row.commit.summary.starts_with(b"root")
    });
    let mut count = 0;
    for row in tail {
        count += 1;
        assert_eq!(row.graph.column, 0);
        assert!(
            row.graph
                .edges
                .iter()
                .all(|edge| edge.from == 0 && edge.to == 0)
        );
    }
    assert!(count > 3_000, "{count}");
}

/// The smallest history that once drew `HEAD` right of another branch: `topic` was committed
/// after `main`, so the walk shows it first.
#[test]
fn head_keeps_column_zero_when_another_branch_is_newer() {
    let mut s = Stream::new();
    let base = s.commit("base", &[], None);
    let fork = s.commit("fork", &[base], None);
    let main = s.commit("main", &[fork], None);
    let topic = s.commit("topic", &[fork], None);
    s.set_ref("refs/heads/main", main);
    s.set_ref("refs/heads/topic", topic);
    let repo = s.import("main", false);
    let log = verify(&repo, &LogScope::All);
    let columns: Vec<u16> = log.rows().iter().map(|row| row.graph.column).collect();
    // topic, main (HEAD), fork, base: topic waits right of the column kept for HEAD.
    assert_eq!(columns, [1, 0, 0, 0]);
}

/// The smallest history that once moved `HEAD`'s line right: `topic` is newer than main,
/// so it is shown first and waits for their fork in column 1; main's line, in the column
/// kept for HEAD, then joined it there and the fork was drawn in column 1.
#[test]
fn a_first_parent_line_never_moves_right() {
    let mut s = Stream::new();
    let base = s.commit("base", &[], None);
    let main = s.commit("main", &[base], None);
    let topic = s.commit("topic", &[base], None);
    s.set_ref("refs/heads/main", main);
    s.set_ref("refs/heads/topic", topic);
    let repo = s.import("main", false);
    let log = verify(&repo, &LogScope::All);
    let columns: Vec<u16> = log.rows().iter().map(|row| row.graph.column).collect();
    // topic, main (HEAD), base: topic's line bends into main's at base.
    assert_eq!(columns, [1, 0, 0]);
}

/// The whole history of a large real repository (`LYCORIS_GRAPH_REPO`, for example a blobless
/// clone of git itself, which has a hundred lanes open at once): checked against git and
/// the invariants like the fixtures, with the time the walk and the layout take printed for
/// the record. Unit tests build without optimisations, so the times are an upper bound; the
/// speed budget is measured by `cargo xtask bench`.
#[test]
#[ignore = "needs LYCORIS_GRAPH_REPO pointing at a large repository"]
#[expect(
    clippy::disallowed_methods,
    reason = "the repository to measure is the caller's choice"
)]
fn a_large_real_history_matches_git_and_reports_its_timings() {
    use std::time::Instant;

    let path = std::env::var_os("LYCORIS_GRAPH_REPO").expect("LYCORIS_GRAPH_REPO");
    let repository =
        Repository::discover_with(std::path::Path::new(&path), RepositoryOptions::default())
            .unwrap();
    let head = repository.head().unwrap().oid();
    let interrupt = Interrupt::new();
    for scope in [LogScope::Head, LogScope::All] {
        let started = Instant::now();
        let mut walk = repository.log_walk(&scope).unwrap();
        let setup_ms = started.elapsed().as_secs_f64() * 1e3;
        let mut log = HistoryLog::new(LogContext {
            head,
            upstream: None,
            head_in_walk: true,
        });
        let first = walk.next_page(1_000, &interrupt).unwrap();
        let walked_ms = started.elapsed().as_secs_f64() * 1e3;
        log.append(&first);
        let first_ms = started.elapsed().as_secs_f64() * 1e3;
        let (mut walk_ms, mut layout_ms, mut slowest_page_ms) = (0f64, 0f64, 0f64);
        let mut more = first.has_more;
        while more {
            let page_started = Instant::now();
            let page = walk.next_page(500, &interrupt).unwrap();
            let walked = page_started.elapsed().as_secs_f64() * 1e3;
            log.append(&page);
            let both = page_started.elapsed().as_secs_f64() * 1e3;
            walk_ms += walked;
            layout_ms += both - walked;
            slowest_page_ms = slowest_page_ms.max(both);
            more = page.has_more;
        }
        let edges: usize = log.layouts().iter().map(|row| row.edges.len()).sum();
        let stored: usize = log.rows().iter().map(|row| row.graph.edges.len()).sum();
        println!(
            "{scope:?}: {} commits; first 1,000: {first_ms:.1} ms ({setup_ms:.1} ms starting the walk, {walked_ms:.1} ms walk, {:.1} ms layout); later pages of 500: slowest {slowest_page_ms:.1} ms, in all {walk_ms:.0} ms walk + {layout_ms:.0} ms layout; {} columns at most, {edges} edges laid out, {stored} stored ({:.1} MB)",
            log.len(),
            first_ms - walked_ms,
            log.graph_width(),
            f64::from(u32::try_from(stored * size_of::<Edge>()).unwrap()) / 1e6,
        );
        let mut args = vec![
            "log".to_owned(),
            "--topo-order".to_owned(),
            "--format=%H".to_owned(),
        ];
        args.extend(revisions(&scope));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let expected: Vec<Oid> = lycoris_testkit::git_in(std::path::Path::new(&path), &args)
            .lines()
            .map(|line| line.parse().unwrap())
            .collect();
        let order: Vec<Oid> = log.rows().iter().map(|row| row.commit.oid).collect();
        assert!(
            order == expected,
            "{scope:?}: the rows differ from git log --topo-order"
        );
        check(&log, head, true);
    }
}

/// How wide the graph of `log` is, for the record: the most columns any row uses, in the
/// first 1,000 rows and in all, and the columns a 28-row viewport needs (median, 90th
/// percentile, most) over the first 5,000 rows.
fn lane_stats(log: &HistoryLog) -> String {
    const VIEWPORT: usize = 28;
    let widths: Vec<u16> = log.layouts().iter().map(super::RowLayout::width).collect();
    let most = widths.iter().copied().max().unwrap_or(0);
    let first_page = widths.iter().take(1_000).copied().max().unwrap_or(0);
    let head: &[u16] = &widths[..widths.len().min(5_000)];
    let mut windows: Vec<u16> = head
        .windows(VIEWPORT.min(head.len()).max(1))
        .map(|window| window.iter().copied().max().unwrap_or(0))
        .collect();
    windows.sort_unstable();
    let at = |percent: usize| {
        windows
            .get((windows.len().saturating_sub(1)) * percent / 100)
            .copied()
            .unwrap_or(0)
    };
    let clipped = |cap: u16| {
        let lanes = cap - 1;
        head.iter()
            .zip(log.layouts())
            .filter(|(width, layout)| **width > cap && layout.column >= lanes)
            .count()
    };
    format!(
        "{} rows, columns: {most} at most ({first_page} in the first 1,000); a {VIEWPORT}-row viewport needs {} (median) / {} (p90) / {} (most) over the first 5,000, where {} / {} dots sit on a clipped lane with 9 / 12 lanes",
        log.len(),
        at(50),
        at(90),
        at(100),
        clipped(9),
        clipped(12),
    )
}

/// Lane counts and first-page times of a large real repository, scope by scope
/// (`LYCORIS_GRAPH_REPO`; made for a team repository with thousands of remote-tracking
/// branches). Read-only: it opens the repository and runs `git log`, nothing else.
#[test]
#[ignore = "needs LYCORIS_GRAPH_REPO pointing at a large repository"]
#[expect(
    clippy::disallowed_methods,
    reason = "the repository to measure is the caller's choice"
)]
fn a_large_real_history_reports_lane_counts_per_scope() {
    use std::time::Instant;

    let path = std::env::var_os("LYCORIS_GRAPH_REPO").expect("LYCORIS_GRAPH_REPO");
    let repository =
        Repository::discover_with(std::path::Path::new(&path), RepositoryOptions::default())
            .unwrap();
    let head = repository.head().unwrap().oid();
    let interrupt = Interrupt::new();
    let all = all_branches(&repository);
    println!(
        "{} remote-only branches left out of All branches by default ({} tips walked)",
        all.remote_only,
        all.tips.len()
    );
    let scopes = [
        ("Current branch", LogScope::Head),
        ("Local branches", LogScope::LocalBranches),
        ("All branches", LogScope::Tips(all.tips)),
        ("All branches + remote-only", LogScope::All),
    ];
    for (name, scope) in scopes {
        let started = Instant::now();
        let mut walk = repository.log_walk(&scope).unwrap();
        let mut log = HistoryLog::new(LogContext {
            head,
            upstream: None,
            head_in_walk: true,
        });
        let first = walk.next_page(1_000, &interrupt).unwrap();
        log.append(&first);
        let first_ms = started.elapsed().as_secs_f64() * 1e3;
        let mut more = first.has_more;
        while more {
            let page = walk.next_page(5_000, &interrupt).unwrap();
            log.append(&page);
            more = page.has_more;
        }
        println!(
            "{name}: first 1,000 walked and laid out in {first_ms:.1} ms; {}",
            lane_stats(&log)
        );
        check(&log, head, true);
    }
}
