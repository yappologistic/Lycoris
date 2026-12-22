# Configuration

Lycoris is configured through two plain TOML files and the Settings screen (`Ctrl+,`).
The Settings screen writes the same `settings.toml` you can edit by hand.

- [The files](#the-files)
- [Live reload](#live-reload)
- [settings.toml](#settingstoml)
- [Themes](#themes)
- [Fonts](#fonts)
- [Key bindings](#key-bindings)
- [Integrations](#integrations)
- [Per-repository settings](#per-repository-settings)
- [Environment](#environment)

## The files

| File | What |
| --- | --- |
| `$XDG_CONFIG_HOME/lycoris/settings.toml` | all settings |
| `$XDG_CONFIG_HOME/lycoris/keymap.toml` | your key bindings |

`$XDG_CONFIG_HOME` defaults to `~/.config`.
Neither file has to exist: without them the defaults apply.
`settings.toml` is created the first time a setting is saved, and "Open keymap file" in the command palette creates `keymap.toml` with a starter comment.

Saving from the Settings screen edits your file in place.
Comments, key order and formatting survive, and only the values that changed are rewritten.

## Live reload

Both files are watched, also when they are symbolic links to files kept elsewhere.
Save an edit and it applies within a moment, without a restart.
If the folder cannot be watched, the files are read again when the window gains focus.

Lycoris never refuses to start over a configuration file:

| Problem in `settings.toml` | What happens |
| --- | --- |
| A key this version does not know | kept as it is, and reported |
| A value of the wrong type, or an unknown choice | that key takes its default; the rest applies |
| A number outside its range | moved to the nearest allowed value |
| A `[[commands]]` entry that cannot be used | that command is left out and named in a notice; the others stay |
| The file is not valid TOML when Lycoris starts | the defaults load, the file stays as it is, and a notice says what is wrong until it is fixed |
| The file stops being valid TOML while Lycoris runs (an edit with a typo) | nothing changes: the settings in use stay, the file stays as it is, and a notice says what is wrong until it is fixed |

Lycoris never writes over or moves a `settings.toml` it cannot read.
Settings changed in the app meanwhile apply at once and are written to the file as soon as it is valid again; everything else in the file is kept.

A `keymap.toml` that is not valid TOML changes nothing: the bindings that worked stay, and a notice says what is wrong.
A single broken entry is skipped and named in the notice; the other entries load.

## settings.toml

Every key is optional.
The tables below give each key with its default.

The file starts with `version = 1`, the format version; leave it as it is.

### `[appearance]`

| Key | Default | Values and meaning |
| --- | --- | --- |
| `theme` | `"system"` | `"system"` follows the desktop's light or dark preference; `"light"`; `"dark"` |
| `dark_theme` | `"lycoris"` | the colour theme used while the appearance is dark; see [Themes](#themes) |
| `light_theme` | `"lycoris"` | the colour theme used while the appearance is light |
| `accent` | `"azure"` | `"azure"` (the theme's own accent), `"teal"`, `"indigo"`, `"pink"`, `"orange"`, `"slate"`, or `"desktop"` for the desktop's accent colour |
| `ui_font` | `"bundled"` | the interface font; see [Fonts](#fonts) |
| `ui_size` | `13.0` | interface text size in points, 12 to 16; zooming (`Ctrl+=`, `Ctrl+-`, `Ctrl+0`) changes this value |
| `code_font` | `"bundled"` | the font for diffs and code |
| `code_size` | `12.5` | code size in points, 11 to 18 |
| `ligatures` | `false` | programming ligatures in code outside diffs |
| `ligatures_in_diffs` | `false` | ligatures inside diffs too; only when `ligatures` is on |
| `colorblind_diffs` | `false` | diff colours without red and green (blue and orange) |
| `density` | `"default"` | `"compact"`, `"default"` or `"comfortable"`: the height of rows, panel headers and diff lines |
| `dates` | `"relative"` | `"relative"` (an age such as "3 hours ago"), `"absolute"` (a date and time) or `"both"` |
| `underline_links` | `false` | underline links in comments and descriptions |
| `thousands_separator` | `false` | write counts as `12,480` instead of `12480` |

### `[git]`

These are app-side preferences.
Your commit identity, signing and pull behaviour live in git's own configuration; Settings → Git edits them there.

| Key | Default | Values and meaning |
| --- | --- | --- |
| `default_branch` | `"main"` | the branch name for repositories you create in Lycoris |
| `clone_folder` | `"~/Desktop"` | the folder offered for clones; it follows the last folder you used. A leading `~` is your home folder |
| `hidden_refs` | five namespaces | ref namespaces kept out of branch lists, history and decorations, as full prefixes such as `"refs/wip/"`. The refs themselves are never touched. The default hides what other tools and Lycoris keep for themselves, `refs/lycoris/` among them. An empty list hides nothing. At most 64 entries are used |
| `update_from_default` | `"follow"` | how "Update from default branch" brings the default branch in: `"follow"` (rebase when git's `pull.rebase` is on, else merge), `"merge"` or `"rebase"` |

### `[behaviour]`

| Key | Default | Values and meaning |
| --- | --- | --- |
| `staging_mode` | `"simple"` | `"simple"`: one list with checkboxes; `"split"`: staged and unstaged sections |
| `stage_new_changes` | `false` | stage files that change while Lycoris is open |
| `ask_before_committing_hidden` | `true` | ask once before a commit includes staged files the list's filter hides |
| `on_switch_with_changes` | `"ask"` | what switching branches does with uncommitted changes: `"ask"`, `"bring"` (carry them along) or `"stash"` (stash them on the old branch) |
| `auto_fetch_minutes` | `10` | minutes between background fetches; `0` turns background fetching off |
| `pause_fetch_on_power_saver` | `true` | hold background fetches while the desktop's power profile is "power saver"; fetching by hand still works |

### `[diff]`

| Key | Default | Values and meaning |
| --- | --- | --- |
| `view` | `"unified"` | `"unified"` or `"split"` (old and new side by side) |
| `wrap` | `false` | soft-wrap long lines |
| `hide_whitespace` | `false` | ignore whitespace-only changes |
| `tab_width` | `4` | columns per tab, 1 to 16 |
| `intraline` | `true` | word-level highlights inside changed lines |

### `[integrations]`

| Key | Default | Values and meaning |
| --- | --- | --- |
| `editor` | `""` | the editor "Open in editor" uses; empty means the first known editor that is installed |
| `terminal` | `""` | the terminal "Open in terminal" uses; empty means the first known terminal that is installed |
| `diff_tool` | `""` | the tool "Open in diff tool" runs, by the name `git difftool --tool` takes, such as `"meld"`; empty offers the setting instead |

See [Integrations](#integrations) for the values.

### `[merge]`

| Key | Default | Values and meaning |
| --- | --- | --- |
| `tool` | `""` | the external merge tool the conflicts panel offers, by the name `git mergetool --tool` takes; empty offers none |

### `[github]`

```toml
[[github.hosts]]
host = "github.com"
client_id = ""
```

| Key | Default | Values and meaning |
| --- | --- | --- |
| `host` | `"github.com"` | a GitHub host name |
| `client_id` | `""` | the OAuth App client ID "Sign in with browser" uses on that host; empty means Lycoris's own app on github.com and no browser sign-in on other hosts |

Two more lists are written by the app when you save a filter.
They are left out of the file while empty.

- `[[github.saved_queries]]` (`name`, `query`): your own sections of the pull request dashboard.
  The query uses GitHub's search syntax, for example `is:open review-requested:@me org:octo-org`.
- `[[github.saved_views]]` (`list`, `name`, `query`): named filters of the pull request list (`list = "pulls"`) or the issue list (`list = "issues"`).

### `[notifications]`

Lycoris notifies only while its window is not focused, and never with a sound.

| Key | Default | Values and meaning |
| --- | --- | --- |
| `desktop` | `true` | desktop notifications at all; off silences every event below |
| `review_requests` | `true` | someone asked you, or a team of yours, for a review |
| `mentions` | `true` | someone mentioned you, or a team of yours |
| `my_pull_requests` | `false` | your own pull request was approved, had changes requested, got a comment or was merged |
| `workflow_runs` | `false` | a workflow run finished on a branch you pushed from Lycoris in the last day |

### `[background]`

| Key | Default | Values and meaning |
| --- | --- | --- |
| `keep_running` | `false` | keep running after the window closes, so inbox notifications keep arriving |
| `start_at_login` | `false` | start without a window at login; only has an effect while `keep_running` is on |

### `[uploads]`

| Key | Default | Values and meaning |
| --- | --- | --- |
| `enabled` | `false` | upload images and videos pasted or dropped into a comment. It uses GitHub's attachment service, which is not part of GitHub's public API and may stop working. github.com only |

### `[commit]` and `[worktrees]`

These two have no row in the Settings screen; set them in the file.

```toml
[commit]
emoji = "shortcode"    # what choosing an emoji in the commit message inserts: "shortcode" (:tada:) or "unicode"

[worktrees]
folder = ""            # where new worktrees go; see below
```

With `folder` empty, a new worktree goes beside the repository, in `<repository>-worktrees/<branch>`.
With a folder set, it goes in `<folder>/<repository name>/<branch>`; a leading `~` is your home folder.

### `[[commands]]`

Your own commands for the command palette (`Ctrl+K`), one entry each:

```toml
[[commands]]
name = "Run the tests"
run = "cargo test"

[[commands]]
name = "Deploy this branch"
run = '''./deploy.sh "$LYCORIS_BRANCH"'''
confirm = true         # ask first; off by default
```

`name` is the title in the palette: one line of at most 60 characters, and no two commands share one.
`run` is a command line for `/bin/sh`.
A key that is not one of these three makes the entry unusable, so a misspelt `confirm` never runs a command unasked.

A command runs in the folder of the repository that is open, with the environment your git hooks get.
It also gets these variables, empty when there is nothing to name:

| Variable | Value |
| --- | --- |
| `LYCORIS_REPOSITORY` | the repository's folder |
| `LYCORIS_BRANCH` | the current branch |
| `LYCORIS_COMMIT` | the commit shown in History while that screen is open, otherwise the current commit |
| `LYCORIS_FILE` | the file whose diff Changes or History shows, relative to the repository |

Put them in double quotes, as above: branch and file names can hold spaces and other special characters.
A command has no terminal and gets no input, so it cannot ask questions.

The task list shows a command's last lines while it runs, and Cancel stops it with everything it started.
Quitting Lycoris sends it the same signal as Ctrl+C; a command that ignores that signal keeps running.
Git work in the repository goes on meanwhile.
Commands come only from this file: nothing inside a repository can add or change one.

## Themes

`appearance.theme` chooses between light and dark, or follows the desktop.
`dark_theme` and `light_theme` choose which colour theme each of the two uses.
Pick them in Settings → Appearance, or write the key in the file.

Dark themes, for `dark_theme` (21):

| Theme | Key |
| --- | --- |
| Lycoris | `"lycoris"` |
| GitHub Dark | `"github-dark"` |
| One Dark | `"one-dark"` |
| Catppuccin Mocha | `"catppuccin-mocha"` |
| Gruvbox Dark | `"gruvbox-dark"` |
| Solarized Dark | `"solarized-dark"` |
| Ayu Mirage | `"ayu-mirage"` |
| Tokyo Night | `"tokyo-night"` |
| Rosé Pine | `"rose-pine"` |
| Night Owl | `"night-owl"` |
| Kanagawa Wave | `"kanagawa-wave"` |
| Everforest Dark | `"everforest-dark"` |
| Flexoki Dark | `"flexoki-dark"` |
| Tomorrow Night | `"tomorrow-night"` |
| Vitesse Dark | `"vitesse-dark"` |
| Iceberg Dark | `"iceberg-dark"` |
| Nightfox | `"nightfox"` |
| Horizon Dark | `"horizon-dark"` |
| Nord | `"nord"` |
| GitHub Dark Dimmed | `"github-dark-dimmed"` |
| Dracula | `"dracula"` |

Light themes, for `light_theme` (21):

| Theme | Key |
| --- | --- |
| Lycoris | `"lycoris"` |
| GitHub Light | `"github-light"` |
| One Light | `"one-light"` |
| Catppuccin Latte | `"catppuccin-latte"` |
| Gruvbox Light | `"gruvbox-light"` |
| Solarized Light | `"solarized-light"` |
| Ayu Light | `"ayu-light"` |
| Tokyo Night Light | `"tokyo-night-light"` |
| Rosé Pine Dawn | `"rose-pine-dawn"` |
| Light Owl | `"light-owl"` |
| Kanagawa Lotus | `"kanagawa-lotus"` |
| Everforest Light | `"everforest-light"` |
| Flexoki Light | `"flexoki-light"` |
| Tomorrow | `"tomorrow"` |
| Vitesse Light | `"vitesse-light"` |
| Iceberg Light | `"iceberg-light"` |
| Dayfox | `"dayfox"` |
| Horizon Bright | `"horizon-bright"` |
| Nord Light | `"nord-light"` |
| Alabaster | `"alabaster"` |
| PaperColor Light | `"papercolor-light"` |

A key this version does not know is kept in the file and shows Lycoris's own theme.

The accent colour is separate.
`accent = "azure"` keeps the theme's own accent; any other accent recolours it and keeps the theme's contrast.
`colorblind_diffs` works with every theme.

## Fonts

`ui_font` and `code_font` each take one of:

- `"bundled"`: the font shipped with the app, Inter for the interface and JetBrains Mono for code;
- `"desktop"`: the desktop's configured interface or monospace font;
- any other text: the name of an installed font family, such as `"Fira Code"`.
  The bundled font is used when that family is missing.

Settings → Appearance has a picker for each, which shows every installed family's name in that family.

```toml
[appearance]
ui_font = "desktop"
code_font = "Fira Code"
code_size = 13.0
ligatures = true
```

## Key bindings

`keymap.toml` uses the same format as the built-in keymap, a list of `[[binding]]` tables:

```toml
[[binding]]
keys = "ctrl-shift-s"            # one keystroke, or a space-separated sequence
action = "stashes::StashAll"     # the action's full name, or "none"
context = "Workspace"            # optional: where the binding works
```

- **Rebinding replaces.** When your file binds an action, all of that action's default bindings are dropped.
- **Disabling.** An entry with `action = "none"` makes its keys do nothing in that context.
- **Context.** Without a context the binding is global.
  With one, it works while focus is inside that part of the window.
  `"Changes > Diff"` means a diff inside the Changes screen, and `!TextInput` excludes a context.

Keys are written in lower case and joined with `-`: `ctrl-k`, `ctrl-shift-up`, `alt-1`, `f6`, `escape`, `shift-n`.

[Keyboard shortcuts](keyboard-shortcuts.md) lists every default binding with its action name and context.
The shortcut sheet in the app (`Ctrl+/`) marks the bindings your file sets as "Custom".

To open the file, run "Open keymap file" from the command palette, or use Settings → Advanced.

## Integrations

### Editor and terminal

Set them in Settings → "Editor and terminal", or in `[integrations]`.
Each value is one of:

- empty: the first known program that is installed ("Automatic");
- the id of a known program;
- a command of your own, in which `{path}`, `{line}` and `{dir}` stand for what is opened.
  The path is appended when the command does not mention it.

Known editors: `zed`, `code`, `codium`, `sublime`, `rustrover`, `idea`, `clion`, `goland`, `pycharm`, `webstorm`, `kate`, `gnome-text-editor`, and the terminal editors `nvim`, `helix`, `micro` and `vim`.
A terminal editor runs inside the chosen terminal.

Known terminals: `ptyxis`, `console`, `gnome-terminal`, `konsole`, `ghostty`, `kitty`, `wezterm`, `alacritty`, `foot`, `xterm`.

Programs are looked up on `PATH` each time, so installing one takes effect at once.

```toml
[integrations]
editor = "zed"
terminal = "kitty"
# editor = "myeditor --goto {path}:{line}"
```

### Diff tool and merge tool

`[integrations] diff_tool` is the "Diff tool" row of Settings → Git.
It names a tool `git difftool` knows: a built-in such as `meld` or `kdiff3`, or one you set up with `difftool.<name>.cmd` in git's configuration.
"Open in diff tool" then opens the file's diff in it.
While the setting is empty, the command offers the setting instead.

`[merge] tool` is the "Merge tool" row beside it, for conflicted files, with the same naming rule (`git mergetool --tool-help` lists the built-in tools).

```toml
[integrations]
diff_tool = "meld"

[merge]
tool = "meld"
```

## Per-repository settings

"Repository settings…" in the command palette, or in the repository switcher's menu, opens the settings of one repository.
They are not stored in `settings.toml`.

| Tab | What |
| --- | --- |
| Remotes | the repository's remotes |
| Identity | the name and email for commits in this repository, and where git takes them from |
| Account and editor | the GitHub account the repository uses, and its own editor |
| Submodules | the repository's submodules |

The editor set here opens this repository's files and wins over `[integrations] editor`.
Clear the field to go back to the app-wide editor.

## Environment

| Variable | What |
| --- | --- |
| `LYCORIS_LOG` | what to log, as a filter such as `info` or `lycoris_git=debug,info` |
| `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME` | where Lycoris keeps its files; see [Troubleshooting](troubleshooting.md#where-lycoris-keeps-its-files) |
