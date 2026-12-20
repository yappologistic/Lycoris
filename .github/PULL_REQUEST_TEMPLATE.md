<!--
Read CONTRIBUTING.md first. AI agents: read AGENTS.md first.
Fill in every section. If one does not apply, say why in a few words; do not delete it.
The title becomes the commit summary: imperative mood, at most 72 characters.
-->

## Summary

<!-- What changes, and why. One topic per pull request. -->

## Linked issue

<!-- "Fixes #123". Anything non-trivial needs an issue labelled `accepted` first. For a small, obvious fix, say why it needs none. -->

## Type of change

- [ ] Bug fix
- [ ] Feature
- [ ] Refactor, with no change in behaviour
- [ ] Documentation
- [ ] Build, tooling or dependencies

## Authorship

<!-- Tick exactly one. When in doubt, choose the lower one. -->

- [ ] Human-written: no AI tool was used
- [ ] AI-assisted: I wrote it; an AI tool suggested, completed or reviewed parts
- [ ] AI-generated, human-reviewed: an AI tool wrote most of it; I read and understood every line
- [ ] Agent-driven: an autonomous agent did the work under my supervision

## AI disclosure

<!-- Required for every level but "Human-written"; otherwise write "None". One block per model if several took part. -->

- Model, with exact version or ID: <!-- e.g. claude-opus-5-5, gpt-5.x-codex -->
- Provider:
- Reasoning effort or thinking level:
- Harness or tool, with version: <!-- e.g. Claude Code 2.x, Codex CLI, Cursor, GitHub Copilot, Aider -->
- Sub-agents or several sessions: <!-- no, or how many and what each did -->
- AI-written files or parts:

## Evidence

<!-- Real, unedited output. Trim long output and mark where. Never paste output you did not see. -->

**Base commit tested:** <!-- full SHA of main -->

**Reproduction on the base commit**

<!-- Bug: exact steps or commands, and what they printed or showed. Feature: what the app did before. -->

```text

```

**New test: fails on the base, passes with the change**

<!-- The test's name, then both runs. The failing run is the base commit with only the test added. -->

```text

```

**Gate**

<!-- The result line of each command, or why it does not apply. CI runs these too; it does not replace your own runs. -->

- [ ] `cargo fmt --all --check`:
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`:
- [ ] `cargo nextest run --workspace`:
- [ ] `cargo test --workspace --doc`:
- [ ] `cargo xtask tidy`:
- [ ] `cargo xtask licenses --check` (when `Cargo.lock` changed):
- [ ] Screenshot tests on a GPU, `cargo xtask screenshot` (visible changes):

**Screenshots**

<!-- Visible changes: attach the PNGs, both themes. Do not commit them. Otherwise "Nothing visible changed". -->

## Independent review

<!--
Required for AI-generated and agent-driven changes, before the pull request is opened.
Two separate reviews when a sensitive area is touched or more than about 400 lines change.
Otherwise write "Not required".
-->

- Reviewed by: <!-- a person, or an agent session with fresh context -->
- Reviewer's model and harness, if an agent:
- Findings, and how each was resolved: <!-- "No findings" is valid -->

## Checklist

- [ ] I have read and agree to the [CLA](https://github.com/yappologistic/Lycoris/blob/main/CLA.md), and signed it through the CLA Assistant check, or with the signing comment, which the maintainer records by hand.
- [ ] I ran the gate above myself, on my machine, and the output here is unedited.
- [ ] No secrets, tokens or real personal data, in fixtures and recordings included.
- [ ] No changes unrelated to the topic.
- [ ] No new dependencies, or each one is justified in the summary.
- [ ] No change to a sensitive area, or the linked issue is labelled `accepted` for it.
- [ ] Agents: I read `AGENTS.md` and followed it.
