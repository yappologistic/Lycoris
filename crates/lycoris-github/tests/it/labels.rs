//! Labels, assignees and milestones: the pickers' listings and the sidebar's writes.

use lycoris_github::{Label, RepoRef, WriteRequest};

use crate::support::{self, assert_finished, run};

fn hello_world() -> RepoRef {
    RepoRef::new("octocat", "Hello-World")
}

#[test]
fn labels_follow_pages_and_milestones_list_open_ones_by_due_date() {
    let (client, replay) = support::client("labels");
    let labels = run(client.labels(&hello_world())).unwrap();
    let names: Vec<&str> = labels.iter().map(|label| label.name.as_str()).collect();
    assert_eq!(names, ["bug", "good first issue", "network"]);
    assert_eq!(
        labels[0].description.as_deref(),
        Some("Something isn't working")
    );
    assert_eq!(labels[1].description, None);

    let milestones = run(client.milestones(&hello_world())).unwrap();
    let titles: Vec<(u64, &str)> = milestones
        .iter()
        .map(|milestone| (milestone.number, milestone.title.as_str()))
        .collect();
    assert_eq!(titles, [(4, "v1.2"), (5, "Someday")]);
    assert!(milestones[0].due_on.is_some() && milestones[1].due_on.is_none());
    assert_finished(&replay);
}

#[test]
fn sidebar_writes_add_and_remove_exactly_what_changed() {
    let (client, replay) = support::client("label_writes");
    let repo = hello_world();
    let added = run(client.write(&WriteRequest::add_labels(
        &repo,
        1347,
        &["network".to_owned(), "ui".to_owned()],
    )))
    .unwrap();
    let labels: Vec<Label> = serde_json::from_slice(&added).unwrap();
    assert_eq!(labels.len(), 3);
    // The name is one path segment, percent-encoded.
    run(client.write(&WriteRequest::remove_label(&repo, 1347, "good first issue"))).unwrap();
    run(client.write(&WriteRequest::add_assignees(
        &repo,
        1347,
        &["hubot".to_owned()],
    )))
    .unwrap();
    run(client.write(&WriteRequest::remove_assignees(
        &repo,
        1347,
        &["monalisa".to_owned()],
    )))
    .unwrap();
    run(client.write(&WriteRequest::set_milestone(&repo, 1347, None))).unwrap();
    assert_finished(&replay);

    let bodies: Vec<String> = replay
        .requests()
        .iter()
        .map(|request| String::from_utf8(request.body_bytes().to_vec()).unwrap())
        .collect();
    assert_eq!(
        bodies,
        [
            r#"{"labels":["network","ui"]}"#,
            "",
            r#"{"assignees":["hubot"]}"#,
            r#"{"assignees":["monalisa"]}"#,
            r#"{"milestone":null}"#,
        ]
    );
}
