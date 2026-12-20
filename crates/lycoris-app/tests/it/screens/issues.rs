//! Renders of the Issues screen: the list of a repository's open issues in both
//! themes, one issue's conversation with its metadata column, and the new-issue sheet with
//! the repository's issue form. All four are golden, seen at the pinned clock.

use gpui::{App, AppContext as _, Window};
use lycoris_app::issues::{Create, OpenIssue};
use lycoris_app::{AppState, Screen, Shell};
use lycoris_git::RemoteRepo;
use lycoris_github::{Host, Secret};
use lycoris_store::ThemeSetting;
use serde_json::{Value, json};

use super::golden::{assert_golden, at_golden_now};
use super::{can_render, render_app_with, save};
use crate::issues::{detail, detail_probe, open_page, person, probe, row, templates, widgets};
use crate::repositories::{TOKEN, viewer};

/// Signs in to github.com, then runs `then` in the main window.
fn sign_in_then(
    shell_cx: &mut gpui::Context<'_, Shell>,
    window: &mut Window,
    then: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    let session = AppState::global(shell_cx).session.clone();
    let task = session.update(shell_cx, |session, cx| {
        session.sign_in_with_token(
            Host::new("github.com").unwrap(),
            Secret::new(TOKEN.to_owned()),
            cx,
        )
    });
    let handle = window.window_handle();
    shell_cx
        .spawn(async move |_, cx| {
            task.await.unwrap();
            cx.update_window(handle, |_, window, cx| then(window, cx))
                .unwrap();
        })
        .detach();
}

fn navigate(screen: Screen, window: &mut Window, cx: &mut App) {
    let shell = AppState::global(cx).shell().unwrap();
    shell.update(cx, |shell, cx| shell.navigate(screen, window, cx));
}

/// `value` by `author`, updated at `updated`, with `comments`.
fn shaped(mut value: Value, author: &str, updated: &str, comments: u64) -> Value {
    value["author"] = person(author);
    value["updatedAt"] = json!(updated);
    value["comments"] = json!({ "totalCount": comments });
    value
}

fn labels(mut value: Value, labels: &[(&str, &str)]) -> Value {
    let nodes: Vec<Value> = labels
        .iter()
        .map(|(name, color)| json!({ "name": name, "color": color }))
        .collect();
    value["labels"] = json!({ "nodes": nodes });
    value
}

fn assignees(mut value: Value, logins: &[&str]) -> Value {
    let nodes: Vec<Value> = logins.iter().map(|login| person(login)).collect();
    value["assignees"] = json!({ "nodes": nodes });
    value
}

fn progress(mut value: Value, completed: u64, total: u64) -> Value {
    value["subIssuesSummary"] = json!({ "total": total, "completed": completed });
    value
}

/// Six open issues in the states a busy repository has: a bug with sub-issues and two
/// assignees, a regression in a milestone, a question without labels, a feature request, a
/// documentation gap and a first issue for newcomers.
fn list_rows() -> Vec<Value> {
    let mut milestone = labels(
        assignees(
            shaped(
                row(229, "Pull hangs when the remote rewrites history"),
                "alice",
                "2026-12-03T11:40:00Z",
                7,
            ),
            &["grace"],
        ),
        &[("bug", "d73a4a"), ("regression", "b60205")],
    );
    milestone["milestone"] = json!({ "title": "0.4" });
    vec![
        progress(
            labels(
                assignees(
                    shaped(
                        row(231, "Fetch scheduler stalls after the laptop sleeps"),
                        "grace",
                        "2026-12-03T13:05:00Z",
                        4,
                    ),
                    &["ada", "octocat"],
                ),
                &[("bug", "d73a4a"), ("networking", "0e8a16")],
            ),
            2,
            5,
        ),
        milestone,
        progress(
            labels(
                assignees(
                    shaped(
                        row(226, "How do I sign commits with an SSH key?"),
                        "monalisa",
                        "2026-12-02T17:20:00Z",
                        2,
                    ),
                    &[],
                ),
                &[],
            ),
            0,
            0,
        ),
        progress(
            labels(
                shaped(
                    row(224, "Show the reflog as a timeline"),
                    "octocat",
                    "2026-12-01T09:15:00Z",
                    12,
                ),
                &[("enhancement", "a2eeef")],
            ),
            1,
            3,
        ),
        progress(
            labels(
                assignees(
                    shaped(
                        row(219, "Document the keymap file"),
                        "hubot",
                        "2026-11-29T15:00:00Z",
                        0,
                    ),
                    &[],
                ),
                &[("docs", "0075ca")],
            ),
            0,
            0,
        ),
        progress(
            labels(
                assignees(
                    shaped(
                        row(214, "Explain conflict markers in the merge editor"),
                        "alice",
                        "2026-11-27T10:30:00Z",
                        1,
                    ),
                    &[],
                ),
                &[("good first issue", "7057ff"), ("docs", "0075ca")],
            ),
            0,
            0,
        ),
    ]
}

fn the_list(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    let image = render_list(theme);
    save(name, &image);
    assert_golden(name, &image);
}

fn no_notifications() -> String {
    crate::pull_requests::get(
        "https://api.github.com/notifications?all=true&is_done=false&per_page=50",
        json!([]),
    )
}

/// The Open tab of six issues in `theme`.
pub(super) fn render_list(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let exchanges = vec![
        viewer(),
        no_notifications(),
        probe(),
        open_page(&list_rows(), true),
    ];
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                navigate(Screen::Issues, window, cx);
            });
        })
        .0
    })
}

#[test]
fn the_issues_screen_dark() {
    the_list(ThemeSetting::Dark, "issues-dark");
}

#[test]
fn the_issues_screen_light() {
    the_list(ThemeSetting::Light, "issues-light");
}

/// Issue #231 with labels, a milestone, an issue type, a parent, a linked pull request, a
/// comment, a label event and reactions on the description.
pub(super) fn rich_detail() -> String {
    let mut value: Value = serde_json::from_str(&detail(
        231,
        "Fetch scheduler stalls after the laptop sleeps",
        "OPEN",
        None,
    ))
    .unwrap();
    let issue = &mut value["response"]["body"]["data"]["repository"]["issue"];
    issue["body"] = json!(
        "After resuming from suspend, background fetches never run again until the app \
         restarts.\n\n**Steps**\n\n1. Open a repository with a remote\n2. Suspend the laptop \
         for a few minutes\n3. Resume and wait\n\n- [x] reproduce on Linux\n- [ ] check the \
         timer after resume"
    );
    issue["labels"] = json!({ "nodes": [
        { "name": "bug", "color": "d73a4a", "description": null },
        { "name": "networking", "color": "0e8a16", "description": null }
    ] });
    issue["assignees"] = json!({ "nodes": [person("ada"), person("octocat")] });
    issue["milestone"] = json!({ "number": 4, "title": "0.4", "dueOn": null });
    issue["issueType"] = json!({ "name": "Bug" });
    issue["parent"] = json!({
        "number": 200, "title": "Background sync", "url": "https://github.com/ada/widgets/issues/200",
        "issueState": "OPEN", "stateReason": null,
        "repository": { "nameWithOwner": "ada/widgets" }
    });
    issue["closedByPullRequestsReferences"] = json!({ "nodes": [{
        "number": 240, "title": "Resume the fetch scheduler after sleep",
        "url": "https://github.com/ada/widgets/pull/240", "pullState": "OPEN",
        "repository": { "nameWithOwner": "ada/widgets" }
    }] });
    issue["reactionGroups"] = json!([
        { "content": "THUMBS_UP", "viewerHasReacted": true, "reactors": { "totalCount": 3 } },
        { "content": "EYES", "viewerHasReacted": false, "reactors": { "totalCount": 1 } }
    ]);
    let mut nodes = issue["timelineItems"]["nodes"].as_array().cloned().unwrap();
    nodes.insert(
        0,
        json!({
            "__typename": "LabeledEvent", "actor": person("grace"),
            "createdAt": "2026-12-01T09:10:00Z", "label": { "name": "bug", "color": "d73a4a" }
        }),
    );
    issue["timelineItems"]["totalCount"] = json!(nodes.len());
    issue["timelineItems"]["nodes"] = Value::Array(nodes);
    value.to_string()
}

#[test]
fn one_issue_dark() {
    one_issue(ThemeSetting::Dark, "issue-detail-dark");
}

#[test]
fn one_issue_light() {
    one_issue(ThemeSetting::Light, "issue-detail-light");
}

/// Issue #231 with a rich timeline, in `theme`, saved as `name`.
fn one_issue(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    let image = render_issue(theme);
    save(name, &image);
    assert_golden(name, &image);
}

/// Issue #231 with its rich timeline in `theme`.
pub(super) fn render_issue(theme: ThemeSetting) -> image::RgbaImage {
    render_issue_from(theme, rich_detail())
}

/// Issue #231 as `detail` answers for it, in `theme` (other reactions).
pub(super) fn render_issue_from(theme: ThemeSetting, detail: String) -> image::RgbaImage {
    let repo = widgets();
    let exchanges = vec![viewer(), no_notifications(), detail_probe(231), detail];
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                navigate(Screen::Issues, window, cx);
                window.dispatch_action(
                    Box::new(OpenIssue {
                        repo: RemoteRepo {
                            host: "github.com".to_owned(),
                            owner: "ada".to_owned(),
                            name: "widgets".to_owned(),
                        },
                        number: 231,
                    }),
                    cx,
                );
            });
        })
        .0
    })
}

// Issue types and pinned issues, the sidebar's sub-issues,
// dependencies, fields and linked branches, and a comment's edit
// history, for the width surveys.

/// The Open tab with typed rows and two pinned issues above them.
pub(super) fn render_list_extras(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let typed = |mut row: Value, name: &str, color: &str| {
        row["issueType"] = json!({ "name": name, "color": color });
        row
    };
    let mut rows = list_rows();
    if let Some(first) = rows.first_mut() {
        first["issueType"] = json!({ "name": "Bug", "color": "RED" });
    }
    if let Some(second) = rows.get_mut(1) {
        second["issueType"] = json!({ "name": "Feature", "color": "BLUE" });
    }
    let mut page: Value = serde_json::from_str(&open_page(&rows, true)).unwrap();
    page["response"]["body"]["data"]["repository"]["pinnedIssues"] = json!({ "nodes": [
        { "issue": typed(row(100, "Roadmap for 0.5"), "Epic", "PURPLE") },
        { "issue": typed(row(101, "Known issues on Wayland"), "Task", "YELLOW") }
    ] });
    let exchanges = vec![viewer(), no_notifications(), probe(), page.to_string()];
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                navigate(Screen::Issues, window, cx);
            });
        })
        .0
    })
}

/// One related issue in ada/widgets, for the sidebar.
fn related(number: u64, title: &str, state: &str, progress: Option<(u64, u64)>) -> Value {
    json!({
        "number": number,
        "title": title,
        "url": format!("https://github.com/ada/widgets/issues/{number}"),
        "issueState": state,
        "stateReason": null,
        "repository": { "nameWithOwner": "ada/widgets" },
        "subIssuesSummary": progress.map_or(
            json!({ "total": 0, "completed": 0 }),
            |(completed, total)| json!({ "total": total, "completed": completed }),
        )
    })
}

/// Issue #231 with sub-issues, a dependency each way, two fields and a linked branch.
pub(super) fn render_issue_extras(theme: ThemeSetting) -> image::RgbaImage {
    let mut value: Value = serde_json::from_str(&rich_detail()).unwrap();
    let issue = &mut value["response"]["body"]["data"]["repository"]["issue"];
    issue["issueType"] = json!({ "name": "Bug", "color": "RED" });
    issue["subIssuesSummary"] = json!({ "total": 3, "completed": 1 });
    issue["subIssues"] = json!({ "totalCount": 3, "nodes": [
        related(233, "Retry the fetch after wake", "CLOSED", None),
        related(235, "Measure timer drift across suspend", "OPEN", Some((1, 4))),
        related(236, "Log the scheduler's state", "OPEN", None)
    ] });
    issue["blockedBy"] = json!({ "totalCount": 1, "nodes": [
        related(210, "Monotonic clock source", "OPEN", None)
    ] });
    issue["blocking"] = json!({ "totalCount": 1, "nodes": [
        related(250, "Release 0.4", "OPEN", None)
    ] });
    issue["issueFieldValues"] = json!({ "nodes": [
        { "__typename": "IssueFieldSingleSelectValue", "field": { "name": "Priority" }, "option": "P1" },
        { "__typename": "IssueFieldNumberValue", "field": { "name": "Estimate" }, "number": 3.0 }
    ] });
    issue["linkedBranches"] = json!({ "nodes": [{
        "ref": { "name": "231-fetch-scheduler-stalls", "repository": { "nameWithOwner": "ada/widgets" } }
    }] });
    render_issue_from(theme, value.to_string())
}

/// Issue #231 with its comment's edit history open: three versions, the first as created.
pub(super) fn render_edit_history(theme: ThemeSetting) -> image::RgbaImage {
    let mut value: Value = serde_json::from_str(&rich_detail()).unwrap();
    let issue = &mut value["response"]["body"]["data"]["repository"]["issue"];
    let comment = &mut issue["timelineItems"]["nodes"][1];
    comment["lastEditedAt"] = json!("2026-12-02T12:00:00Z");
    let id = comment["id"].as_str().unwrap_or_default().to_owned();
    let edit = |at: &str, login: &str, text: &str| {
        json!({
            "editedAt": at,
            "editor": { "__typename": "User", "login": login, "avatarUrl": "" },
            "diff": text,
            "deletedAt": null
        })
    };
    let history = crate::pull_requests::graphql(
        "CommentEdits",
        json!({ "id": id }),
        json!({
            "rateLimit": crate::issues::rate_limit(),
            "node": {
                "__typename": "IssueComment",
                "includesCreatedEdit": true,
                "userContentEdits": { "totalCount": 3, "nodes": [
                    edit("2026-12-02T12:00:00Z", "grace", "It happens on every second start, after the laptop sleeps."),
                    edit("2026-12-02T11:00:00Z", "grace", "It happens on every second start."),
                    edit("2026-12-02T10:00:00Z", "grace", "It happens on every start.")
                ] }
            }
        }),
    );
    let repo = widgets();
    let exchanges = vec![
        viewer(),
        no_notifications(),
        detail_probe(231),
        value.to_string(),
        history,
    ];
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, move |_, window, cx| {
            sign_in_then(cx, window, move |window, cx| {
                navigate(Screen::Issues, window, cx);
                window.dispatch_action(
                    Box::new(OpenIssue {
                        repo: RemoteRepo {
                            host: "github.com".to_owned(),
                            owner: "ada".to_owned(),
                            name: "widgets".to_owned(),
                        },
                        number: 231,
                    }),
                    cx,
                );
                open_history_once_shown(id, cx);
            });
        })
        .0
    })
}

/// Opens comment `id`'s edit history as soon as the detail's timeline shows it.
fn open_history_once_shown(id: String, cx: &mut App) {
    let Some(shell) = AppState::global(cx).shell() else {
        return;
    };
    let opened = std::rc::Rc::new(std::cell::Cell::new(false));
    cx.observe(&shell, move |shell, cx| {
        let timeline = shell
            .read(cx)
            .screen_view(Screen::Issues)
            .and_then(|view| view.downcast::<lycoris_app::issues::IssuesScreen>().ok())
            .and_then(|screen| screen.read(cx).detail().cloned())
            .map(|detail| detail.read(cx).timeline().clone());
        let Some(timeline) = timeline else {
            return;
        };
        let (id, opened) = (id.clone(), opened.clone());
        cx.observe(&timeline, move |timeline, cx| {
            if !opened.get() {
                let shown =
                    timeline.update(cx, |timeline, cx| timeline.toggle_edit_history(&id, cx));
                opened.set(shown);
            }
        })
        .detach();
    })
    .detach();
}

#[test]
fn the_new_issue_sheet_dark() {
    the_new_issue_sheet(ThemeSetting::Dark, "issue-create-dark");
}

#[test]
fn the_new_issue_sheet_light() {
    the_new_issue_sheet(ThemeSetting::Light, "issue-create-light");
}

/// The new-issue sheet with the repository's templates, in `theme`, saved as `name`.
fn the_new_issue_sheet(theme: ThemeSetting, name: &str) {
    if !can_render() {
        return;
    }
    let image = render_new_issue(theme);
    save(name, &image);
    assert_golden(name, &image);
}

/// The new-issue sheet with the repository's templates in `theme`.
pub(super) fn render_new_issue(theme: ThemeSetting) -> image::RgbaImage {
    let repo = widgets();
    let mut exchanges = vec![
        viewer(),
        no_notifications(),
        probe(),
        open_page(&list_rows(), true),
    ];
    exchanges.extend(templates());
    at_golden_now(|| {
        render_app_with(theme, Some(&repo), &exchanges, |_, window, cx| {
            sign_in_then(cx, window, |window, cx| {
                navigate(Screen::Issues, window, cx);
                window.dispatch_action(Box::new(Create), cx);
            });
        })
        .0
    })
}

/// The list filtered through its field and filter menus (uses this module's fixtures).
pub(super) mod filters;
