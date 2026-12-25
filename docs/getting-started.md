# Getting started

This page takes you from a checkout to a signed-in app with a repository open.

- [Requirements](#requirements)
- [Build and install](#build-and-install)
- [First launch](#first-launch)
- [Sign in to GitHub](#sign-in-to-github)
- [Accounts](#accounts)
- [Repositories](#repositories)
- [Next steps](#next-steps)

## Requirements

Lycoris runs on Linux only.
Any modern distribution with a Vulkan driver should work; it is developed and tested on an Arch-based distribution, on x86-64.
Windows may follow later, and macOS is not planned.

To run Lycoris you need:

- Linux, on Wayland or X11.
- A Vulkan driver.
  Without a hardware Vulkan adapter Lycoris tries the other graphics backends, OpenGL included.
- git 2.41 or newer.
  With no git, or an older one, the first screen says so instead of showing its steps.
- glibc 2.36 (Debian 12) or newer for a release binary built on such a system; one built on a newer system can need a newer glibc.

These are optional:

- A Secret Service keyring such as GNOME Keyring, KWallet or KeePassXC.
  Without one, a sign-in lasts only until Lycoris quits.
- The GitHub CLI (`gh`), if you want to sign in with its session.
- `git-lfs`, for repositories that use Git LFS.

To build it you need:

- Rust through rustup.
  The toolchain is pinned in `rust-toolchain.toml`; rustup installs it on the first build.
- A C compiler and `pkg-config`.
- The development files of the libraries the binary links: `libxcb`, `libxkbcommon` and `libxkbcommon-x11`.
- The development files of `fontconfig` and FreeType, which the build looks up with `pkg-config`.
  With no FreeType, or one older than 2.12.1, the build compiles its bundled copy, which needs a C++ compiler.

| Distribution | Packages |
| --- | --- |
| Arch | `base-devel libxcb libxkbcommon libxkbcommon-x11 fontconfig freetype2` |
| Debian, Ubuntu | `build-essential pkg-config libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libfontconfig-dev libfreetype-dev` |
| Fedora | `gcc pkgconf-pkg-config libxcb-devel libxkbcommon-devel libxkbcommon-x11-devel fontconfig-devel freetype-devel` |

Everything else is built from source with the app: SQLite, the TLS library and the tree-sitter grammars.
The Wayland client libraries (`libwayland-client`, `libwayland-egl`), the Vulkan loader (`libvulkan`) and `libEGL` are not linked: Lycoris loads them when it starts, so they need no development files.

## Build and install

From the repository root:

```sh
cargo xtask install
```

The command builds the release binary and copies it, with its desktop files, into `~/.local`.
The first release build takes about 20 minutes on a desktop machine and about 3 GB of disk: it compiles every dependency and uses fat link-time optimization.

| Installed path | What |
| --- | --- |
| `bin/lycoris` | the application |
| `share/applications/dev.lycoris.Lycoris.desktop` | the desktop entry |
| `share/icons/hicolor/` | the app icon, in every size |
| `share/metainfo/dev.lycoris.Lycoris.metainfo.xml` | AppStream metadata |
| `share/licenses/lycoris/` | the license (the GNU GPL, version 3) and the third-party notices |
| `share/lycoris/install-manifest` | every file and folder the install created |

The desktop entry starts `lycoris` by name, so `~/.local/bin` must be on your `PATH`.
The install command tells you when it is not.

### Another prefix

```sh
cargo xtask install --prefix /usr/local
```

The prefix must be an absolute path.

### Update

Pull the new source and run `cargo xtask install` again.
Each file is replaced in one step, so installing over a running Lycoris is safe; restart it to use the new version.

### Uninstall

```sh
cargo xtask install --uninstall                       # from ~/.local
cargo xtask install --prefix /usr/local --uninstall   # from another prefix
```

Uninstalling removes exactly what the install wrote, as recorded in the manifest.
Files it never wrote, and folders that existed before, are left alone.
Your settings and data are not touched; see [Troubleshooting](troubleshooting.md#where-lycoris-keeps-its-files) for where they are.

### Run without installing

```sh
cargo run --release    # or: cargo run, for a debug build
```

### A tarball for another machine

`cargo xtask dist` builds the release binary and packs the same file tree into `target/dist/lycoris-<version>-x86_64-linux.tar.gz`.
Unpack it into a prefix:

```sh
tar -xzf lycoris-<version>-x86_64-linux.tar.gz --strip-components=1 -C ~/.local
```

## First launch

Start Lycoris from your application launcher, or run `lycoris` in a terminal.
While no repository is added, the window shows three steps:

1. **Sign in to GitHub.**
   Sign in, or choose "Use local repositories only".
2. **Check your commit identity.**
   The name and email come from your global git configuration (`git config --global`).
   Edits are saved there when a field loses focus.
3. **Add a repository.**
   Clone one, add a local folder or create a new one.
   These unlock once the identity is complete.
   When you are signed in, "Your repositories" lists your six most recently pushed repositories; one click clones one.

Everything here can be changed later in Settings (`Ctrl+,`).

## Sign in to GitHub

Open the sign-in dialog from the first screen, from Settings → Accounts ("Add account"), or with "Sign in to GitHub" in the command palette (`Ctrl+K`).

There are three ways to sign in:

- **Sign in with browser.**
  Lycoris shows a one-time code and opens github.com, where you enter it and approve Lycoris.
  Lycoris never sees your password, and it renews the token when it expires.
  On an Enterprise Server this option appears only when you set a client ID for that server in `settings.toml`; see [Configuration](configuration.md#github).
- **Use the GitHub CLI session.**
  Lycoris asks `gh` for its token whenever it needs one and never copies it.
  Run `gh auth login` first if `gh` is not signed in.
- **Paste a personal access token.**
  Use a classic token with the scopes `repo`, `read:org`, `workflow` and `user:email`, or a fine-grained token.
  "Create a token" under the field opens the page that makes a classic token on github.com, or on the server typed in "Server", with those scopes already chosen.
  With a fine-grained token repositories and pull requests work, but notifications do not.
  The token is checked with GitHub and then kept in your keyring.

After a sign-in the dialog tells you if the token lacks a scope and what will not work without it.
More on scopes is in [Troubleshooting](troubleshooting.md#github-tokens-and-scopes).

**GitHub Enterprise Server:** type the server's address, such as `https://github.example.com`, in the dialog's "Server" field.
An Enterprise Cloud host with data residency is typed the same way (`octocorp.ghe.com`).
Leave it empty for github.com.

Tokens are stored in the Secret Service keyring, never in a file.
git authenticates through Lycoris while it runs a network operation, so nothing in your git configuration changes.

If an organisation requires single sign-on, a banner offers "Authorize", which opens GitHub's authorisation page.

## Accounts

You can sign in to several accounts, on github.com and on Enterprise Server hosts.

- The **account row** in the sidebar (`Ctrl+Alt+U`) switches the active repository's account, adds an account and signs out.
- **Settings → Accounts** lists every account by host, with its scopes, where its token is kept, the repositories that use it, and "Sign out".
- Each repository uses one account.
  Change it in the repository's settings ("Repository settings…" in the palette, tab "Account and editor").
  Where a host has several accounts, repositories bound to none use the default one.

An account's name and noreply address become a repository's commit identity only when you click the button for it.

## Repositories

Lycoris keeps a list of repositories and shows one at a time.
`Ctrl+T` opens the repository switcher.

### Add a local repository

- Press `Ctrl+O` ("Add local repository…") and choose the folder.
- Or drop one or more folders anywhere on the window.
- Or run `lycoris <path>` in a terminal; see [Command line](command-line.md).

A folder that is not a git repository gets an offer to create one there.

### Clone

Press `Ctrl+Shift+O` ("Clone repository…").

- The **GitHub** tab lists your repositories and filters as you type.
- The **URL** tab takes an HTTPS or SSH URL, a local path, or `owner/name`.
  A pasted `git clone …` or `gh repo clone …` command works too, and so does the address of any github.com page inside a repository (`…/tree/main`, `…/pull/7`).
- "Local path" starts as the clone folder plus the repository's name.
- "Branch" checks out another branch than the default one.
- "Include submodules" is on by default.

The clone shows its progress in the dialog.
"Run in background" closes the dialog; the status bar keeps showing the clone, and its task can be cancelled or retried there.

When you clone a GitHub repository you cannot push to from the dialog, Lycoris asks whether to fork it first.
If you agree, it clones your fork and adds the original as the remote `upstream`.
Only one clone runs at a time; starting another meanwhile tells you so.

Clones and new repositories go into the clone folder.
It starts as `~/Desktop`, remembers the last folder you used, and can be set in Settings → General ("Clone into").

### Create

- `Ctrl+N` ("New repository…") runs `git init`, adds starter files, and can publish the repository to GitHub.
- "New repository from template…" in the palette creates a repository on GitHub from one of your template repositories and clones it.
- "Publish repository" in the palette puts an existing local repository on GitHub.

### Scan a folder

"Scan folder for repositories…" in the palette finds every repository under a folder and lists them as they are found.
Tick the ones to add.

The scan goes at most six levels deep.
It skips hidden folders, `node_modules` and `target`, does not follow symbolic links, and does not look inside a repository it found.

### Switch and organise

In the repository switcher (`Ctrl+T`):

- Repositories are grouped by owner; type to filter.
- Pin a repository to keep it in a group on top.
- Reorder by dragging, or with `Alt+Up` and `Alt+Down`.
- Give a repository an alias, shown instead of its folder name.
- Right-click a row for its menu.

Linked worktrees appear in the list like any other repository; `Ctrl+Alt+W` switches between the worktrees of the active one.

### Remove

`Ctrl+Backspace` ("Remove repository from list") takes the repository off the list.
Its files are untouched, and the toast offers Undo.

If a repository's folder was moved or deleted, its screen says so and offers "Locate…".

## Next steps

- [Features](features.md): what each screen does.
- [Keyboard shortcuts](keyboard-shortcuts.md): every default key.
- [Configuration](configuration.md): settings, themes, fonts and key bindings.
- [Troubleshooting](troubleshooting.md): when something does not work.
