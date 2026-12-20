//! Template repositories: the list is the templates among the user's repositories
//! over as many pages as GitHub has (up to the limit), with who may own a new repository;
//! creating sends exactly the documented input and returns the URLs to clone.

use lycoris_github::{
    ApiError, NewFromTemplate, ReplayTransport, TemplateOwner, TemplateRepository,
    TemplateVisibility,
};
use serde_json::{Value, json};

use crate::support::{assert_finished, client, run};

/// The JSON bodies of the requests the replay received, in order.
fn sent(replay: &ReplayTransport) -> Vec<Value> {
    replay
        .requests()
        .iter()
        .filter_map(|request| serde_json::from_slice(request.body_bytes()).ok())
        .collect()
}

#[test]
fn templates_are_the_template_repositories_of_every_page_with_their_possible_owners() {
    let (client, replay) = client("repo_templates_list");

    let available = run(client.template_repositories()).unwrap();

    assert_eq!(
        available.templates,
        [
            TemplateRepository {
                id: "R_kgDOAAAAA2".to_owned(),
                owner: "widgets-inc".to_owned(),
                name: "service-template".to_owned(),
                description: Some("Starting point for a new service".to_owned()),
                private: true,
            },
            TemplateRepository {
                id: "R_kgDOAAAAA4".to_owned(),
                owner: "ada".to_owned(),
                name: "paper-template".to_owned(),
                description: None,
                private: false,
            },
            TemplateRepository {
                id: "R_kgDOAAAAA6".to_owned(),
                owner: "grace".to_owned(),
                name: "cli-template".to_owned(),
                description: Some("A command-line tool with tests and releases".to_owned()),
                private: false,
            },
        ],
        "only templates, in GitHub's order; a blank description is none"
    );
    assert_eq!(
        available.owners,
        [
            TemplateOwner {
                id: "U_kgDOAAAAAQ".to_owned(),
                login: "ada".to_owned(),
            },
            TemplateOwner {
                id: "O_kgDOAAAAAg".to_owned(),
                login: "widgets-inc".to_owned(),
            },
        ],
        "the user first; an organization she cannot create in is left out"
    );

    let bodies = sent(&replay);
    assert_eq!(bodies.len(), 2, "one request per page");
    assert_eq!(bodies[0]["operationName"], "TemplateRepositories");
    assert_eq!(bodies[0]["variables"], json!({ "after": null }));
    assert_eq!(
        bodies[1]["variables"],
        json!({ "after": "Y3Vyc29yOnYyOpHOAAAABA==" })
    );
    assert_eq!(
        bodies[0]["query"],
        include_str!("../../src/graphql/template_repositories.graphql")
    );
    assert_finished(&replay);
}

#[test]
fn creating_from_a_template_sends_the_documented_input_and_returns_where_to_clone() {
    let (client, replay) = client("repo_templates_create");

    let created = run(client.create_from_template(&NewFromTemplate {
        template_id: "R_kgDOAAAAA2".to_owned(),
        owner_id: "O_kgDOAAAAAg".to_owned(),
        name: "billing".to_owned(),
        description: Some("Invoices and receipts".to_owned()),
        visibility: TemplateVisibility::Private,
        include_all_branches: true,
    }))
    .unwrap();

    assert_eq!(created.owner, "widgets-inc");
    assert_eq!(created.name, "billing");
    assert_eq!(created.url, "https://github.com/widgets-inc/billing");
    assert_eq!(created.ssh_url, "git@github.com:widgets-inc/billing.git");
    assert!(created.private);

    // A taken name: GitHub's refusal comes back with its message, and nothing else is sent.
    let refused = run(client.create_from_template(&NewFromTemplate {
        template_id: "R_kgDOAAAAA2".to_owned(),
        owner_id: "U_kgDOAAAAAQ".to_owned(),
        name: "scratch".to_owned(),
        description: Some("  ".to_owned()),
        visibility: TemplateVisibility::Public,
        include_all_branches: false,
    }))
    .unwrap_err();
    let ApiError::GraphQl { messages } = &refused else {
        panic!("a GraphQL refusal: {refused:?}");
    };
    assert_eq!(messages, &["Name already exists on this account"]);

    let bodies = sent(&replay);
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0]["operationName"], "CloneTemplate");
    assert_eq!(
        bodies[0]["variables"],
        json!({ "input": {
            "repositoryId": "R_kgDOAAAAA2",
            "ownerId": "O_kgDOAAAAAg",
            "name": "billing",
            "description": "Invoices and receipts",
            "visibility": "PRIVATE",
            "includeAllBranches": true,
        } })
    );
    assert_eq!(
        bodies[1]["variables"],
        json!({ "input": {
            "repositoryId": "R_kgDOAAAAA2",
            "ownerId": "U_kgDOAAAAAQ",
            "name": "scratch",
            "visibility": "PUBLIC",
            "includeAllBranches": false,
        } }),
        "a blank description is not sent"
    );
    assert_eq!(
        bodies[0]["query"],
        include_str!("../../src/graphql/clone_template.graphql")
    );
    assert_finished(&replay);
}
