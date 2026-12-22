//! Integration tests of the GitHub client over recorded responses (`tests/fixtures/`) and, for
//! the HTTP transport, local sockets. Nothing here touches the network.

// Marked as test code so Clippy's test exceptions (unwrap) cover its helpers too.
#[cfg(test)]
mod actions;
mod auth;
mod checks;
mod comments;
mod errors;
mod fixtures;
// Marked as test code so Clippy's test exceptions (unwrap) cover its helpers too.
#[cfg(test)]
mod graphql;
mod http_transport;
// Marked as test code so Clippy's test exceptions (unwrap) cover its helpers too.
#[cfg(test)]
mod issues;
mod labels;
mod merge;
// Marked as test code so Clippy's test exceptions (unwrap) cover its helpers too.
#[cfg(test)]
mod notifications;
mod pull_detail;
mod pulls;
mod pulls_list;
mod repos;
// Marked as test code so Clippy's test exceptions (unwrap) cover its helpers too.
#[cfg(test)]
mod schedule;
mod support;
mod templates;
mod users;
// Marked as test code so Clippy's test exceptions (unwrap) cover its helpers too.
mod pull_events;
mod review_threads;
#[cfg(test)]
mod write_requests;
// Rate-limit headers from hosts that are not GitHub's API.
#[cfg(test)]
mod rate_limit_hosts;
// Tests that catch mutants the other tests let survive.
#[cfg(test)]
mod issue_state_reason;
#[cfg(test)]
mod scheduler_holds;
// Deeply nested issue forms and front matter.
#[cfg(test)]
mod issue_form_nesting;
// Reviews.
mod reviewer_teams;
#[cfg(test)]
mod reviews;
// Suggested changes on GitHub.
mod commit_on_branch;
// Files changed and viewed marks.
#[cfg(test)]
mod pull_files;
// GitHub Enterprise Server: meta probe, API version, endpoints.
mod ghes;
// Properties that generalise every fixed GitHub engine bug.
#[cfg(test)]
mod proptest_bugs;
// Attachments through the upload service.
mod uploads;
// One side of a binary file through the contents API.
mod raw_file;
// Filtered pages with counts, and the filter menus' choices.
#[cfg(test)]
mod filters;
// Hover cards.
mod hovercards;
// Search across repositories.
mod search_items;
// Saved replies.
#[cfg(test)]
mod saved_replies;
// Actions: running a workflow by hand, artifact downloads.
#[cfg(test)]
mod artifact_download;
// Marked as test code so Clippy's test exceptions (unwrap) cover its helpers too.
#[cfg(test)]
mod workflow_dispatch;
// History: the pull requests of a commit.
#[cfg(test)]
mod commit_pulls;
// Forks, branch rules and push-protection bypasses.
#[cfg(test)]
mod push_safety;
// Path segments, search queries, open pull request pages, dispatch and downloads.
#[cfg(test)]
mod path_segments;
#[cfg(test)]
mod search_query_and_dispatch;
#[cfg(test)]
mod search_query_and_downloads;
// Repository watch subscriptions.
#[cfg(test)]
mod subscription;
// Issue extras, edit history, lock and linked branches.
#[cfg(test)]
mod issue_extras;
// Pull request reads on a server whose schema lacks a field.
#[cfg(test)]
mod older_servers;
// Account emails and public signing keys.
#[cfg(test)]
mod identity;
// About, contributors, the README fallback and releases.
#[cfg(test)]
mod browse;
// Template repositories.
#[cfg(test)]
mod repo_templates;
// Core invariants, strict replay, and request-budget and rate-limit state machines.
#[cfg(test)]
mod invariants;
#[cfg(test)]
mod proptest_invariants;
// Creating, editing and deleting releases; generated notes.
#[cfg(test)]
mod release_writes;
// The files of a release: upload, download, delete.
#[cfg(test)]
mod release_assets;
// Stacked pull requests.
#[cfg(test)]
mod stacks;
