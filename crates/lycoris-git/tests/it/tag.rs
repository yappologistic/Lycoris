//! Tags: the list against `git for-each-ref refs/tags`, creation and deletion.

use std::os::unix::fs::PermissionsExt as _;

use lycoris_git::{NewTag, Oid, RefError, TagOutcome};
use lycoris_testkit::TestRepo;

use crate::support::open;

#[test]
fn tags_match_for_each_ref_with_annotations_peeled_to_commits() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        tag light
        write a.txt two
        commit second
        ",
    );
    repo.git(&["tag", "-a", "-m", "Release one\n\nWith a body.", "v1.0"]);
    repo.git(&["tag", "-a", "-m", "tag of a tag", "nested", "v1.0"]);
    repo.git(&["tag", "tree-tag", "HEAD^{tree}"]);
    let expected: Vec<(String, String, String)> = repo
        .git(&[
            "for-each-ref",
            "--format=%(refname:short)%00%(if)%(*objectname)%(then)%(*objectname)%(else)%(objectname)%(end)%00%(*objecttype)%(objecttype)",
            "refs/tags",
        ])
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split('\0').collect();
            (fields[0].to_owned(), fields[1].to_owned(), fields[2].to_owned())
        })
        // A tag of a tree leads to no commit, so the engine leaves it out.
        .filter(|(name, ..)| name != "tree-tag")
        .collect();
    let tags = open(&repo).tags().unwrap();
    let actual: Vec<(String, String)> = tags
        .iter()
        .map(|tag| (tag.name.to_string(), tag.target.to_string()))
        .collect();
    assert_eq!(
        actual,
        expected
            .iter()
            .map(|(name, target, _)| (name.clone(), target.clone()))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        actual
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["light", "nested", "v1.0"]
    );

    let light = &tags[0];
    assert_eq!(light.annotation, None);
    let release = &tags[2];
    let annotation = release.annotation.as_ref().unwrap();
    assert_eq!(annotation.message, "Release one\n\nWith a body.\n");
    let tagger = annotation.tagger.as_ref().unwrap();
    assert_eq!(tagger.name, lycoris_testkit::NAME);
    assert_eq!(tagger.email, lycoris_testkit::EMAIL);
    assert_eq!(
        tags[1].target, release.target,
        "a tag of a tag peels to the same commit"
    );
}

#[test]
fn hidden_namespaces_are_left_out() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        tag visible
        tag wip/hidden
        ",
    );
    let engine = lycoris_git::Repository::discover_with(
        repo.path(),
        lycoris_git::RepositoryOptions {
            env: crate::support::env(&repo),
            hidden_refs: lycoris_git::HiddenRefs::new(["refs/tags/wip/"]),
        },
    )
    .unwrap();
    let names: Vec<String> = engine
        .tags()
        .unwrap()
        .into_iter()
        .map(|tag| tag.name.to_string())
        .collect();
    assert_eq!(names, ["visible"]);
}

#[test]
fn lightweight_and_annotated_tags_are_created_as_git_would() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        write a.txt two
        commit second
        ",
    );
    let engine = open(&repo);
    let first: Oid = repo.rev_parse("HEAD~1").parse().unwrap();
    let outcome = engine
        .create_tag(&NewTag {
            name: "light".to_owned(),
            target: first,
            message: None,
        })
        .unwrap();
    assert_eq!(outcome, TagOutcome::Created);
    assert_eq!(repo.git(&["cat-file", "-t", "refs/tags/light"]), "commit\n");
    assert_eq!(repo.rev_parse("light"), first.to_string());

    let head: Oid = repo.rev_parse("HEAD").parse().unwrap();
    engine
        .create_tag(&NewTag {
            name: "v2".to_owned(),
            target: head,
            message: Some("Version 2  \n\n#1 fixed\n\n\n".to_owned()),
        })
        .unwrap();
    assert_eq!(repo.git(&["cat-file", "-t", "refs/tags/v2"]), "tag\n");
    assert_eq!(repo.rev_parse("v2^{commit}"), head.to_string());
    assert_eq!(
        repo.git(&["tag", "-l", "--format=%(contents)", "v2"]),
        "Version 2\n\n#1 fixed\n\n",
        "whitespace cleanup only: `#` lines are kept"
    );
}

#[test]
fn existing_and_invalid_names_are_refused_before_git_runs() {
    let repo = TestRepo::script("write a.txt one\ncommit first\ntag taken");
    let engine = open(&repo);
    let head: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let tag = |name: &str| NewTag {
        name: name.to_owned(),
        target: head,
        message: None,
    };
    assert!(matches!(
        engine.create_tag(&tag("taken")),
        Err(RefError::Exists { name }) if name == "taken"
    ));
    for bad in ["bad..name", "-option", "trailing.lock", "sp ace"] {
        assert!(
            matches!(
                engine.create_tag(&tag(bad)),
                Err(RefError::InvalidName { .. })
            ),
            "{bad}"
        );
    }
    assert_eq!(repo.git(&["tag", "-l"]), "taken\n");
}

#[test]
fn a_failing_signer_with_tag_gpgsign_gives_signing_failed_and_no_tag() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        write gpg.sh #!/bin/sh\\necho 'gpg: signing failed: No pinentry' >&2\\nexit 2
        chmod +x gpg.sh
        git config tag.gpgSign true
        ",
    );
    let script = repo.path().join("gpg.sh");
    assert!(std::fs::metadata(&script).unwrap().permissions().mode() & 0o100 != 0);
    repo.git(&["config", "gpg.program", script.to_str().unwrap()]);
    let engine = open(&repo);
    let head: Oid = repo.rev_parse("HEAD").parse().unwrap();
    let outcome = engine
        .create_tag(&NewTag {
            name: "signed".to_owned(),
            target: head,
            message: Some("signed release".to_owned()),
        })
        .unwrap();
    let TagOutcome::SigningFailed { output } = outcome else {
        panic!("expected SigningFailed, got {outcome:?}");
    };
    assert!(output.contains("No pinentry"), "{output}");
    assert_eq!(repo.git(&["tag", "-l"]), "");

    // A lightweight tag is never signed, so the same configuration still makes it.
    let outcome = engine
        .create_tag(&NewTag {
            name: "light".to_owned(),
            target: head,
            message: None,
        })
        .unwrap();
    assert_eq!(outcome, TagOutcome::Created);
}

#[test]
fn deleting_returns_the_old_ref_value() {
    let repo = TestRepo::script(
        "
        write a.txt one
        commit first
        tag light
        git tag -a -m annotated heavy
        ",
    );
    let engine = open(&repo);
    let heavy_object = repo.rev_parse("refs/tags/heavy");
    assert_eq!(
        engine.delete_tag("heavy").unwrap().to_string(),
        heavy_object
    );
    assert_eq!(
        engine.delete_tag("light").unwrap().to_string(),
        repo.rev_parse("HEAD")
    );
    assert_eq!(repo.git(&["tag", "-l"]), "");
    assert!(matches!(
        engine.delete_tag("light"),
        Err(RefError::NotFound { .. })
    ));
}
