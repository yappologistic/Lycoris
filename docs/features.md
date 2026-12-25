# Features

A tour of Lycoris by area.
Keys are the defaults; [Keyboard shortcuts](keyboard-shortcuts.md) has the full list.

- [The window](#the-window)
- [Appearance](#appearance)
- [Changes and commit](#changes-and-commit)
- [Diffs](#diffs)
- [History](#history)
- [Branches and tags](#branches-and-tags)
- [Sync](#sync)
- [Operations and conflicts](#operations-and-conflicts)
- [Stashes](#stashes)
- [Undo](#undo)
- [Pull requests and review](#pull-requests-and-review)
- [Issues](#issues)
- [Actions](#actions)
- [Inbox](#inbox)
- [Code and Releases](#code-and-releases)
- [Worktrees, submodules and Git LFS](#worktrees-submodules-and-git-lfs)
- [Search and the command palette](#search-and-the-command-palette)
- [Integrations](#integrations)
- [Accounts, offline use and rate limits](#accounts-offline-use-and-rate-limits)

## The window

The sidebar lists the screens.
The repository screens are Changes (`Ctrl+1`), History (`Ctrl+2`), Branches, Stashes (`Ctrl+H`) and Code (`Ctrl+7`).
The GitHub screens are Pull requests (`Ctrl+3`), Issues (`Ctrl+4`), Actions (`Ctrl+5`) and Releases.
Inbox (`Ctrl+6`) and Settings (`Ctrl+,`) sit outside the two groups.
The GitHub screens need a repository with a GitHub remote and a signed-in account for its host.
Changes and Stashes show their counts in the sidebar.

The title bar holds the repository switcher (`Ctrl+T`), the branch switcher (`Ctrl+B`), the sync button and the current branch's pull request with its checks.
A repository's menu in the switcher copies its name (the alias, if it has one) or its clone URL, and "Move to trash…" sends the folder to the desktop's trash after a confirmation, from where it can be restored.
On a desktop without a folder-chooser portal, adding, locating or scanning for repositories asks for the folder's path as text (`~` is your home folder).
The status bar shows a summary of the screen, key hints, and a task list with running and finished operations: their progress, output, Cancel and Retry.
A commit held up by a slow hook can be cancelled there too: the hook gets the same signal as Ctrl+C in a terminal, nothing is committed, what was staged stays staged, and the message stays in its fields.
The window's title names the active repository ("widgets — Lycoris"), for taskbars, Alt+Tab and window rules.

`F6` moves between panes, `Alt+Left` and `Alt+Right` go back and forward, and `Ctrl+\` hides the sidebar.
As on GitHub, `J` and `K` move through lists, and `G` then a letter shows a screen: `G P` pull requests, `G I` issues, `G N` inbox, `G A` Actions, `G C` code.

Lycoris remembers the window's size and place, whether the sidebar is collapsed, the screen each repository showed last, and the width of each pane.
It also keeps a few view choices, such as the file tree in Changes and the graph in History.

## Appearance

- 42 colour themes, 21 dark and 21 light; the light and the dark theme are chosen separately (Settings → Appearance).
- The font pickers show each font's name in that font.
- See [Configuration](configuration.md#themes) for the theme names.
- Short, quiet transitions; menus, the palette, selecting, staging and moving between screens are instant.
  When the desktop asks for less motion (GNOME: Settings → Accessibility → Reduce Animation), nothing moves.

## Changes and commit

**Changes** (`Ctrl+1`) shows the working tree.

- The changed files show as a list or a folder tree.
- Staging works directly on git's index: whole files, hunks, or single lines from the diff.
- One list with checkboxes, or separate staged and unstaged sections (Settings → General, "Staging").
- Discarding is undoable, and so are staging and unstaging.
- "Ignore only for me" in a file's menu adds it to `.git/info/exclude`, which is neither shared nor committed.
  Untracked folders collapse to one row.
- A file can be restored to its version in any commit, and that is undoable too.
- Double-click a file to open it in your editor.
- When nothing is left to commit, Changes offers the next step: publish the branch, pull, push, or create its pull request.

**The commit box** has a summary and a description.

- Amend, co-authors, commit templates, and recall of earlier messages (`Alt+Up`).
- Signing as configured in git.
- A failing hook or signing error is shown in place with its output.
- The message completes `#` issues and pull requests, `@` people and `:` emoji from what is already cached.
- `Ctrl+Enter` commits; `Ctrl+Shift+Enter` commits and pushes.
- You can start the next message while a commit runs: what you typed since stays in the fields.
- A message you are writing is not lost when Amend, "Undo last commit" or a recalled message needs the fields.
  It comes back when you turn Amend off, after the next commit, or at once with "Switch to it".

Notes above the commit box say what GitHub will make of the commit:

- an email address your account does not have, with a button to use the noreply address;
- a co-author GitHub does not know;
- a signing key missing from your account;
- a protected branch, with "Create a branch and commit there";
- staged files over GitHub's size limits, with "Track with LFS".

A file over 100 MB blocks the commit only in a repository on GitHub; elsewhere the note is a warning.
The two most serious notes show; the rest wait behind "more notes".
Lycoris asks GitHub about your account only once the commit box is used.

## Diffs

The same diff view is used everywhere a diff shows.

- Unified and split layouts (`Ctrl+Alt+V`).
- Syntax highlighting for 30 languages, and word-level highlighting inside changed lines.
- Find (`Ctrl+F`), expandable context, line wrapping (`Alt+Z`), and whitespace and tab-width options.
- Clear placeholders for binary files, submodules, mode changes and Git LFS pointers.
- Changed images compare side by side, with a swipe handle, or as an onion skin.
- A file with bidirectional Unicode control characters gets a warning above its diff, as on GitHub: such text can read differently from how a compiler reads it.

From a diff's more menu you can copy the file's path, copy a link to the line on GitHub, open the file in your editor at the line, open it in an external diff tool, and copy the selection as a patch.

Right-clicking a line or a hunk header opens a menu for it: copy the selected text or the line, blame the line or show its history, open the file in your editor at it, and copy a link to the line or open it on GitHub.
`Shift+F10` or the `Menu` key opens the same menu for the line under the cursor.
In **Changes** the menu also stages or unstages the line, the checked lines or the hunk, and discards them after asking.
In a pull request it starts a comment on the line.

## History

**History** (`Ctrl+2`) is the commit list with its graph.
The graph stays readable with thousands of branches.

- Every branch line is drawn, however many branches run side by side.
  The graph takes at most 40% of the list's width: past that its lanes move closer together, and when they still do not fit, the graph scrolls sideways.
- Scroll the graph with a sideways swipe, or with `Shift` and the mouse wheel over it.
  A fade at either edge shows that lanes are out of view there, and lines to them run to that edge.
- Selecting a commit brings its lane into view.

- Commit details with their diffs.
  Several selected commits show one combined diff.
- Commit actions: create a branch or tag, check out, revert, cherry-pick, reset, reword, squash, fixup, reorder and drop.
  On a tagged commit, the menu also copies the tag name or deletes the tag (undoable).
- An interactive rebase editor for longer edits ("Edit history from here…").
  Commits can also be dragged to reorder or squash them.
- "Split commit…" makes two commits of one.
  Choose the files, hunks or lines of the first commit and write both messages; the rest becomes the second commit, and the commits above follow.
  The author, the date and your uncommitted changes stay as they are, and one undo puts everything back.
  A merge commit cannot be split.
- Search (`Ctrl+F`) finds commits by message, author, SHA, path or changed text.
- Compare (`Ctrl+Shift+B`) shows the commits and files between any two branches, tags or commits.
- A file has its own history across renames, line history, and blame.
  A commit's menu in file history shows it in History, opens blame at that commit, or copies its SHA.
- A file in a commit's details has a menu: open it in your editor, show it in the file manager, its history, blame, or its page on GitHub.
- You can amend an older commit, move unpushed commits to a new branch, cherry-pick onto another branch, squash-merge a branch (`Ctrl+Shift+H`) and update from the default branch (`Ctrl+Shift+U`).
- Commits can be copied or saved as a patch.
  A patch or mailbox file is applied after a preview of what it changes.
  A mailbox that would overwrite local changes to its files is refused before it starts, and the notice names those files, with "Stash and retry".

## Branches and tags

- The branch switcher (`Ctrl+B`) has tabs for branches, pull requests and tags.
  A row's menu (right click or `Shift+F10`) checks out, renames, deletes, copies the name or the link, or opens the branch on GitHub.
- "Delete current branch…" (`Ctrl+Shift+D`) switches to the default branch and deletes the one you were on; one undo brings it back.
- The Branches screen has pins and sorting, rename, delete (undoable), upstream tracking and the pull request of each branch.
- Rebase the current branch onto another (`Ctrl+Shift+E`), or merge another branch into it (`Ctrl+Shift+M`).
- "Clean up branches…" lists merged and gone branches.
- Tags can be created, pushed and deleted.
- Ref namespaces you do not want to see can be hidden (Settings → Git, "Hidden refs").

## Sync

One button publishes, pushes, pulls or fetches as needed.
The keys are `Ctrl+Shift+Up` (push), `Ctrl+Shift+Down` (pull) and `Ctrl+Shift+T` (fetch).

- Background fetching runs every 10 minutes by default.
  It is held back while the desktop's power saver is on, unless you turn that off.
  It never asks for a password: a remote that needs one fails quietly, and the sync button says why.
  It gives up after 5 minutes.
- A repository with several remotes fetches them all at once.
- Fetching runs beside your local work: staging, committing and other local operations never wait for it.
  Pull and push stop a background fetch instead of waiting behind it.
- After a fetch or push, only the branches and tags are read again; the working tree is not.
- A network operation whose transfer stalls for 60 seconds gives up, unless git's `http.lowSpeedLimit` or `http.lowSpeedTime` is set.
- A push goes where `git push` without arguments would send it: to `branch.<name>.pushRemote`, else `remote.pushDefault`, else the remote the branch tracks; there it updates the branch it tracks, or a branch of its own name when that is another remote or `push.default` is `current` or `matching`.
- When that branch is named differently from yours, the sync button says where the push goes ("Push to origin/main").
  Before such a push lands on the remote's default branch, or on a branch Lycoris already knows GitHub's rules protect, it asks first, for Commit and Push too:
  "Push as new branch" publishes the branch under its own name and tracks it from then on, and "Push to origin/main" pushes there.
  That second choice is remembered for the branch in the repository's git config, so the question comes back only if the destination changes.
- A rejected push is explained in plain words.
- Force push first checks that it would not delete commits you never had, and names them if it would.
  It then offers to pull them first, or to merge them when the branch it would replace is not the one you pull from.
- You can push to another remote or branch ("Push to…"; the refspec is shown first), fork and push when you have no write access, and sync a fork.
- Refusals from GitHub come with the way out: branch rules, detected secrets (remove them, or bypass with a reason) and a private email address.

## Operations and conflicts

Merges, rebases, cherry-picks, reverts and patch series in progress show a banner with continue, skip and abort.

Conflicted files are listed with what happened to each.
For each file you get a diff that shows the conflict markers, one-click choices named after the branches involved, and a button to open your editor or your merge tool.

The built-in conflict editor (`Enter` on a conflicted file) resolves a file block by block: the current side, the incoming side, both, or your own edit, with the base on request.

While an operation is in progress, commands that would tangle with it say so instead of running: switching branches and "Undo last commit" ask you to finish or abort it first, and during a merge "Discard all changes" points to aborting the merge, since discarding everything would record the other branch as merged without its changes.
"Amend last commit" is unavailable while a merge, a stopped cherry-pick or revert, or a rebase stopped on conflicts still waits for its commit: the commit below it is not the one you mean to amend. At a rebase's `edit` stop it works as usual. An amend replaces only the commit whose message the composer loaded when Amend was turned on, also after a restart: if another commit was made since (in a terminal, for instance), nothing is amended and a notice says to turn Amend off and on again.

Undoing a merge commit ("Undo last commit", or `Ctrl+Z` after the commit that concluded a merge) puts the merge back in progress with its result staged, so committing again makes the merge again and Abort drops it.

## Stashes

- Stash everything (`Ctrl+Shift+S`), with an optional message, or only chosen files or the staged changes.
- The Stashes screen (`Ctrl+H`) shows each stash with its diffs, untracked files included.
- Apply, pop, drop, or turn a stash into a branch.

## Undo

`Ctrl+Z` undoes local operations and `Ctrl+Shift+Z` redoes them.
That covers staging and unstaging, commits, discards, ignores, branch and tag changes, checkouts, resets, merges, rebases, history edits, cherry-picks, reverts, restored files, applied patches, and stash apply, pop and drop.

"Show undo history" in the palette lists the operations with their times and goes back to any of them.

## Pull requests and review

**Pull requests** (`Ctrl+3`) lists the repository's pull requests with filters and search.
A dashboard collects the ones that need you across repositories, and you can save your own filters and dashboard sections.

A pull request opens in the app with four tabs: conversation (`Alt+1`), commits (`Alt+2`), checks (`Alt+3`) and files (`Alt+4`).
In a window less than 640 px high, the header of a pull request or an issue is compact: the back button sits beside the title, and the title stays on one line.

- Comment, react, and edit the title and description.
- In a pull request you opened from a fork, "Allow edits from maintainers" can be changed from the sidebar; it is on by default when you create one.
- Set reviewers, assignees, labels and milestone.
- Dismiss an approval or a change request, with the reason GitHub shows in its place, from the review's `⋯` menu when you may write to the repository.
- Mark it ready, close or reopen it, lock it, and check it out, also into a worktree of its own.
- A check from another app expands to its title, summary and text.
- Commit statuses, which some services report instead of checks, are listed with the checks: the context, the service's description and a link to its page.

**Review** happens in the Files tab:

- viewed ticks per file (`V`);
- comments on lines and ranges, and threads you can resolve;
- a new comment on a line or range: `Shift+C` (with `Shift+Up` and `Shift+Down` to widen it), the `+` in the gutter, a drag over the line numbers, or "Comment on lines" in the diff's menu;
- "Add review comment" (`Ctrl+Enter`) adds it to your pending review, and "Add single comment" posts it at once while no review is pending;
- "Suggest change" proposes new text for the lines, on the new side of the diff;
- a pending review, submitted as approve, request changes or comment (`R` opens "Review changes");
- suggested changes you can apply.

The commit picker shows all commits, one commit, several in a row, or everything since your last review.
You can comment in each of these views.
GitHub takes comments only on the latest version of the lines a pull request changes, so Lycoris finds your line there and sends the comment for it.
When a later commit changed the line, or the pull request as a whole does not change it, the reason shows under the line and nothing is sent.
Threads and pending comments show in these views where their line is certain.
A draft stays with the view it was written in.

**The merge box** shows what blocks a merge and merges with the methods the repository allows.
It also handles auto-merge, the merge queue, updating the branch and deleting it afterwards.
"Merge pull request…" in the palette opens the same confirmation while GitHub allows the merge.
When the pull request conflicts with its base, "Resolve conflicts" (also in the palette) checks out its branch at the latest commit, merges the latest base into it and opens the conflict editor.
Uncommitted changes are stashed only after you agree.
Once the merge is concluded, or when it had no conflicts after all, "Push to pull request" is offered; nothing is pushed by itself.
A local branch that has diverged from the pull request is checked out but not merged into, and "Pull" is offered.
When the repository is not in Lycoris, the conflicts open on GitHub and you can clone it.
On a merged pull request, "Revert" asks first, then opens GitHub's revert pull request and shows it.

**Stacked pull requests** are pull requests that build on each other, on github.com and on servers that have them.
A list row says "Stack 2/3", and the pull request shows every layer with its state above the merge box; `Alt+Shift+Up` and `Alt+Shift+Down` open the one above or below.
GitHub merges a stacked pull request together with every open one below it: the merge box names them, and names the one that blocks the others.
Auto-merge is offered only for one with no open pull request below it.
A new pull request whose base is the branch of another open one goes on top of it unless you turn that off, and an existing one can be stacked the same way from its page.
This works for a branch in the same repository, not for one from a fork.
"Dissolve stack…" takes a stack apart; its pull requests stay open.
When a branch of the stack lacks commits of the one below, Lycoris says so.
With the clone open and the top branch checked out, "Rebase onto …" fetches, then opens the rebase dialog; the result is never pushed by itself.

**Conversations** have find (`Ctrl+F`), saved replies (`Ctrl+.`) and each comment's edit history.
Unsent comments survive a restart.
A line comment refused by GitHub comes back under its lines with its text and the reason.
When the pull request got new commits since the lines were read, a line comment is not sent and its text stays.
When a comment gets no clear answer (a time-out or a server error), Lycoris reads the pull request again: a comment that arrived shows as GitHub has it, and one that did not comes back with a note that it may not have been sent.
Images and videos can be attached once you turn uploads on in Settings → Accounts; this works on github.com only.

In the pull request, issue, run and Inbox lists, Ctrl+click opens the item on GitHub instead of in the app.

**Creating** a pull request (`Ctrl+R`) offers templates, reviewers, draft, and a preview of its commits and diff.
The current branch's pull request and its checks sit in the title bar.

## Issues

**Issues** (`Ctrl+4`) lists, filters and opens the repository's issues.

- Create an issue (`Ctrl+I`), with templates.
  A title and text you leave unsent are there when you open it again, also after a restart.
  The answers in an issue form stay while you look at another repository or issue, but not after a restart; `Esc` leaves a form with answers open.
- Comment, close with a reason, reopen and lock.
- Subscribe to an issue's notifications or unsubscribe, and assign yourself while nobody is assigned, from its sidebar; a pull request has both too.
- Rename an issue in place: click its title or press `F2`.
- Create a branch for an issue, linked on GitHub when you may.
- Pin an issue above the list, or unpin it, from its `⋯` menu or the palette when you may write to the repository; GitHub keeps at most three pinned.
- Issue types, pinned issues, sub-issues, dependencies and field values are shown.
  The arrow keys reach the pinned issues too.

## Actions

**Actions** (`Ctrl+5`) shows workflow runs with their jobs and steps.

- Logs with colours, search (`Ctrl+F`) and jumps between errors (`Ctrl+E`); step logs while a job runs.
- Once a job finishes, "Copy log" and "Save log…" (to your Downloads folder) sit above its log.
- A run's menu copies its link, and offers "Cancel run" while it runs, when you may write to the repository.
- Re-run failed or all jobs, cancel, and approve a run.
- Run a workflow with its inputs.
- Download artifacts, review a waiting deployment, and look at earlier attempts.
  Re-run and cancel always act on the latest attempt.
- `F5` also reads a finished job's log again that could not be loaded.

## Inbox

**Inbox** (`Ctrl+6`) holds your GitHub notifications.

- One click opens a notification.
- Mark done (`E`, with undo), mark read (`Shift+I`), save (`S`) and unsubscribe (`M`).
- "Mark all as read" can be undone while its notice shows.
- A row's menu (right click or `Shift+F10`) opens it here or on GitHub, copies its link, marks it read or done, saves it, or unsubscribes.
- Views for unread, all, participating and saved (`Alt+1` to `Alt+4`).
- Desktop notifications for review requests and mentions; activity on your own pull requests and finished workflow runs are opt-in.
- "Watch…" changes a repository's watch setting.
- The unread count shows on the app icon where the dock supports it.

Lycoris keeps running after the window closes, and starts at login, only when you turn that on (Settings → Notifications, "Background").

## Code and Releases

**Code** (`Ctrl+7`) shows the files of the repository at any branch, tag or commit, read from your clone.

- A file tree and a file viewer, with Markdown and image preview (PNG, JPEG, GIF, WebP, SVG, ICO and BMP).
- Images a README or Markdown file names by a path in the repository load from the commit shown.
  Badges and images from other sites come through GitHub's image proxy, as on GitHub, once you are signed in; nothing is fetched from those sites directly.
  This holds too for a README GitHub serves because your clone could not read its own (a partial clone, or a very large file).
- Links in a README or Markdown file to another file or folder of the repository open it in the Code screen at the same revision (`#L12` after a file opens it at that line); a link to a heading (`#install`) scrolls to it.
  Links to other sites open in the browser.
- The README with the repository's About facts and contributors.
- Go to file (`T`) and code search through `git grep` (`/`).
- Find in the open file (`Ctrl+F`, then `F3` and `Shift+F3`) and go to a line (`Ctrl+G`).
- Permalinks to a file or lines (`Ctrl+Alt+C`).
- A file with bidirectional Unicode control characters is shown under the same warning as in diffs.

**Releases** lists a repository's releases with their notes and assets.
Click an uploaded file to save it in your download folder; a file already there is never replaced.
The row counts while it downloads (with a cancel button), then shows the file in its folder.
Its menu has "Save as…" and its link, and `D` lists the files of the release under the cursor.
Files of private repositories work too. A source archive opens in the browser.
A release's menu opens it on GitHub, copies its link, copies its tag name, edits it or deletes it.
The arrow keys (or `J` and `K`) move between releases, and `Enter` opens the one under the cursor on GitHub.
Open it from the sidebar or with "Show releases" in the palette.

"New release" (in the screen's header, or "New release…" in the palette) creates a release, and a release's "Edit" button changes one:

- The tag: type one or pick one of your clone's tags.
  A tag your clone does not have is made on GitHub when the release is published, on the branch or commit you name (the default branch when left empty).
- A title and notes in Markdown, with Write and Preview tabs.
  "Generate notes" asks GitHub to list the pull requests merged since the previous release.
- "Save as draft" and "Pre-release".
  The button says what happens: "Publish release", "Save draft" or "Update release" (`Ctrl+Enter`).
- If GitHub refuses (a tag that already has a release, a target it does not know), the reason shows in the dialog and nothing is lost.
- Closing the dialog keeps what you typed. The next time it opens, the text is back, with a button to discard it.
  For a release that is already on GitHub, only the fields you changed come back; a line says so when one of them was changed on GitHub too.
- "Delete release" asks first; the release and its uploaded files go, the tag stays.
- Files: "Add files…", or drop them on the dialog.
  Each shows its size and progress, and can be cancelled, removed or replaced.
  An empty file, one of 2 GiB or more, and a name the release already has are refused with the reason.
- A release with files is saved as a draft first and published once every file is on GitHub.
  If one fails, the draft stays and says so; "Retry" sends only that file, or saves the form first if you changed it.
  While files are uploading, none can be added and none on the release can be removed.
  You can close the dialog: the upload goes on, and the task centre shows it.
  Uploads do not survive quitting: the draft stays with the files that arrived.

## Worktrees, submodules and Git LFS

**Worktrees.**
Each linked worktree is a repository entry of its own.
`Ctrl+Alt+W` switches between the worktrees of the active repository and `Ctrl+Shift+W` creates one.
Worktrees can be moved, removed and pruned.
Removing a worktree with uncommitted changes stashes them first, and Lycoris asks before a removal would delete ignored files.

**Submodules** can be initialized, updated and synced, and opened as repositories.
A banner says when they are out of date.

**Git LFS** works through `git lfs`, as on the command line.
A repository that uses it says so when the tool is missing or the repository is not set up, and offers "Set up Git LFS".

## Search and the command palette

- **Command palette** (`Ctrl+K` or `Ctrl+Shift+P`): every command, with its shortcut.
- **Go to anything** (`Ctrl+P`): jump to a repository, branch, tag, commit, file or pull request, or to a pasted GitHub link.
- **Search** (`Ctrl+Shift+K`): issues and pull requests across GitHub, with completion of the search qualifiers.
- **Your own commands**: name a command line in `settings.toml` and run it from the palette in the open repository, with its output in the task list ([how](configuration.md#commands)).
- **Shortcut sheet** (`Ctrl+/`): every key binding as it is right now, searchable.
- **Open GitHub URL…** in the palette opens a pasted pull request, issue, run, commit or file link in the app.

## Integrations

- **Editor** (`Ctrl+Shift+A`), **terminal** (`` Ctrl+` ``) and **file manager** (`Ctrl+Shift+F`) open the active repository.
  Lycoris finds the installed programs by itself; you can pick one or give your own command.
- A repository can have its own editor, which wins over the app-wide one.
- "Open with default app" asks first when the file could run as a program (an execute bit, a launcher, a script), since anyone can commit such a file.
- An **external diff tool** and **merge tool**, any tool `git difftool` and `git mergetool` know.
- **Open on GitHub** (`Ctrl+Shift+G`) opens what is in view: the pull request, issue, notification, run, commit, file or release shown, and otherwise the repository.
  The palette has an "Open … on GitHub" command for each of these, and "Open branch on GitHub" and "Compare on GitHub" for the current branch.
- The **command line**: `lycoris <path>`, `lycoris clone`, `lycoris pr`, `lycoris issue`; see [Command line](command-line.md).

Set these up in [Configuration](configuration.md#integrations).

## Accounts, offline use and rate limits

- Sign in through your browser, with the GitHub CLI's session, or with a personal access token; see [Getting started](getting-started.md#sign-in-to-github).
- GitHub Enterprise Server hosts, and GitHub Enterprise Cloud hosts with data residency (`<name>.ghe.com`), work too, with several accounts per host and one account per repository.
  On an older server that lacks newer GitHub features, issues and pull requests still open, without the sections that server cannot fill.
- Cached GitHub pages stay readable offline and refresh when the connection returns.
- GitHub's rate limits are respected and shown in the status bar.
- Markdown renders as GitHub does: tables, task lists, alerts, emoji shortcodes, the HTML GitHub allows, images, and math.
