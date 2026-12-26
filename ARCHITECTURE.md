# Architecture

This document is a map of the code.
It describes the parts that rarely change; read the crate docs (`//!` at the top of each `lib.rs`) for the details.
What the app does for its users is in [docs/features.md](docs/features.md); building and testing are in [docs/development.md](docs/development.md).

## Bird's-eye view

Lycoris is a desktop client over two sources of truth: git repositories on the local disk, and the GitHub API.
The UI must stay responsive whatever those sources do.
A status scan of a large repository, a slow network or a long-running push never blocks a frame.

The flow is always the same.
Engines read and write the outside world and return plain data.
The model layer runs engines on background tasks and keeps the latest results in GPUI entities.
Views render those entities and turn input into actions.
GitHub data is cached locally, so every screen renders from cache at once and refreshes in the background.

## Code map

The workspace is a flat list of crates under `crates/`, plus `xtask/` for automation.
`vendor/` holds the one third-party crate built with local changes (GPUI's renderer and text system, patched so start-up scans system fonts in the background and initialises one GPU backend); it is not a workspace member, and `vendor/PATCHES.md` says what changed and how to drop it.
Dependencies point one way, from the top of this list to the bottom:

```
lycoris-app ─┬─ lycoris-ui ── lycoris-theme ── lycoris-assets
             │   └─ (data types only) lycoris-diff, lycoris-syntax
             └─ lycoris-state ─┬─ lycoris-git ── lycoris-diff
                               ├─ lycoris-github
                               ├─ lycoris-store
                               ├─ lycoris-markdown
                               └─ lycoris-syntax
lycoris-testkit (dev-dependency only, no internal dependencies)
```

`cargo xtask tidy` checks this graph.

### Engines (no GPUI)

- `lycoris-diff`: the diff model shared by local changes and pull requests: parsing unified diffs, hunks, line selections turned into patches, intraline ranges.
- `lycoris-git`: reads through `gix`; every write and network operation through the `git` binary, via its process runner, the one place that spawns processes.
  It also owns the credential and askpass protocol and the operation log used for undo.
  History pages come from `GraphTopo`, git's own incremental topological walk run straight over the commit-graph file, so the first page of a very large history arrives in milliseconds.
  Compare, merge bases and which branches contain a commit are answered in process from the commit-graph file as well (`graph.rs`), and file histories and path searches skip commits whose changed-path Bloom filters say the path is unchanged (`bloom.rs`).
  Both readers check the files before they trust them and give the same answers as git; when there is no usable commit-graph, or it cannot answer, the question goes to `git` instead.
  One module per topic keeps the rest apart: linked worktrees (`worktree.rs`), submodules (`submodule.rs`), Git LFS state, set-up and the large-file check (`lfs.rs`), a commit's files one directory at a time, read in process (`tree.rs`), a streamed `git grep` (`grep.rs`), patch files made and applied (`patch.rs`), one file restored from a commit (`restore.rs`), the external diff tool (`diff_tool.rs`), the configured signing key (`signing_key.rs`), where a configuration value comes from (`config_origin.rs`), and a remote's URL changed, checked or removed (`remote.rs`).
  Lycoris never speaks the LFS protocol: `git-lfs` runs as git's own filter and hook, and a repository whose attribute files name no `lfs` filter never starts it.
  The process runner lays the user's login-shell environment under every git run (`process/login_env.rs`: asked once, `$SHELL -l -i -c 'env -0'`, at most 5 s, empty on failure), so hooks, credential helpers and signers find the tools a terminal finds.
  Programs a repository's own config names never run on Lycoris' reads: every git run turns off the repository's `core.fsmonitor` program (through `GIT_CONFIG_COUNT`, so the user's own setting and git's built-in daemon still apply), blame, line history and content search pass `--no-textconv`, merge previews replace configured merge drivers, and signature checks use the user's own verifier.
  Where a plain push goes is decided as `git push` without arguments decides it (`sync/push.rs`: `PushRoute` from `branch.<name>.pushRemote`, `remote.pushDefault`, the upstream and `push.default`; `PushPlan` adds the remote's default branch and whether the user already confirmed that destination, kept as `branch.<name>.lycorisConfirmedPush` in the repository's config), and the push itself names its destination explicitly, so it goes where the plan said.
  The runner keeps a run's standard error bounded: its first 4 MiB and its last 1 MiB, the part that holds the error.
  Every network run refuses the `ext::` and `fd::` transports, and sets a stall limit (`http.lowSpeedLimit`/`http.lowSpeedTime`, 60 s) unless the user set one.
  `fetch --all` fetches several remotes in parallel unless the user set `fetch.parallel`.
  `display_text.rs` finds bidirectional control characters for the app's Trojan Source warning, and `shallow.rs` reads the shallow and graft state that decides which commits a history walk can reach.
- `lycoris-github`: the GitHub API client: authentication, REST with ETag revalidation, GraphQL (typed operations, validated against the vendored public schema in tests), rate limits, repository creation.
  The `Scheduler` transport wrapper paces every request per API host: at most four reads in flight (the user's before background polls), writes one at a time at least a second apart, and GitHub's rate-limit waits held per budget.
  Beyond pull requests, issues, Actions and notifications it reads releases (and creates, edits and deletes them, and uploads and downloads their files), a repository's About facts and contributors, the README (for a clone that has none), an account's email addresses and public signing keys, the repository subscription, template repositories, a comment's edit history, an issue's linked branches, a commit's statuses beside its check runs, and a Markdown file as GitHub renders it (for the image-proxy addresses of its pictures), and it locks conversations and dismisses reviews.
  On an older GitHub Enterprise Server that refuses a newer field, the issue and pull request reads ask once for a basic version of the same document and remember that for the host while the app runs (`older_servers.rs`).
  TLS is rustls with aws-lc-rs, post-quantum key exchange first.
  `.cargo/config.toml` sets `AWS_LC_SYS_USE_SYSTEM = "0"`, so AWS-LC is always built from the vendored source and linked statically, whatever the build machine has installed; a variable already set in the environment still wins.
- `lycoris-store`: paths, settings, the SQLite data and cache databases, and secrets in the Secret Service.
  Saving settings edits the user's file in place, so comments, key order and formatting survive.
  The data database is at schema step 9.
  Step 8 added the editor chosen for one repository (`repo_settings.rs`); step 9 added the interface state that comes back at the next launch, for the app and for each repository (`ui_state.rs`: the window, the sidebar, the last screen, pane widths and a few view choices).
  That state is read once when the database opens, so restoring it adds no query to the launch.
- `lycoris-markdown`: GitHub-flavoured Markdown parsed with comrak into a render tree (blocks, inlines, classified links, mentions and issue references), with the HTML tags GitHub allows turned into structure, emoji shortcodes, and math laid out by RaTeX; the app's `markdown` module renders it off the UI thread and draws it with `MarkdownView`.
- `lycoris-syntax`: tree-sitter highlighting into styled spans for 30 languages (29 grammars; C++ uses the C grammar with its own keyword list), chosen by path, Markdown fence name or shebang.

### Model layer

- `lycoris-state`: GPUI entities for the workspace, each open repository, the task centre, the GitHub session and notifications; the per-repository write queue with undo over the operation log; the file watcher.
  `SyncService` keeps the current branch's pull request and checks fresh (cached first, then conditional requests, polled faster while checks run), `SettingsModel` saves settings in the background, and `AvatarClient` is GPUI's HTTP client for avatar images, over `lycoris-github`'s transport.
  `github/` holds one model per GitHub screen (pull request lists and detail, issues, runs and logs, notifications), each a `ScopeSync` over the cache, plus `GitHubWrites`; when the network is gone they retry at 15 s, doubling to 5 minutes, and refresh together on the first success.
  The pull request and issue lists filter by GitHub search text, parsed and edited by `lycoris-github`'s `SearchQuery` (the filter field and the filter menus are two views of that one text): a filter the loaded rows answer exactly is applied in the same frame with no request, any other is one search request that also returns the open and closed counts, and the menus' labels, milestones and people are one cached, never-polled request per repository (`FilterOptionsScope`).
  A repository opens in two stages (`repository.rs`): its parts are read in parallel, the first snapshot is published as soon as everything but the working tree is in (`RepoSnapshot::status_pending`, an empty status that means "not known yet"), and the status follows as the first refresh.
  A ref or a part that cannot be read is left out and said once per repository (`repository/problems.rs`); it is never a reason to refuse the repository.
  `WorktreeLists` holds each open repository's worktrees in memory, read when the repository opens, when a refresh finds `HEAD` or the branches changed (adding, removing or pruning a worktree shows there), and after the app's own worktree jobs, so the worktree switcher draws without asking git.
  `ConfigWatcher` is one inotify watch on the config directory, plus one on the folder of a file that is a symbolic link elsewhere: its thread sleeps until an event arrives, then reports `keymap.toml` and `settings.toml` changes after a 100 ms debounce; nothing polls.
  `kept_refs` prunes the hidden refs Lycoris keeps in a repository (undo entries Undo can no longer reach, pull request heads fetched long ago), run quietly a minute after launch by the app's `maintenance` module; `trash` moves a repository's folder to the freedesktop trash.
  `AccountIdentities` keeps what GitHub says about each account's email addresses and signing keys, asked once per account per run and never stored; the About, contributors and Releases scopes back the Code and Releases screens (About once per repository per run, Releases every 10 minutes while shown).
  `ReleaseUploads` saves a release with its files: it is a draft until GitHub lists every file, and published last.

### Design system

- `lycoris-assets`: embedded fonts (stored compressed, inflated once at start-up) and icons, with `IconName`, and the eight reaction emoji as colour images (`Emoji`).
- `lycoris-theme`: colour tokens (with accent colours derived from a seed at the designed tokens' luminance, so contrast holds for any accent), the type scale, metrics (including the conversation page and graph sizes), the row `Density` (list, commit and two-line rows, panel headers and the diff line height at three steps, read through `Theme`'s accessors), `Theme` and `ThemePreference`, the named colour themes (`ThemeId` and `ThemeSelection`: upstream palettes in `themes/`, mapped onto every token by one derivation that holds the contrast floors, resolved once into static tables; attribution in `assets/themes/THEME-NOTICES`), and the GPUI asset source.
  Controls are told apart from their surface by fill, not outlines; a test checks that every fill stands off its surface and keeps text readable.
- `lycoris-ui`: the component library, styled only with theme tokens. Counts are written by `count`, which follows the `DigitGrouping` global (the thousands-separator setting).
  Most components are stateless values built with a fluent API (`Button`, `Checkbox`, `ListRow`, `Dialog`, `Toast`, ...); the few that own focus, text or a highlighted item are entities (`TextInput`, `TextArea`, `Menu`, and the virtualized `DiffView` and `CodeView`, which highlight in the background and support text selection and copy). A list of equal rows is a `uniform_list`; in a scrolled column that also holds a header or an opened row, `LazyRow` keeps each row's place and builds only the rows in view.
  Transitions go through its `motion` module: they turn round from where they are, ask for frames only while they move, and show their end at once under reduced motion.
  Clicking a button never takes keyboard focus from the list or field the user is working in; dialogs cycle their controls with Tab.
  A region with nothing to show yet (loading, empty, or a problem with nothing cached) draws a `Placeholder`, which fills the region and centres its message there at every window size; skeleton rows are not placeholders and stand in the content's own column.

### Application

- `lycoris-app`: the `lycoris` binary.
  The same binary is git's credential helper and the askpass program while Lycoris runs a network operation; `main` checks for those modes before any GUI start-up.
  `--version` and `--help` answer next; then the single-instance guard either hands the launch's arguments and working directory to the running instance and exits, or makes this process the one instance.
  The first launch and a hand-over route their arguments through the same `cli::route`, so both reach the same state.
  At startup it loads `settings.toml` through `lycoris-store`, applies theme and typography, and logs to the file the store rotates.
  `launch::start` then wires up what runs for the session (second-launch hand-overs, the config watch, the unread badge, the desktop's accent colour and its "reduce motion" setting), opens the window and routes the command line; tests drive the same function.
  `ui_state` keeps the remembered interface state in memory: the window opens at its remembered size and place in the first frame, and changes are written in the background shortly after they stop, and at quit.
  `AppState`, a GPUI global built from `AppServices`, holds the long-lived `lycoris-state` entities (workspace, notice centre, task centre, session, settings, sync service); tests build it over in-memory secrets, a replay transport and a hermetic git environment.

  The pieces, by module:

  | Module | What it is |
  | --- | --- |
  | `shell`, `navigation`, `screens` | `Shell`, the root view: title bar, sidebar (or icon rail), the sheet showing the current `Screen`, status bar, the toast layer and the one open dialog, inside a client-side decorated frame. It keeps each visited screen alive, routes to first run while no repository is active and to Changes once one is, and draws the status bar; feature modules fill its title-bar slots. |
  | `screens::changes`, `diff_pane` | The working tree: staging files, hunks and lines through the index, discard, the commit composer. `DiffPane` loads and shows one file's diff from any source (working tree, index, commit, range, stash) for every screen that needs one. |
  | `screens::history` | The commit list with its graph (lanes sized to what is visible and never dropped: past their room they tighten, then scroll sideways; a stored row keeps only its own lines, and the lanes passing through are rebuilt for the rows drawn from a checkpoint every 256 rows; remote-only branches folded away when there are many), the commit detail, and the commands on commits. |
  | `screens::branches`, `branch_switcher`, `tags`, `sync` | Branches and tags, the branch switcher, and the sync button with background fetching. Before a push, the plan is read off the UI thread; when it would put a branch onto the remote's default branch, or a branch whose GitHub rules are known to protect it, under another name, `sync::push_guard` asks first ("Push as new branch" or "Push to origin/main", the latter remembered for the branch). |
  | `screens::stashes`, `screens::settings` (`settings_screen`), `accounts` | Stashes; the Settings screen; signing in and answering git's credential prompts. |
  | `operations`, `conflicts`, `rebase_editor`, `undo` | Merges, rebases and other multi-step operations: the operation banner, the conflict panel (per-file choices named after the branches, Mark resolved, Continue) and the conflicted file's read-only diff against the current side, the interactive rebase editor, and undo and redo. |
  | `pull_requests`, `markdown` | The current branch's pull request in the title bar with its checks popover (re-run failed jobs), the create dialog (templates, reviewers, draft, preview of the commits and diff), checking out a pull request, and the cross-repository dashboard; Markdown rendered off the UI thread into a tree that `MarkdownView` draws, with code blocks highlighted, images loaded only from GitHub's hosts and its image proxy (or, in the Code screen, from the shown commit when written as a path in the repository), and only `http`/`https` links opened in the browser; in the Code screen a link to a file of the repository opens it at the same commit, and a `#heading` link scrolls to the heading. |
  | `screens::pull_requests`, `screens::issues`, `conversation` | The GitHub group's list and detail screens. A detail is keyed by repository and number, so items of repositories that aren't added open too. `conversation` is shared by pull requests and issues: the timeline, the composer with `@` and `#` completion, reactions, a comment's edit history (`edits`), locking (`lock`), and the sidebar with its people, label and milestone pickers, in a centred page column. |
  | `screens::actions`, `checks`, `screens::inbox`, `desktop_notifications` | Workflow runs, jobs, steps and logs (`LogView` in `lycoris-ui`), the checks of a commit, the "Run workflow" form, artifact downloads (streamed to disk, shown in the task centre) and deployment reviews; a run's detail is keyed by repository and run, so runs of repositories that aren't added open too; the Inbox of notifications with its pull request dashboard segment, and desktop notifications. |
  | `blame`, `file_history` | Full-window sheets over any screen: a file at a commit with who last changed each line (`CodeView` with a gutter filled as git reports chunks, one redraw per frame), and the commits that changed a file or a line range beside each commit's diff of it. Closing a sheet interrupts its read. |
  | `screens::code`, `browse`, `screens::releases` | The Code screen: a commit's file tree read one level at a time, the file viewer, the README with the About column, "Go to file", the revision picker and code search, opened anywhere through the `browse::OpenCode` action. It sits in the sidebar's Repository group, since it needs only the clone. The Releases screen sits in the GitHub group. |
  | `review`, `compare`, `search`, `hovercards`, `drag`, `forks` | Review threads, the pending review and suggestions (new line and range comments start in the pull request's Files tab, `screens::pull_requests::detail::files::comment`; a comment whose send got no clear answer is looked up on GitHub before it is handed back); the compare sheet; the cross-repository Search screen; hover cards; dragging rows in History, the rebase editor and the repository switcher; "Fork and push" and "Sync fork". |
  | `item_row`, `github_status` | The list row every GitHub list shares; the status-bar notes for offline and rate-limited states. |
  | `cli`, `single_instance`, `background` | `--version` and `--help`, the argument parser (`cli::parse`), the router of a parsed command (`cli::route`: a path, `clone`, `pr`, `issue` or a GitHub URL) and the "Open GitHub URL…" dialog; the one-instance guard and its hand-over; running without a window when the user turned that on. |
  | `launch`, `ui_state` | The start-up wiring shared by `main` and the tests; the window, sidebar, last screen and pane widths remembered across launches. |
  | `repositories`, `integrations`, `screens::first_run` | Adding, cloning, creating and publishing repositories, the repository switcher, the gate a screen shows when its repository can't be read, first run, and launching editors, terminals and the file manager (a repository's own editor wins over the app-wide one; a file that could run as a program opens only after a confirmation). Without a folder-chooser portal, `repositories::path_dialog` takes a folder path as text. Under `repositories`: scanning a folder (`scan`), the repository settings sheet (`settings`: remotes, identity, account and editor, submodules), creating from a template (`template_dialog`) and the submodule monitor with its banner (`submodules`). |
  | `worktrees`, `lfs` | The worktree switcher and the new, move, remove and prune flows (a worktree is a repository entry like any other); the Git LFS banners and "Set up Git LFS". |
  | `patches`, `identity`, `screens::changes::notes` | Restoring a file from a commit, and patch files copied, saved and applied, each as one undoable job; the pure checks of what GitHub will make of a commit's email, co-authors and signing key; `CommitNotes`, the notes above the commit box, where only a blocking note disables Commit. |
  | `watch`, `launcher_badge` | The Watch dialog for a repository's subscription; the unread count sent to the dock as a `com.canonical.Unity.LauncherEntry` signal when it changes. |
  | `notices`, `active_repository`, `git_jobs` | Drawing banners, toasts and inline messages; following the active repository; queuing network jobs that authenticate through Lycoris. |
  | `commands`, `palette`, `keymap`, `settings`, `desktop_accent`, `reduced_motion`, `clock` | Every command with its title and availability, the command palette, the keymap file format and loader; applying appearance settings live, the desktop's accent colour from the settings portal for "Follow desktop", its "reduce motion" setting from there too, and the clock relative times are measured from (pinned in screenshot tests). |
  | `goto`, `panes`, `task_center`, `shortcuts`, `app_menu` | Go to anything (the palette's go-to mode, matched off the UI thread); pane registration with F6 cycling and keyboard resizing; the task centre's indicator and popover; the shortcut sheet; the F10 application menu, full screen and "Show logs". |
  | `custom_commands` | The user's own palette commands from `[[commands]]` in `settings.toml`: each runs in the active repository's folder on a thread of its own, outside the write queue, as an external task of the task centre |

  Every palette command is registered in `CommandRegistry`, and every action a key can trigger is a GPUI action declared next to the feature that handles it.
  Key bindings come from `assets/keymap/default.toml` merged with the user's `keymap.toml`.
  Both `keymap.toml` and `settings.toml` reload when they change on disk; a keymap that is not valid TOML is reported and the bindings that worked stay.
  The file formats and every key are in [docs/configuration.md](docs/configuration.md), the default bindings in [docs/keyboard-shortcuts.md](docs/keyboard-shortcuts.md) and the command line in [docs/command-line.md](docs/command-line.md).

### Support

- `lycoris-testkit`: scripted fixture repositories with a hermetic git environment, and helpers that parse git's own output to use git as the test oracle.
  `ToolPath` gives a test a `PATH` it controls: with a stand-in `git-lfs`, or provably without one.
- `xtask`: `cargo xtask tidy` (repository rules), `cargo xtask screenshot` (headless renders of every screen in both themes, the component gallery and the diff and code views), `cargo xtask licenses` (`THIRD-PARTY-NOTICES` from the dependency graph, with the license policy), `cargo xtask bench-fixtures` and `cargo xtask bench` (generated large repositories and the performance budgets measured against them, each row in its own process, history in `target/bench-history.jsonl`), `cargo xtask dist` (the release tarball) and `cargo xtask install` (into a prefix, and `--uninstall`).

## Data flow

One example shows the shape every feature follows: staging a single line from the diff.

1. In the Changes diff the user selects a line (L shows the selection gutter, Space toggles the line) and presses Enter.
   The key resolves to an action in the diff view's key context; the diff view turns it into an event, and the Changes screen handles it.
2. The screen builds a patch for the selected line with `lycoris-diff` and enqueues a job on the repository's write queue (`RepositoryModel::enqueue`).
   The handler returns at once; nothing runs on the UI thread.
3. The queue runs the job on a background thread: `lycoris-git` applies the patch to the index with `git apply --cached`.
   Had the operation been destructive, the queue would first have recorded an oplog entry so Ctrl+Z can restore the previous state.
4. When the job ends, the model refreshes what the job declared it may change (`Job::refreshes`, here the status) and publishes a new immutable snapshot.
   File-system events that arrived during the job are folded into that refresh.
   A fetch or push declares `RefreshScope::REFS`, so it re-reads branches and tags but not the working tree, and refs that read back equal keep their generation, so no screen reloads for a fetch that brought nothing.
5. Every view that follows the active repository re-derives its view-model from the snapshot (off the UI thread when that is expensive) and redraws: the file's checkbox turns mixed and the line leaves the unstaged diff.
6. A failure would have become one notice, placed where the action happened, with git's output behind "Details".

GitHub data follows the same pattern with the local cache in front: a view renders the cached response at once, `lycoris-state` revalidates it with a conditional request in the background, and the view redraws when the model changes.
Each screen's data is a `ScopeSync` (a cheap conditional REST probe gates the GraphQL fetch; polling stops while the screen or the window is hidden), and every change goes through `GitHubWrites`: shown at once, sent through one queue per account, rolled back with an inline error on failure, recorded so a change left at quit comes back as "Not sent" instead of being replayed.

## Architecture invariants

**Architecture Invariant:** engines (`lycoris-diff`, `lycoris-git`, `lycoris-github`, `lycoris-store`, `lycoris-markdown`, `lycoris-syntax`) do not depend on GPUI or on each other, except `lycoris-git` on `lycoris-diff`.
They are tested with plain `#[test]`.

**Architecture Invariant:** `lycoris-ui` knows nothing about repositories, GitHub or application state.
Components take plain data and callbacks; the diff and code views render the pure data types of `lycoris-diff` and `lycoris-syntax`.

**Architecture Invariant:** only `lycoris-app` knows about windows, actions and keybindings.
`lycoris-state` renders nothing.

**Architecture Invariant:** every subprocess is spawned by `lycoris-git`'s process runner: `GitCommand` for git, `ToolCommand` for other programs.
`std::process::Command::new` is a disallowed method everywhere else; the only exceptions are the test fixtures in `lycoris-testkit` and `xtask`.

**Architecture Invariant:** the UI thread does no I/O: no file reads, no `gix` calls, no subprocesses, no SQLite, no blocking locks.

**Architecture Invariant:** only `lycoris-github` talks to the network, and only `lycoris-store` writes application files.

**Architecture Invariant:** tokens never appear in argv, the environment, files or logs.

**Architecture Invariant:** colours, sizes and type styles come from `lycoris-theme`; no other crate writes a literal colour or a literal pixel size outside tests.

**Architecture Invariant:** tests never touch the network, the user's git configuration or the real XDG directories.

## Cross-cutting concerns

**Threading and cancellation.**
Engine calls run inside `cx.background_spawn`.
An entity keeps in-flight work in a `Task` field, and replacing that field cancels the old task, so the latest request wins.
Mutating git operations on one repository run through that repository's write queue; reads never wait for writes.
The queue has two lanes: a fetch runs beside local writes (staging and committing never wait for it), while a pull, a push, a destructive job or a job that touches remotes (removing one) waits for a running fetch, and a fetch waits for them.
Pull and push stop a running background fetch rather than queue behind it; background fetching never prompts for credentials and gives up after 5 minutes.
A destructive job's oplog entry is recorded before the job runs; when recording fails, the job does not run.
The operation log has 27 kinds of entry; staging and unstaging are the newest (they record index entries only, never the working tree), and a `git am` series that stopped is undone as a whole, like a rebase.
What the oplog does not cover is guarded another way: a forced worktree removal stashes the worktree's changes first (untracked files included), and an unforced one refuses while ignored files exist (`RemoveWorktreeOutcome::HasIgnoredFiles`), so the app asks before they are deleted.
File changes reach a repository through one app-wide inotify watcher: events are classified, debounced (150 ms trailing, 1 s at most) and held while that repository runs a job, whose own refresh covers them.

**Errors.**
Libraries return typed errors (`thiserror`); only `lycoris-app` and `xtask` use `anyhow`.
Expected states such as conflicts, rejected pushes or failing hooks are values, not errors.
Real failures become one non-modal notice and one log line.
Nothing panics outside tests.

**Caching.**
GitHub responses are stored with their ETag.
Screens render the cached rows immediately and revalidate in the background; a 304 costs nothing against the rate limit.
Old entries are evicted at start and once a day while the app runs (responses after 30 days, closed items' details and old workflow runs after 90, job logs beyond 256 MB, avatars beyond 32 MB); "Clear cache" and signing out drop rows together with the validators that vouch for them, so screens fetch again in full.

**Testing.**
Engines are tested against real temporary repositories, with git itself as the oracle.
The GitHub client is tested against recorded responses, replayed strictly: a request the recording does not answer, or a recorded answer nobody asks for, fails the test.
Entities and views are tested with GPUI's deterministic test context.
Every screen is rendered headlessly on the GPU to PNG in both themes; each render asserts the state it shows, and representative ones are compared with golden images.
Key screens are also rendered at the minimum window size and at 1280, 1920 and 2560 pixels wide.
A request-budget test replays a simulated hour over every GitHub screen and fails if the app asks GitHub for more than its schedule allows.
Scenario suites replay whole working sessions, alone and with several people sharing a remote.
`cargo xtask bench` measures the performance budgets against generated large repositories.
CI runs the tests on every pull request; the screenshot tests skip there, since they need a GPU, and run on the contributor's machine.
[docs/development.md](docs/development.md#the-checks) lists the checks and their commands.

## Glossary

| Code | UI |
| --- | --- |
| index | staged changes |
| worktree changes | changes |
| `HEAD` | current branch or commit |
| upstream | the remote branch a branch tracks |
| oplog entry | an undoable operation |
