//! Integration tests for the application: the application state and routing, notices and
//! the dialog layer, keymap loading, navigation and the sidebar, zoom and settings, startup
//! failure paths, layout facts on the test platform, and real GPU renders to PNG on the
//! headless renderer (`screens`).

// Holds test helpers outside `#[test]` functions (a fake `gh`, a secret store without a
// Secret Service), marked as test code like `screens`.
#[cfg(test)]
mod accounts;
// Holds fixtures and helpers outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod actions;
// Holds a fake transport outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod avatars;
// Holds helpers outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod background;
// Holds a test view outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod app_state;
// Uses the shared helpers of `operations`, marked as test code like `screens`.
#[cfg(test)]
mod branches;
// Uses the shared helpers of `operations`, marked as test code like `screens`.
#[cfg(test)]
mod branch_cleanup;
// Holds helpers outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod changes;
// Uses the shared helpers of `repositories`, marked as test code like `screens`.
#[cfg(test)]
mod first_run;
// Uses the shared helpers of `operations`, marked as test code like `screens`.
#[cfg(test)]
mod conflicts;
// Holds helpers outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod diff_pane;
// Holds helpers outside `#[test]` functions (the speed fixture), marked as test code like
// `screens`.
#[cfg(test)]
mod goto;
// Holds a counting view and helpers outside `#[test]` functions, marked as test code like
// `screens`.
#[cfg(test)]
mod frame_work;
// Uses the shared helpers of `repositories` and `pull_requests`, marked as test code like
// `screens`.
#[cfg(test)]
mod github_group;
// Holds helpers outside `#[test]` functions (the HTTP server), marked as test code like
// `screens`.
#[cfg(test)]
mod helper;
// Holds fixture helpers outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod inbox;
#[cfg(test)]
mod integrations;
// Holds fixtures and helpers outside `#[test]` functions and uses those of `pull_requests`,
// marked as test code like `screens`.
#[cfg(test)]
mod issues;
// Holds helpers outside `#[test]` functions and uses those of `operations`, marked as test
// code like `screens`.
#[cfg(test)]
mod history;
mod keymap;
mod layout;
// Holds a test view outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod markdown;
// Holds test views outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod notices;
// Holds helpers the conflict, rebase editor and undo tests share, marked as test code like
// `screens`.
#[cfg(test)]
mod operations;
mod palette;
// Holds a test view outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod panes;
// Holds a centring check shared with `opening` and `ui_layout`, marked as test code like
// `screens`.
#[cfg(test)]
mod placeholders;
// Holds fixtures and helpers outside `#[test]` functions and uses those of `pull_requests`,
// marked as test code like `screens`.
#[cfg(test)]
mod pull_request_list;
// Holds fixtures and helpers outside `#[test]` functions and uses those of `pull_requests`
// and `repositories`, marked as test code like `screens`.
#[cfg(test)]
mod push_safety;
// Fork and push, sync fork, the remembered pull request target.
#[cfg(test)]
mod forks;
// Uses the fixtures and helpers of `pull_request_list`, `pull_requests` and
// `repositories`, marked as test code like `screens`.
#[cfg(test)]
mod pull_request_detail;
// Uses the fixtures and helpers of `pull_request_list`, `pull_requests` and
// `repositories`, marked as test code like `screens`.
#[cfg(test)]
mod pull_merge;
// Uses the fixtures and helpers of `pull_merge`, `pull_request_list` and `pull_requests`, marked
// as test code like `screens`.
#[cfg(test)]
mod pull_stacks;
// "Resolve conflicts" in the merge box: from GitHub's word to a merge in the clone, against git.
#[cfg(test)]
mod resolve_pull_conflicts;
// Uses the shared helpers of `operations` and `repositories`, marked as test code like
// `screens`.
#[cfg(test)]
mod pull_requests;
// Uses the shared helpers of `operations`, marked as test code like `screens`.
#[cfg(test)]
mod rebase_editor;
// Holds test views and helpers outside `#[test]` functions, marked as test code like
// `screens`.
#[cfg(test)]
mod repositories;
// Holds a steady-state transport outside `#[test]` functions, marked as test code like
// `screens`.
#[cfg(test)]
mod request_budget;
// Holds helpers outside `#[test]` functions: marked as test code so the test lint
// exceptions (unwrap, expect) apply to them too.
#[cfg(test)]
mod screens;
// Holds helpers outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod settings_github;
// Holds helpers outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod settings_screen;
mod shell;
// Holds helpers outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod shortcuts;
// Holds helpers outside `#[test]` functions, marked as test code like `screens`.
mod startup;
#[cfg(test)]
mod stashes;
// Shared helpers, test code for the same reason as `screens`.
#[cfg(test)]
mod support;
// Uses the shared helpers of `operations`, marked as test code like `screens`.
#[cfg(test)]
mod sync;
// Uses the shared helpers of `operations`, marked as test code like `screens`.
#[cfg(test)]
mod tags;
// Holds helpers outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod task_center;
// Uses the shared helpers of `operations`, marked as test code like `screens`.
#[cfg(test)]
mod undo;
mod zoom;
// User stories of a developer on a busy team repository.
#[cfg(test)]
mod scenarios_team;
// Long user sessions of a solo developer; holds helpers outside `#[test]` functions, marked as
// test code like `screens`.
#[cfg(test)]
mod scenarios_solo;
// User stories of the GitHub screens: Inbox triage, fixing CI, issue to
// pull request, a flaky network and the rate limit.
#[cfg(test)]
mod scenarios_github;
// The opt-in real-repository benchmark (`cargo xtask bench-t3code`); holds helpers outside
// `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod bench_t3code;
// The T3 Code repository's GitHub side: recorded fixtures replayed through the real screens,
// the opt-in recorder and the visual survey; holds helpers outside `#[test]` functions.
#[cfg(test)]
mod bench_t3code_github;
// Conflicts, drafts and auto-staging; media; and perceived-speed measurements (opt-in:
// Markdown, timeline frames, conversation decode, job logs, titles and start-up pieces),
// which hold helpers outside `#[test]`.
#[cfg(test)]
mod conflicts_drafts_and_auto_staging;
#[cfg(test)]
mod media;
#[cfg(test)]
mod messages_set_aside;
#[cfg(test)]
mod perceived_speed;
// Holds a test view outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod media_screens;
#[cfg(test)]
mod syntax_screens;
#[cfg(test)]
mod t3code_media;
// Regression tests: dialogs over the prompt sheet; images, prompts, staging and runs.
mod images_prompts_and_runs;
#[cfg(test)]
mod prompt_sheet_dialogs;
// Hostile images in comments.
#[cfg(test)]
mod hostile_images;
// User stories of v0.2.0 (a user simulation): a switcher, a maintainer, a keyboard
// power user; holds helpers outside `#[test]` functions.
#[cfg(test)]
mod scenarios_v02;
// Holds helpers outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod conversation_layout;
// Holds test views outside `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod timeline_speed;
// Review threads in the app (resolve, hide, delete, n/Shift+N, all review comments).
#[cfg(test)]
mod review_blocks;
// Drafts in every composer.
#[cfg(test)]
mod drafts;

// The pull request Files tab.
#[cfg(test)]
mod pull_files;
// The conflict editor.
#[cfg(test)]
mod conflict_editor;
// The single-instance guard.
#[cfg(test)]
mod single_instance;
// Guards for the merge box's confirmation and a suggestion applied locally.
#[cfg(test)]
mod merge_confirmation_and_suggestions;
// Regression tests for conflict resolutions and a second launch.
#[cfg(test)]
mod resolutions_and_second_launch;
// The account row and menu, repository bindings.
#[cfg(test)]
mod account_switch;
// Shaping and frame times while a long timeline scrolls.
#[cfg(test)]
mod timeline_stutter;
// Regression tests for the merge tool, resolving and review replies.
#[cfg(test)]
mod merge_tool_resolve_and_replies;
// Holds helpers outside `#[test]` functions and uses those of `history` and `operations`,
// marked as test code like `screens`.
#[cfg(test)]
mod drag;
// Properties over hostile media; holds a harness outside `#[test]` functions.
#[cfg(test)]
mod proptest_media;
// Signing in to a GitHub Enterprise Server from the dialog.
#[cfg(test)]
mod enterprise_sign_in;
// The conversation timeline's scrollbar (shown at rest, drag, track, estimate).
#[cfg(test)]
mod timeline_scrollbar;
// Uses the shared helpers of `operations` and `support`, marked as test code like `screens`.
#[cfg(test)]
mod arrangement;
// Binary files in a diff drawn as images, a video card or sizes.
#[cfg(test)]
mod image_diff;
// T3 Code #49564's screenshots in tables, laid out as GitHub lays them out.
#[cfg(test)]
mod media_layout;
// Back links, headers and scrollbars at the smallest window, by element bounds.
#[cfg(test)]
mod ui_layout;
// Back and forward; uses the fixtures of `pull_request_detail`.
#[cfg(test)]
mod navigation;
// An issue row's author avatar, through the avatar client.
#[cfg(test)]
mod issue_row_avatar;
// Links in a conversation open in the app.
mod hovercard;
#[cfg(test)]
mod links;
// Find in a conversation.
#[cfg(test)]
mod conversation_find;
// Density, dates, link underline and the thousands separator apply live.
#[cfg(test)]
mod density;
// START: the first frame waits for no system font, one GPU backend, an unreachable display.
#[cfg(test)]
mod start_guards;
// START: the font picker loads one face at rest; the family list is read once.
#[cfg(test)]
mod font_picker_previews;
// OPEN: content before the working tree is read; unreadable refs and parts.
#[cfg(test)]
mod opening;
// The Search screen.
#[cfg(test)]
mod search;
// The composer's writing aids, attachments and saved replies; editable hidden ref
// namespaces; the power saver's hold on auto-fetch; the 24-hour push memory across
// restarts. (Running without a window is `background`, above.) All hold helpers outside
// `#[test]` functions, marked as test code like `screens`.
#[cfg(test)]
mod composer_aids;
#[cfg(test)]
mod composer_uploads;
#[cfg(test)]
mod saved_replies;
// F1: a repository bound to the host's second account uses it.
#[cfg(test)]
mod bound_account;
#[cfg(test)]
mod hidden_refs;
#[cfg(test)]
mod power_saver;
#[cfg(test)]
mod push_memory;
// The blame sheet; the file history sheet and the file picker. Helpers outside `#[test]`
// functions, marked as test code like `screens`.
#[cfg(test)]
mod blame;
#[cfg(test)]
mod file_history;
// The multi-step rewrites, each checked against git and its undo entry.
#[cfg(test)]
mod rewrite;
// The undo history dialog and "Restore to before this".
#[cfg(test)]
mod undo_history;
// Squash merge, update from default, partial stashes, stash comparison.
#[cfg(test)]
mod rewrite_ops;
// The Actions screen's writes, downloads and runs of other repositories.
#[cfg(test)]
mod actions_writes;
// History search, compare and the commit page. Helpers outside `#[test]` functions,
// marked as test code like `screens`.
#[cfg(test)]
mod compare;
#[cfg(test)]
mod history_extras;
#[cfg(test)]
mod history_search;
#[cfg(test)]
mod rebase_drag_and_timeline_density;
#[cfg(test)]
mod rebase_prefill_and_streamed_media;
// CLI, GitHub URLs, open-at-line, per-repo editor, live keymap/settings reload, Watch, badge.
#[cfg(test)]
mod command_line_and_integrations;
// The Code and Releases screens, code search.
#[cfg(test)]
mod code;
// Issue types, pinned issues, sub-issues, fields, linked branches, edit history, lock.
#[cfg(test)]
mod issue_extras;
// Worktrees, Git LFS banners.
#[cfg(test)]
mod worktrees_lfs_and_repository_settings;
// Restore from commit, patches, diff tool, copy link, commit-message completion.
#[cfg(test)]
mod commit_and_diff_extras;
// Interface state across restarts (the window, the sidebar, last screens).
#[cfg(test)]
mod ui_state;
// Ctrl+Shift+G on what is in view, J/K, the G sequences, R for Review changes.
#[cfg(test)]
mod github_list_keys;
// Security behaviour of the app's views (bidirectional text warnings).
#[cfg(test)]
mod bidi_warnings;
// Virtualization guards for large branch/ref pickers and keymap property tests.
#[cfg(test)]
mod picker_speed;
#[cfg(test)]
mod proptest_keymap;
// New review comments on lines of a pull request's Files tab.
#[cfg(test)]
mod line_comments;
// Review comments and threads while one commit or "Since your last review" is shown.
#[cfg(test)]
mod commit_range_comments;
// The end-of-test strict replay check reaches every app test.
#[cfg(test)]
mod strict_replay;
// The diff's context menu (right click on a line or a hunk header).
#[cfg(test)]
mod diff_menu;
// Upkeep while the app runs: daily cache eviction.
#[cfg(test)]
mod upkeep;
// Creating, editing and deleting releases.
#[cfg(test)]
mod release_editor;
// The files of a release: uploading and downloading them.
#[cfg(test)]
mod release_files;
// Markdown links in the Code screen; the README GitHub serves for the clone.
#[cfg(test)]
mod code_links;
// The daily loop joined end to end (commit, branch, sync; GitHub review, issues,
// inbox), and the same flows at the smallest and a wide window.
#[cfg(test)]
mod daily_loop;
// First-day trouble: pasted clone addresses, the empty repository, no network, mid-merge commands.
#[cfg(test)]
mod day_one;
// "Split commit…" from the keyboard, against git.
#[cfg(test)]
mod split_commit;

// Commands from the user's settings.toml: the palette, the task list, cancel and retry.
#[cfg(test)]
mod custom_commands;
