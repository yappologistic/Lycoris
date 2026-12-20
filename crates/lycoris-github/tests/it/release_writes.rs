//! Writing releases: the create, edit and delete writes go out as exactly the request the
//! endpoint documents, GitHub's answers read back, a tag that already has a release is refused
//! in GitHub's words, and generated notes come back as text for the form.

use lycoris_github::{
    ApiError, NotesRequest, ReleaseForm, ReleaseId, RepoRef, Resend, SavedRelease,
};
use serde_json::{Value, json};

use crate::support::{assert_finished, client, run};

fn repo() -> RepoRef {
    RepoRef::new("octo-org", "hello-world")
}

/// The JSON body of request `index`, whole (the replay matches bodies as a subset only).
fn sent(replay: &lycoris_github::ReplayTransport, index: usize) -> Value {
    serde_json::from_slice(replay.requests()[index].body_bytes()).unwrap()
}

#[test]
fn creating_editing_and_deleting_a_release_send_the_documented_requests() {
    let (client, replay) = client("releases_write");

    let notes = run(client.generate_release_notes(
        &repo(),
        &NotesRequest {
            tag_name: "v2.2.0".to_owned(),
            target_commitish: Some("main".to_owned()),
            previous_tag_name: None,
        },
    ))
    .unwrap();
    assert_eq!(notes.name, "v2.2.0");
    assert!(notes.body.starts_with("## What's Changed\n"));
    assert_eq!(
        sent(&replay, 0),
        json!({ "tag_name": "v2.2.0", "target_commitish": "main" }),
        "no previous tag: GitHub picks the previous release"
    );

    let form = ReleaseForm {
        tag_name: "v2.2.0".to_owned(),
        target_commitish: Some("main".to_owned()),
        name: "Hello 2.2".to_owned(),
        body: "Faster greetings.".to_owned(),
        draft: false,
        prerelease: false,
    };
    let create = form.create(&repo());
    assert_eq!(
        create.resend(),
        Resend::Ask,
        "a second copy makes a second release: ask first"
    );
    let body = run(client.write(&create)).unwrap();
    assert_eq!(
        SavedRelease::from_response(&body).unwrap(),
        SavedRelease {
            id: 2202,
            tag_name: "v2.2.0".to_owned(),
            name: Some("Hello 2.2".to_owned()),
            draft: false,
            html_url: "https://github.com/octo-org/hello-world/releases/tag/v2.2.0".to_owned(),
        }
    );
    assert_eq!(
        sent(&replay, 1),
        json!({
            "tag_name": "v2.2.0", "target_commitish": "main", "name": "Hello 2.2",
            "body": "Faster greetings.", "draft": false, "prerelease": false
        })
    );

    // The same tag again: GitHub's 422 comes back as its field error.
    let again = run(client.write(&form.create(&repo()))).unwrap_err();
    assert!(
        matches!(&again, ApiError::Validation { messages } if messages == &["Release.tag_name already_exists"]),
        "{again:?}"
    );

    // An edit sends the tag and every field that changed since the release was read; without
    // a target, none is sent (the tag exists).
    let read = ReleaseForm {
        tag_name: "v2.1.0-rc.2".to_owned(),
        target_commitish: None,
        name: "2.1.0 release candidate".to_owned(),
        body: "Try it now.".to_owned(),
        draft: true,
        prerelease: false,
    };
    let edit = ReleaseForm {
        tag_name: "v2.1.0-rc.2".to_owned(),
        target_commitish: None,
        name: "2.1.0 release candidate 2".to_owned(),
        body: "Try it.".to_owned(),
        draft: false,
        prerelease: true,
    }
    .update(&read, &repo(), ReleaseId(2110));
    assert_eq!(edit.resend(), Resend::Safe, "a PATCH sets a state");
    let saved = SavedRelease::from_response(&run(client.write(&edit)).unwrap()).unwrap();
    assert_eq!((saved.id, saved.draft), (2110, false));
    assert_eq!(
        sent(&replay, 3),
        json!({
            "tag_name": "v2.1.0-rc.2", "name": "2.1.0 release candidate 2", "body": "Try it.",
            "draft": false, "prerelease": true
        })
    );

    let deleted = run(client.write(&ReleaseId(2110).delete(&repo()))).unwrap();
    assert!(deleted.is_empty(), "204: no body");
    assert_eq!(replay.requests()[4].method().as_str(), "DELETE");
    assert_finished(&replay);
}
