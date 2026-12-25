# Keyboard shortcuts

Every default key binding, grouped by where it works.
The list follows `assets/keymap/default.toml`, the keymap compiled into the app.

Inside Lycoris, `Ctrl+/` (or `?` outside a text field) opens the shortcut sheet.
It shows the bindings as they are right now, your own changes included, and it is searchable.
The command palette (`Ctrl+K`) also shows each command's keys.

How to read the tables:

- **Keys** are written as on the keyboard: `Ctrl+Shift+Up`.
  A single letter such as `S` is the plain key.
- **Command** is the name the command palette uses, where the action is a palette command.
- **Action** is the name to use in `keymap.toml`.
- **Context** is the part of the window that must have focus.
  A binding also works in everything inside its context.

To change a binding, see [Configuration](configuration.md#key-bindings).

## Anywhere

These work in the whole window (context `Workspace`); the zoom keys, quit and `Ctrl+7` have no context at all.

### Application and window

| Keys | Command | Action |
| --- | --- | --- |
| `Ctrl+Q` | Quit Lycoris | `app::Quit` |
| `Ctrl+=` | Zoom in | `app::ZoomIn` |
| `Ctrl+-` | Zoom out | `app::ZoomOut` |
| `Ctrl+0` | Reset zoom | `app::ResetZoom` |
| `Ctrl+\` | Toggle sidebar | `workspace::ToggleSidebar` |
| `F5` | Refresh repository | `workspace::Refresh` |
| `Ctrl+,` | Open settings | `settings::Show` |
| `Ctrl+Alt+U` | Switch account | `accounts::ToggleAccountMenu` |
| `Ctrl+/`, `?` | Show keyboard shortcuts | `shortcuts::Show` |
| `F10` | Open application menu | `app::ApplicationMenu` |
| `F11` | Toggle full screen | `app::ToggleFullScreen` |

### Screens

Branches and Releases have no key of their own: use the sidebar or the palette ("Show branches", "Show releases").

| Keys | Command | Action |
| --- | --- | --- |
| `Ctrl+1` | Show changes | `changes::Show` |
| `Ctrl+2` | Show history | `history::Show` |
| `Ctrl+3` | Show pull requests | `screens::PullRequests` |
| `Ctrl+4` | Show issues | `screens::Issues` |
| `Ctrl+5` | Show workflow runs | `screens::Actions` |
| `Ctrl+6` | Show inbox | `inbox::Show` |
| `Ctrl+7` | Show code | `browse::Show` |
| `Ctrl+H` | Show stashes | `stashes::Show` |
| `Ctrl+Shift+K` | Search issues and pull requests | `search::Show` |

### Navigation and panes

| Keys | Command | Action |
| --- | --- | --- |
| `Alt+Left` | Go back | `navigation::GoBack` |
| `Alt+Right` | Go forward | `navigation::GoForward` |
| `Ctrl+K`, `Ctrl+Shift+P` | Command palette | `palette::Toggle` |
| `F6` | Focus next pane | `panes::NextPane` |
| `Shift+F6` | Focus previous pane | `panes::PreviousPane` |
| `Shift+F10`, `Menu` | Open context menu | `panes::ContextMenu` |
| `Ctrl+9` | Grow pane | `panes::GrowPane` |
| `Ctrl+8` | Shrink pane | `panes::ShrinkPane` |
| `Ctrl+P` | Go to anything | `goto::Toggle` |

### Repositories and worktrees

| Keys | Command | Action |
| --- | --- | --- |
| `Ctrl+T` | Switch repository | `repositories::Switch` |
| `Ctrl+N` | New repository… | `repositories::Create` |
| `Ctrl+O` | Add local repository… | `repositories::AddLocal` |
| `Ctrl+Shift+O` | Clone repository… | `repositories::Clone` |
| `Ctrl+Backspace` | Remove repository from list | `repositories::Remove` |
| `Ctrl+Shift+G` | View repository on GitHub | `repositories::OpenOnGitHub` |
| `Ctrl+Shift+A` | Open in editor | `integrations::OpenInEditor` |
| `` Ctrl+` `` | Open in terminal | `integrations::OpenInTerminal` |
| `Ctrl+Shift+F` | Show in file manager | `integrations::RevealInFileManager` |
| `Ctrl+Alt+W` | Switch worktree | `worktrees::Switch` |
| `Ctrl+Shift+W` | New worktree… | `worktrees::New` |

### Branches and sync

| Keys | Command | Action |
| --- | --- | --- |
| `Ctrl+Shift+B` | Compare with… | `compare::Open` |
| `Ctrl+B` | Switch branch… | `branches::Switch` |
| `Ctrl+Shift+N` | Create branch… | `branches::New` |
| `Ctrl+Shift+R` | Rename branch… | `branches::Rename` |
| `Ctrl+Shift+E` | Rebase current branch onto… | `branches::RebaseCurrent` |
| `Ctrl+Shift+D` | Delete current branch… | `branches::DeleteCurrent` |
| `Ctrl+Shift+Up` | Push | `sync::Push` |
| `Ctrl+Shift+Down` | Pull | `sync::Pull` |
| `Ctrl+Shift+T` | Fetch | `sync::Fetch` |
| `Ctrl+Shift+C` | Compare on GitHub | `branches::CompareOnGitHub` |
| `Ctrl+Alt+B` | Open branch on GitHub | `branches::OpenBranchOnGitHub` |

### Operations, stash and undo

`Ctrl+Shift+U` is also the Unicode entry key of IBus on many desktops; rebind it if the desktop takes it first.

| Keys | Command | Action |
| --- | --- | --- |
| `Ctrl+Shift+S` | Stash all changes | `stashes::StashAll` |
| `Ctrl+Z` | Undo | `undo::Undo` |
| `Ctrl+Shift+Z` | Redo | `undo::Redo` |
| `Ctrl+Shift+M` | Merge into current branch… | `operations::MergeIntoCurrent` |
| `Ctrl+Shift+H` | Squash merge into current branch… | `operations::SquashMerge` |
| `Ctrl+Shift+U` | Update from default branch | `operations::UpdateFromDefault` |

### Pull requests and issues

| Keys | Command | Action |
| --- | --- | --- |
| `Ctrl+R` | Create pull request… | `pull_requests::Create` |
| `Ctrl+Alt+P` | Preview pull request | `pull_requests::Preview` |
| `Ctrl+I` | New issue… | `issues::Create` |

## Command palette

Context `Palette`.
Go to anything (`Ctrl+P`) is the palette's go-to mode and uses the same keys.

| Keys | Command | Action |
| --- | --- | --- |
| `Down` | Next item | `menu::SelectNext` |
| `Up` | Previous item | `menu::SelectPrevious` |
| `Page Up` | First item | `menu::SelectFirst` |
| `Page Down` | Last item | `menu::SelectLast` |
| `Tab` | More actions for the selected row | `palette::SecondaryActions` |

## Keys like GitHub's

Single letters, so they never apply while a text field has the keyboard or a menu is open (there a letter picks a menu item).
`J` and `K` move like Down and Up; `G` then a letter shows a screen.

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `J` | Next item | `menu::SelectNext` | `InboxList && !TextInput && !(InboxList > Menu)`, `PullRequestList && !TextInput && !(PullRequestList > Menu)`, `IssueList && !TextInput && !(IssueList > Menu)`, `RunList && !TextInput && !(RunList > Menu)`, `ChangesList && !TextInput && !(ChangesList > Menu)`, `Releases && !TextInput && !(Releases > Menu)` |
| `K` | Previous item | `menu::SelectPrevious` | `InboxList && !TextInput && !(InboxList > Menu)`, `PullRequestList && !TextInput && !(PullRequestList > Menu)`, `IssueList && !TextInput && !(IssueList > Menu)`, `RunList && !TextInput && !(RunList > Menu)`, `ChangesList && !TextInput && !(ChangesList > Menu)`, `Releases && !TextInput && !(Releases > Menu)` |
| `J` | Next commit | `history::SelectNext` | `HistoryList && !TextInput && !(HistoryList > Menu)` |
| `K` | Previous commit | `history::SelectPrevious` | `HistoryList && !TextInput && !(HistoryList > Menu)` |
| `J` | Next row | `browse::SelectNext` | `CodeTree && !TextInput && !(CodeTree > Menu)` |
| `K` | Previous row | `browse::SelectPrevious` | `CodeTree && !TextInput && !(CodeTree > Menu)` |
| `G P` | Show pull requests | `screens::PullRequests` | `Workspace && !TextArea && !TextInput && !Menu`, `InboxList && !(InboxList > Menu) || IssueList && !(IssueList > Menu) || RunList && !(RunList > Menu)` |
| `G I` | Show issues | `screens::Issues` | `Workspace && !TextArea && !TextInput && !Menu`, `InboxList && !(InboxList > Menu) || IssueList && !(IssueList > Menu) || RunList && !(RunList > Menu)` |
| `G N` | Show inbox | `inbox::Show` | `Workspace && !TextArea && !TextInput && !Menu`, `InboxList && !(InboxList > Menu) || IssueList && !(IssueList > Menu) || RunList && !(RunList > Menu)` |
| `G A` | Show workflow runs | `screens::Actions` | `Workspace && !TextArea && !TextInput && !Menu`, `InboxList && !(InboxList > Menu) || IssueList && !(IssueList > Menu) || RunList && !(RunList > Menu)` |
| `G C` | Show code | `browse::Show` | `Workspace && !TextArea && !TextInput && !Menu`, `InboxList && !(InboxList > Menu) || IssueList && !(IssueList > Menu) || RunList && !(RunList > Menu)` |

## Changes

### File list

`Ctrl+Enter` continues an operation in progress (a merge, a rebase) when it can continue; otherwise it commits.

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Space` | Stage or unstage the selected files | `changes::ToggleStage` | `ChangesList` |
| `Enter` | Move into the file's diff | `changes::FocusDiff` | `ChangesList` |
| `Ctrl+A` | Select all files | `changes::SelectAll` | `ChangesList` |
| `Down` | Next item | `menu::SelectNext` | `ChangesList` |
| `Up` | Previous item | `menu::SelectPrevious` | `ChangesList` |
| `Home` | First item | `menu::SelectFirst` | `ChangesList` |
| `End` | Last item | `menu::SelectLast` | `ChangesList` |
| `Shift+Down` | Extend the selection down | `changes::ExtendNext` | `ChangesList` |
| `Shift+Up` | Extend the selection up | `changes::ExtendPrevious` | `ChangesList` |
| `Ctrl+Alt+A` | Stage all changes | `changes::StageAll` | `Changes` |
| `Ctrl+Alt+Shift+A` | Unstage all changes | `changes::UnstageAll` | `Changes` |
| `Ctrl+Shift+Backspace` | Discard all changes | `changes::DiscardAll` | `Changes` |
| `Delete`, `Backspace` | Discard the selection (undoable) | `changes::Discard` | `ChangesList` |
| `Ctrl+L` | Filter changed files | `changes::Filter` | `Changes` |
| `Ctrl+G` | Focus commit summary | `changes::FocusSummary` | `Changes` |
| `Ctrl+Enter` | Commit | `changes::Commit` | `ChangesList` |
| `Ctrl+Shift+Enter` | Commit and push | `changes::CommitAndPush` | `ChangesList` |
| `Ctrl+Enter` | Continue operation | `operations::Continue` | `ChangesList` |

### Commit box

Context `CommitEditor`.

| Keys | Command | Action |
| --- | --- | --- |
| `Ctrl+Enter` | Commit | `changes::Commit` |
| `Ctrl+Shift+Enter` | Commit and push | `changes::CommitAndPush` |
| `Alt+Up` | Recall an earlier commit message | `changes::RecallMessage` |

### Diff in Changes

Context `Changes > Diff`: keys the Changes screen adds to its diff.

| Keys | Command | Action |
| --- | --- | --- |
| `Delete`, `Backspace` | Discard the selection (undoable) | `changes::Discard` |
| `L` | Toggle line selection | `changes::ToggleLineSelection` |

### Conflicted files in Changes

Context `Changes > Conflicts`.
A conflicted file is resolved, not staged: these keys stage and discard nothing there, and the panel says how to resolve the file.

| Keys | Command | Action |
| --- | --- | --- |
| `Space` | Stage or unstage the selected files | `changes::ToggleStage` |
| `Delete`, `Backspace` | Discard the selection (undoable) | `changes::Discard` |

## Diff

Context `Diff`: the diff pane in any screen.

| Keys | Command | Action |
| --- | --- | --- |
| `Ctrl+F` | Find in diff | `diff_pane::Find` |
| `Alt+Z` | Toggle line wrapping in diffs | `diff_pane::ToggleWrap` |
| `Ctrl+Alt+V` | Toggle unified or split diff | `diff_pane::ToggleLayout` |
| `Ctrl+Alt+Down` | Next file | `diff_pane::NextFile` |
| `Ctrl+Alt+Up` | Previous file | `diff_pane::PreviousFile` |

The diff view itself adds these keys.
They are built into the component, not listed in `default.toml`.

| Keys | What it does |
| --- | --- |
| `Up`, `Down`, `Page Up`, `Page Down`, `Home`, `End` | Move the line cursor |
| `Shift+Up`, `Shift+Down` | Extend the line selection |
| `Space` | Select or deselect the lines under the cursor |
| `Enter` | Stage or unstage the hunk under the cursor |
| `Shift+Enter` | Stage or unstage the whole file |
| `Alt+Down`, `]` | Next hunk |
| `Alt+Up`, `[` | Previous hunk |
| `F3`, `Shift+F3` | Next and previous find match |
| `Ctrl+C`, `Ctrl+Insert` | Copy the selected text |

## Conflicts

### Conflicts panel

Context `Conflicts`.

| Keys | Command | Action |
| --- | --- | --- |
| `Ctrl+Enter` | Continue operation | `operations::Continue` |
| `Down` | Next item | `menu::SelectNext` |
| `Up` | Previous item | `menu::SelectPrevious` |
| `Alt+1` | Resolve with the current side | `conflicts::UseOurs` |
| `Alt+2` | Resolve with the incoming side | `conflicts::UseTheirs` |
| `Alt+3` | Mark conflict resolved | `conflicts::MarkResolved` |
| `Shift+Delete` | Resolve by deleting the file | `conflicts::DeleteFile` |
| `Enter` | Resolve in the conflict editor | `conflicts::OpenEditor` |

### Conflict editor

Context `ConflictEditor`.
Except for `F7` and `Shift+F7`, the keys do not apply while a block is being edited as text: the text field keeps Enter, `Ctrl+Z` and Esc.

| Keys | Command | Action |
| --- | --- | --- |
| `F7` | Next conflict | `conflict_editor::NextConflict` |
| `Shift+F7` | Previous conflict | `conflict_editor::PreviousConflict` |
| `Alt+1` | Use the current side for this conflict | `conflict_editor::TakeOurs` |
| `Alt+2` | Use the incoming side for this conflict | `conflict_editor::TakeTheirs` |
| `Alt+3` | Use both sides for this conflict | `conflict_editor::TakeBoth` |
| `Enter` | Edit this conflict by hand | `conflict_editor::EditBlock` |
| `Ctrl+Z` | Undo the last conflict choice | `conflict_editor::UndoChoice` |
| `Ctrl+Shift+Z` | Redo the last conflict choice | `conflict_editor::RedoChoice` |
| `Ctrl+S` | Save and mark resolved | `conflict_editor::SaveResolution` |
| `Esc` | Close the conflict editor | `conflict_editor::CloseEditor` |

## History

### Commit list

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Down` | Next commit | `history::SelectNext` | `HistoryList` |
| `Up` | Previous commit | `history::SelectPrevious` | `HistoryList` |
| `Shift+Down` | Extend the selection down | `history::ExtendNext` | `HistoryList` |
| `Shift+Up` | Extend the selection up | `history::ExtendPrevious` | `HistoryList` |
| `Home` | Jump to HEAD | `history::JumpToHead` | `HistoryList` |
| `Ctrl+C` | Copy commit SHA | `history::CopySha` | `HistoryList` |
| `Enter` | Move to the commit's files | `history::OpenFiles` | `HistoryList` |
| `Esc` | Back to the commit list | `history::Back` | `History` |
| `Ctrl+F` | Search commits | `history::SearchCommits` | `HistoryList` |
| `P` | Open the commit's pull request | `history::OpenCommitPull` | `HistoryList` |
| `F2` | Reword commit… | `history::Reword` | `HistoryList` |
| `S` | Squash into parent | `history::SquashIntoParent` | `HistoryList` |
| `F` | Fixup into parent | `history::FixupIntoParent` | `HistoryList` |
| `Delete` | Drop commit | `history::Drop` | `HistoryList` |
| `Alt+Up` | Move commit up | `history::MoveUp` | `HistoryList` |
| `Alt+Down` | Move commit down | `history::MoveDown` | `HistoryList` |
| `B` | Create branch at commit… | `history::CreateBranchHere` | `HistoryList` |
| `T` | Create tag at commit… | `history::CreateTagHere` | `HistoryList` |
| `Ctrl+Shift+G` | View commit on GitHub | `history::ViewOnGitHub` | `History` |

### Compare

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Down` | Next commit | `compare::SelectNext` | `CompareList` |
| `Up` | Previous commit | `compare::SelectPrevious` | `CompareList` |
| `Home` | Newest commit | `compare::SelectFirst` | `CompareList` |
| `End` | Oldest commit | `compare::SelectLast` | `CompareList` |
| `Right` | Next tab (Behind, Ahead, Files) | `compare::NextTab` | `Compare && !TextInput` |
| `Left` | Previous tab | `compare::PreviousTab` | `Compare && !TextInput` |
| `Enter` | Show the compared commit in History | `compare::ShowCommit` | `CompareList` |
| `Esc` | Close comparison | `compare::Close` | `Compare && !TextInput` |

### Rebase editor

Context `RebaseEditor`.

| Keys | Command | Action |
| --- | --- | --- |
| `P` | Pick the commit | `rebase_editor::Pick` |
| `R` | Reword the commit | `rebase_editor::Reword` |
| `E` | Stop after the commit to amend it | `rebase_editor::Edit` |
| `S` | Squash into the commit before | `rebase_editor::Squash` |
| `F` | Fixup into the commit before | `rebase_editor::Fixup` |
| `D` | Drop the commit | `rebase_editor::Drop` |
| `Alt+Up` | Move the commit up | `rebase_editor::MoveUp` |
| `Alt+Down` | Move the commit down | `rebase_editor::MoveDown` |
| `Ctrl+Enter` | Carry out the plan | `rebase_editor::Start` |
| `Esc` | Close without changing anything | `rebase_editor::Cancel` |

### Split commit

Contexts `SplitFiles` (the file list) and `SplitDiff > Diff` (the diff beside it).
In the diff, lines are selected as in Changes.

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Down` | Next file | `menu::SelectNext` | `SplitFiles` |
| `Up` | Previous file | `menu::SelectPrevious` | `SplitFiles` |
| `Space` | Put the file in the first commit, or take it out | `split_commit::ToggleSplitFile` | `SplitFiles` |
| `Enter` | Move to the file's diff | `split_commit::PreviewSplitFile` | `SplitFiles` |
| `Esc` | Back to the files | `split_commit::BackToFiles` | `(SplitDiff > Diff) && !TextInput` |

### Blame

Context `Blame`.
Enter, the single letters and Esc do not apply while the find or go-to-line field has focus.

| Keys | Command | Action |
| --- | --- | --- |
| `Enter` | Show this line's commit | `blame::ShowCommit` |
| `B` | Blame the version before this line's commit | `blame::BlamePrior` |
| `L` | History of the selected lines | `blame::LineHistory` |
| `Alt+Left` | Back to the later blame | `blame::Back` |
| `Ctrl+Alt+C` | Copy a link to these lines | `blame::CopyPermalink` |
| `Ctrl+F` | Find in the blamed file | `blame::Find` |
| `Ctrl+G` | Go to line in the blamed file | `blame::GoToLine` |
| `Esc` | Close blame | `blame::Close` |

### File history

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Down` | Next commit | `file_history::SelectNext` | `FileHistoryList` |
| `Up` | Previous commit | `file_history::SelectPrevious` | `FileHistoryList` |
| `Home` | First commit | `file_history::SelectFirst` | `FileHistoryList` |
| `End` | Last commit | `file_history::SelectLast` | `FileHistoryList` |
| `Enter` | Show the selected commit in History | `file_history::ShowCommit` | `FileHistoryList` |
| `B` | Blame the file at the selected commit | `file_history::Blame` | `FileHistoryList` |
| `Esc` | Close file history | `file_history::Close` | `FileHistory && !TextInput` |
| `Down` | Next file | `file_history::PickNext` | `FilePicker` |
| `Up` | Previous file | `file_history::PickPrevious` | `FilePicker` |

## Branches and stashes

### Branch switcher

Context `BranchSwitcher`.

| Keys | Command | Action |
| --- | --- | --- |
| `Enter` | Check out the selected branch | `branch_switcher::Checkout` |
| `Ctrl+Tab` | Next tab (Branches, Pull requests, Tags) | `branch_switcher::NextTab` |
| `Down` | Next item | `menu::SelectNext` |
| `Up` | Previous item | `menu::SelectPrevious` |
| `Ctrl+Enter` | Check out the selected pull request | `branch_switcher::CheckoutPullRequest` |

### Branches screen

Context `BranchList`.

| Keys | Command | Action |
| --- | --- | --- |
| `Enter` | Check out selected branch | `branches::CheckoutSelected` |
| `F2` | Rename selected branch… | `branches::RenameSelected` |
| `Delete` | Delete selected branch… | `branches::DeleteSelected` |
| `Down` | Next item | `menu::SelectNext` |
| `Up` | Previous item | `menu::SelectPrevious` |

### Stashes

Context `StashList`.

| Keys | Command | Action |
| --- | --- | --- |
| `Enter` | Apply stash | `stashes::ApplySelected` |
| `Delete` | Drop stash | `stashes::DropSelected` |

## Code

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Down` | Next row | `browse::SelectNext` | `CodeTree`, `CodePicker` |
| `Up` | Previous row | `browse::SelectPrevious` | `CodeTree`, `CodePicker` |
| `Right` | Expand the folder | `browse::Expand` | `CodeTree` |
| `Left` | Collapse the folder | `browse::Collapse` | `CodeTree` |
| `Enter` | Open the file or folder | `browse::Open` | `CodeTree` |
| `Esc` | Back to the tree | `browse::Back` | `CodeFile` |
| `Ctrl+Alt+C` | Copy a permalink | `browse::CopyPermalink` | `CodeFile` |
| `T` | Go to file… | `browse::GoToFile` | `Code && !TextInput` |
| `/` | Search code… | `browse::SearchCode` | `Code && !TextInput` |
| `Down` | Next result | `browse::NextResult` | `CodeSearch` |
| `Up` | Previous result | `browse::PreviousResult` | `CodeSearch` |
| `Alt+R` | Toggle regular expression | `browse::ToggleRegex` | `CodeSearch` |
| `Alt+C` | Toggle match case | `browse::ToggleCase` | `CodeSearch` |
| `Ctrl+Shift+G` | Open file on GitHub | `browse::OpenOnGitHub` | `Code` |
| `Ctrl+F` | Find in file | `browse::Find` | `CodeFile` |
| `Ctrl+G` | Go to line… | `browse::GoToLine` | `CodeFile` |
| `F3` | Next match | `diff::NextMatch` | `CodeFile` |
| `Shift+F3` | Previous match | `diff::PreviousMatch` | `CodeFile` |
| `Shift+Enter` | Previous match | `diff::PreviousMatch` | `CodeFind` |

## Pull requests

### List and dashboard

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Enter` | Open selected pull request | `pull_requests::Open` | `PullRequestList` |
| `Ctrl+Enter` | Check out selected pull request | `pull_requests::Checkout` | `PullRequestList` |
| `/`, `Ctrl+F` | Filter pull requests | `pull_requests::Filter` | `PullRequestList` |
| `Down` | Next item | `menu::SelectNext` | `PullRequestList`, `PullRequestFilter`, `PullRequestSections` |
| `Up` | Previous item | `menu::SelectPrevious` | `PullRequestList`, `PullRequestFilter`, `PullRequestSections` |
| `Tab` | Accept the suggestion | `pull_requests::AcceptCompletion` | `PullRequestFilter` |
| `Ctrl+Tab` | Next tab | `pull_requests::NextTab` | `PullRequestList`, `PullRequestFilter`, `PullRequestSections` |
| `Ctrl+Shift+Tab` | Previous tab | `pull_requests::PreviousTab` | `PullRequestList`, `PullRequestFilter`, `PullRequestSections` |
| `Ctrl+Shift+G` | Open pull request on GitHub | `pull_requests::OpenOnGitHub` | `PullRequestList` |

### Detail

The single letters never apply while a field, the composer or a menu has focus.

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Esc` | Back to the list | `pull_requests::Back` | `PullRequestDetail` |
| `Alt+1` | Show the conversation | `pull_requests::ShowConversation` | `PullRequestDetail` |
| `Alt+2` | Show the commits | `pull_requests::ShowCommits` | `PullRequestDetail` |
| `Alt+3` | Show the checks | `pull_requests::ShowChecks` | `PullRequestDetail` |
| `Ctrl+F` | Find in conversation | `conversation::Find` | `PullRequestDetail` |
| `Alt+4` | Show files changed | `pull_requests::ShowFiles` | `PullRequestDetail` |
| `Alt+Shift+Up` | Pull request above in the stack | `pull_requests::StackUp` | `PullRequestDetail` |
| `Alt+Shift+Down` | Pull request below in the stack | `pull_requests::StackDown` | `PullRequestDetail` |
| `V` | Mark file as viewed | `pull_requests::ToggleViewed` | `PullFiles && !TextArea && !TextInput && !Menu` |
| `Down` | Next item | `menu::SelectNext` | `PullCommits` |
| `Up` | Previous item | `menu::SelectPrevious` | `PullCommits` |
| `Enter` | Open the selected item | `menu::Confirm` | `PullCommits` |
| `Ctrl+C` | Copy commit SHA | `pull_requests::CopySha` | `PullCommits` |
| `F2` | Edit pull request title | `pull_requests::EditTitle` | `PullRequestDetail` |
| `C` | Comment on pull request | `pull_requests::Comment` | `PullRequestDetail && !TextArea && !TextInput && !Menu` |
| `N` | Next review thread | `review::NextThread` | `PullRequestDetail && !TextArea && !TextInput && !Menu` |
| `Shift+N` | Previous review thread | `review::PreviousThread` | `PullRequestDetail && !TextArea && !TextInput && !Menu` |
| `Ctrl+Shift+Enter` | Submit review | `review::SubmitReview` | `ReviewSubmit` |
| `Ctrl+Shift+G` | Open pull request on GitHub | `pull_requests::OpenOnGitHub` | `PullRequestDetail` |
| `R` | Review changes | `review::OpenReview` | `PullRequestDetail && !TextArea && !TextInput && !Menu` |
| `Shift+C` | Comment on lines | `pull_requests::CommentOnLines` | `PullFiles && !TextArea && !TextInput && !Menu` |

## Issues

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Ctrl+F` | Find in conversation | `conversation::Find` | `IssueDetail` |
| `Enter` | Open selected issue | `issues::Open` | `IssueList` |
| `/`, `Ctrl+F` | Filter issues | `issues::Filter` | `IssueList` |
| `Down` | Next item | `menu::SelectNext` | `IssueFilter` |
| `Up` | Previous item | `menu::SelectPrevious` | `IssueFilter` |
| `Tab` | Accept the suggestion | `issues::AcceptCompletion` | `IssueFilter` |
| `Ctrl+Enter` | Create the issue | `issues::SubmitIssue` | `IssueCreate` |
| `Esc` | Back to the list | `issues::Back` | `IssueCreate`, `IssueDetail` |
| `F2` | Edit issue title | `issues::EditTitle` | `IssueDetail` |
| `C` | Comment on issue | `issues::Comment` | `IssueDetail && !TextArea && !TextInput && !Menu` |
| `Ctrl+Shift+G` | Open issue on GitHub | `issues::OpenOnGitHub` | `IssueDetail`, `IssueList` |

## Conversations

The comment composer and the find field are shared by pull requests and issues.

### Composer

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Ctrl+Enter` | Send the comment | `conversation::Submit` | `Composer` |
| `Ctrl+B` | Bold | `conversation::Bold` | `Composer > TextArea` |
| `Ctrl+I` | Italic | `conversation::Italic` | `Composer > TextArea` |
| `Ctrl+K` | Insert a link | `conversation::InsertLink` | `Composer > TextArea` |
| `Ctrl+E` | Code | `conversation::Code` | `Composer > TextArea` |
| `Ctrl+.` | Insert a saved reply | `conversation::InsertSavedReply` | `Composer > TextArea` |
| `Enter` | Continue or end the list | `conversation::ContinueList` | `Composer > TextArea` |
| `Tab` | Indent the list item | `conversation::IndentListItem` | `Composer > TextArea` |
| `Shift+Tab` | Outdent the list item | `conversation::OutdentListItem` | `Composer > TextArea` |

### Find in a conversation

Context `ConversationFind`.

| Keys | Command | Action |
| --- | --- | --- |
| `Enter`, `F3` | Next match | `conversation::FindNext` |
| `Esc` | Close find | `conversation::CloseFind` |
| `Shift+Enter`, `Shift+F3` | Previous match | `conversation::FindPrevious` |

### Completion lists

While the `#`, `@` or `:` list is open in the commit box, or the `@` or `#` list in a composer, these keys move in the list instead of the text (contexts `CommitEditor && completing > TextInput`, `CommitEditor && completing > TextArea` and `Composer && completing > TextArea`).

| Keys | Command | Action |
| --- | --- | --- |
| `Down` | Next suggestion | `conversation::NextCompletion` |
| `Up` | Previous suggestion | `conversation::PreviousCompletion` |
| `Enter`, `Tab` | Accept the suggestion | `conversation::AcceptCompletion` |
| `Esc` | Close the suggestions | `conversation::DismissCompletion` |

## Actions

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Enter` | Open selected run | `actions::Open` | `RunList` |
| `/`, `Ctrl+F` | Filter workflow runs | `actions::Filter` | `RunList` |
| `Ctrl+F` | Find in the log | `log_view::Find` | `LogView` |
| `Ctrl+E` | Next error | `log_view::NextError` | `LogView` |
| `Ctrl+Shift+G` | Open run on GitHub | `actions::OpenOnGitHub` | `RunJobs`, `LogView`, `RunList` |

## Releases

Context `Releases`.
Enter opens the release under the cursor on GitHub.

| Keys | Command | Action |
| --- | --- | --- |
| `Ctrl+Shift+G` | Open releases on GitHub | `releases::OpenOnGitHub` |
| `D` | Download release file… | `releases::DownloadFile` |
| `Down` | Next item | `menu::SelectNext` |
| `Up` | Previous item | `menu::SelectPrevious` |
| `Enter` | Open the selected item | `menu::Confirm` |

## Inbox

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Enter` | Open notification | `inbox::Open` | `InboxList` |
| `E` | Mark notification as done | `inbox::Done` | `InboxList` |
| `Shift+I` | Mark notification as read | `inbox::MarkRead` | `InboxList` |
| `S` | Save notification for later | `inbox::Save` | `InboxList` |
| `M` | Unsubscribe from thread | `inbox::Unsubscribe` | `InboxList` |
| `X` | Select or deselect the thread | `inbox::ToggleSelect` | `InboxList` |
| `Shift+Down` | Extend the selection down | `inbox::ExtendNext` | `InboxList` |
| `Shift+Up` | Extend the selection up | `inbox::ExtendPrevious` | `InboxList` |
| `Alt+1` | Show unread notifications | `inbox::ShowUnread` | `Inbox` |
| `Alt+2` | Show all notifications | `inbox::ShowAll` | `Inbox` |
| `Alt+3` | Show participating notifications | `inbox::ShowParticipating` | `Inbox` |
| `Alt+4` | Show saved notifications | `inbox::ShowSaved` | `Inbox` |
| `Ctrl+Shift+G` | Open notification on GitHub | `inbox::OpenOnGitHub` | `InboxList` |

## Search

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Down` | Next item | `menu::SelectNext` | `Search` |
| `Up` | Previous item | `menu::SelectPrevious` | `Search` |
| `Enter` | Accept the suggestion, open the result, or search | `search::Confirm` | `Search` |
| `Tab` | Accept the suggestion | `search::AcceptCompletion` | `Search > TextInput` |

## Other

| Keys | Command | Action | Context |
| --- | --- | --- | --- |
| `Ctrl+F` | Search settings | `settings::Search` | `Settings` |
| `Esc` | Cancel the drag | `drag::Cancel` | `Dragging` |
| `Alt+Up` | Move the repository up | `repositories::MoveRepositoryUp` | `RepositorySwitcher` |
| `Alt+Down` | Move the repository down | `repositories::MoveRepositoryDown` | `RepositorySwitcher` |

## Text fields, menus and dialogs

Text fields use the usual editing keys: arrows, `Ctrl+Left` and `Ctrl+Right` by word, `Home` and `End`, Shift to select, `Ctrl+A`, `Ctrl+C`, `Ctrl+X`, `Ctrl+V`, `Ctrl+Z` and `Ctrl+Shift+Z` (or `Ctrl+Y`).
In a multi-line field, `Enter` starts a new line and `Ctrl+Enter` confirms.

Menus and lists take `Up`, `Down`, `Home`, `End`, `Enter` and `Esc`.

In a dialog, `Tab` and `Shift+Tab` move between its controls, `Enter` or `Ctrl+Enter` confirms and `Esc` cancels.
