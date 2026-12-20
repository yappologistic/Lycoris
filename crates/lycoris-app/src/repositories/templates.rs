//! Starter files for a new repository: GitHub's `.gitignore` templates and
//! licenses, listed once per host and kept for the rest of the run (they change rarely), and
//! the files made from the user's choices.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Datelike as _;
use gpui::{App, Global, Task};
use lycoris_git::InitFile;
use lycoris_github::{ApiError, Client, LicenseSummary};

/// The starter lists of one host.
#[derive(Debug, Default)]
pub(crate) struct StarterLists {
    /// `.gitignore` template names (`Rust`, `Node`, …), in GitHub's order.
    pub(crate) gitignore: Vec<String>,
    /// Commonly used licenses.
    pub(crate) licenses: Vec<LicenseSummary>,
}

/// The lists fetched this run, by host.
#[derive(Default)]
struct Cached(HashMap<String, Arc<StarterLists>>);

impl Global for Cached {}

/// The starter lists for `client`'s host: from memory when they were fetched this run,
/// otherwise from GitHub (and then kept).
pub(crate) fn lists(client: Client, cx: &mut App) -> Task<Result<Arc<StarterLists>, ApiError>> {
    let host = client.host().name().to_owned();
    if let Some(lists) = cx
        .try_global::<Cached>()
        .and_then(|cached| cached.0.get(&host))
    {
        return Task::ready(Ok(lists.clone()));
    }
    cx.spawn(async move |cx| {
        let gitignore = client.gitignore_templates().await?;
        let licenses = client.licenses().await?;
        let lists = Arc::new(StarterLists {
            gitignore,
            licenses,
        });
        cx.update(|cx| {
            cx.default_global::<Cached>().0.insert(host, lists.clone());
        });
        Ok(lists)
    })
}

/// What the user chose to start a repository with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StarterChoice {
    /// The repository name, the README's heading.
    pub(crate) name: String,
    /// The description, the README's first paragraph.
    pub(crate) description: String,
    /// Write a README.
    pub(crate) readme: bool,
    /// The `.gitignore` template to fetch.
    pub(crate) gitignore: Option<String>,
    /// The license key to fetch.
    pub(crate) license: Option<String>,
    /// The copyright holder for the license (the commit identity's name).
    pub(crate) holder: Option<String>,
}

/// The files `choice` asks for, fetching template and license texts from GitHub when chosen.
pub(crate) async fn files(
    choice: &StarterChoice,
    client: Option<&Client>,
) -> Result<Vec<InitFile>, ApiError> {
    let mut files = Vec::new();
    if choice.readme {
        files.push(InitFile {
            path: PathBuf::from("README.md"),
            contents: readme(&choice.name, &choice.description).into_bytes(),
        });
    }
    if let (Some(template), Some(client)) = (&choice.gitignore, client) {
        files.push(InitFile {
            path: PathBuf::from(".gitignore"),
            contents: client.gitignore_template(template).await?.into_bytes(),
        });
    }
    if let (Some(key), Some(client)) = (&choice.license, client) {
        let license = client.license(key).await?;
        let year = chrono::Local::now().year();
        files.push(InitFile {
            path: PathBuf::from("LICENSE"),
            contents: fill_license(&license.body, year, choice.holder.as_deref()).into_bytes(),
        });
    }
    Ok(files)
}

/// A README with the name as its heading and the description below.
pub(crate) fn readme(name: &str, description: &str) -> String {
    let description = description.trim();
    if description.is_empty() {
        format!("# {name}\n")
    } else {
        format!("# {name}\n\n{description}\n")
    }
}

/// GitHub's license text with the year and the copyright holder filled in. GitHub writes
/// them as `[year]`/`[yyyy]` and `[fullname]`; a holder that is unknown stays a placeholder
/// for the user to fill.
pub(crate) fn fill_license(body: &str, year: i32, holder: Option<&str>) -> String {
    let year = year.to_string();
    let body = body.replace("[year]", &year).replace("[yyyy]", &year);
    match holder.map(str::trim).filter(|holder| !holder.is_empty()) {
        Some(holder) => body.replace("[fullname]", holder),
        None => body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readmes_have_a_heading_and_an_optional_description() {
        assert_eq!(readme("tools", "  "), "# tools\n");
        assert_eq!(
            readme("tools", "Small helpers. "),
            "# tools\n\nSmall helpers.\n"
        );
    }

    #[test]
    fn license_placeholders_are_filled() {
        let mit = "Copyright (c) [year] [fullname]\n";
        assert_eq!(
            fill_license(mit, 2026, Some("Ada")),
            "Copyright (c) 2026 Ada\n"
        );
        assert_eq!(
            fill_license(mit, 2026, Some(" ")),
            "Copyright (c) 2026 [fullname]\n",
            "an empty name leaves the placeholder"
        );
        assert_eq!(
            fill_license("Copyright [yyyy]", 2026, None),
            "Copyright 2026"
        );
    }
}
