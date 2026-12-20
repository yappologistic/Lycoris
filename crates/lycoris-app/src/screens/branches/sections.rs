//! The branch list both the switcher and the Branches screen show: rows grouped into
//! sections, filtered by the search field, with the "Create branch" row the
//! field doubles as.
//!
//! Sections, top to bottom:
//!
//! - **Current**: the checked-out branch.
//! - **Pinned**: the branches the user pinned for this repository, local or remote,
//!   in the order they were pinned (a pin whose branch is gone matches nothing). A pinned
//!   branch shows here only, never again in the sections below.
//! - **Recent**: up to five other local branches, most recently checked out first, as
//!   the `HEAD` reflog tells ([`load_recent`]; only while not filtering).
//! - **Local**: the remaining local branches by name, or newest commit first when the
//!   repository sorts by date (`BranchSort`, per repository).
//! - **Remote**, one section per remote: remote-tracking branches that no local branch tracks
//!   or shares a name with, in the same order. Collapsed until opened, or while filtering.
//! - **Tags** (the Branches screen only; the switcher has a Tags tab): collapsed until
//!   opened, or while filtering.
//!
//! Hidden namespaces never reach this module: the engine leaves them out of the
//! snapshot's branches and tags.
//!
//! # Cost
//!
//! The list is rebuilt on every keystroke of the filter, on the UI thread, over refs that can
//! number thousands (T3 Code: 6,194 remote branches, 1,122 tags). So the work that depends
//! only on the refs is done once per snapshot in a [`ListIndex`]: names written out, local
//! branches and each remote's branches sorted by name, the branches a local one covers left
//! out, tags sorted newest version first. A keystroke then prepares its query once and scores
//! each name, sorts only the matches, and builds rows only for open sections (a collapsed
//! section is a header with a count).

use std::cell::OnceCell;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;

use bstr::{BString, ByteSlice as _};
use gpui::{App, AppContext as _, Entity, SharedString, Task};
use lycoris_git::{Branch, BranchKind, Remote, Tag};
use lycoris_state::{BranchSort, RepositoryModel};

use crate::fuzzy;

/// How many branches "Recent" lists.
pub(crate) const RECENT_LIMIT: usize = 5;

/// A group of rows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Section {
    /// The checked-out branch.
    Current,
    /// Branches the user pinned.
    Pinned,
    /// Local branches most recently checked out.
    Recent,
    /// The other local branches.
    Local,
    /// Remote-only branches of one remote.
    Remote(SharedString),
    /// Tags (Branches screen).
    Tags,
}

impl Section {
    /// The header text.
    pub(crate) fn title(&self) -> SharedString {
        match self {
            Self::Current => "Current".into(),
            Self::Pinned => "Pinned".into(),
            Self::Recent => "Recent".into(),
            Self::Local => "Local".into(),
            Self::Remote(remote) => remote.clone(),
            Self::Tags => "Tags".into(),
        }
    }

    /// Whether the section starts collapsed and can be opened and closed.
    pub(crate) fn is_collapsible(&self) -> bool {
        matches!(self, Self::Remote(_) | Self::Tags)
    }
}

/// One row of a branch list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Row {
    /// A section header with the number of rows the section holds.
    Header {
        /// The section.
        section: Section,
        /// Its rows, also while collapsed.
        count: usize,
        /// Whether its rows are hidden.
        collapsed: bool,
    },
    /// A local or remote-tracking branch.
    Branch(Branch),
    /// A tag.
    Tag(Tag),
    /// Create a branch named after the filter, from the current branch.
    Create {
        /// The name the branch will get (the filter, sanitised).
        name: String,
    },
}

impl Row {
    /// Whether the row can be selected (headers cannot).
    pub(crate) fn is_selectable(&self) -> bool {
        !matches!(self, Row::Header { .. })
    }
}

/// The section row `index` of `rows` belongs to: the nearest header above it.
pub(crate) fn section_of(rows: &[Row], index: usize) -> Option<&Section> {
    rows.iter()
        .take(index.saturating_add(1))
        .rev()
        .find_map(|row| match row {
            Row::Header { section, .. } => Some(section),
            _ => None,
        })
}

/// What the list is built from.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ListInput<'a> {
    /// The snapshot's refs, sorted once ([`ListIndex`]).
    pub(crate) index: &'a ListIndex,
    /// Whether the list has a Tags section.
    pub(crate) with_tags: bool,
    /// Local branches most recently checked out, newest first ([`load_recent`]).
    pub(crate) recent: &'a [BString],
    /// The filter text.
    pub(crate) query: &'a str,
    /// Collapsible sections the user opened.
    pub(crate) expanded: &'a HashSet<Section>,
    /// The pinned branches, by full ref name, oldest pin first (`Workspace::branch_pins`).
    pub(crate) pinned: &'a [String],
    /// How the local and remote sections are ordered.
    pub(crate) sort: BranchSort,
}

/// One ref in a [`ListIndex`]: where it is in the snapshot's list and its name written out.
#[derive(Clone, Debug)]
struct Named {
    index: usize,
    name: SharedString,
}

/// Each remote's name with its remote-only branches, in the order of the remotes.
type RemoteSections = Vec<(String, Vec<Named>)>;

/// The refs of one snapshot, prepared for [`rows`] (see the module's "Cost"): built once per
/// snapshot, kept by the view while the snapshot's ref lists are the same (`Arc` identity).
#[derive(Debug)]
pub(crate) struct ListIndex {
    branches: Arc<Vec<Branch>>,
    tags: Arc<Vec<Tag>>,
    remotes: Arc<Vec<Remote>>,
    /// The checked-out local branch.
    current: Option<Named>,
    /// The other local branches, by name.
    locals: Vec<Named>,
    /// Each remote's remote-only branches (no local branch tracks them or has their name),
    /// by name, in the order of the remotes.
    remote_sections: RemoteSections,
    /// Date-sorted `(locals, remote_sections)`, computed lazily on first [`BranchSort::Date`]
    /// use so the default name-sorted open pays zero date-sort or clone cost.
    by_date: OnceCell<(Vec<Named>, RemoteSections)>,
    /// Every tag, newest version first, with its name in lower case for the Tags tab.
    tags_sorted: Vec<(Named, String)>,
}

impl ListIndex {
    /// Prepares the refs of a snapshot.
    pub(crate) fn new(
        branches: Arc<Vec<Branch>>,
        remotes: Arc<Vec<Remote>>,
        tags: Arc<Vec<Tag>>,
    ) -> Self {
        let named = |index: usize, name: &[u8]| Named {
            index,
            name: SharedString::from(name.to_str_lossy().into_owned()),
        };
        let mut current = None;
        let mut locals = Vec::new();
        for (index, branch) in branches.iter().enumerate() {
            if branch.kind != BranchKind::Local {
                continue;
            }
            if branch.is_head && current.is_none() {
                current = Some(named(index, &branch.name));
            } else {
                locals.push(named(index, &branch.name));
            }
        }
        locals.sort_by(|a, b| a.name.cmp(&b.name));
        let local_names = LocalNames::of(&branches);
        let remote_sections: RemoteSections = remote_names(&branches, &remotes)
            .into_iter()
            .map(|remote| {
                let prefix = format!("{remote}/");
                let mut section: Vec<Named> = branches
                    .iter()
                    .enumerate()
                    .filter(|(_, branch)| branch.kind == BranchKind::Remote)
                    .filter(|(_, branch)| branch.name.starts_with(prefix.as_bytes()))
                    .filter(|(_, branch)| !local_names.covers(branch, &prefix))
                    .map(|(index, branch)| named(index, &branch.name))
                    .collect();
                section.sort_by(|a, b| a.name.cmp(&b.name));
                (remote, section)
            })
            .collect();
        let mut tags_sorted: Vec<(Named, String)> = tags
            .iter()
            .enumerate()
            .map(|(index, tag)| {
                let named = named(index, &tag.name);
                let lower = named.name.to_lowercase();
                (named, lower)
            })
            .collect();
        tags_sorted.sort_by(|(a, _), (b, _)| natural_cmp(&b.name, &a.name));
        Self {
            branches,
            tags,
            remotes,
            current,
            locals,
            remote_sections,
            by_date: OnceCell::new(),
            tags_sorted,
        }
    }

    /// Date-sorted `(locals, remote_sections)`, newest commit first (ties keep name order).
    fn by_date(&self) -> &(Vec<Named>, RemoteSections) {
        self.by_date.get_or_init(|| {
            // The sorts are stable over lists sorted by name, so equal times stay by name.
            let sort_by_date = |named: &[Named]| {
                let mut sorted = named.to_vec();
                sorted.sort_by_key(|named| {
                    std::cmp::Reverse(
                        self.branches
                            .get(named.index)
                            .map_or(i64::MIN, |branch| branch.last_commit_time),
                    )
                });
                sorted
            };
            let locals_by_date = sort_by_date(&self.locals);
            let remote_sections_by_date = self
                .remote_sections
                .iter()
                .map(|(remote, named)| (remote.clone(), sort_by_date(named)))
                .collect();
            (locals_by_date, remote_sections_by_date)
        })
    }

    /// Whether the index was built from exactly these ref lists.
    pub(crate) fn is_for(
        &self,
        branches: &Arc<Vec<Branch>>,
        remotes: &Arc<Vec<Remote>>,
        tags: &Arc<Vec<Tag>>,
    ) -> bool {
        Arc::ptr_eq(&self.branches, branches)
            && Arc::ptr_eq(&self.remotes, remotes)
            && Arc::ptr_eq(&self.tags, tags)
    }

    /// The tags newest version first whose name contains `needle` (lower case; every tag
    /// when it is empty): the switcher's Tags tab.
    pub(crate) fn tags_containing(&self, needle: &str) -> Vec<Tag> {
        self.tags_sorted
            .iter()
            .filter(|(_, lower)| needle.is_empty() || lower.contains(needle))
            .filter_map(|(named, _)| self.tags.get(named.index).cloned())
            .collect()
    }

    /// How many local branches there are.
    pub(crate) fn local_count(&self) -> usize {
        usize::from(self.current.is_some()) + self.locals.len()
    }

    /// How many remote branches the list has rows for: those no local branch tracks or
    /// shares a name with, over every remote.
    pub(crate) fn remote_only_count(&self) -> usize {
        self.remote_sections
            .iter()
            .map(|(_, branches)| branches.len())
            .sum()
    }

    fn branch(&self, named: &Named) -> Option<&Branch> {
        self.branches.get(named.index)
    }
}

/// The rows for `input`: the sections in order, with the "Create branch" row.
pub(crate) fn rows(input: &ListInput<'_>) -> Vec<Row> {
    let query = input.query.trim();
    let pattern = fuzzy::Pattern::new(query);
    let index = input.index;
    let mut out = Vec::new();
    let filtering = !query.is_empty();

    if let Some(current) = index
        .current
        .as_ref()
        .filter(|current| pattern.score(&current.name).is_some())
        .and_then(|current| index.branch(current))
    {
        push_section(&mut out, Section::Current, 1, false, || {
            vec![Row::Branch(current.clone())]
        });
    }

    // Pinned branches, in pin order; matches only while filtering.
    let full_name = |named: &Named| {
        index
            .branch(named)
            .map(|branch| branch.full_name.as_slice())
    };
    let is_pinned = |named: &Named| {
        full_name(named).is_some_and(|full| input.pinned.iter().any(|pin| pin.as_bytes() == full))
    };
    let pinned: Vec<&Named> = input
        .pinned
        .iter()
        .filter_map(|pin| {
            index
                .locals
                .iter()
                .chain(index.remote_sections.iter().flat_map(|(_, named)| named))
                .find(|named| full_name(named) == Some(pin.as_bytes()))
        })
        .filter(|named| pattern.score(&named.name).is_some())
        .collect();
    push_section(&mut out, Section::Pinned, pinned.len(), false, || {
        branch_rows(index, pinned.iter().copied())
    });

    let mut recent_names: Vec<&str> = Vec::new();
    if !filtering {
        let recent: Vec<&Named> = input
            .recent
            .iter()
            .filter_map(|name| index.locals.iter().find(|local| *local.name == *name))
            .filter(|named| !is_pinned(named))
            .take(RECENT_LIMIT)
            .collect();
        recent_names = recent.iter().map(|named| named.name.as_ref()).collect();
        push_section(&mut out, Section::Recent, recent.len(), false, || {
            branch_rows(index, recent.iter().copied())
        });
    }
    let (locals, remote_sections) = match input.sort {
        BranchSort::Name => (&index.locals, &index.remote_sections),
        BranchSort::Date => {
            let (locals, remotes) = index.by_date();
            (locals, remotes)
        }
    };
    let locals: Vec<&Named> = ranked(
        &pattern,
        locals
            .iter()
            .filter(|local| !recent_names.contains(&local.name.as_ref()) && !is_pinned(local)),
    );
    push_section(&mut out, Section::Local, locals.len(), false, || {
        branch_rows(index, locals.iter().copied())
    });

    for (remote, branches) in remote_sections {
        let section = Section::Remote(remote.clone().into());
        let collapsed = !filtering && !input.expanded.contains(&section);
        let pinned_here = branches.iter().filter(|named| is_pinned(named)).count();
        if collapsed {
            // Sorted already: a closed section needs only its count.
            push_section(
                &mut out,
                section,
                branches.len() - pinned_here,
                true,
                Vec::new,
            );
        } else {
            let matching = ranked(&pattern, branches.iter().filter(|named| !is_pinned(named)));
            push_section(&mut out, section, matching.len(), false, || {
                branch_rows(index, matching.iter().copied())
            });
        }
    }

    if input.with_tags {
        let collapsed = !filtering && !input.expanded.contains(&Section::Tags);
        let tags = index.tags_sorted.iter().map(|(named, _)| named);
        if collapsed {
            push_section(
                &mut out,
                Section::Tags,
                index.tags_sorted.len(),
                true,
                Vec::new,
            );
        } else {
            let matching = ranked(&pattern, tags);
            push_section(&mut out, Section::Tags, matching.len(), false, || {
                matching
                    .iter()
                    .filter_map(|named| index.tags.get(named.index).cloned().map(Row::Tag))
                    .collect()
            });
        }
    }
    // While filtering every section is open, so the create row lands first when nothing
    // matches and after the matches otherwise.
    if let Some(name) = create_name(query, index) {
        out.push(Row::Create { name });
    }
    out
}

/// The branch rows for `named`, in order.
fn branch_rows<'a>(index: &ListIndex, named: impl Iterator<Item = &'a Named>) -> Vec<Row> {
    named
        .filter_map(|named| index.branch(named).cloned().map(Row::Branch))
        .collect()
}

/// The local branches `model`'s repository checked out most recently, newest first, read
/// from the `HEAD` reflog on the background executor. Empty when the reflog cannot be read.
pub(crate) fn load_recent(model: &Entity<RepositoryModel>, cx: &App) -> Task<Vec<BString>> {
    let Some(repository) = model.read(cx).repository().cloned() else {
        return Task::ready(Vec::new());
    };
    cx.background_spawn(async move {
        repository
            .recent_branches(RECENT_LIMIT)
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "reading the recent branches failed");
                Vec::new()
            })
    })
}

/// Appends a header with `count` rows and, unless collapsed, the rows `make` builds. Empty
/// sections are left out.
fn push_section(
    out: &mut Vec<Row>,
    section: Section,
    count: usize,
    collapsed: bool,
    make: impl FnOnce() -> Vec<Row>,
) {
    if count == 0 {
        return;
    }
    out.push(Row::Header {
        section,
        count,
        collapsed,
    });
    if !collapsed {
        out.extend(make());
    }
}

/// The remotes with remote-tracking branches, in the order of `remotes` (then any others
/// by name).
fn remote_names(branches: &[Branch], remotes: &[Remote]) -> Vec<String> {
    let mut names: Vec<String> = remotes
        .iter()
        .map(|remote| remote.name.to_str_lossy().into_owned())
        .collect();
    let mut prefixes: Vec<String> = names.iter().map(|name| format!("{name}/")).collect();
    for branch in branches {
        if branch.kind != BranchKind::Remote {
            continue;
        }
        let known = prefixes
            .iter()
            .any(|prefix| branch.name.starts_with(prefix.as_bytes()));
        if !known && let Some((remote, _)) = branch.name.to_str_lossy().split_once('/') {
            prefixes.push(format!("{remote}/"));
            names.push(remote.to_owned());
        }
    }
    names
}

/// The local branches' names and upstreams, looked up once per list instead of once per
/// remote branch.
struct LocalNames<'a> {
    names: HashSet<&'a [u8]>,
    upstreams: HashSet<&'a [u8]>,
}

impl<'a> LocalNames<'a> {
    fn of(branches: &'a [Branch]) -> Self {
        let locals = branches
            .iter()
            .filter(|branch| branch.kind == BranchKind::Local);
        LocalNames {
            names: locals.clone().map(|local| local.name.as_slice()).collect(),
            upstreams: locals
                .filter_map(|local| local.upstream.as_ref())
                .map(|upstream| upstream.full_name.as_slice())
                .collect(),
        }
    }

    /// Whether a local branch tracks `remote_branch` or has its name (without `prefix`), so
    /// the remote branch needs no row of its own.
    fn covers(&self, remote_branch: &Branch, prefix: &str) -> bool {
        let short = remote_branch
            .name
            .strip_prefix(prefix.as_bytes())
            .unwrap_or_default();
        self.names.contains(short) || self.upstreams.contains(remote_branch.full_name.as_slice())
    }
}

/// The refs of `named` (sorted by name) that match `pattern`: all of them, in order, for an
/// empty query; otherwise best match first, ties by name (the sort is stable).
fn ranked<'a>(pattern: &fuzzy::Pattern, named: impl Iterator<Item = &'a Named>) -> Vec<&'a Named> {
    if pattern.is_empty() {
        return named.collect();
    }
    let mut scored: Vec<(u32, &Named)> = named
        .filter_map(|named| Some((pattern.score(&named.name)?, named)))
        .collect();
    scored.sort_by(|(a, _), (b, _)| b.cmp(a));
    scored.into_iter().map(|(_, named)| named).collect()
}

/// Compares `a` and `b` with runs of ASCII digits compared by value.
pub(crate) fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.split_first(), b.split_first()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some((x, _)), Some((y, _))) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (a_digits, a_rest) = split_digits(a);
                let (b_digits, b_rest) = split_digits(b);
                let order = compare_numbers(a_digits, b_digits);
                if order != Ordering::Equal {
                    return order;
                }
                (a, b) = (a_rest, b_rest);
            }
            (Some((x, a_rest)), Some((y, b_rest))) => {
                if x != y {
                    return x.cmp(y);
                }
                (a, b) = (a_rest, b_rest);
            }
        }
    }
}

/// The leading run of ASCII digits of `bytes`, and the rest.
fn split_digits(bytes: &[u8]) -> (&[u8], &[u8]) {
    let len = bytes.iter().take_while(|c| c.is_ascii_digit()).count();
    bytes.split_at_checked(len).unwrap_or((bytes, &[]))
}

/// `digits` without its leading zeros.
fn significant(digits: &[u8]) -> &[u8] {
    let zeros = digits.iter().take_while(|c| **c == b'0').count();
    digits
        .split_at_checked(zeros)
        .map_or(digits, |(_, rest)| rest)
}

/// Compares two runs of digits by value; equal values with more leading zeros sort later.
fn compare_numbers(a: &[u8], b: &[u8]) -> Ordering {
    let (a_value, b_value) = (significant(a), significant(b));
    a_value
        .len()
        .cmp(&b_value.len())
        .then_with(|| a_value.cmp(b_value))
        .then_with(|| a.len().cmp(&b.len()))
}

/// The name a "Create branch" row offers for `query`, or `None` when the query is empty or
/// a local branch already has that name.
fn create_name(query: &str, index: &ListIndex) -> Option<String> {
    let name = sanitize_branch_name(query);
    let taken = index
        .current
        .iter()
        .chain(&index.locals)
        .any(|local| local.name == name);
    if name.is_empty() || taken {
        return None;
    }
    Some(name)
}

/// `input` turned into a name git accepts for a branch, as the create field shows it live
/// ("Will be created as feat/foo-bar"): whitespace runs become `-`, characters git refuses in
/// ref names are dropped, and the shapes `git check-ref-format` rejects (`..`, `@{`, a
/// leading `-` or `.`, a component starting with `.` or ending in `.lock`, a trailing `/` or
/// `.`, empty components) are repaired. The engine still validates the result before
/// creating anything.
pub(crate) fn sanitize_branch_name(input: &str) -> String {
    let mut spaced = String::with_capacity(input.len());
    let mut in_space = false;
    for c in input.trim().chars() {
        if c.is_whitespace() {
            if !in_space {
                spaced.push('-');
            }
            in_space = true;
            continue;
        }
        in_space = false;
        let refused = c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\');
        if !refused {
            spaced.push(c);
        }
    }
    while spaced.contains("..") {
        spaced = spaced.replace("..", ".");
    }
    while spaced.contains("@{") {
        spaced = spaced.replace("@{", "@");
    }
    let components: Vec<String> = spaced
        .split('/')
        .map(|component| {
            let mut component = component.trim_start_matches('.').to_owned();
            while let Some(stripped) = component.strip_suffix(".lock") {
                component = stripped.to_owned();
            }
            component
        })
        .filter(|component| !component.is_empty())
        .collect();
    let mut name = components.join("/");
    name = name.trim_start_matches('-').to_owned();
    while name.ends_with('.') {
        name.pop();
    }
    if name == "@" {
        name.clear();
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_git::{AheadBehind, Oid, Upstream, UpstreamState};

    fn oid(byte: u8) -> Oid {
        format!("{byte:02x}").repeat(20).parse().unwrap()
    }

    fn local(name: &str, time: i64) -> Branch {
        Branch {
            name: name.into(),
            full_name: format!("refs/heads/{name}").into(),
            kind: BranchKind::Local,
            oid: oid(1),
            is_head: false,
            upstream: None,
            last_commit_time: time,
        }
    }

    fn remote(name: &str) -> Branch {
        Branch {
            name: name.into(),
            full_name: format!("refs/remotes/{name}").into(),
            kind: BranchKind::Remote,
            oid: oid(2),
            is_head: false,
            upstream: None,
            last_commit_time: 0,
        }
    }

    fn tracking(mut branch: Branch, upstream: &str) -> Branch {
        branch.upstream = Some(Upstream {
            name: upstream.into(),
            full_name: format!("refs/remotes/{upstream}").into(),
            state: UpstreamState::Tracking(AheadBehind::default()),
        });
        branch
    }

    fn origin() -> Remote {
        Remote {
            name: "origin".into(),
            fetch_url: "/tmp/origin".into(),
            push_url: "/tmp/origin".into(),
        }
    }

    /// The rows as short strings: `# Title (count)` for headers, `+ name` for create.
    fn outline(input: &ListInput<'_>) -> Vec<String> {
        rows(input)
            .into_iter()
            .map(|row| match row {
                Row::Header {
                    section,
                    count,
                    collapsed,
                } => format!(
                    "# {} ({count}){}",
                    section.title(),
                    if collapsed { " closed" } else { "" }
                ),
                Row::Branch(branch) => branch.name.to_str_lossy().into_owned(),
                Row::Tag(tag) => format!("tag {}", tag.name),
                Row::Create { name } => format!("+ {name}"),
            })
            .collect()
    }

    fn index(branches: &[Branch], remotes: &[Remote]) -> ListIndex {
        ListIndex::new(
            Arc::new(branches.to_vec()),
            Arc::new(remotes.to_vec()),
            Arc::default(),
        )
    }

    fn input<'a>(
        index: &'a ListIndex,
        query: &'a str,
        expanded: &'a HashSet<Section>,
    ) -> ListInput<'a> {
        ListInput {
            index,
            with_tags: false,
            recent: &[],
            query,
            expanded,
            pinned: &[],
            sort: BranchSort::Name,
        }
    }

    #[test]
    fn pinned_branches_lead_in_pin_order_and_leave_their_own_sections() {
        let mut main = local("main", 10);
        main.is_head = true;
        let branches = vec![
            main,
            local("alpha", 1),
            local("beta", 2),
            local("gamma", 3),
            remote("origin/review"),
            remote("origin/other"),
        ];
        let remotes = [origin()];
        let index = index(&branches, &remotes);
        let expanded = HashSet::from([Section::Remote("origin".into())]);
        let pinned = [
            "refs/remotes/origin/review".to_owned(),
            "refs/heads/gone".to_owned(),
            "refs/heads/gamma".to_owned(),
        ];
        let recent = [BString::from("gamma"), BString::from("beta")];
        let list = ListInput {
            pinned: &pinned,
            recent: &recent,
            ..input(&index, "", &expanded)
        };

        assert_eq!(
            outline(&list),
            [
                "# Current (1)",
                "main",
                "# Pinned (2)",
                "origin/review",
                "gamma",
                "# Recent (1)",
                "beta",
                "# Local (1)",
                "alpha",
                "# origin (1)",
                "origin/other",
            ],
            "a gone pin matches nothing; a pinned branch is listed once"
        );
        // Filtering keeps the matching pins on top, listed once.
        let filtered = outline(&ListInput {
            query: "gam",
            ..list
        });
        assert_eq!(filtered[..2], ["# Pinned (1)", "gamma"]);
        assert_eq!(filtered.iter().filter(|row| *row == "gamma").count(), 1);
    }

    #[test]
    fn sorting_by_date_puts_the_newest_commit_first_in_local_and_remote_sections() {
        let mut origin_new = remote("origin/new");
        origin_new.last_commit_time = 50;
        let branches = vec![
            local("old", 1),
            local("newest", 30),
            local("middle", 20),
            local("also-middle", 20),
            remote("origin/older"),
            origin_new,
        ];
        let remotes = [origin()];
        let index = index(&branches, &remotes);
        let expanded = HashSet::from([Section::Remote("origin".into())]);
        let by_date = ListInput {
            sort: BranchSort::Date,
            ..input(&index, "", &expanded)
        };

        assert_eq!(
            outline(&by_date),
            [
                "# Local (4)",
                "newest",
                "also-middle",
                "middle",
                "old",
                "# origin (2)",
                "origin/new",
                "origin/older",
            ],
            "equal times stay by name"
        );
        assert_eq!(
            outline(&input(&index, "", &expanded))[1..5],
            ["also-middle", "middle", "newest", "old"],
            "by name"
        );
    }

    #[test]
    fn sections_group_current_local_and_remote_only_branches() {
        let mut main = tracking(local("main", 10), "origin/main");
        main.is_head = true;
        let branches = vec![
            main,
            local("topic", 5),
            local("feature/x", 7),
            remote("origin/main"),
            remote("origin/topic"),
            remote("origin/review"),
        ];
        let remotes = [origin()];
        let index = index(&branches, &remotes);
        let mut expanded = HashSet::new();
        assert_eq!(
            outline(&input(&index, "", &expanded)),
            [
                "# Current (1)",
                "main",
                "# Local (2)",
                "feature/x",
                "topic",
                "# origin (1) closed",
            ],
            "origin/main is tracked and origin/topic shares a local name: only review is remote-only"
        );
        expanded.insert(Section::Remote("origin".into()));
        let rows = outline(&input(&index, "", &expanded));
        assert_eq!(rows[rows.len() - 2..], ["# origin (1)", "origin/review"]);
    }

    #[test]
    fn recent_follows_the_checkout_order_of_existing_branches() {
        let mut branches: Vec<Branch> = (0..8).map(|i| local(&format!("b{i}"), i)).collect();
        branches[0].is_head = true;
        let expanded = HashSet::new();
        // Newest checkout first; the current branch and a deleted branch are left out.
        let recent: Vec<BString> = ["b3", "gone", "b0", "b1", "b7", "b6", "b5", "b4"]
            .map(BString::from)
            .to_vec();
        let index = index(&branches, &[]);
        let mut with_recent = input(&index, "", &expanded);
        with_recent.recent = &recent;
        assert_eq!(
            outline(&with_recent),
            [
                "# Current (1)",
                "b0",
                "# Recent (5)",
                "b3",
                "b1",
                "b7",
                "b6",
                "b5",
                "# Local (2)",
                "b2",
                "b4"
            ]
        );
        assert!(
            !outline(&input(&index, "", &expanded))
                .iter()
                .any(|row| row.starts_with("# Recent")),
            "no Recent without a reflog"
        );
        with_recent.query = "b3";
        assert!(
            !outline(&with_recent)
                .iter()
                .any(|row| row.starts_with("# Recent"))
        );
    }

    #[test]
    fn filtering_opens_remote_sections_and_offers_create() {
        let branches = vec![
            local("main", 1),
            local("fetch-scheduler", 2),
            remote("origin/fetch-retry"),
        ];
        let remotes = [origin()];
        let index = index(&branches, &remotes);
        let expanded = HashSet::new();
        assert_eq!(
            outline(&input(&index, "fetch", &expanded)),
            [
                "# Local (1)",
                "fetch-scheduler",
                "# origin (1)",
                "origin/fetch-retry",
                "+ fetch"
            ]
        );
        assert_eq!(
            outline(&input(&index, "new idea", &expanded)),
            ["+ new-idea"],
            "nothing matches: the create row comes first"
        );
        assert_eq!(
            outline(&input(&index, "main", &expanded)),
            ["# Local (1)", "main"],
            "an existing name offers no create row"
        );
    }

    #[test]
    fn tags_are_listed_newest_version_first() {
        let tag = |name: &str| Tag {
            name: name.into(),
            target: oid(3),
            annotation: None,
        };
        let tags = vec![tag("v1.9"), tag("v1.10"), tag("v1.2"), tag("nightly")];
        let index = ListIndex::new(Arc::default(), Arc::default(), Arc::new(tags));
        let names = |tags: Vec<Tag>| -> Vec<String> {
            tags.into_iter().map(|tag| tag.name.to_string()).collect()
        };
        assert_eq!(
            names(index.tags_containing("")),
            ["v1.10", "v1.9", "v1.2", "nightly"]
        );
        assert_eq!(
            names(index.tags_containing("v1.")),
            ["v1.10", "v1.9", "v1.2"]
        );
        // The Branches screen's open Tags section keeps the same order, filtered or not.
        let expanded = HashSet::from([Section::Tags]);
        let mut list = input(&index, "", &expanded);
        list.with_tags = true;
        assert_eq!(
            outline(&list),
            [
                "# Tags (4)",
                "tag v1.10",
                "tag v1.9",
                "tag v1.2",
                "tag nightly"
            ]
        );
        assert_eq!(natural_cmp("a01", "a1"), Ordering::Greater);
        assert_eq!(natural_cmp("a2", "a10"), Ordering::Less);
    }

    #[test]
    fn branch_names_are_sanitised_like_git_wants() {
        for (input, want) in [
            ("feat foo bar", "feat-foo-bar"),
            ("  spaced   out  ", "spaced-out"),
            ("a..b", "a.b"),
            ("what?*~^:[x]\\", "whatx]"),
            ("-leading", "leading"),
            (".hidden/.dot", "hidden/dot"),
            ("trailing.", "trailing"),
            ("double//slash/", "double/slash"),
            ("x.lock/y.lock", "x/y"),
            ("at@{brace", "at@brace"),
            ("@", ""),
            ("", ""),
            ("feat/ünïcode", "feat/ünïcode"),
        ] {
            assert_eq!(sanitize_branch_name(input), want, "{input:?}");
        }
    }

    #[test]
    fn lazy_date_sort_defers_work_until_requested_and_breaks_ties_by_name() {
        let mut main = local("main", 10);
        main.is_head = true;
        let mut branches = vec![main];
        for (name, time) in [
            ("zeta", 100),
            ("alpha", 100),
            ("beta", 200),
            ("origin/rem-b", 50),
            ("origin/rem-a", 50),
            ("origin/rem-c", 300),
        ] {
            let mut b = if name.starts_with("origin/") {
                remote(name)
            } else {
                local(name, time)
            };
            b.last_commit_time = time;
            branches.push(b);
        }
        let index = ListIndex::new(Arc::new(branches), Arc::new(vec![origin()]), Arc::default());
        // Name sort (default) never initializes `by_date`.
        let expanded = HashSet::from([Section::Remote("origin".into())]);
        let name_rows = outline(&input(&index, "", &expanded));
        assert!(
            index.by_date.get().is_none(),
            "name sort must not eagerly build date-sorted lists"
        );
        assert_eq!(
            name_rows,
            [
                "# Current (1)",
                "main",
                "# Local (3)",
                "alpha",
                "beta",
                "zeta",
                "# origin (3)",
                "origin/rem-a",
                "origin/rem-b",
                "origin/rem-c",
            ]
        );

        // Date sort lazily builds once, newest first with tied times ordered by name.
        let mut date_input = input(&index, "", &expanded);
        date_input.sort = BranchSort::Date;
        let date_rows = outline(&date_input);
        assert!(index.by_date.get().is_some());
        assert_eq!(
            date_rows,
            [
                "# Current (1)",
                "main",
                "# Local (3)",
                "beta",
                "alpha",
                "zeta",
                "# origin (3)",
                "origin/rem-c",
                "origin/rem-a",
                "origin/rem-b",
            ]
        );
    }
}
