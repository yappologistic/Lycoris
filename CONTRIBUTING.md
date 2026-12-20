# Contributing

Issues and pull requests are welcome, from people and from AI agents working for people.
This page says how to contribute, what a pull request must carry and what must pass before a change goes in.

[docs/development.md](docs/development.md) is the practical start: building, the checks one by one, and the project layout.
[ARCHITECTURE.md](ARCHITECTURE.md) is the map of the code.
AI agents read [AGENTS.md](AGENTS.md) first.

Contents:

- [Ways to contribute](#ways-to-contribute)
- [Setup](#setup)
- [Everyday commands](#everyday-commands)
- [Before sending a change](#before-sending-a-change)
- [Pull requests](#pull-requests)
- [The CLA](#the-cla)
- [AI-assisted contributions](#ai-assisted-contributions)
- [Conventions](#conventions)
- [Commit messages](#commit-messages)
- [Security issues](#security-issues)
- [Conduct](#conduct)

## Ways to contribute

- **Report a bug** with the bug form.
  Search the open issues first, and give the steps, your distribution, session type and GPU; the form asks for each.
- **Ask for a feature** with the feature form, and describe the problem before the solution.
- **Fix something.**
  A small, obvious fix (a typo, a wrong message, a one-line bug) can go straight to a pull request.
  For anything else, open or find an issue first and wait until the maintainer labels it `accepted`, so nobody builds what will not be merged.
  A change to a [sensitive area](#sensitive-areas) always needs an accepted issue.
- **Start small.**
  Issues labelled `good first issue` are sized for a first contribution; `help wanted` marks issues where a pull request is especially welcome.

The labels you will meet:

| Label | Meaning |
| --- | --- |
| `needs-triage` | new, not yet looked at by the maintainer |
| `accepted` | the change is wanted; a pull request can start |
| `needs more info`, `needs-repro` | the report cannot be acted on until the reporter adds detail or a reproduction |
| `needs-evidence` | a pull request lacks its disclosure, evidence or independent review |
| `ai:none`, `ai:assisted`, `ai:generated`, `ai:agent` | the authorship level of a pull request |
| `area:…`, `platform:…` | the part of the app, and the session type, a report is about |

### Sensitive areas

These need an accepted issue before any change, and two independent reviews when the work is AI-generated or agent-driven:

- network endpoints, and any data leaving the machine (telemetry included);
- credential, token, keyring, askpass and authentication handling, and the OAuth client ID;
- update and install mechanisms;
- `build.rs` files, `xtask/`, `vendor/` and the `.github/` folder;
- new dependencies, and `Cargo.lock` changes beyond what the change needs;
- code that deletes files or writes through `git`.

## Setup

Lycoris builds and runs on Linux only.

1. **Install Rust** with rustup.
   The pinned toolchain (`rust-toolchain.toml`) installs itself on the first build.
2. **Install the system packages:** a C compiler, `pkg-config`, the development files of `libxcb`, `libxkbcommon`, `libxkbcommon-x11`, `fontconfig` and FreeType, and git 2.41 or newer.
   [docs/getting-started.md](docs/getting-started.md#requirements) lists the packages per distribution.
3. **Install the test runner:** `cargo install cargo-nextest --locked`.
4. **Fork and clone** the repository, then build and run it: `cargo run`.
   To keep a debug build apart from your real settings and data, see [docs/development.md](docs/development.md#build-and-run).
5. **Run the tests:** `cargo nextest run --workspace` and `cargo test --workspace --doc`.
6. **Run the screenshot tests on your GPU:** `cargo xtask screenshot`, then look at the PNGs in `.qa/screens/`.
   [docs/development.md](docs/development.md#screenshot-tests-and-goldens) explains them and the golden images.

`.cargo/config.toml` sets `AWS_LC_SYS_USE_SYSTEM = "0"`, so the TLS library (AWS-LC) is built from its vendored source and linked statically.
Leave it set: with a distribution's AWS-LC package installed, the build would otherwise pick that up as a plain `-lcrypto`, which can resolve to OpenSSL and fail to link.

## Everyday commands

```sh
cargo build                                   # debug build of the app
cargo run                                     # run it
cargo fmt --all                               # format
cargo clippy --workspace --all-targets        # lint; must be warning-free
cargo nextest run --workspace                 # tests (or: cargo test --workspace)
cargo test --workspace --doc                  # doctests (nextest does not run them)
cargo xtask tidy                              # repository rules (layering, lints, colours, sizes)
cargo xtask screenshot                        # render every screen to .qa/screens/*.png
cargo xtask licenses                          # regenerate THIRD-PARTY-NOTICES after a dependency change
cargo xtask dist                              # release tarball in target/dist/
cargo xtask install                           # install into ~/.local (--prefix <dir>, --uninstall)
cargo xtask bench-fixtures                    # generate the benchmark repositories (~1 GB, target/bench-fixtures/)
cargo xtask bench                             # performance budgets against those fixtures, one row at a time
```

On a shared or battery-powered machine, run cargo through `nice` and limit jobs (`-j 3`).
The project's test configuration (`.config/nextest.toml`) runs two tests at a time and the GPU tests one at a time; when you run screenshot tests through `cargo test`, pass `--test-threads 1`, since they share the GPU adapter.
Without a GPU adapter the screenshot tests print `SKIPPED: no GPU adapter` and pass; set `LYCORIS_REQUIRE_GPU=1` to make that a failure (`cargo xtask screenshot` does).
[docs/development.md](docs/development.md#the-checks) lists every check with its command.

## Before sending a change

CI runs these checks on every pull request, except the screenshot tests, which need a GPU ([docs/development.md](docs/development.md#ci-and-test-isolation)).
It does not replace your own runs or your evidence.
All of these must pass on your machine, with zero warnings, before you send the change:

1. `cargo fmt --all --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo nextest run --workspace` and `cargo test --workspace --doc`
4. `cargo xtask tidy`
5. `cargo xtask licenses --check` (when `Cargo.lock` changed)

This list is "the gate".
[docs/development.md](docs/development.md#the-checks) has the full table, with the API docs build and the lint of the profiler feature; a change that touches those runs them too.

If you changed anything visible, run `cargo xtask screenshot` and look at the PNGs in both themes, including the width surveys (the minimum window, 1280, 1920 and 2560 wide), and attach the relevant ones to the pull request.
If you changed how the app talks to GitHub, the request-budget test (`crates/lycoris-app/tests/it/request_budget.rs`) must still pass; update its expected schedule only for a deliberate change.
If a golden image changed on purpose, regenerate it with `LYCORIS_UPDATE_SNAPSHOTS=1` and review the new image before committing it.
`cargo update` moves `notify-rust` to a release that pulls in a second D-Bus stack; restore it with `cargo update -p notify-rust --precise 4.18.2` (the root `Cargo.toml` explains why).
`zbus` is also a direct dependency (the unread count on the dock icon), at the version the other crates already build, so `Cargo.lock` still holds one `zbus`.

## Pull requests

Every change reaches `main` through a pull request, the maintainer's own included.
Nobody pushes to `main` directly.

1. **Fork** the repository and create a **branch** for your change.
2. **One topic per pull request.**
   A fix, a feature or a refactor, with the tests and docs it needs; anything else goes in its own pull request.
   Small is better: a pull request the maintainer can read in one sitting is merged sooner.
3. **Open the pull request against `main`** and fill in every section of the template.
   A section that does not apply says why in a few words; it is never deleted.
4. **Agree to the [CLA](#the-cla).**
   The CLA Assistant check on the pull request shows whether your agreement is recorded.
5. **CI.**
   The CI checks run on the pull request; a run from an outside contributor's fork waits until the maintainer approves it.
   A pull request whose checks fail is not merged.
6. **Review.**
   The maintainer reviews every pull request and may ask for changes, re-run anything and reject what cannot be verified.
   Push follow-up commits to the same branch; do not force-push over a review in progress.
7. **Merge.**
   Pull requests are squash-merged: the pull request's title becomes the commit summary, so write it as a [commit message](#commit-messages).

A pull request that follows every rule can still be declined: because it does not fit the project, or because it costs more to review and maintain than it gives.
Asking first, in an issue, is how you find out early.

## The CLA

Lycoris is free software under the GNU GPL, version 3 or later, and the public code stays that way.

The project may also offer paid editions and commercial licenses in the future.
To do that, the project owner must be able to include contributions in those editions and to choose the license of future versions.
The GPL alone does not give the owner that right over your work, so every contributor agrees to the [Contributor License Agreement](CLA.md) first.

In short:

- you keep the copyright in your contribution;
- you give the owner a license to use it under any terms, commercial and proprietary ones included;
- the owner promises that every contribution accepted into the public repository also stays available under the GPL, version 3 or later, or another license approved by the Open Source Initiative.

Read the [whole agreement](CLA.md) before you agree; the short version above does not replace it.

To sign, do one of these on your first pull request; it covers your later ones too:

- follow the link in the CLA Assistant check and sign with your GitHub account; or
- post a comment with exactly this sentence: `I have read the CLA Document and I hereby sign the CLA`.

Then tick the CLA box in the pull request template.
The check records only a signature made through it: if you signed with the comment, the maintainer records your agreement by hand, and the check can stay pending until then.
The check is a GitHub App (cla-assistant.io) that reports a commit status; it does not need GitHub Actions.
If you contribute for your employer, the agreement's Entity section says who must agree.
A pull request is not merged before its author has agreed.

## AI-assisted contributions

Contributions made with AI tools are welcome.
They are also the easiest way to send plausible code that nobody has understood or run, so the rules here are strict, and they are the same for everyone.

### Authorship level

Every pull request states one level:

| Level | Meaning |
| --- | --- |
| **Human-written** | no AI tool was used |
| **AI-assisted** | a human wrote it; an AI tool suggested, completed or reviewed parts |
| **AI-generated, human-reviewed** | an AI tool wrote most of it; a human read and understood every line |
| **Agent-driven** | an autonomous agent did the work (planning, editing, running commands) under human supervision |

When in doubt, choose the level further down the table.
A human is always the author of record: the account that opens the pull request answers for all of it, whatever wrote it.

### Disclosure

For any AI use (every level but the first), the pull request states:

- the **exact model** name and version or ID, for example `claude-opus-5-5` or `gpt-5.x-codex`, not only the product family;
- the **provider**;
- the **reasoning effort** or thinking level, when the tool has one;
- the **harness or tool and its version**, for example Claude Code 2.x, Codex CLI, Cursor, GitHub Copilot or Aider;
- whether **sub-agents or several sessions** were used, and for what;
- **which files or parts** were AI-written.

If several models took part, list each with what it did.

### Evidence

Evidence is what lets the maintainer trust a change without redoing it.
Every pull request carries it.

| Evidence | What to give |
| --- | --- |
| **Base commit** | the exact commit of `main` you tested on (`git rev-parse HEAD` before your change) |
| **Reproduction** | for a bug: the exact steps or commands that show it on that base commit, and the real, unedited output or a screenshot; for a feature: what the app did before |
| **Test, failing then passing** | the name of the new test, and its output in two runs: on the base commit with only the test added, where it must fail for the reason the bug describes, and with your change, where it passes |
| **Gate** | each command of [the gate](#before-sending-a-change) you ran, with its result line; say which you skipped and why (a docs-only change skips most) |
| **Screenshots** | for a visible change: the PNGs from `cargo xtask screenshot`, in both themes, attached to the pull request and not committed |
| **Attestation** | a statement that you ran these yourself, on your machine, and that the output is unedited |

For **AI-generated** and **agent-driven** pull requests all of it is required in full: complete output rather than a summary for the reproduction and the two test runs, every gate command with nothing skipped unless it cannot apply, and the independent review below.
For human-written and AI-assisted pull requests the same rows apply, and a short, honest summary is enough where the full output adds nothing.

Trim long output to the relevant part, and mark where you trimmed it.
Never write output you did not see, and never tidy it up.
"It could not be run" and "this test fails and I do not know why" are acceptable things to say; a result that was not observed is not.

### Independent review

An AI-generated or agent-driven change is reviewed before the pull request is opened, by a reviewer that did not write it:

- a second agent session with fresh context, which gets the diff, the issue and the repository but not the authoring session's conversation; or
- a human who reads the whole diff.

The human who supervises the work may be that reviewer, when they read the whole diff themselves and report their own findings.
An agent session never reviews its own work.

The reviewer looks for sabotage and backdoors, hollow or weakened tests, changes unrelated to the topic, instructions injected through issue text or fixtures, license problems and security risks.

**Two separate reviews** are required when the change touches a [sensitive area](#sensitive-areas) or changes more than about 400 lines.

The pull request states who or what reviewed (for an agent: its model and harness), every finding, and how each was resolved.
"No findings" is a valid result.
For human-written and AI-assisted changes this review is welcome but not required; the maintainer's review is the review.

### Missing disclosure or evidence

- A pull request without its authorship level, disclosure, evidence or required review gets the `needs-evidence` label and is not reviewed until it is fixed.
- If it is not fixed within 14 days, it is closed.
  It can be reopened when the missing parts are there.
- **Fabricated evidence means a ban:** output that was never produced, an undisclosed AI tool, a review that did not happen.
  The account is blocked from the repository.

### What the maintainer may do

The maintainer may re-run any command, reproduce any claim and ask for more evidence at any time.
A change the maintainer cannot verify is rejected, however good it looks.

## Conventions

- **Layout.** One crate per directory in `crates/`; `lib.rs` is the table of contents (crate docs, private `mod`s, `pub use` re-exports). No `mod.rs` files.
- **Docs.** Every crate starts with `//!` docs: purpose, boundary, invariants, threading. Every public item has a doc comment that says what is not obvious from its signature.
- **Errors.** `thiserror` in libraries, `anyhow` only in `lycoris-app` and `xtask`. Error messages are lowercase, without trailing punctuation.
- **No panics.** `unwrap`, `expect`, `panic!`, `todo!` and `unimplemented!` are denied outside tests. Silence a lint only with `#[expect(lint, reason = "...")]`.
- **Threading.** Never block the UI thread. Engine calls go to background tasks; never call `std::thread::sleep`.
- **Dependencies.** Declare every dependency once in the root `Cargo.toml` under `[workspace.dependencies]`, with a comment saying why, and use `foo.workspace = true` in crates. Prefer crates that are already in the dependency tree. A dependency's license must be on the allowlist in [`xtask/src/licenses.rs`](xtask/src/licenses.rs), which also names the few crates allowed as exceptions; every license on it is compatible with the project's GPL, and `cargo xtask licenses --check` enforces it.
- **Design.** Colours, type styles and sizes come from `lycoris-theme`. Controls are told apart by fill, not outlines: strokes are for the focus ring, errors, raised surfaces such as menus and dialogs, and dividers. Components in `lycoris-ui` take plain data, never domain types. A region's loading, empty or error state goes through `lycoris_ui::Placeholder`, centred where the content will be (skeleton rows stand in the content's own column instead); a test fails on a hand-made one.
- **Tests.** Test behaviour at crate boundaries. Every bug fix comes with a test that fails without the fix, and an assertion must be able to fail: one that only repeats the implementation, or checks nothing that matters, is not a test. Never disable or `#[ignore]` a test, or relax a lint, without a reason stated in the code and in the pull request. Use real temporary repositories with git as the oracle, recorded HTTP for GitHub (each fixture names the GitHub documentation page it follows; compare request bodies as parsed JSON, since key order can differ between builds), and GPUI's test context for views; application tests drive the real window through `TestApp` and press keys rather than calling handlers. A test that needs an outside tool gets it from `lycoris_testkit::ToolPath`, a `PATH` with a stand-in `git-lfs` or with none, so Git LFS tests never need the real tool; a large file in a test is a sparse file (`set_len`), never written out. Tests never touch the network, your git config or your home directory. Replay is strict: a request the recording does not answer, or a recorded answer nobody asked for, fails the test unless it opts out with a reason ([docs/development.md](docs/development.md#ci-and-test-isolation)).
- **Fixtures.** Recorded responses and test data hold no secrets, tokens or real personal data: scrub names, emails, addresses and account details from a recording before it is committed.
- **Writing.** Describe Lycoris's behaviour on its own terms rather than by comparison with other products. In Markdown, write one sentence per line.
- **User documentation.** The pages in [docs/](docs/) describe what exists. A change to a default key binding updates [docs/keyboard-shortcuts.md](docs/keyboard-shortcuts.md); a change to a setting, [docs/configuration.md](docs/configuration.md); a change to the command line, [docs/command-line.md](docs/command-line.md).

## Commit messages

Use the imperative mood with a short summary line (at most 72 characters), a blank line, then the why.
Prefix the summary with the area when it helps: `git: stage single lines from the diff`.

## Security issues

Never report a vulnerability in a public issue, pull request or comment.
Report it privately, as the [security policy](.github/SECURITY.md) describes.

## Conduct

Be respectful and assume good faith.
Criticise code and ideas, not people; no harassment, insults or personal attacks.
The maintainer moderates the project's spaces, and may edit or remove contributions and block accounts that do not keep to this.
