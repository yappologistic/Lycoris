//! [`Host`]: which GitHub a client talks to, and the URLs that follow from it.

use url::Url;

/// A GitHub host: `github.com` or a GitHub Enterprise Server instance.
///
/// The host decides every base URL: the REST API (`https://api.github.com` or
/// `https://<host>/api/v3`), GraphQL (`https://api.github.com/graphql` or
/// `https://<host>/api/graphql`) and the web and OAuth endpoints (`https://<host>`). It is
/// validated once, so building request URLs from it cannot fail later.
///
/// An enterprise on GitHub Enterprise Cloud with data residency has a host of its own under
/// `ghe.com` (`octocorp.ghe.com`). It is no Enterprise Server: like github.com, its REST API is
/// at `https://api.<host>` and GraphQL at `https://api.<host>/graphql`.
///
/// It also carries the REST API version sent to the host (`X-GitHub-Api-Version`): github.com
/// always gets the newest, an Enterprise Server the oldest every supported release accepts
/// until [`Host::with_installed_version`] says what the server runs (its `GET /api/v3/meta`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    name: String,
    kind: HostKind,
    api: Url,
    graphql: Url,
    web: Url,
    api_version: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostKind {
    GitHubCom,
    Enterprise,
}

/// The host name of github.com, as written in settings and remote URLs.
pub const GITHUB_COM: &str = "github.com";

/// Names of github.com that are not hosts of their own: typed as a server's address, they mean
/// github.com ([`Host::from_address`]).
const GITHUB_COM_ALIASES: [&str; 2] = ["www.github.com", "api.github.com"];

/// The domain every GitHub Enterprise Cloud host with data residency is under
/// (`octocorp.ghe.com`), with its leading dot.
const ENTERPRISE_CLOUD_DOMAIN: &str = ".ghe.com";

/// REST API version sent to github.com (`X-GitHub-Api-Version`).
const GITHUB_COM_API_VERSION: &str = "2026-03-10";

/// REST API version sent to an Enterprise Server whose release is not known (yet), or older
/// than [`ENTERPRISE_NEWEST_FROM`]: every supported release accepts it, and GitHub uses it when
/// no version is sent.
const ENTERPRISE_API_VERSION: &str = "2022-11-28";

/// The first Enterprise Server release that accepts [`GITHUB_COM_API_VERSION`] (the GHES 3.21
/// "API versions" page lists `2026-03-10` and `2022-11-28`; 3.20's lists only `2022-11-28`).
const ENTERPRISE_NEWEST_FROM: (u32, u32) = (3, 21);

/// A host name that cannot be a GitHub host.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{name}` is not a valid host name")]
pub struct InvalidHost {
    /// The rejected input.
    pub name: String,
}

impl Host {
    /// Parses what someone types as a server's address: `ghe.example.com`,
    /// `https://ghe.example.com/` or a pasted `https://ghe.example.com/api/v3`, normalised to
    /// `https://<host>`. `http://` is accepted and upgraded: requests carry the token, so they
    /// only ever go over https. Anything else in the address (a path, a query, a user name) is
    /// rejected rather than dropped, so the host is never a guess.
    ///
    /// github.com's other names (`www.github.com`, as the browser's address bar may show it,
    /// and `api.github.com`) mean github.com: neither is a server of its own, and taken as
    /// one every request would go to an API root that does not exist.
    ///
    /// An enterprise's API address on GitHub Enterprise Cloud (`api.octocorp.ghe.com`) means
    /// the enterprise's host (`octocorp.ghe.com`), the one its remote URLs name.
    pub fn from_address(address: &str) -> Result<Host, InvalidHost> {
        let invalid = || InvalidHost {
            name: address.to_owned(),
        };
        let trimmed = address.trim();
        let lower = trimmed.to_ascii_lowercase();
        let rest = ["https://", "http://"]
            .iter()
            .find_map(|scheme| lower.strip_prefix(scheme).map(|_| &trimmed[scheme.len()..]))
            .unwrap_or(trimmed);
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let path = path.trim_end_matches('/');
        if !(path.is_empty() || path.eq_ignore_ascii_case("api/v3")) {
            return Err(invalid());
        }
        let authority = authority.strip_suffix(":443").unwrap_or(authority);
        let authority = if GITHUB_COM_ALIASES
            .iter()
            .any(|alias| authority.eq_ignore_ascii_case(alias))
        {
            GITHUB_COM
        } else {
            enterprise_cloud_host(authority)
        };
        Host::new(authority).map_err(|_| invalid())
    }

    /// Parses a host name such as `github.com` or `git.example.com:8443` (no scheme, no path).
    /// Names are case-insensitive and stored lowercase.
    pub fn new(name: &str) -> Result<Host, InvalidHost> {
        let invalid = || InvalidHost {
            name: name.to_owned(),
        };
        let lower = name.trim().to_ascii_lowercase();
        if lower.is_empty() || lower.contains(['/', '@', '?', '#', ' ']) {
            return Err(invalid());
        }
        let web = Url::parse(&format!("https://{lower}/")).map_err(|_| invalid())?;
        // The URL parser normalises what it accepts (IDNA, default ports); insisting on a round
        // trip rejects anything that would not name the same server when printed back.
        let authority = match web.port() {
            Some(port) => format!("{}:{port}", web.host_str().unwrap_or_default()),
            None => web.host_str().unwrap_or_default().to_owned(),
        };
        if authority != lower {
            return Err(invalid());
        }

        let (kind, api, graphql) = if lower == GITHUB_COM {
            (
                HostKind::GitHubCom,
                Url::parse("https://api.github.com/"),
                Url::parse("https://api.github.com/graphql"),
            )
        } else if lower.ends_with(ENTERPRISE_CLOUD_DOMAIN) {
            let api = format!("https://api.{lower}/");
            (
                HostKind::Enterprise,
                Url::parse(&api),
                Url::parse(&format!("{api}graphql")),
            )
        } else {
            (
                HostKind::Enterprise,
                web.join("api/v3/"),
                web.join("api/graphql"),
            )
        };
        Ok(Host {
            name: lower,
            kind,
            api: api.map_err(|_| invalid())?,
            graphql: graphql.map_err(|_| invalid())?,
            web,
            api_version: match kind {
                HostKind::GitHubCom => GITHUB_COM_API_VERSION,
                HostKind::Enterprise => ENTERPRISE_API_VERSION,
            },
        })
    }

    /// The host name, lowercase, as given to [`Host::new`].
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether this is github.com rather than an Enterprise Server.
    pub fn is_github_com(&self) -> bool {
        self.kind == HostKind::GitHubCom
    }

    /// The REST API version this client sends to the host.
    pub fn api_version(&self) -> &'static str {
        self.api_version
    }

    /// This host, sending the newest API version the Enterprise Server release
    /// `installed_version` (its `GET /api/v3/meta`, such as `"3.21.0"`) accepts. A version that
    /// does not read as `<major>.<minor>` keeps the version every release accepts; github.com
    /// is unchanged.
    #[must_use]
    pub fn with_installed_version(mut self, installed_version: &str) -> Host {
        if self.kind == HostKind::Enterprise {
            self.api_version = match release(installed_version) {
                Some(release) if release >= ENTERPRISE_NEWEST_FROM => GITHUB_COM_API_VERSION,
                _ => ENTERPRISE_API_VERSION,
            };
        }
        self
    }

    /// A REST endpoint: the API base followed by `segments`, each percent-encoded, so an owner
    /// or branch name can never add path components of its own.
    pub(crate) fn rest(&self, segments: &[&str]) -> Url {
        append_segments(&self.api, segments)
    }

    /// The GraphQL endpoint.
    pub(crate) fn graphql(&self) -> Url {
        self.graphql.clone()
    }

    /// An endpoint on the host's attachment service (`https://uploads.<host>/<segments>`,
    /// the GitHub CLI's `UserAssetUploadPrefix`); only github.com has one Lycoris uses.
    pub(crate) fn uploads(&self, segments: &[&str]) -> Option<Url> {
        let base = Url::parse(&format!("https://uploads.{}/", self.name)).ok()?;
        Some(append_segments(&base, segments))
    }

    /// An endpoint for release files: `https://uploads.github.com/<segments>`,
    /// `https://uploads.<host>/<segments>` for an enterprise under `ghe.com`, and
    /// `https://<host>/api/uploads/<segments>` on an Enterprise Server. Made from the host
    /// alone: the `upload_url` a release's answer carries is never trusted with the token.
    pub(crate) fn release_uploads(&self, segments: &[&str]) -> Url {
        let subdomain = self.is_github_com() || self.name.ends_with(ENTERPRISE_CLOUD_DOMAIN);
        let base = if subdomain {
            Url::parse(&format!("https://uploads.{}/", self.name))
        } else {
            self.web.join("api/uploads/")
        };
        debug_assert!(base.is_ok(), "a checked host name makes a URL");
        // Never reached: a path on the host itself, which has no such endpoint.
        append_segments(base.as_ref().unwrap_or(&self.web), segments)
    }

    /// A web or OAuth endpoint on the host itself (`https://<host>/<segments>`).
    pub(crate) fn web(&self, segments: &[&str]) -> Url {
        append_segments(&self.web, segments)
    }

    /// Whether `url` points at this host's REST API, so the token may be sent to it. Used for
    /// pagination links, which GitHub returns as absolute URLs.
    pub(crate) fn is_api_url(&self, url: &Url) -> bool {
        url.scheme() == "https"
            && url.host_str() == self.api.host_str()
            && url.port_or_known_default() == self.api.port_or_known_default()
            && url.path().starts_with(self.api.path())
    }
}

/// `octocorp.ghe.com` for `api.octocorp.ghe.com`, the API address of a GitHub Enterprise Cloud
/// host; any other name as given.
fn enterprise_cloud_host(authority: &str) -> &str {
    const API: &str = "api.";
    let lower = authority.to_ascii_lowercase();
    if lower.starts_with(API) && lower.ends_with(ENTERPRISE_CLOUD_DOMAIN) {
        authority.get(API.len()..).unwrap_or(authority)
    } else {
        authority
    }
}

/// `"3.21.0"` (or `"3.21"`) as `(3, 21)`.
fn release(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

fn append_segments(base: &Url, segments: &[&str]) -> Url {
    let mut url = base.clone();
    if let Ok(mut path) = url.path_segments_mut() {
        path.pop_if_empty().extend(segments);
    } else {
        debug_assert!(false, "https URLs always have a path");
    }
    url
}

#[cfg(test)]
mod tests {
    use super::{Host, InvalidHost};

    #[test]
    fn github_com_uses_the_api_subdomain() {
        let host = Host::new("GitHub.com").unwrap();
        assert!(host.is_github_com());
        assert_eq!(host.name(), "github.com");
        assert_eq!(
            host.rest(&["repos", "cli", "cli"]).as_str(),
            "https://api.github.com/repos/cli/cli"
        );
        assert_eq!(host.graphql().as_str(), "https://api.github.com/graphql");
        assert_eq!(
            host.web(&["login", "device", "code"]).as_str(),
            "https://github.com/login/device/code"
        );
        assert_eq!(host.api_version(), "2026-03-10");
    }

    #[test]
    fn enterprise_uses_api_v3_on_the_host() {
        let host = Host::new("git.example.com:8443").unwrap();
        assert!(!host.is_github_com());
        assert_eq!(
            host.rest(&["user"]).as_str(),
            "https://git.example.com:8443/api/v3/user"
        );
        assert_eq!(
            host.graphql().as_str(),
            "https://git.example.com:8443/api/graphql"
        );
        assert_eq!(host.api_version(), "2022-11-28");
    }

    #[test]
    fn enterprise_cloud_uses_the_api_subdomain_of_its_own_host() {
        let host = Host::new("Octocorp.GHE.com").unwrap();
        assert!(!host.is_github_com());
        assert_eq!(host.name(), "octocorp.ghe.com");
        assert_eq!(
            host.rest(&["user"]).as_str(),
            "https://api.octocorp.ghe.com/user"
        );
        assert_eq!(
            host.graphql().as_str(),
            "https://api.octocorp.ghe.com/graphql"
        );
        assert_eq!(
            host.web(&["login", "device"]).as_str(),
            "https://octocorp.ghe.com/login/device"
        );
        let next = url::Url::parse("https://api.octocorp.ghe.com/repositories/1/pulls?page=2");
        assert!(host.is_api_url(&next.unwrap()));
        let elsewhere = url::Url::parse("https://octocorp.ghe.com/api/v3/user").unwrap();
        assert!(!host.is_api_url(&elsewhere));

        // The API address typed at sign-in names the same host as the remote URLs do.
        for address in ["api.octocorp.ghe.com", "https://API.octocorp.ghe.com/"] {
            assert_eq!(Host::from_address(address).unwrap(), host, "{address}");
        }
        // A server that only looks alike keeps the Enterprise Server layout.
        let server = Host::new("ghe.com.example.org").unwrap();
        assert_eq!(
            server.rest(&["user"]).as_str(),
            "https://ghe.com.example.org/api/v3/user"
        );
    }

    #[test]
    fn segments_are_percent_encoded() {
        let host = Host::new("github.com").unwrap();
        let url = host.rest(&["repos", "o", "../../user", "pulls"]);
        assert_eq!(
            url.as_str(),
            "https://api.github.com/repos/o/..%2F..%2Fuser/pulls"
        );
    }

    #[test]
    fn rejects_anything_but_a_host_name() {
        for name in [
            "",
            "https://github.com",
            "github.com/cli",
            "user@github.com",
            "git hub.com",
            "github.com?x",
            "github.com:443",
        ] {
            assert_eq!(
                Host::new(name),
                Err(InvalidHost {
                    name: name.to_owned()
                }),
                "{name:?}"
            );
        }
    }

    #[test]
    fn an_address_is_normalised_to_its_https_host() {
        for address in [
            "ghe.example.com",
            "  GHE.example.com ",
            "https://ghe.example.com",
            "https://ghe.example.com/",
            "HTTPS://ghe.example.com/api/v3/",
            "http://ghe.example.com",
            "https://ghe.example.com:443/",
        ] {
            let host = Host::from_address(address).unwrap();
            assert_eq!(host.name(), "ghe.example.com", "{address:?}");
            assert_eq!(
                host.rest(&["meta"]).as_str(),
                "https://ghe.example.com/api/v3/meta",
                "{address:?}"
            );
        }
        assert_eq!(
            Host::from_address("http://ghe.example.com:8443")
                .unwrap()
                .name(),
            "ghe.example.com:8443"
        );
        assert!(
            Host::from_address("https://github.com/")
                .unwrap()
                .is_github_com()
        );
        // github.com by its other names is github.com, never an Enterprise Server.
        for address in [
            "www.github.com",
            "https://www.github.com/",
            "https://WWW.GitHub.com",
            "api.github.com",
            "https://api.github.com/",
        ] {
            let host = Host::from_address(address).unwrap();
            assert!(host.is_github_com(), "{address:?}");
            assert_eq!(
                host.rest(&["user"]).as_str(),
                "https://api.github.com/user",
                "{address:?}"
            );
        }
        for address in [
            "",
            "https://",
            "https://ghe.example.com/cli/cli",
            "https://user@ghe.example.com",
            "https://ghe.example.com/?next=x",
            "ftp://ghe.example.com",
        ] {
            assert!(Host::from_address(address).is_err(), "{address:?}");
        }
    }

    #[test]
    fn an_enterprise_server_gets_the_newest_version_it_accepts() {
        let host = Host::new("ghe.example.com").unwrap();
        for (installed, version) in [
            ("3.21.0", "2026-03-10"),
            ("3.21", "2026-03-10"),
            ("3.22.4", "2026-03-10"),
            ("4.0.0", "2026-03-10"),
            ("3.20.9", "2022-11-28"),
            ("3.14.0", "2022-11-28"),
            ("", "2022-11-28"),
            ("unknown", "2022-11-28"),
        ] {
            assert_eq!(
                host.clone().with_installed_version(installed).api_version(),
                version,
                "{installed:?}"
            );
        }
        let github = Host::new("github.com")
            .unwrap()
            .with_installed_version("3.14.0");
        assert_eq!(github.api_version(), "2026-03-10");
    }

    #[test]
    fn api_urls_are_recognised_for_pagination() {
        let host = Host::new("github.com").unwrap();
        let next = url::Url::parse("https://api.github.com/repositories/1/pulls?page=2").unwrap();
        assert!(host.is_api_url(&next));
        for other in [
            "http://api.github.com/user/repos",
            "https://evil.example/user/repos",
            "https://github.com/user/repos",
            "https://api.github.com:444/user/repos",
        ] {
            assert!(
                !host.is_api_url(&url::Url::parse(other).unwrap()),
                "{other}"
            );
        }
        let enterprise = Host::new("git.example.com").unwrap();
        assert!(
            enterprise.is_api_url(&url::Url::parse("https://git.example.com/api/v3/x").unwrap())
        );
        assert!(!enterprise.is_api_url(&url::Url::parse("https://git.example.com/x").unwrap()));
    }
}
