//! Starter files for a new repository: `.gitignore` templates and licenses.
//!
//! Both lists change rarely; the caller caches them. The license text keeps GitHub's
//! placeholders (`[year]`, `[fullname]`) for the caller to fill.

use serde::Deserialize;

use crate::Client;
use crate::error::ApiError;
use crate::repos::PER_PAGE;

/// A license in GitHub's list of commonly used licenses (`GET /licenses`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseSummary {
    /// The key to fetch it with (`mit`, `apache-2.0`).
    pub key: String,
    /// The display name (`MIT License`).
    pub name: String,
    /// The SPDX identifier (`MIT`), when the license has one.
    pub spdx_id: Option<String>,
}

/// A license with its text (`GET /licenses/{license}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct License {
    /// The key (`mit`).
    pub key: String,
    /// The display name.
    pub name: String,
    /// The SPDX identifier, when the license has one.
    pub spdx_id: Option<String>,
    /// The full text, with `[year]` and `[fullname]` (and similar) placeholders.
    pub body: String,
}

const TEMPLATES_ROUTE: &str = "GET /gitignore/templates";
const TEMPLATE_ROUTE: &str = "GET /gitignore/templates/{name}";
const LICENSES_ROUTE: &str = "GET /licenses";
const LICENSE_ROUTE: &str = "GET /licenses/{license}";

#[derive(Deserialize)]
struct WireTemplate {
    source: String,
}

#[derive(Deserialize)]
struct WireLicenseSummary {
    key: String,
    name: String,
    spdx_id: Option<String>,
}

#[derive(Deserialize)]
struct WireLicense {
    key: String,
    name: String,
    spdx_id: Option<String>,
    body: String,
}

/// GitHub reports `NOASSERTION` for licenses without an SPDX identifier.
fn spdx(id: Option<String>) -> Option<String> {
    id.filter(|id| id != "NOASSERTION")
}

impl Client {
    /// The names of the `.gitignore` templates GitHub offers (`Rust`, `Node`, ...), in GitHub's
    /// order.
    #[tracing::instrument(skip_all)]
    pub async fn gitignore_templates(&self) -> Result<Vec<String>, ApiError> {
        let url = self.rest_url(&["gitignore", "templates"]);
        let (names, _) = self.get_json::<Vec<String>>(url, TEMPLATES_ROUTE).await?;
        Ok(names)
    }

    /// The text of `.gitignore` template `name` (a name from
    /// [`gitignore_templates`](Self::gitignore_templates)).
    #[tracing::instrument(skip_all)]
    pub async fn gitignore_template(&self, name: &str) -> Result<String, ApiError> {
        let url = self.rest_url(&["gitignore", "templates", name]);
        let (template, _) = self.get_json::<WireTemplate>(url, TEMPLATE_ROUTE).await?;
        Ok(template.source)
    }

    /// GitHub's commonly used licenses (about a dozen, one page).
    #[tracing::instrument(skip_all)]
    pub async fn licenses(&self) -> Result<Vec<LicenseSummary>, ApiError> {
        let mut url = self.rest_url(&["licenses"]);
        url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        let (licenses, _) = self
            .get_json::<Vec<WireLicenseSummary>>(url, LICENSES_ROUTE)
            .await?;
        Ok(licenses
            .into_iter()
            .map(|wire| LicenseSummary {
                key: wire.key,
                name: wire.name,
                spdx_id: spdx(wire.spdx_id),
            })
            .collect())
    }

    /// License `key` with its text.
    #[tracing::instrument(skip_all)]
    pub async fn license(&self, key: &str) -> Result<License, ApiError> {
        let url = self.rest_url(&["licenses", key]);
        let (wire, _) = self.get_json::<WireLicense>(url, LICENSE_ROUTE).await?;
        Ok(License {
            key: wire.key,
            name: wire.name,
            spdx_id: spdx(wire.spdx_id),
            body: wire.body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noassertion_means_no_spdx_id() {
        assert_eq!(spdx(Some("NOASSERTION".to_owned())), None);
        assert_eq!(spdx(Some("MIT".to_owned())), Some("MIT".to_owned()));
        assert_eq!(spdx(None), None);
    }
}
