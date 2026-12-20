<p align="center">
  <img src="assets/icons/hicolor/256x256/apps/dev.lycoris.Lycoris.png" width="112" alt="The Lycoris icon">
</p>

# Lycoris

A fast, native git and GitHub client for Linux.

![Lycoris browsing the code of a repository, with the file tree and a TypeScript file open](docs/images/hero.webp)

Lycoris covers the daily loop of a developer who works on GitHub, in one keyboard-friendly window: review and stage changes down to single lines, commit, branch, sync, rewrite local history, undo mistakes, and work with pull requests, code review, issues, Actions runs and notifications.
It is written in Rust with GPUI, a GPU-accelerated UI framework, and the interface never waits for git or the network.

## Features

- **Changes and commits:** stage files, hunks or single lines; amend, co-authors, commit templates.
- **History:** a commit graph, search, compare, blame, file and line history, and an interactive rebase editor.
- **Branches and sync:** one sync button, background fetching, a force push that checks first, a question before a branch lands on the default branch under another name, forks.
- **Undo:** `Ctrl+Z` undoes local git operations, and an undo history goes back to any of them.
- **Conflicts:** a built-in conflict editor, or your own merge tool.
- **Pull requests and review:** lists, a dashboard across repositories, conversations, line comments, suggestions and the merge box.
- **Issues, Actions and Inbox:** issues, workflow runs with logs, and GitHub notifications.
- **Code and Releases:** browse the files of any branch, tag or commit, and read, create, edit and delete a repository's releases.
- **Worktrees, submodules and Git LFS.**
- **Keyboard first:** a command palette (`Ctrl+K`), go to anything (`Ctrl+P`), and every shortcut can be changed.
- **Configurable:** colour themes, accent, fonts and density, kept in a plain TOML file.

![A pull request with a suggested change, ready to merge](docs/images/pull-request.png)

The full tour is in [docs/features.md](docs/features.md).

## Status

Lycoris is pre-release software.
There are no releases and no binaries yet: build it from source, and expect bugs.
The first release will be 1.0.0; until then behaviour, settings and key bindings can change at any time.

## Supported platforms

Lycoris runs on Linux only.
Any modern distribution with a Vulkan driver should work, on Wayland or X11; it is developed and tested on an Arch-based distribution, on x86-64.
Windows may follow later.
macOS is not planned, because it cannot be tested.

## Requirements

To run:

- Linux, on Wayland or X11.
- A Vulkan driver.
  Without a hardware Vulkan adapter Lycoris tries the other graphics backends, OpenGL included.
- git 2.41 or newer.

Optional:

- A Secret Service keyring (GNOME Keyring, KWallet, KeePassXC), so sign-ins are remembered.
- The GitHub CLI (`gh`), to sign in with its session.
- `git-lfs`, for repositories that use Git LFS.

To build:

- Rust through rustup.
  The toolchain is pinned in `rust-toolchain.toml` and installs itself on the first build.
- A C compiler, `pkg-config`, and the development files of `libxcb`, `libxkbcommon`, `libxkbcommon-x11`, `fontconfig` and FreeType:

  | Distribution | Packages |
  | --- | --- |
  | Arch | `base-devel libxcb libxkbcommon libxkbcommon-x11 fontconfig freetype2` |
  | Debian, Ubuntu | `build-essential pkg-config libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libfontconfig-dev libfreetype-dev` |
  | Fedora | `gcc pkgconf-pkg-config libxcb-devel libxkbcommon-devel libxkbcommon-x11-devel fontconfig-devel freetype-devel` |

## Install

Lycoris is built from source.
From a checkout of this repository:

```sh
cargo xtask install
```

This builds the optimized binary (about 20 minutes and 3 GB of disk the first time) and installs it for your user under `~/.local`:

| Path | What |
| --- | --- |
| `bin/lycoris` | the application |
| `share/applications/dev.lycoris.Lycoris.desktop` | the desktop entry |
| `share/icons/hicolor/` | the app icon |
| `share/metainfo/dev.lycoris.Lycoris.metainfo.xml` | AppStream metadata |
| `share/licenses/lycoris/` | the license (the GNU GPL, version 3) and the third-party notices |
| `share/lycoris/install-manifest` | the list of installed files, used to uninstall |

`~/.local/bin` must be on your `PATH`, because the desktop entry starts `lycoris` from there.

```sh
cargo xtask install --prefix /usr/local   # another prefix
cargo xtask install --uninstall           # removes exactly what the install wrote
```

More in [docs/getting-started.md](docs/getting-started.md).

## First run

1. Start Lycoris from your application launcher, or run `lycoris`.
2. Sign in to GitHub in your browser, with the GitHub CLI's session, or with a personal access token.
   You can also choose "Use local repositories only".
3. Check the name and email your commits will carry.
4. Add a repository: clone one (`Ctrl+Shift+O`), add a local folder (`Ctrl+O`) or create a new one (`Ctrl+N`).
   From a terminal, `lycoris <path>` opens the repository that contains the path.

After that, `Ctrl+K` lists every command and `Ctrl+/` every shortcut.

## Documentation

| Page | What it covers |
| --- | --- |
| [Getting started](docs/getting-started.md) | install, first launch, signing in, accounts, repositories |
| [Features](docs/features.md) | a tour of the app by area |
| [Keyboard shortcuts](docs/keyboard-shortcuts.md) | every default key binding |
| [Configuration](docs/configuration.md) | `settings.toml`, `keymap.toml`, themes, fonts, integrations |
| [Command line](docs/command-line.md) | `lycoris <path>`, `clone`, `pr`, `issue`, and the flags |
| [Troubleshooting](docs/troubleshooting.md) | graphics, keyring, tokens, logs, resetting settings |
| [Development](docs/development.md) | building, testing and the project layout |
| [Architecture](ARCHITECTURE.md) | how the code is organised and the rules it follows |
| [Contributing](CONTRIBUTING.md) | how to contribute, the pull request rules and what must pass before a change |

## Contributing

Issues and pull requests are welcome.
[CONTRIBUTING.md](CONTRIBUTING.md) explains how to report a bug, set up a build and send a change.

- Every contributor agrees to the [Contributor License Agreement](CLA.md) on their first pull request.
- Contributions made with AI tools are welcome, with disclosure: a pull request says what wrote it and shows the evidence that it works.
- AI agents read [AGENTS.md](AGENTS.md) before they touch anything.
- Security problems are reported privately, as the [security policy](.github/SECURITY.md) describes.

## License

Lycoris is free software under the GNU General Public License, version 3 or (at your option) any later version.
The full text is in [LICENSE](LICENSE).

Copyright © the Lycoris project owner and contributors.
Lycoris comes with no warranty, to the extent the law permits.

Third-party components keep their own licenses and are listed in [THIRD-PARTY-NOTICES](THIRD-PARTY-NOTICES).
The renderer vendored in `vendor/gpui-pre-wgpu` stays under the Apache License 2.0, with its license file beside it.

The Lycoris name and logo are trademarks of the project owner.
The GPL does not license them: a modified version you distribute needs its own name and icon, and must not suggest that it is the official Lycoris.
