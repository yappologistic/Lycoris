//! Markdown in the app: pull request bodies now, and every GitHub body, comment and check
//! summary later.
//!
//! Showing Markdown takes two steps, so the UI thread never parses:
//!
//! 1. [`render`] parses the text (`lycoris-markdown`), highlights fenced code by its info
//!    string (`lycoris-syntax`) and resolves links against a [`LinkContext`], all on the
//!    background executor. The result is a [`Rendered`]: cheap to clone, independent of the
//!    theme. Keep the task in a field (latest wins) and store the result.
//! 2. [`MarkdownView`] draws a [`Rendered`] with the current theme's tokens. It does not
//!    scroll; put it in the host's scrolling column (reading width at most 760).
//!
//! ```text
//! let task = markdown::render(body, context, cx);
//! self.preview_task = Some(cx.spawn(async move |this, cx| {
//!     let rendered = task.await;
//!     this.update(cx, |this, cx| {
//!         this.preview = rendered;
//!         cx.notify();
//!     })
//! }));
//! // In `render`:
//! MarkdownView::new("pr-preview", self.preview.clone())
//! ```
//!
//! # Looks
//!
//! Text is `type.md` with 8 px between blocks; headings step down from `type.md.title`
//! (GitHub's 2em) to the body size;
//! emphasis draws in the interface font's italic faces (comment bodies are the one place the
//! design allows italic); code blocks
//! use the code font on `bg.inset` with a hairline border and scroll sideways rather than
//! wrap; alerts are a neutral box with a semantic icon and no coloured bar; tables use
//! `type.sm` with hairlines between rows. A line break in the source is a line break, as in
//! GitHub comments.
//!
//! # Untrusted content
//!
//! Raw HTML becomes structure only where GitHub's sanitizer keeps it (`<details>`, `<p
//! align>`, `<picture>`, tables, `<kbd>`, …); the tags it filters stay text and the rest are
//! unwrapped, nested at most `lycoris_markdown::MAX_DEPTH` deep. A link shows its target on
//! hover and opens in the browser only when it is an absolute `http` or `https` URL; other
//! links (relative paths, `mailto:`, `javascript:`) show their target and do nothing when
//! clicked. Mentions link to `https://<host>/<login>` and `#123` to
//! `https://<host>/<owner>/<repo>/issues/123` (GitHub redirects pull request numbers).
//!
//! # Media
//!
//! An image alone in its paragraph (a pasted screenshot) draws at the size GitHub gives it,
//! with its box reserved from its `width` and `height` before it arrives, the
//! colour-scheme source of a `<picture>` that matches the theme, a click that opens it in the
//! browser, and GIFs that play without redrawing every frame (`view::media`). A failed image
//! is a calm card with its alt text and "Open on GitHub"; an uploaded video or file is a card
//! that opens it in the browser. Images load through the app's GitHub client, at most 10 MB
//! encoded (one ranged `GET`) and within a decoded-size limit, with the token only for the
//! host's own `user-attachments` (`images`), and only once their row is laid out: rows never
//! scrolled into view fetch nothing. An SVG (a badge) is checked and drawn to pixels without
//! scripts, external references or system fonts (`svg`). Images are fetched only from
//! GitHub's own hosts (`sources` lists them and why): an image on another host loads
//! through GitHub's image proxy when the body came with its rendered HTML
//! ([`render_with_html`], [`ImageSources`]), and is never fetched from its own host, which
//! would learn the reader's address. A Markdown file of a clone ([`render_file`]: a README
//! in the Code screen) reads its images written as paths from the clone, at the commit and
//! folder of the file (`repo_files`). Inside text, an image about a line tall draws in the
//! line; otherwise it shows as its alt text linking to the source.
//!
//! # Threading
//!
//! [`render`] runs on the background executor (parsing and highlighting a typical body takes
//! about a millisecond); [`MarkdownView`] only maps the result to elements.

mod commits;
// Find in a conversation.
mod find;
// A long animation's frames, decoded one at a time.
mod image_frames;
mod image_size;
mod images;
mod model;
mod repo_files;
mod sources;
mod svg;
mod view;

use gpui::{App, AppContext as _, Task};
use lycoris_git::RemoteRepo;
use lycoris_markdown::{IssueReference, Mention};

pub use model::Rendered;
pub use repo_files::RepositoryFiles;
pub use sources::ImageSources;
pub use view::MarkdownView;

// The media pipeline, shared with the media view of a diff (`diff_pane::media`): the same
// checks, budget, cap and animation player, never a second decode path.
pub(crate) use images::{ImageState, Picture, provide, provided, touch};
pub(crate) use view::{animated_image, stream_image};
#[cfg(test)]
pub(crate) use view::{stream_playing, test_counting_gif, test_stream};
// Find in a conversation.
pub(crate) use find::{FindMarks, Needle, TextMatches, matches as find_matches};

/// The repository a Markdown text belongs to: mentions and issue references link into it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LinkContext {
    /// The host name (`github.com`, or a GitHub Enterprise host).
    pub host: String,
    /// The repository's owner.
    pub owner: String,
    /// The repository's name.
    pub repo: String,
}

impl LinkContext {
    /// The context of `owner/repo` on `host`.
    pub fn new(host: impl Into<String>, owner: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            owner: owner.into(),
            repo: repo.into(),
        }
    }

    /// The profile page of a user, or a team's page.
    pub(crate) fn mention_url(&self, mention: &Mention) -> String {
        match mention {
            Mention::User(login) => format!("https://{}/{login}", self.host),
            Mention::Team { org, team } => format!("https://{}/orgs/{org}/teams/{team}", self.host),
        }
    }

    /// The page of an issue or pull request, in this repository unless the reference names
    /// another.
    pub(crate) fn issue_url(&self, reference: &IssueReference) -> String {
        let (owner, repo) = reference
            .repository
            .as_ref()
            .map_or((self.owner.as_str(), self.repo.as_str()), |repository| {
                (repository.owner.as_str(), repository.name.as_str())
            });
        format!(
            "https://{}/{owner}/{repo}/issues/{}",
            self.host, reference.number
        )
    }
}

impl From<&RemoteRepo> for LinkContext {
    fn from(remote: &RemoteRepo) -> Self {
        Self::new(&remote.host, &remote.owner, &remote.name)
    }
}

/// Parses `text`, highlights its code blocks and resolves its links against `context`, on
/// the background executor. Dropping the task cancels the work.
///
/// A commit hash links when it names a commit: looked up in a clone of `context`'s
/// repository when the workspace has one open, else judged by its shape (`commits`).
pub fn render(text: impl Into<String>, context: LinkContext, cx: &App) -> Task<Rendered> {
    let text = text.into();
    let clone = commits::clone_for(&context, cx);
    cx.background_spawn(async move {
        let document = parse(&text, &context, clone.as_deref());
        Rendered::new(&document, &context)
    })
}

/// `text` parsed, with its commit hashes checked against `clone` (`commits::verify`).
fn parse(
    text: &str,
    context: &LinkContext,
    clone: Option<&lycoris_git::Repository>,
) -> lycoris_markdown::Document {
    let mut document = lycoris_markdown::parse_unverified(text);
    commits::verify(&mut document, context, clone);
    document
}

/// [`render`] for a Markdown file of a clone (a README, a guide opened in the Code screen):
/// its images written as paths load from `files`, the commit and folder the file was read
/// from, as github.com shows them ([`RepositoryFiles`]).
pub fn render_file(
    text: impl Into<String>,
    context: LinkContext,
    files: RepositoryFiles,
    cx: &App,
) -> Task<Rendered> {
    let text = text.into();
    let clone = commits::clone_for(&context, cx);
    cx.background_spawn(async move {
        let document = parse(&text, &context, clone.as_deref());
        Rendered::new(&document, &context).with_files(files)
    })
}

/// [`render`] for a body that came with GitHub's rendering of it (`bodyHTML`), whose image
/// proxy URLs let images on other hosts load without contacting those hosts
/// ([`ImageSources`]). The HTML is read for its images only; the Markdown is what is drawn.
pub fn render_with_html(
    text: impl Into<String>,
    html: impl Into<String>,
    context: LinkContext,
    cx: &App,
) -> Task<Rendered> {
    let (text, html) = (text.into(), html.into());
    let clone = commits::clone_for(&context, cx);
    cx.background_spawn(async move {
        let document = parse(&text, &context, clone.as_deref());
        let sources = ImageSources::from_html(&html, &context.host);
        Rendered::new(&document, &context).with_sources(sources)
    })
}

/// [`render_with_html`] for a review comment on the file at `path`: a
/// ```` ```suggestion ```` block in it is code for that file, highlighted in the file's
/// language as GitHub shows it (plain when the language is not known).
pub fn render_review_comment(
    text: impl Into<String>,
    html: impl Into<String>,
    context: LinkContext,
    path: &str,
    cx: &App,
) -> Task<Rendered> {
    let (text, html) = (text.into(), html.into());
    let language = lycoris_syntax::Language::for_path(std::path::Path::new(path));
    let clone = commits::clone_for(&context, cx);
    cx.background_spawn(async move {
        let document = parse(&text, &context, clone.as_deref());
        let sources = ImageSources::from_html(&html, &context.host);
        Rendered::on_file(&document, &context, language).with_sources(sources)
    })
}
