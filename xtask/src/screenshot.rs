//! `cargo xtask screenshot`: renders headless screenshots to `.qa/screens/`.
//!
//! Each package listed in [`SCREENS`] has a `screens` module in its integration-test binary
//! (`tests/it/screens.rs`) that renders through the headless GPU renderer and writes PNGs to
//! `$LYCORIS_SCREENS_DIR`. This command runs those tests with `LYCORIS_REQUIRE_GPU=1`, so a
//! machine without a GPU adapter fails them instead of skipping, and fails unless every listed
//! PNG was written fresh.

use std::path::Path;

use anyhow::{Context as _, bail, ensure};

/// The packages with screenshot tests and the PNGs each must write. Add a row (or a file)
/// when a package gains a screenshot test.
const SCREENS: &[(&str, &[&str])] = &[
    (
        "lycoris-app",
        &[
            "shell-dark.png",
            "shell-light.png",
            "shell-rail-dark.png",
            "palette-dark.png",
            "palette-light.png",
            "palette-query-dark.png",
            "palette-no-match-light.png",
            "notices-dark.png",
            "notices-light.png",
            "dialog-dark.png",
            "dialog-light.png",
            "firstrun-dark.png",
            "firstrun-light.png",
            "switcher-dark.png",
            "clone-light.png",
            "clone-fork-dark.png",
            "clone-fork-light.png",
            "create-dark.png",
            "publish-light.png",
            "repo-missing-dark.png",
            "operation-banner-dark.png",
            "operation-banner-light.png",
            "conflicts-dark.png",
            "conflicts-light.png",
            "conflicts-many-dark.png",
            "conflicts-many-light.png",
            "rebase-editor-dark.png",
            "rebase-editor-light.png",
            "merge-picker-light.png",
            "history-dark.png",
            "history-light.png",
            "history-menu-dark.png",
            "history-multi-select-light.png",
            "history-working-copy-light.png",
            "history-long-message-dark.png",
            "history-long-message-light.png",
            "history-many-branches-dark.png",
            "history-many-branches-light.png",
            "history-many-branches-wide-dark.png",
            "history-many-branches-wide-light.png",
            "image-diff-2up-dark.png",
            "image-diff-2up-light.png",
            "image-diff-swipe-dark.png",
            "image-diff-swipe-light.png",
            "image-diff-onion-dark.png",
            "image-diff-onion-light.png",
            "image-diff-added-dark.png",
            "image-diff-added-light.png",
            "image-diff-deleted-dark.png",
            "image-diff-deleted-light.png",
            "image-diff-video-dark.png",
            "image-diff-video-light.png",
            "image-diff-binary-dark.png",
            "image-diff-binary-light.png",
            "settings-dark.png",
            "settings-light.png",
            "settings-accounts-dark.png",
            "sign-in-light.png",
            "stashes-dark.png",
            "stashes-light.png",
            "stashes-empty-dark.png",
            "changes-dark.png",
            "changes-light.png",
            "changes-split-light.png",
            "changes-empty-dark.png",
            "changes-hook-failed-light.png",
            "changes-detached-dark.png",
            "diff-selection-dark.png",
            "branches-dark.png",
            "branches-light.png",
            "switcher-branches-dark.png",
            "switcher-tags-light.png",
            "sync-button-states-dark.png",
            "push-rejected-light.png",
            "markdown-dark.png",
            "markdown-light.png",
            "goto-dark.png",
            "palette-secondary-light.png",
            "task-center-dark.png",
            "task-center-light.png",
            "shortcuts-dark.png",
            "app-menu-light.png",
            "clone-options-dark.png",
            "pr-indicator-dark.png",
            "checks-popover-light.png",
            "create-pr-dark.png",
            "create-pr-light.png",
            "create-pr-changes-dark.png",
            "switcher-pulls-dark.png",
            "switcher-pulls-retrying-dark.png",
            "switcher-pulls-failed-dark.png",
            "inbox-dark.png",
            "inbox-light.png",
            "inbox-pull-requests-dark.png",
            "inbox-pull-requests-light.png",
            "pull-requests-dark.png",
            "pull-requests-light.png",
            "pr-dashboard-dark.png",
            "pr-dashboard-light.png",
            "issues-dark.png",
            "issues-light.png",
            "filters-pulls-dark.png",
            "filters-pulls-light.png",
            "filters-issues-dark.png",
            "filters-issues-light.png",
            "issue-detail-dark.png",
            "issue-detail-light.png",
            "pr-detail-dark.png",
            "pr-detail-light.png",
            "pr-detail-bot-dark.png",
            "pr-timeline-dark.png",
            "pr-timeline-light.png",
            "pr-line-comment-dark.png",
            "pr-line-comment-light.png",
            "issue-create-dark.png",
            "issue-create-light.png",
            "actions-dark.png",
            "actions-light.png",
            "run-detail-dark.png",
            "run-detail-light.png",
            "markdown-cui-181-dark.png",
            "markdown-cui-181-light.png",
            "markdown-paperkit-4142-dark.png",
            "markdown-paperkit-4142-light.png",
            "markdown-gfm-dark.png",
            "markdown-gfm-light.png",
            "markdown-math-dark.png",
            "markdown-math-light.png",
            "markdown-code-scroll-dark.png",
            "pull-requests-1280-dark.png",
            "pull-requests-1920-light.png",
            "pr-detail-1280-dark.png",
            "pr-detail-1920-light.png",
            "issue-detail-1280-dark.png",
            "issue-detail-1920-light.png",
            "media-1280-dark.png",
            "media-1920-light.png",
            "media-49564-1280-dark.png",
            "syntax-1280-dark.png",
            "syntax-1920-light.png",
            // The pull request Files tab.
            "pr-files-dark.png",
            "pr-files-light.png",
            // THEMES: every colour theme on Changes with a diff.
            "theme-lycoris-dark-changes.png",
            "theme-github-dark-changes.png",
            "theme-one-dark-changes.png",
            "theme-catppuccin-mocha-dark-changes.png",
            "theme-gruvbox-dark-changes.png",
            "theme-solarized-dark-changes.png",
            "theme-ayu-mirage-dark-changes.png",
            "theme-tokyo-night-dark-changes.png",
            "theme-rose-pine-dark-changes.png",
            "theme-night-owl-dark-changes.png",
            "theme-kanagawa-wave-dark-changes.png",
            "theme-everforest-dark-changes.png",
            "theme-flexoki-dark-changes.png",
            "theme-nord-dark-changes.png",
            "theme-github-dark-dimmed-changes.png",
            "theme-dracula-dark-changes.png",
            "theme-lycoris-light-changes.png",
            "theme-github-light-changes.png",
            "theme-one-light-changes.png",
            "theme-catppuccin-latte-light-changes.png",
            "theme-gruvbox-light-changes.png",
            "theme-solarized-light-changes.png",
            "theme-ayu-light-changes.png",
            "theme-tokyo-night-light-changes.png",
            "theme-rose-pine-dawn-light-changes.png",
            "theme-light-owl-changes.png",
            "theme-kanagawa-lotus-light-changes.png",
            "theme-everforest-light-changes.png",
            "theme-flexoki-light-changes.png",
            "theme-nord-light-changes.png",
            "theme-alabaster-light-changes.png",
            "theme-papercolor-light-changes.png",
            "account-popover-dark.png",
            "account-popover-light.png",
            "density-changes-compact-dark.png",
            "density-changes-default-dark.png",
            "density-changes-comfortable-dark.png",
            "density-changes-compact-light.png",
            "density-history-compact-dark.png",
            "density-history-default-dark.png",
            "density-history-comfortable-dark.png",
            "density-history-compact-light.png",
            "density-pr-detail-compact-dark.png",
            "density-pr-detail-default-dark.png",
            "density-pr-detail-comfortable-dark.png",
            "density-pr-detail-compact-light.png",
            "settings-lists-and-text-dark.png",
            "settings-lists-and-text-light.png",
            "reactions-emoji-dark.png",
            "reactions-emoji-light.png",
            // The composer's writing aids, saved replies and upload hint; the
            // Background rows of Settings → Notifications.
            "composer-aids-dark.png",
            "composer-aids-light.png",
            "composer-replies-dark.png",
            "composer-replies-light.png",
            "composer-upload-hint-dark.png",
            "composer-upload-hint-light.png",
            "settings-background-dark.png",
            "settings-background-light.png",
            "settings-background-on-dark.png",
            "settings-background-on-light.png",
            // The "Run workflow" form, a run waiting for review, a re-run run with an
            // expired artifact, a run of another repository.
            "dispatch-form-dark.png",
            "dispatch-form-light.png",
            "run-deployments-dark.png",
            "run-deployments-light.png",
            "run-attempts-dark.png",
            "run-elsewhere-light.png",
            // The blame sheet, the history of one file and the history of a line range.
            "blame-dark.png",
            "blame-light.png",
            "file-history-dark.png",
            "file-history-light.png",
            "line-history-dark.png",
            // The comparison sheet.
            "compare-dark.png",
            // The Code screen (a file, the README with About, the code search) and
            // the Releases screen.
            "code-file-dark.png",
            "code-overview-light.png",
            "code-search-light.png",
            "releases-dark.png",
        ],
    ),
    (
        "lycoris-ui",
        &[
            "gallery-controls-dark.png",
            "gallery-controls-light.png",
            "gallery-forms-dark.png",
            "gallery-forms-light.png",
            "gallery-overlays-dark.png",
            "gallery-overlays-light.png",
            "gallery-dialog-dark.png",
            "gallery-dialog-light.png",
            "diff-changes-dark.png",
            "diff-changes-light.png",
            "diff-annotations-dark.png",
            "diff-annotations-light.png",
            "diff-split-dark.png",
            "diff-split-light.png",
            "diff-history-dark.png",
            "diff-history-light.png",
            "diff-colorblind-dark.png",
            "diff-colorblind-light.png",
            "diff-states-dark.png",
            "diff-states-light.png",
            "diff-wrap-dark.png",
            "diff-wrap-light.png",
            "diff-ligatures-dark.png",
            "diff-ligatures-light.png",
            "code-view-dark.png",
            "code-view-light.png",
            "syntax-c-diff-dark.png",
            "syntax-c-diff-light.png",
            "syntax-cpp-diff-dark.png",
            "syntax-cpp-diff-light.png",
            "gallery-github-dark.png",
            "gallery-github-light.png",
            "log-view-dark.png",
            "log-view-light.png",
        ],
    ),
];

pub(crate) fn run(root: &Path) -> anyhow::Result<()> {
    let out_dir = root.join(".qa/screens");
    std::fs::create_dir_all(&out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    let files = || SCREENS.iter().flat_map(|(_, files)| files.iter());
    for file in files() {
        let path = out_dir.join(file);
        if path.exists() {
            std::fs::remove_file(&path)
                .with_context(|| format!("removing stale {}", path.display()))?;
        }
    }

    for (package, _) in SCREENS {
        // Niced, three jobs, one test thread: the machine is a daily-use laptop.
        let status = crate::command("ionice")
            .args(["-c3", "nice", "-n", "19", "cargo", "test", "-j", "3"])
            .args(["--package", package, "--test", "it", "--"])
            .args(["screens::", "--test-threads=1", "--nocapture"])
            .env("LYCORIS_SCREENS_DIR", &out_dir)
            // A missing GPU adapter fails the tests instead of skipping them.
            .env("LYCORIS_REQUIRE_GPU", "1")
            .current_dir(root)
            .status()
            .context("running cargo test")?;
        ensure!(
            status.success(),
            "the screenshot tests of {package} failed ({status})"
        );
    }

    let missing: Vec<_> = files()
        .filter(|file| !out_dir.join(file).exists())
        .collect();
    if !missing.is_empty() {
        bail!("no PNG written for {missing:?}; was the GPU test skipped (no adapter)?");
    }
    for file in files() {
        println!("{}", out_dir.join(file).display());
    }
    Ok(())
}
