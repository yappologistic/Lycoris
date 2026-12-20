# Troubleshooting

- [Lycoris does not start](#lycoris-does-not-start)
- [Graphics](#graphics)
- [The keyring](#the-keyring)
- [GitHub tokens and scopes](#github-tokens-and-scopes)
- [git is missing or too old](#git-is-missing-or-too-old)
- [Hooks cannot find a tool](#hooks-cannot-find-a-tool)
- [Fetching and remotes](#fetching-and-remotes)
- [Programs a repository names](#programs-a-repository-names)
- [The window does not come to the front](#the-window-does-not-come-to-the-front)
- [Key bindings](#key-bindings)
- [Logs](#logs)
- [Where Lycoris keeps its files](#where-lycoris-keeps-its-files)
- [Reset](#reset)

## Lycoris does not start

Run `lycoris` from a terminal and read what it prints.

**`lycoris: cannot reach the display: …`**
The display named in the environment does not answer.
Usually `WAYLAND_DISPLAY` or `DISPLAY` is left over from another session, for example inside a terminal multiplexer or a service.
Start Lycoris from a terminal of the running desktop session, or fix the variable.

**Nothing appears, and the command returns at once with "Opened in the running Lycoris."**
Lycoris is already running, and the launch was handed to it; see [The window does not come to the front](#the-window-does-not-come-to-the-front).

**No window, no message.**
With neither `WAYLAND_DISPLAY` nor `DISPLAY` set, Lycoris runs without a window.
The log says so.

For anything else, look at the [log](#logs).

## Graphics

Lycoris draws with the GPU.
It tries Vulkan first and accepts a hardware adapter only.
If that fails it tries every backend, OpenGL included, and takes software rendering if nothing else is there.

To check which one is used:

```sh
lycoris --exit-after-first-frame
```

This starts Lycoris, prints the start-up timings once the first frame is drawn, and quits.
It runs as an instance of its own, so it works while Lycoris is open.
A line such as this one means the window was drawn:

```text
process_start 0.0 ms → gpui_init 41.2 ms → first_window 88.0 ms → first_frame 131.5 ms
```

Then look for the `GPU:` line in the [log](#logs):

| Log line | Meaning |
| --- | --- |
| `GPU: using Vulkan; the GL backend was not initialised` | a hardware Vulkan adapter is used |
| `GPU: no hardware Vulkan adapter (…); trying every backend` | Vulkan was not usable; the fallback ran |

If the fallback runs on a machine with a GPU, install the Vulkan driver for it (the distribution's Vulkan package for your Intel, AMD or NVIDIA card) and check with `vulkaninfo`.
In a virtual machine, or with a software Vulkan driver only, the fallback is expected and start-up takes a little longer.

## The keyring

Lycoris keeps GitHub tokens in the Secret Service keyring, and nowhere else.
There is no plain-text fallback.

**"No keyring is available, so this sign-in lasts until Lycoris quits."**
No Secret Service is running.
The sign-in works for this run and is forgotten afterwards.
Install and start a keyring such as GNOME Keyring or KWallet, then sign in again.
Settings → Accounts shows the same note on an account held only for the session.

**The keyring asks for a password.**
A locked keyring is unlocked the first time Lycoris needs a token.
The prompt comes from the keyring itself.

**Signing in with the GitHub CLI.**
The token stays with `gh`; Lycoris asks `gh` for it when needed.
If the dialog says the GitHub CLI isn't signed in, run `gh auth login --hostname <host>` and try again.

## GitHub tokens and scopes

Settings → Accounts lists each account with the scopes of its token.

A classic personal access token needs these scopes:

| Scope | Without it |
| --- | --- |
| `repo` | private repositories, pull requests and checks are unavailable |
| `read:org` | teams cannot be requested as reviewers |
| `workflow` | pushing changes to `.github/workflows` fails |

One more scope is optional:

| Scope | What it adds |
| --- | --- |
| `user:email` | lets Lycoris read your account's email addresses, so the commit box can warn when a commit's email is not one of them. Without the scope that check is hidden; nothing else changes |

To add `user:email` to a classic token, edit the token on GitHub.
For the GitHub CLI's session, run `gh auth refresh --scopes user:email`.

**Fine-grained tokens** have no classic scopes.
Repositories and pull requests work with them; notifications do not.

**"GitHub rejected this token."**
Check that the token is copied in full and has not expired.

**A "Signed out" banner.**
GitHub no longer accepts the sign-in.
Use the banner's "Sign in" button.

**An "Authorize" banner for an organisation.**
The organisation requires single sign-on for the token.
"Authorize" opens GitHub's page for it.

## git is missing or too old

Lycoris needs git 2.41 or newer on `PATH`.
With no git, or an older one, the first screen says which, instead of its three steps.
Install or update git with your distribution's package manager, then restart Lycoris.

For Git LFS repositories, install `git-lfs` as well; Lycoris says so in the repository when it is missing.

## Hooks cannot find a tool

Started from the desktop's launcher, Lycoris inherits the session's environment, not the one your shell builds.
So that hooks, credential helpers and signing find the same tools as in a terminal (version managers, `~/.local/bin`), Lycoris asks your login shell for its environment once, when git first runs, and lays it under every git command.
A shell that fails or takes too long is skipped, and git runs with the session's environment.
If a hook still says "command not found", set the `PATH` it needs in your shell's login files (`~/.profile`, `~/.zprofile`, `config.fish`), quit Lycoris and start it again.

A hook's output shows in the task list while the hook runs.

## Fetching and remotes

- **Background fetching fails quietly.**
  It never asks for a password or passphrase: a remote that needs one fails, and the sync button says why.
  Fetch by hand once, or set up a credential helper, or an SSH key that is unlocked for the session.
- **A fetch, pull or push gives up.**
  A transfer that moves nothing for 60 seconds is stopped; background fetching also stops after 5 minutes.
  On a very slow link, set git's `http.lowSpeedLimit` and `http.lowSpeedTime`; Lycoris then leaves the limit to git.
- **"ext" and "fd" remotes are refused.**
  Remote URLs that start a local command (`ext::…`, `fd::…`) are never used, even with `protocol.allow=always`, because a cloned repository or a submodule can name one.

## Programs a repository names

A repository's own `.git/config` can name programs that git runs: a file-system monitor, text conversion for diffs, a merge driver, a signature verifier.
Lycoris reads repositories in the background before you do anything, so these reads never run such programs.
The file-system monitor named by a repository is never run by Lycoris; your own git configuration and git's built-in monitor still apply.
Blame, line history and content search show the file's own lines, without text conversion.
Signatures are checked with your own verifier, not one the repository names.
Hooks still run when you commit, merge or push, as on the command line.

## The window does not come to the front

Lycoris runs once per user.
Starting it again hands the launch to the running app.

On X11 the window then comes to the front.
On Wayland it is only marked urgent, so its taskbar entry is highlighted: compositors do not let an application take focus by itself.
The command you ran still took effect in that window.

More in [Command line](command-line.md#one-instance).

## Key bindings

**A notice lists skipped bindings.**
Each entry it names in `keymap.toml` has an unknown action, a key that cannot be read, or a bad context.
The other entries are loaded.
Fix the file and save; the notice goes away.

**`keymap.toml` is "not valid TOML".**
Nothing changed: the bindings that worked before stay until the file is fixed.

**`Ctrl+Shift+U` does nothing.**
On many desktops IBus takes this key for Unicode entry.
Bind "Update from default branch" (`operations::UpdateFromDefault`) to another key; see [Configuration](configuration.md#key-bindings).

**A key does something else than this documentation says.**
Open the shortcut sheet (`Ctrl+/`).
It shows the bindings as they are now and marks the ones your file sets as "Custom".

## Logs

Every run writes a log file:

```text
$XDG_STATE_HOME/lycoris/logs/lycoris.log      # this run
$XDG_STATE_HOME/lycoris/logs/lycoris.log.1    # the run before
```

`$XDG_STATE_HOME` defaults to `~/.local/state`.
"Show logs" in the command palette opens the folder, and so does the "Logs" row of Settings → Advanced.

`LYCORIS_LOG` sets what is logged.
The default is `info`.

```sh
LYCORIS_LOG=debug lycoris
LYCORIS_LOG=lycoris_git=debug,info lycoris        # git at debug, the rest at info
LYCORIS_LOG=lycoris_github=debug,info lycoris     # GitHub requests at debug
```

Quit Lycoris first, or the new launch is handed to the running app and the variable has no effect.

Settings → Advanced ends with the version line; include it in a bug report.

Tokens are never written to the log.
A debug build also logs to the terminal, and so does any build that cannot open its log file.

## Where Lycoris keeps its files

| Folder | Default | What is in it |
| --- | --- | --- |
| `$XDG_CONFIG_HOME/lycoris` | `~/.config/lycoris` | `settings.toml` and `keymap.toml` |
| `$XDG_DATA_HOME/lycoris` | `~/.local/share/lycoris` | `lycoris.sqlite3`: the repository list and how you arranged it, drafts, the window and layout you left, and other state that must survive |
| `$XDG_STATE_HOME/lycoris` | `~/.local/state/lycoris` | the logs |
| `$XDG_CACHE_HOME/lycoris` | `~/.cache/lycoris` | `github.sqlite3` and avatars: the GitHub cache, always safe to delete |

Tokens are in the keyring, not in these folders.
Lycoris keeps its folders private to you: one with access for others is made private, and one owned by another user is not used.
Your repositories are never stored or moved by Lycoris; removing one from the list leaves its files alone.

## Reset

Quit Lycoris before you change these files.

**Settings.**
Move `settings.toml` away:

```sh
mv ~/.config/lycoris/settings.toml ~/.config/lycoris/settings.toml.old
```

Lycoris starts with the defaults and writes a new file the first time a setting is saved.
There is no "reset" button in the app.

**Key bindings.**
Move `keymap.toml` away in the same way; the default bindings apply.

**The GitHub cache.**
Use "Clear" on the "GitHub cache" row of Settings → Advanced.
Pull requests, issues, runs and logs are fetched again.
Deleting `~/.cache/lycoris` while Lycoris is closed does the same.

**The undo history of a repository.**
Use "Clear" on the "Undo history" row of Settings → Advanced.

**Accounts.**
Sign out in Settings → Accounts; that removes the account's token from the keyring.

**Everything.**
Sign out of your accounts, quit, then remove the four folders above.
Your repositories stay as they are.
