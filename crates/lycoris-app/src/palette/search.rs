//! Turning a query into palette rows: the scope its prefix picks, and the matching rows of
//! each source, best first.
//!
//! # Scopes
//!
//! `>` commands, `@` branches, `#` open pull requests, `:` go to line. Without a prefix the
//! command palette (Ctrl+K) searches commands and go to anything (Ctrl+P) searches
//! everything else: repositories, branches, tags, commits, files and pull requests, with a
//! pasted GitHub link or a revision (`a1b2c3d`, `HEAD~3`, `main^`) resolved to its item.
//!
//! # Threading
//!
//! [`search`] is pure apart from the git reads a revision or commit link needs, and runs on
//! the background executor over [`Sources`], a copy of what the palette lists taken on the UI
//! thread when it opens. It checks `interrupt` while it walks the index paths, so a newer
//! query stops an older one. Narrowing a query (typing one more character) searches only the
//! paths the previous query matched ([`FileMatches`]).

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bstr::ByteSlice as _;
use gpui::SharedString;
use lycoris_git::{Branch, BranchKind, Interrupt, Remote, RemoteRepo, Repository, Tag};
use lycoris_store::RepoId;

use super::item::{BranchItem, Group, Item};
use crate::fuzzy::{Pattern, Prepared};
use crate::goto::url::{self, Link};

/// Which palette opened: the default scope of a query without a prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The command palette (Ctrl+K): commands.
    Commands,
    /// Go to anything (Ctrl+P): repositories, branches, tags, commits, files, pull requests.
    GoTo,
}

/// What a query searches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Commands (`>`).
    Commands,
    /// Branches (`@`).
    Branches,
    /// Open pull requests (`#`).
    PullRequests,
    /// A line in the focused diff (`:`).
    Line,
    /// Everything go to anything lists.
    Anything,
}

/// A query split into its scope and the text after the prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Query {
    /// What it searches.
    pub(crate) scope: Scope,
    /// The text to match, trimmed, without the prefix.
    pub(crate) text: String,
}

/// Splits `raw` into a scope and text: a leading `>`, `@`, `#` or `:` picks the scope,
/// otherwise `mode` does.
pub(crate) fn parse(mode: Mode, raw: &str) -> Query {
    let trimmed = raw.trim_start();
    let (scope, text) = match trimmed.chars().next() {
        Some('>') => (Scope::Commands, &trimmed[1..]),
        Some('@') => (Scope::Branches, &trimmed[1..]),
        Some('#') => (Scope::PullRequests, &trimmed[1..]),
        Some(':') => (Scope::Line, &trimmed[1..]),
        _ => match mode {
            Mode::Commands => (Scope::Commands, trimmed),
            Mode::GoTo => (Scope::Anything, trimmed),
        },
    };
    Query {
        scope,
        text: text.trim().to_owned(),
    }
}

/// A command as the search sees it: copied from the registry on the UI thread with its
/// availability for the element focused before the palette opened.
#[derive(Clone, Debug)]
pub(crate) struct CommandEntry {
    /// Index into the registry.
    pub(crate) index: usize,
    /// The title.
    pub(crate) title: SharedString,
    /// Other words that find it.
    pub(crate) synonyms: Vec<SharedString>,
    /// Its place among the recently run commands (0 = most recent).
    pub(crate) recent: Option<usize>,
    /// Its place among the commands that lead the empty list after the recent ones: adding a
    /// repository and signing in while no repository is listed (see `sources::LEADING`).
    pub(crate) leading: Option<usize>,
    /// `None` when it can run; otherwise the reason it cannot.
    pub(crate) unavailable: Option<SharedString>,
}

impl CommandEntry {
    /// How well `pattern` matches the title or a synonym (a synonym match ranks just below an
    /// equally good title match).
    fn score(&self, pattern: &Pattern) -> Option<u32> {
        let title = pattern.score(&self.title);
        let synonym = self
            .synonyms
            .iter()
            .filter_map(|word| pattern.score(word))
            .max()
            .map(|score| score.saturating_sub(1));
        title.max(synonym)
    }
}

/// An added repository as the search sees it.
#[derive(Clone, Debug)]
pub(crate) struct RepositoryEntry {
    pub(crate) id: RepoId,
    /// The name shown: the user's alias, else the folder name (`Workspace::display_name`).
    pub(crate) name: SharedString,
    /// The folder name when `name` is an alias: typing either finds the repository.
    pub(crate) folder: Option<SharedString>,
    pub(crate) path: PathBuf,
}

/// An open pull request as the search sees it.
#[derive(Clone, Debug)]
pub(crate) struct PullEntry {
    pub(crate) number: u64,
    pub(crate) title: SharedString,
    pub(crate) url: SharedString,
    pub(crate) author: Option<SharedString>,
}

/// Everything a query is matched against, copied on the UI thread when the palette opens.
#[derive(Clone, Debug, Default)]
pub(crate) struct Sources {
    pub(crate) commands: Vec<CommandEntry>,
    pub(crate) repositories: Vec<RepositoryEntry>,
    /// The active repository's branches, remotes and tags, shared with its snapshot.
    pub(crate) refs: Refs,
    /// The followed repository's open pull requests, cached.
    pub(crate) pulls: Vec<PullEntry>,
    /// The active repository, for revisions and commit links.
    pub(crate) repository: Option<Arc<Repository>>,
    /// The active repository's GitHub remote, which pasted links must name.
    pub(crate) github: Option<RemoteRepo>,
    /// Why "go to line" cannot run (focus is not in a diff); `None` when it can.
    pub(crate) line_unavailable: Option<SharedString>,
}

/// The active repository's refs as its snapshot holds them. Opening the palette shares the
/// snapshot's lists rather than copying 6,000 branch names on the UI thread; a search makes
/// rows only for the refs it lists.
#[derive(Clone, Debug, Default)]
pub(crate) struct Refs {
    pub(crate) branches: Arc<Vec<Branch>>,
    pub(crate) remotes: Arc<Vec<Remote>>,
    pub(crate) tags: Arc<Vec<Tag>>,
}

impl Refs {
    /// The branches in listing order with their names: local ones first, the checked-out
    /// one at the top, then the remote-tracking ones, each run in the snapshot's order.
    fn branches(&self) -> impl Iterator<Item = (&Branch, Cow<'_, str>)> {
        let local = |head: bool| {
            self.branches
                .iter()
                .filter(move |branch| branch.kind == BranchKind::Local && branch.is_head == head)
        };
        let remote = self
            .branches
            .iter()
            .filter(|branch| branch.kind != BranchKind::Local);
        local(true)
            .chain(local(false))
            .chain(remote)
            .map(|branch| (branch, branch.name.to_str_lossy()))
    }

    /// The tags with their names, in the snapshot's order.
    fn tags(&self) -> impl Iterator<Item = (&Tag, Cow<'_, str>)> {
        self.tags.iter().map(|tag| (tag, tag.name.to_str_lossy()))
    }

    /// Whether a branch or tag is named `name`.
    fn has(&self, name: &str) -> bool {
        self.branch(name).is_some() || self.tag(name).is_some()
    }

    fn branch(&self, name: &str) -> Option<&Branch> {
        self.branches
            .iter()
            .find(|branch| branch.name.as_slice() == name.as_bytes())
    }

    fn tag(&self, name: &str) -> Option<&Tag> {
        self.tags
            .iter()
            .find(|tag| tag.name.as_slice() == name.as_bytes())
    }

    /// `branch`'s row.
    fn branch_item(&self, branch: &Branch) -> BranchItem {
        let name = branch.name.to_str_lossy().into_owned();
        let remote = (branch.kind == BranchKind::Remote)
            .then(|| {
                let remotes: Vec<String> = self
                    .remotes
                    .iter()
                    .map(|remote| remote.name.to_str_lossy().into_owned())
                    .collect();
                super::sources::split_remote(&name, &remotes)
            })
            .flatten();
        BranchItem {
            name: name.into(),
            kind: branch.kind,
            is_head: branch.is_head,
            remote,
        }
    }
}

/// `tag`'s row.
fn tag_item(tag: &Tag) -> Item {
    Item::Tag {
        name: tag.name.to_str_lossy().into_owned().into(),
        target: tag.target,
    }
}

/// The best `limit` of `candidates` by `pattern`, in their order for an empty pattern (which
/// takes the first `limit` without scoring the rest).
fn best_named<'a, T: 'a>(
    pattern: &Pattern,
    candidates: impl Iterator<Item = (&'a T, Cow<'a, str>)>,
    limit: usize,
) -> Vec<&'a T> {
    if pattern.is_empty() {
        return candidates.take(limit).map(|(item, _)| item).collect();
    }
    best(
        candidates.filter_map(|(item, name)| Some((pattern.score(&name)?, item))),
        limit,
    )
}

/// The index paths of the active repository, loaded once per palette and prepared for
/// quick matching.
#[derive(Debug, Default)]
pub(crate) struct FileIndex {
    paths: Vec<String>,
    prepared: Prepared,
}

impl FileIndex {
    /// Prepares `paths` for matching; run it off the UI thread for a large index.
    pub(crate) fn new(paths: Vec<String>) -> Self {
        let prepared = Prepared::new(paths.iter().map(String::as_str));
        FileIndex { paths, prepared }
    }
}

/// The paths a query matched: what narrowing that query searches.
#[derive(Clone, Debug)]
pub(crate) struct FileMatches {
    /// The pattern text, lowercased, without spaces.
    key: String,
    /// Indices into the [`FileIndex`] that matched.
    indices: Arc<Vec<u32>>,
}

/// The rows for a query, in display order, and the file matches to narrow from next time.
#[derive(Debug, Default)]
pub(crate) struct Results {
    pub(crate) rows: Vec<(Group, Item)>,
    pub(crate) files: Option<FileMatches>,
}

/// Rows per group when go to anything mixes groups.
const MIXED_LIMIT: usize = 6;
/// File rows when go to anything mixes groups.
const MIXED_FILE_LIMIT: usize = 8;
/// Rows when a prefix limits the search to one group.
const SCOPED_LIMIT: usize = 200;
/// Paths matched between two looks at the interrupt flag.
const CHECK_EVERY: usize = 2048;
/// How many file candidates make one thread's segment; a longer list is split.
const FILES_PER_THREAD: usize = 16_384;
/// The most threads one file search uses.
const MAX_THREADS: usize = 8;

/// The rows for `query`. `files` are the index paths once loaded, `previous` what the last
/// finished search matched among them. `None` when `interrupt` stopped the search.
pub(crate) fn search(
    query: &Query,
    sources: &Sources,
    files: Option<&FileIndex>,
    previous: Option<&FileMatches>,
    interrupt: &Interrupt,
) -> Option<Results> {
    let mut results = Results::default();
    let pattern = Pattern::new(&query.text);
    match query.scope {
        Scope::Commands => results.rows = commands(&query.text, &pattern, sources),
        Scope::Branches => {
            push(
                &mut results.rows,
                Group::Branches,
                branches(&pattern, sources, SCOPED_LIMIT),
            );
        }
        Scope::PullRequests => {
            push(
                &mut results.rows,
                Group::PullRequests,
                pulls(&query.text, sources, SCOPED_LIMIT),
            );
        }
        Scope::Line => {
            if let Ok(line) = query.text.parse::<u32>()
                && line > 0
            {
                let disabled = sources.line_unavailable.clone();
                results
                    .rows
                    .push((Group::Line, Item::Line { line, disabled }));
            }
        }
        Scope::Anything => {
            if let Some(link) = url::parse(&query.text) {
                results.rows = link_rows(&link, sources, files);
                return Some(results);
            }
            if let Some(commit) = revision(&query.text, sources) {
                results.rows.push((Group::Commits, commit));
            }
            if interrupt.is_interrupted() {
                return None;
            }
            push(
                &mut results.rows,
                Group::Repositories,
                repositories(&pattern, sources),
            );
            push(
                &mut results.rows,
                Group::Branches,
                branches(&pattern, sources, MIXED_LIMIT),
            );
            push(&mut results.rows, Group::Tags, tags(&pattern, sources));
            if let Some(files) = files.filter(|_| !pattern.is_empty()) {
                let (rows, matches) =
                    match_files(&query.text, &pattern, files, previous, interrupt)?;
                push(&mut results.rows, Group::Files, rows);
                results.files = Some(matches);
            }
            push(
                &mut results.rows,
                Group::PullRequests,
                pulls(&query.text, sources, MIXED_LIMIT),
            );
        }
    }
    Some(results)
}

fn push(rows: &mut Vec<(Group, Item)>, group: Group, items: Vec<Item>) {
    rows.extend(items.into_iter().map(|item| (group, item)));
}

/// The best `limit` items of `candidates` by score (ties keep the given order).
fn best<T>(candidates: impl Iterator<Item = (u32, T)>, limit: usize) -> Vec<T> {
    let mut scored: Vec<(u32, usize, T)> = candidates
        .enumerate()
        .map(|(order, (score, item))| (score, order, item))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(limit)
        .map(|(.., item)| item)
        .collect()
}

/// Commands: recently run first for an empty query, then the leading ones, else by score with recent ones winning
/// near-ties. An unavailable command is listed, disabled with its reason, only when its title
/// is typed exactly.
fn commands(text: &str, pattern: &Pattern, sources: &Sources) -> Vec<(Group, Item)> {
    /// Score bonus that lets a recently run command win ties in a filtered list.
    const RECENT_BONUS: u32 = 2;
    let row = |entry: &CommandEntry, disabled: Option<SharedString>| Item::Command {
        index: entry.index,
        title: entry.title.clone(),
        disabled,
    };
    if pattern.is_empty() {
        let mut available: Vec<&CommandEntry> = sources
            .commands
            .iter()
            .filter(|entry| entry.unavailable.is_none())
            .collect();
        // Recent first in recency order, then the leading commands in their order; `None`
        // sorts after every `Some` this way round.
        available.sort_by_key(|entry| {
            (
                entry.recent.is_none(),
                entry.recent,
                entry.leading.is_none(),
                entry.leading,
                entry.index,
            )
        });
        return available
            .into_iter()
            .map(|entry| {
                let group = if entry.recent.is_some() {
                    Group::Recent
                } else {
                    Group::Commands
                };
                (group, row(entry, None))
            })
            .collect();
    }
    let exact = |entry: &CommandEntry| entry.title.eq_ignore_ascii_case(text.trim());
    let matched = sources
        .commands
        .iter()
        .filter_map(|entry| match &entry.unavailable {
            None => {
                let bonus = if entry.recent.is_some() {
                    RECENT_BONUS
                } else {
                    0
                };
                Some((entry.score(pattern)? + bonus, row(entry, None)))
            }
            Some(reason) if exact(entry) => {
                Some((entry.score(pattern)?, row(entry, Some(reason.clone()))))
            }
            Some(_) => None,
        });
    best(matched, usize::MAX)
        .into_iter()
        .map(|item| (Group::Commands, item))
        .collect()
}

/// Repositories by the name shown or, for one with an alias, its folder name: whichever
/// matches better.
fn repositories(pattern: &Pattern, sources: &Sources) -> Vec<Item> {
    let matched = sources.repositories.iter().filter_map(|repo| {
        let shown = pattern.score(&repo.name);
        let folder = repo
            .folder
            .as_ref()
            .and_then(|folder| pattern.score(folder));
        let score = shown.max(folder)?;
        Some((
            score,
            Item::Repository {
                id: repo.id,
                name: repo.name.clone(),
                path: repo.path.clone(),
            },
        ))
    });
    best(matched, MIXED_LIMIT)
}

fn branches(pattern: &Pattern, sources: &Sources, limit: usize) -> Vec<Item> {
    let refs = &sources.refs;
    best_named(pattern, refs.branches(), limit)
        .into_iter()
        .map(|branch| Item::Branch(refs.branch_item(branch)))
        .collect()
}

fn tags(pattern: &Pattern, sources: &Sources) -> Vec<Item> {
    best_named(pattern, sources.refs.tags(), MIXED_LIMIT)
        .into_iter()
        .map(tag_item)
        .collect()
}

/// Pull requests: a number matches by its digits (an exact number first), anything else by
/// title.
fn pulls(text: &str, sources: &Sources, limit: usize) -> Vec<Item> {
    let digits = text.trim_start_matches('#');
    let by_number = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    let pattern = Pattern::new(text);
    let matched = sources.pulls.iter().filter_map(|pull| {
        let score = if by_number {
            let number = pull.number.to_string();
            if number == digits {
                u32::MAX
            } else if number.starts_with(digits) {
                1
            } else {
                return None;
            }
        } else {
            pattern.score(&pull.title)?
        };
        Some((score, pull_item(pull)))
    });
    best(matched, limit)
}

fn pull_item(pull: &PullEntry) -> Item {
    Item::PullRequest {
        number: pull.number,
        title: pull.title.clone(),
        url: pull.url.clone(),
        author: pull.author.clone(),
    }
}

/// Whether `text` reads as a revision rather than a name to match: an object id prefix, or
/// revision syntax (`~`, `^`, `@{`), or `HEAD`.
pub(crate) fn looks_like_revision(text: &str) -> bool {
    !text.is_empty()
        && !text.contains(char::is_whitespace)
        && (url::is_hex(text)
            || text.starts_with("HEAD")
            || text.contains(['~', '^'])
            || text.contains("@{"))
}

/// The commit `text` names, when it reads as a revision and the active repository has it.
fn revision(text: &str, sources: &Sources) -> Option<Item> {
    if !looks_like_revision(text) {
        return None;
    }
    commit(text, sources)
}

/// The commit row for `spec` in the active repository, or `None` when it names no commit.
fn commit(spec: &str, sources: &Sources) -> Option<Item> {
    let repository = sources.repository.as_ref()?;
    let oid = repository
        .resolve_commit(spec)
        .inspect_err(|error| tracing::debug!(%error, spec, "couldn't resolve a revision"))
        .ok()??;
    let summary = repository
        .commit(oid)
        .map_or_default(|detail| SharedString::from(detail.summary.to_str_lossy().into_owned()));
    Some(Item::Commit { oid, summary })
}

/// The rows a pasted GitHub link resolves to, when it names the active repository's GitHub
/// repository (host and owner/name compared without case).
fn link_rows(
    link: &url::GitHubUrl,
    sources: &Sources,
    files: Option<&FileIndex>,
) -> Vec<(Group, Item)> {
    let same_repository = sources.github.as_ref().is_some_and(|github| {
        github.host.eq_ignore_ascii_case(&link.host)
            && github.owner.eq_ignore_ascii_case(&link.owner)
            && github.name.eq_ignore_ascii_case(&link.repo)
    });
    if !same_repository {
        return Vec::new();
    }
    let is_ref = |name: &str| sources.refs.has(name);
    match &link.link {
        Link::Pull(number) => {
            let known = sources.pulls.iter().find(|pull| pull.number == *number);
            let item = known.map_or_else(
                || Item::PullRequest {
                    number: *number,
                    title: format!("Pull request #{number}").into(),
                    url: format!(
                        "https://{}/{}/{}/pull/{number}",
                        link.host, link.owner, link.repo
                    )
                    .into(),
                    author: None,
                },
                pull_item,
            );
            vec![(Group::PullRequests, item)]
        }
        Link::Issue(number) => sources.github.clone().map_or_default(|repo| {
            vec![(
                Group::Issues,
                Item::Issue {
                    repo,
                    number: *number,
                },
            )]
        }),
        Link::Run { run, job } => sources.github.clone().map_or_default(|repo| {
            vec![(
                Group::Runs,
                Item::Run {
                    repo,
                    run_id: *run,
                    job_id: *job,
                },
            )]
        }),
        Link::Commit(sha) => {
            commit(sha, sources).map_or_default(|item| vec![(Group::Commits, item)])
        }
        Link::Tree(name) => {
            if let Some(branch) = sources.refs.branch(name) {
                vec![(
                    Group::Branches,
                    Item::Branch(sources.refs.branch_item(branch)),
                )]
            } else if let Some(tag) = sources.refs.tag(name) {
                vec![(Group::Tags, tag_item(tag))]
            } else {
                Vec::new()
            }
        }
        Link::Blob { rest, line } => {
            let (_, path) = url::split_ref(rest, is_ref);
            // A path that would leave the repository is refused, index loaded or not.
            let Some(path) = url::repository_path(path) else {
                return Vec::new();
            };
            let known = match files {
                Some(files) => files.paths.contains(&path),
                // While the index loads, the path must also resolve inside the working tree:
                // through a tracked symlinked directory (`docs -> /etc`) a link would
                // otherwise open a file outside it. The search runs off the UI thread.
                None => sources
                    .repository
                    .as_deref()
                    .is_none_or(|repository| resolves_inside(repository.work_dir(), &path)),
            };
            if !known {
                return Vec::new();
            }
            vec![(
                Group::Files,
                Item::File {
                    path: path.into(),
                    line: *line,
                },
            )]
        }
    }
}

/// Whether `path` (relative, already normalised) names an existing file or directory that,
/// with every symlink resolved, is still inside `work_dir`. Touches the file system.
fn resolves_inside(work_dir: &Path, path: &str) -> bool {
    match (work_dir.canonicalize(), work_dir.join(path).canonicalize()) {
        (Ok(root), Ok(resolved)) => resolved.starts_with(root),
        _ => false,
    }
}

/// The best file rows for `pattern` and every index that matched. Searches only `previous`'s
/// matches when this query narrows that one. A long list is split into segments scored on
/// their own threads, so a keystroke on a 100k-file index stays quick.
fn match_files(
    text: &str,
    pattern: &Pattern,
    files: &FileIndex,
    previous: Option<&FileMatches>,
    interrupt: &Interrupt,
) -> Option<(Vec<Item>, FileMatches)> {
    let key: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    let narrowed = previous.filter(|previous| key.starts_with(&previous.key));
    let count = narrowed.map_or(files.paths.len(), |previous| previous.indices.len());
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let threads = count
        .div_ceil(FILES_PER_THREAD)
        .clamp(1, MAX_THREADS.min(cores).max(1));
    let size = count.div_ceil(threads);
    let scan = |range: std::ops::Range<usize>| match narrowed {
        Some(previous) => scan_files(
            previous
                .indices
                .get(range)
                .unwrap_or_default()
                .iter()
                .copied(),
            pattern,
            files,
            interrupt,
        ),
        None => scan_files(
            range.filter_map(|index| u32::try_from(index).ok()),
            pattern,
            files,
            interrupt,
        ),
    };
    let ranges = (0..threads).map(|segment| segment * size..((segment + 1) * size).min(count));
    let segments: Option<Vec<Segment>> = if threads == 1 {
        Some(vec![scan(0..count)?])
    } else {
        std::thread::scope(|scope| {
            let running: Vec<_> = ranges
                .map(|range| {
                    let thread = std::thread::Builder::new()
                        .spawn_scoped(scope, {
                            let range = range.clone();
                            move || scan(range)
                        })
                        .ok();
                    (range, thread)
                })
                .collect();
            // A segment whose thread couldn't start (or stopped) is scored here instead.
            running
                .into_iter()
                .map(|(range, thread)| {
                    thread
                        .and_then(|thread| thread.join().ok())
                        .unwrap_or_else(|| scan(range))
                })
                .collect()
        })
    };
    let mut matched = Vec::with_capacity(count);
    let mut top = BinaryHeap::new();
    for segment in segments? {
        matched.extend(segment.matched);
        for row in segment.top {
            keep(&mut top, row);
        }
    }
    let rows = top
        .into_sorted_vec()
        .into_iter()
        .filter_map(|Reverse((_, _, Reverse(index)))| files.paths.get(index as usize))
        .map(|path| Item::File {
            path: path.clone().into(),
            line: None,
        })
        .collect();
    let matches = FileMatches {
        key,
        indices: Arc::new(matched),
    };
    Some((rows, matches))
}

/// A file row's rank: score, then the shorter path, then index order. Reversed, so a
/// [`BinaryHeap`] of rows is a min-heap whose top is the weakest row kept.
type FileRow = Reverse<(u32, Reverse<usize>, Reverse<u32>)>;

/// What scoring one segment of the candidates found: the indices that matched, in order,
/// and its best rows.
struct Segment {
    matched: Vec<u32>,
    top: BinaryHeap<FileRow>,
}

/// Scores `candidates` (indices into `files`); `None` once `interrupt` fires.
fn scan_files(
    candidates: impl Iterator<Item = u32>,
    pattern: &Pattern,
    files: &FileIndex,
    interrupt: &Interrupt,
) -> Option<Segment> {
    let mut segment = Segment {
        matched: Vec::new(),
        top: BinaryHeap::new(),
    };
    for (count, index) in candidates.enumerate() {
        if count % CHECK_EVERY == 0 && interrupt.is_interrupted() {
            return None;
        }
        let Some(path) = files.paths.get(index as usize) else {
            continue;
        };
        let Some(score) = pattern.score_prepared(files.prepared.get(index as usize), path) else {
            continue;
        };
        segment.matched.push(index);
        keep(
            &mut segment.top,
            Reverse((score, Reverse(path.len()), Reverse(index))),
        );
    }
    Some(segment)
}

/// Adds `row` to the best [`MIXED_FILE_LIMIT`] rows in `top` if it ranks among them.
fn keep(top: &mut BinaryHeap<FileRow>, row: FileRow) {
    if top.len() < MIXED_FILE_LIMIT {
        top.push(row);
    } else if top.peek().is_some_and(|weakest| row < *weakest) {
        top.pop();
        top.push(row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(index: usize, title: &str, recent: Option<usize>) -> CommandEntry {
        CommandEntry {
            index,
            title: SharedString::from(title.to_owned()),
            synonyms: Vec::new(),
            recent,
            leading: None,
            unavailable: None,
        }
    }

    fn labels(results: &Results) -> Vec<String> {
        results
            .rows
            .iter()
            .map(|(_, item)| item.label().to_string())
            .collect()
    }

    fn run(mode: Mode, raw: &str, sources: &Sources, files: Option<&FileIndex>) -> Results {
        search(&parse(mode, raw), sources, files, None, &Interrupt::new()).unwrap()
    }

    fn refs() -> Refs {
        let oid: lycoris_git::Oid = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".parse().unwrap();
        let branch = |name: &str, kind, is_head| Branch {
            name: name.into(),
            full_name: format!("refs/x/{name}").into(),
            kind,
            oid,
            is_head,
            upstream: None,
            last_commit_time: 0,
        };
        Refs {
            branches: Arc::new(vec![
                branch("origin/feature/x", BranchKind::Remote, false),
                branch("alpha", BranchKind::Local, false),
                branch("main", BranchKind::Local, true),
                branch("mirror/main", BranchKind::Remote, false),
            ]),
            remotes: Arc::new(
                ["origin", "mirror"]
                    .map(|name| Remote {
                        name: name.into(),
                        fetch_url: "".into(),
                        push_url: "".into(),
                    })
                    .to_vec(),
            ),
            tags: Arc::new(vec![Tag {
                name: "v1.0".into(),
                target: oid,
                annotation: None,
            }]),
        }
    }

    #[test]
    fn branches_list_the_current_then_local_then_remote_and_rows_split_the_remote() {
        let sources = Sources {
            refs: refs(),
            ..Sources::default()
        };
        assert_eq!(
            labels(&run(Mode::GoTo, "@", &sources, None)),
            ["main", "alpha", "origin/feature/x", "mirror/main"]
        );
        let found = run(Mode::GoTo, "@feat", &sources, None);
        assert_eq!(labels(&found), ["origin/feature/x"]);
        match found.rows.first() {
            Some((_, Item::Branch(branch))) => {
                assert_eq!(branch.remote, Some(("origin".into(), "feature/x".into())));
            }
            other => panic!("a branch row, not {other:?}"),
        }
        assert_eq!(labels(&run(Mode::GoTo, "v1", &sources, None)), ["v1.0"]);
    }

    /// While the index loads, a link through a tracked symlinked
    /// directory that points out of the repository opens nothing; a file reached inside the
    /// working tree (through a symlink that stays inside, too) is still offered.
    #[test]
    fn a_blob_link_through_a_symlink_out_of_the_tree_opens_nothing_while_indexing() {
        let repo = lycoris_testkit::TestRepo::script(
            "write src/a.rs fn main() {}\nsymlink src inner\ncommit first",
        );
        let outside = repo.home().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("passwd"), "root").unwrap();
        std::os::unix::fs::symlink(&outside, repo.path().join("docs")).unwrap();
        repo.git(&["add", "docs"]);
        repo.git(&["commit", "-m", "link out"]);
        let repository = Repository::discover_with(
            repo.path(),
            lycoris_git::RepositoryOptions {
                env: lycoris_git::GitEnv::hermetic(repo.home()),
                ..lycoris_git::RepositoryOptions::default()
            },
        )
        .unwrap();
        let sources = Sources {
            refs: refs(),
            repository: Some(Arc::new(repository)),
            github: Some(RemoteRepo {
                host: "github.com".into(),
                owner: "o".into(),
                name: "r".into(),
            }),
            ..Sources::default()
        };
        let file = |url: &str| labels(&run(Mode::GoTo, url, &sources, None));
        assert_eq!(
            file("https://github.com/o/r/blob/main/docs/passwd"),
            Vec::<String>::new(),
            "the symlink leads out of the working tree"
        );
        assert_eq!(
            file("https://github.com/o/r/blob/main/src/a.rs"),
            ["src/a.rs"]
        );
        assert_eq!(
            file("https://github.com/o/r/blob/main/inner/a.rs"),
            ["inner/a.rs"]
        );
    }

    #[test]
    fn a_pasted_blob_link_never_leaves_the_repository() {
        let sources = Sources {
            refs: refs(),
            github: Some(RemoteRepo {
                host: "github.com".into(),
                owner: "o".into(),
                name: "r".into(),
            }),
            ..Sources::default()
        };
        let file =
            |url: &str, files: Option<&FileIndex>| labels(&run(Mode::GoTo, url, &sources, files));
        // While the index loads any path inside the repository is offered, normalised.
        assert_eq!(
            file("https://github.com/o/r/blob/main/src/./bin/../a.rs", None),
            ["src/a.rs"]
        );
        for escaping in [
            "https://github.com/o/r/blob/main/../../etc/hosts",
            "https://github.com/o/r/blob/main/src/%2e%2e/%2e%2e/etc/hosts",
            "https://github.com/o/r/blob/main/..",
        ] {
            assert_eq!(file(escaping, None), Vec::<String>::new(), "{escaping}");
        }
        let index = FileIndex::new(vec!["src/a.rs".to_owned()]);
        assert_eq!(
            file(
                "https://github.com/o/r/blob/main/src/x/../a.rs#L3",
                Some(&index)
            ),
            ["src/a.rs"]
        );
    }

    #[test]
    fn prefixes_pick_the_scope_in_either_mode() {
        for mode in [Mode::Commands, Mode::GoTo] {
            assert_eq!(parse(mode, "> zoom").scope, Scope::Commands);
            assert_eq!(parse(mode, "@main").scope, Scope::Branches);
            assert_eq!(parse(mode, "#12").scope, Scope::PullRequests);
            assert_eq!(parse(mode, ":40").scope, Scope::Line);
        }
        assert_eq!(parse(Mode::Commands, "zoom").scope, Scope::Commands);
        assert_eq!(parse(Mode::GoTo, "zoom").scope, Scope::Anything);
        assert_eq!(parse(Mode::GoTo, "  @ fea ").text, "fea");
    }

    #[test]
    fn unavailable_commands_show_only_when_typed_exactly() {
        let mut push = command(0, "Push", None);
        push.unavailable = Some("No upstream branch".into());
        let mut pull = command(1, "Pull", None);
        pull.unavailable = Some("Nothing to pull".into());
        let sources = Sources {
            commands: vec![push, pull, command(2, "Publish branch", None)],
            ..Sources::default()
        };
        assert_eq!(
            labels(&run(Mode::Commands, "pu", &sources, None)),
            ["Publish branch"]
        );
        let exact = run(Mode::Commands, "push", &sources, None);
        assert_eq!(
            exact.rows.first().map(|(_, item)| item.disabled().cloned()),
            Some(Some("No upstream branch".into()))
        );
        let any_case = run(Mode::Commands, "PULL", &sources, None);
        assert_eq!(
            any_case
                .rows
                .first()
                .and_then(|(_, item)| item.disabled().cloned()),
            Some("Nothing to pull".into())
        );
        assert!(
            labels(&run(Mode::Commands, "", &sources, None)) == ["Publish branch"],
            "the empty list hides them"
        );
    }

    #[test]
    fn the_empty_command_list_starts_with_recent_commands() {
        let sources = Sources {
            commands: vec![
                command(0, "Zoom in", None),
                command(1, "Zoom out", Some(1)),
                command(2, "Quit", Some(0)),
            ],
            ..Sources::default()
        };
        let results = run(Mode::Commands, "", &sources, None);
        assert_eq!(labels(&results), ["Quit", "Zoom out", "Zoom in"]);
        let groups: Vec<Group> = results.rows.iter().map(|(group, _)| *group).collect();
        assert_eq!(groups, [Group::Recent, Group::Recent, Group::Commands]);
    }

    #[test]
    fn leading_commands_follow_the_recent_ones() {
        let leading = |index, title, place| CommandEntry {
            leading: Some(place),
            ..command(index, title, None)
        };
        let sources = Sources {
            commands: vec![
                command(0, "Toggle sidebar", None),
                leading(1, "Sign in to GitHub", 1),
                command(2, "Zoom in", Some(0)),
                leading(3, "Clone repository…", 0),
            ],
            ..Sources::default()
        };
        assert_eq!(
            labels(&run(Mode::Commands, "", &sources, None)),
            [
                "Zoom in",
                "Clone repository…",
                "Sign in to GitHub",
                "Toggle sidebar"
            ]
        );
    }

    #[test]
    fn files_are_ranked_and_narrowing_reuses_the_previous_matches() {
        let files = FileIndex::new(
            [
                "src/main.rs",
                "src/shell.rs",
                "docs/readme.md",
                "src/screens/history.rs",
            ]
            .map(str::to_owned)
            .to_vec(),
        );
        let sources = Sources::default();
        let first = search(
            &parse(Mode::GoTo, "s"),
            &sources,
            Some(&files),
            None,
            &Interrupt::new(),
        )
        .unwrap();
        let matches = first.files.unwrap();
        assert_eq!(matches.indices.len(), 4);

        // Narrowing searches only what matched before: a path removed from that set is not
        // found again, which proves the full list was not walked.
        let narrowed_from = FileMatches {
            key: matches.key,
            indices: Arc::new(vec![1]),
        };
        let narrowed = search(
            &parse(Mode::GoTo, "shrs"),
            &sources,
            Some(&files),
            Some(&narrowed_from),
            &Interrupt::new(),
        )
        .unwrap();
        assert_eq!(labels(&narrowed), ["src/shell.rs"]);

        // A query that does not extend the previous one walks everything.
        let other = search(
            &parse(Mode::GoTo, "readme"),
            &sources,
            Some(&files),
            Some(&narrowed_from),
            &Interrupt::new(),
        )
        .unwrap();
        assert_eq!(labels(&other), ["docs/readme.md"]);
    }

    #[test]
    fn a_long_list_split_across_threads_matches_like_one_scan() {
        let paths: Vec<String> = (0..3 * FILES_PER_THREAD + 5)
            .map(|i| format!("dir_{}/file_{i}.txt", i % 7))
            .collect();
        let files = FileIndex::new(paths.clone());
        let pattern = Pattern::new("fil1");
        let (rows, matches) = match_files("fil1", &pattern, &files, None, &Interrupt::new())
            .expect("not interrupted");

        let expected: Vec<u32> = (0..paths.len())
            .filter(|&i| pattern.score(&paths[i]).is_some())
            .map(|i| u32::try_from(i).unwrap())
            .collect();
        assert!(expected.len() > FILES_PER_THREAD, "several segments match");
        assert_eq!(*matches.indices, expected, "every match, in index order");

        let mut ranked: Vec<(u32, usize, usize)> = expected
            .iter()
            .map(|&i| {
                let path = &paths[i as usize];
                let score = pattern.score_prepared(files.prepared.get(i as usize), path);
                (score.unwrap(), path.len(), i as usize)
            })
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let best: Vec<String> = ranked
            .iter()
            .take(MIXED_FILE_LIMIT)
            .map(|&(_, _, i)| paths[i].clone())
            .collect();
        let shown: Vec<String> = rows
            .iter()
            .map(|row| match row {
                Item::File { path, .. } => path.to_string(),
                other => panic!("a file row: {other:?}"),
            })
            .collect();
        assert_eq!(shown, best);
    }

    #[test]
    fn an_interrupted_search_returns_nothing() {
        let files = FileIndex::new(vec!["a".to_owned(); 10]);
        let interrupt = Interrupt::new();
        interrupt.interrupt();
        assert!(
            search(
                &parse(Mode::GoTo, "a"),
                &Sources::default(),
                Some(&files),
                None,
                &interrupt
            )
            .is_none()
        );
    }

    #[test]
    fn pull_requests_match_by_number_or_title() {
        let pull = |number, title: &str| PullEntry {
            number,
            title: SharedString::from(title.to_owned()),
            url: SharedString::from(format!("https://github.com/o/r/pull/{number}")),
            author: None,
        };
        let sources = Sources {
            pulls: vec![
                pull(12, "Fix the parser"),
                pull(123, "Add a palette"),
                pull(7, "Docs"),
            ],
            ..Sources::default()
        };
        assert_eq!(
            labels(&run(Mode::GoTo, "#123", &sources, None)),
            ["Add a palette"]
        );
        assert_eq!(
            labels(&run(Mode::GoTo, "#12", &sources, None)),
            ["Fix the parser", "Add a palette"],
            "the exact number first, then longer numbers"
        );
        assert_eq!(
            labels(&run(Mode::GoTo, "#palette", &sources, None)),
            ["Add a palette"]
        );
    }

    #[test]
    fn links_must_name_the_active_repository() {
        let sources = Sources {
            github: Some(RemoteRepo {
                host: "github.com".into(),
                owner: "owner".into(),
                name: "repo".into(),
            }),
            ..Sources::default()
        };
        let rows = run(
            Mode::GoTo,
            "https://github.com/Owner/Repo/pull/9",
            &sources,
            None,
        );
        assert_eq!(labels(&rows), ["Pull request #9"]);
        let rows = run(
            Mode::GoTo,
            "https://github.com/owner/repo/issues/4",
            &sources,
            None,
        );
        assert_eq!(labels(&rows), ["Issue #4"]);
        let rows = run(
            Mode::GoTo,
            "https://github.com/owner/repo/actions/runs/8/job/9",
            &sources,
            None,
        );
        assert_eq!(labels(&rows), ["Workflow run 8"]);
        let other = run(
            Mode::GoTo,
            "https://github.com/someone/else/pull/9",
            &sources,
            None,
        );
        assert_eq!(other.rows, []);
    }

    #[test]
    fn revisions_are_told_from_names() {
        for text in ["a1b2c3d", "HEAD", "HEAD~3", "main~2", "v1.0^", "main@{1}"] {
            assert!(looks_like_revision(text), "{text}");
        }
        for text in ["main", "fix parser", "abc", "", "src/main.rs"] {
            assert!(!looks_like_revision(text), "{text}");
        }
    }

    #[test]
    fn go_to_line_needs_a_number() {
        let sources = Sources::default();
        assert_eq!(
            labels(&run(Mode::GoTo, ":42", &sources, None)),
            ["Go to line 42"]
        );
        assert_eq!(run(Mode::Commands, ":x", &sources, None).rows, []);
        assert_eq!(run(Mode::Commands, ":0", &sources, None).rows, []);
    }

    #[test]
    fn fuzzy_and_pattern_agree() {
        assert_eq!(
            crate::fuzzy::score("zi", "Zoom in"),
            Pattern::new("zi").score("Zoom in")
        );
    }
}
