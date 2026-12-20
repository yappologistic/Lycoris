//! The images on other hosts in a Markdown file the Code screen shows (a README's badges, a
//! guide's screenshots on a CDN), drawn through GitHub's image proxy.
//!
//! The app never fetches an image from a host that is not GitHub's: that host would learn
//! the reader's address (`markdown` module docs). github.com shows such an image
//! through its proxy, at an address only GitHub's rendering of the file gives. So when a
//! rendered file has images neither the clone nor GitHub's own hosts can give, and the
//! repository is on GitHub with an account signed in, GitHub is asked once for the file
//! rendered to HTML (`Client::rendered_file`), and the proxied addresses in it are what
//! those images load from ([`ImageSources`]). A file whose images are all in the clone or on
//! GitHub asks nothing; a commit GitHub does not have (never pushed) keeps the cards.
//!
//! Answers are remembered for the run, by repository, commit and path, so showing the file
//! again asks nothing. "GitHub has no rendering" (most often a commit not pushed yet) is
//! believed for [`UNRENDERED_FOR`] only, so badges appear once the commit is pushed (the README
//! overview and a file open in the viewer ask again when shown again or refreshed). A request
//! that failed (offline) is not remembered: the next showing tries again.
//!
//! # Threading
//!
//! The request and the reading of the HTML run on the background executor; the caller keeps
//! the returned task in a field (latest wins).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Global, Task};
use lycoris_git::{Oid, RemoteRepo};
use lycoris_github::RepoRef;

use crate::AppState;
use crate::markdown::{ImageSources, Rendered};

/// How many answers are remembered; past that they are forgotten together.
const MAX_ANSWERS: usize = 256;

/// How long "GitHub does not render the file at that commit" is believed: the commit may be
/// pushed meanwhile.
const UNRENDERED_FOR: Duration = Duration::from_mins(5);

/// GitHub's answers so far, each with when it came: the proxied sources of a file, or `None`
/// when GitHub does not render it at that commit.
#[derive(Default)]
struct Answers(HashMap<String, (Option<ImageSources>, Instant)>);

impl Global for Answers {}

/// The proxied image sources of the file at `path` of `commit`, when `rendered` (that file)
/// has images only GitHub's proxy can show and `github` names a repository with an account
/// signed in (module docs); `None` when nothing needs asking. The task answers `None` when
/// GitHub has no rendering to give.
pub(crate) fn proxied_sources(
    rendered: &Rendered,
    github: Option<&RemoteRepo>,
    commit: Oid,
    path: &str,
    cx: &mut App,
) -> Option<Task<Option<ImageSources>>> {
    if !rendered.has_images_behind_a_proxy() {
        return None;
    }
    let github = github?;
    let key = format!(
        "{}/{}/{}@{commit}:{path}",
        github.host, github.owner, github.name
    );
    // The executor's clock, which tests advance.
    let now = cx.background_executor().now();
    if let Some((answer, _)) = cx
        .try_global::<Answers>()
        .and_then(|answers| answers.0.get(&key))
        .filter(|(answer, at)| {
            answer.is_some() || now.saturating_duration_since(*at) < UNRENDERED_FOR
        })
    {
        return Some(Task::ready(answer.clone()));
    }
    let client = AppState::global(cx)
        .session
        .read(cx)
        .client_for_repo(github)?;
    let repo = RepoRef::new(github.owner.clone(), github.name.clone());
    let (host, path) = (github.host.clone(), path.to_owned());
    let asking = cx.background_spawn(async move {
        let html = client
            .rendered_file(&repo, &path, &commit.to_string())
            .await
            .ok()?;
        Some(html.map(|html| ImageSources::from_html(&html, &host)))
    });
    Some(cx.spawn(async move |cx| {
        let answer = asking.await?;
        cx.update(|cx| {
            let at = cx.background_executor().now();
            let answers = &mut cx.default_global::<Answers>().0;
            if answers.len() >= MAX_ANSWERS {
                answers.clear();
            }
            answers.insert(key, (answer.clone(), at));
        });
        answer
    }))
}
