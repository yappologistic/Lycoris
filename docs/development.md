# Development

How to build Lycoris, run its checks and find your way around the source.

This page is the practical start.
These documents at the repository root go deeper, and this page does not repeat them:

- [ARCHITECTURE.md](../ARCHITECTURE.md): the code map, the data flow and the invariants.
- [CONTRIBUTING.md](../CONTRIBUTING.md): how to contribute, the pull request rules, conventions and what must pass before a change.
- [AGENTS.md](../AGENTS.md): the rules for AI agents working on the code.

Contents:

- [Set up](#set-up)
- [Build and run](#build-and-run)
- [The checks](#the-checks)
- [Screenshot tests and goldens](#screenshot-tests-and-goldens)
- [CI and test isolation](#ci-and-test-isolation)
- [Project layout](#project-layout)
- [xtask commands](#xtask-commands)
- [Notes](#notes)

## Set up

- **Rust** through rustup.
  `rust-toolchain.toml` pins the toolchain (1.100.0, with rustfmt and clippy); rustup installs it on the first build.
- **A C compiler, `pkg-config`, and the development files of `libxcb`, `libxkbcommon`, `libxkbcommon-x11`, `fontconfig` and FreeType.**
  [Getting started](getting-started.md#requirements) lists the packages for Arch, Debian, Ubuntu and Fedora.
- **git 2.41 or newer.** The tests run real git.
- **cargo-nextest**, the test runner: `cargo install cargo-nextest --locked`.

## Build and run

```sh
cargo build              # debug build of the app
cargo run                # run it
cargo run -- <path>      # run it on a repository; see docs/command-line.md
cargo build --release    # the optimized binary: fat LTO, slow to build
```

A debug build also logs to the terminal.
`LYCORIS_LOG=lycoris_git=debug,info cargo run` raises the log level of one crate.

Three build profiles matter:

| Profile | Use |
| --- | --- |
| `dev` | everyday work; dependencies are optimized, so the app is usable |
| `release` | what `cargo xtask install` and `cargo xtask dist` build |
| `profiling` | benchmarks and profilers: quick to build, with symbols (`--profile profiling`) |

To keep a debug build apart from your real settings and data, point the XDG variables somewhere else:

```sh
XDG_CONFIG_HOME=/tmp/lyc/config XDG_DATA_HOME=/tmp/lyc/data \
XDG_STATE_HOME=/tmp/lyc/state XDG_CACHE_HOME=/tmp/lyc/cache cargo run
```

Such a profile is its own instance: it does not hand over to an installed Lycoris that is running.

## The checks

All of these must pass, with zero warnings, before a change goes in.

| Check | Command |
| --- | --- |
| Format | `cargo fmt --all --check` |
| Lints | `cargo clippy --workspace --all-targets -- -D warnings` |
| Lints, profiler feature | `cargo clippy -p lycoris-app --features profiler -- -D warnings` |
| API docs | `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` |
| Tests | `cargo nextest run --workspace` |
| Doc tests | `cargo test --workspace --doc` (nextest does not run them) |
| Screenshot tests on a GPU | `LYCORIS_REQUIRE_GPU=1 cargo nextest run --workspace -E 'test(/screens::/)'` |
| Repository rules | `cargo xtask tidy` |
| Licenses | `cargo xtask licenses --check` (when `Cargo.lock` changed) |

What each one covers:

- **clippy.** The workspace denies `unwrap`, `expect`, `panic!`, `todo!` and friends outside tests; see CONTRIBUTING.md.
- **API docs.** Every crate, module and public item is documented, and broken intra-doc links fail the build.
- **nextest.** `.config/nextest.toml` runs two tests at a time and the GPU tests one at a time.
  Under plain `cargo test`, pass `--test-threads 1` for the screenshot tests.
- **tidy.** The crate layering, lint inheritance, workspace-only dependencies, colours and sizes only from the theme crate, and a few naming rules.
- **licenses.** Every dependency's license must be on the allowed list, and `THIRD-PARTY-NOTICES` must be current.
  Lycoris itself is under the GNU GPL, version 3 or later, so every license on that list is one the GPL is compatible with.
  Without `--check` the command rewrites that file.

If you changed how the app talks to GitHub, the request-budget test (`crates/lycoris-app/tests/it/request_budget.rs`) must still pass.

On a shared or battery-powered machine, run cargo through `nice` and limit the build jobs (`-j 3`; with nextest, `--build-jobs 3`).

## Screenshot tests and goldens

Every screen is rendered headlessly on the GPU, in both themes, and each render asserts the state it shows.
Representative renders are compared with golden images in `crates/lycoris-app/tests/snapshots/`.

- **Without a GPU adapter** these tests print `SKIPPED: no GPU adapter` and pass.
  Set `LYCORIS_REQUIRE_GPU=1` to make that a failure, so a green run really rendered.
- **One at a time.** The renders share the GPU adapter. nextest already does this (the `gpu` test group); with `cargo test` pass `--test-threads 1`.
- **`cargo xtask screenshot`** runs them with `LYCORIS_REQUIRE_GPU=1` and writes every PNG to `.qa/screens/` (not tracked by git), so you can look at them.
- **Updating a golden** on purpose: run the test with `LYCORIS_UPDATE_SNAPSHOTS=1`, then look at the new image before you commit it.

If you changed anything visible, look at the renders in both themes, including the width surveys (the minimum window, 1280, 1920 and 2560 wide).

## CI and test isolation

CI runs on GitHub Actions (`.github/workflows/ci.yml`) for every pull request to `main` and every push to it, on Ubuntu 24.04:

| Job | Runs |
| --- | --- |
| `fmt` | `cargo fmt --all -- --check` |
| `clippy` | `cargo clippy --workspace --all-targets -- -D warnings`, and the lint of the profiler feature |
| `docs` | `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` |
| `test` | `cargo nextest run --workspace --profile ci` and `cargo test --workspace --doc` |
| `tidy` | `cargo xtask tidy` and `cargo xtask licenses --check` |
| `ci-ok` | passes only when every job above passed |

CI has no GPU, so the screenshot tests skip there and prove nothing: for a visible change, run them on your own GPU.
CI is a second check, not the first one.
Run the checks above on your own machine before you push, and keep the evidence a pull request carries: a green CI run is not a reproduction, and not a test failing on the base commit and passing with the change.

Tests never touch the network, your git configuration or your home folder: git runs in a hermetic environment on temporary repositories, GitHub is replayed from recorded responses, and app tests use a temporary data folder.

Replay is strict.
A test fails when the app sends a request its replay has no answer for, or when a recorded answer is never asked for.
A test that means either opts out on its `ReplayTransport` with a reason: `allow_unmatched("…")` or `allow_unused("…")`.

## Project layout

```text
crates/
  lycoris-app        the `lycoris` binary: window, screens, commands, key bindings
  lycoris-ui         the component library, and the diff and code views
  lycoris-theme      colours, colour themes, type scale, metrics
  lycoris-assets     embedded fonts, icons, the default keymap
  lycoris-state      models: repositories, the write queue and undo, GitHub sync
  lycoris-git        every git read and write, credentials, the operation log
  lycoris-diff       the diff model and parser
  lycoris-github     the GitHub API client (the only crate on the network)
  lycoris-store      paths, settings, the SQLite databases, the keyring, log rotation
  lycoris-syntax     syntax highlighting (tree-sitter)
  lycoris-markdown   GitHub-flavoured Markdown
  lycoris-testkit    test fixtures (a dev-dependency)
xtask/               repository automation: `cargo xtask <command>`
packaging/           package files for distributions, prepared for the next release
assets/              fonts, icons, the default keymap, desktop files, theme notices
vendor/              one third-party crate built with local changes; see vendor/PATCHES.md
docs/                the user and developer documentation
```

Dependencies point one way: the app on top, then UI and state, then the engines.
`cargo xtask tidy` enforces the graph.
ARCHITECTURE.md explains each crate and the rules between them.

Where to look first:

| To change | Look in |
| --- | --- |
| a screen | `crates/lycoris-app/src/screens/<name>.rs` and the folder beside it |
| a default key binding | `assets/keymap/default.toml` |
| a setting | `crates/lycoris-store/src/settings.rs`, then `crates/lycoris-app/src/screens/settings/` |
| a git operation | `crates/lycoris-git/src/` |
| a GitHub request | `crates/lycoris-github/src/` |
| a colour or a size | `crates/lycoris-theme/src/` |
| the command line | `crates/lycoris-app/src/cli.rs` and `cli/` |

When a default key binding or a setting changes, update [keyboard-shortcuts.md](keyboard-shortcuts.md) or [configuration.md](configuration.md) in the same change.

## xtask commands

| Command | What it does |
| --- | --- |
| `cargo xtask tidy` | checks the repository rules |
| `cargo xtask screenshot` | renders every screen to `.qa/screens/` |
| `cargo xtask licenses [--check]` | regenerates `THIRD-PARTY-NOTICES`, or checks that it is current |
| `cargo xtask install [--prefix <dir>] [--uninstall]` | builds the release binary and installs it into a prefix (default `~/.local`), or removes an install |
| `cargo xtask dist` | builds the release binary and packs `target/dist/lycoris-<version>-x86_64-linux.tar.gz` |
| `cargo xtask bench-fixtures [--clean]` | generates the benchmark repositories under `target/bench-fixtures/` (about 1 GB), or deletes them |
| `cargo xtask bench [<row>…]` | measures the performance budgets on those fixtures |
| `cargo xtask bench-t3code --repo <clone> [--github] [--survey]` | opt-in: measures the same budgets on a clone of a large real repository, never writing to it; `--github` adds the recorded GitHub fixtures, `--survey` renders every screen over them into `.qa/t3code/`; the opt-in ignored tests read the same clone's path from `LYCORIS_BENCH_REPO` |

Only `cargo xtask licenses` without `--check` changes a tracked file.

## Notes

**AWS-LC.**
`.cargo/config.toml` sets `AWS_LC_SYS_USE_SYSTEM = "0"`, so the TLS library is always built from its bundled source and linked statically.
Leave it set.
Without it, a machine that has a system AWS-LC installed links it as a plain `-lcrypto`, which can resolve to OpenSSL and fail with undefined `aws_lc_*` symbols.
A variable already set in your environment still wins, so make sure it is not set to something else.

**`notify-rust`.**
`cargo update` moves `notify-rust` to a release that pulls in a second D-Bus stack.
Restore it with `cargo update -p notify-rust --precise 4.18.2`; the root `Cargo.toml` explains why.

**The vendored renderer.**
`vendor/gpui-pre-wgpu` is GPUI's renderer with two start-up changes and two small guards.
`vendor/PATCHES.md` says what changed and how to drop or update the patch.

**Measuring.**
`lycoris --exit-after-first-frame` prints the start-up timings, `--measure-idle <seconds>` the idle CPU and memory, and `--measure-frames <seconds>` the frame and input times (build with `--features profiler`).
`cargo xtask bench` measures the budgets on generated repositories.
