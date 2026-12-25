//! [`Overview`]: what the Code screen shows while no file is open:
//! the shown commit's README in a reading column and, for a repository on GitHub, its
//! About facts and top contributors.
//!
//! # Local first
//!
//! The README comes from the clone: the commit's tree is searched where github.com
//! searches (`.github/`, the root, `docs/`), the file is read in process and rendered, and
//! its images written as paths (`./assets/logo.png`) are read from the same commit
//! (`markdown::RepositoryFiles`).
//! None of that touches the network, and none of it waits for the About column: the two
//! are independent, and the column has its width from the start, so GitHub's answer
//! arriving moves nothing that is drawn.
//!
//! GitHub is asked for the README only when the clone cannot show one: the tree has none,
//! or the file was never downloaded (a partial clone). That is one REST request per commit
//! per run (`Client::readme`), and only for a repository with a GitHub remote and an
//! account. When the clone names the file it could not read, GitHub's copy is the same file:
//! its images written as paths load from the clone like a local README's, and its images on
//! other hosts through the proxy below.
//!
//! A README's images on other hosts (badges, screenshots on a CDN) are never fetched from
//! those hosts; they draw through GitHub's image proxy, whose addresses GitHub's rendering
//! of the file holds. Only a README that has such images asks for it, once per commit per
//! run (`image_proxy`); until it answers, or without an account, each is a calm card.
//!
//! The About facts and the contributors are two [`ScopeSync`] scopes shared by every
//! overview of the repository: drawn from the cache at once, asked for once per run.
//!
//! # Layout
//!
//! While the overview's pane is at least `CODE_ABOUT_BESIDE_FROM` wide the About column
//! stands beside the README; in a narrower one it follows the README. The pane is measured
//! (the window less the sidebar and the file tree, whatever their widths), not guessed from
//! the window: at 1280 with the default tree, or with the tree dragged wide, the README
//! would be left narrower than a conversation's minimum, so About goes below.

use std::collections::HashMap;
use std::sync::Arc;

use bstr::{BStr, BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, canvas, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{FileSource, GitError, Oid, RemoteRepo, Repository, TreeEntry};
use lycoris_github::{Contributor, RepoAbout, RepoRef};
use lycoris_state::{AboutScope, ContributorsScope, ScopeEvent, ScopeSync};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Avatar, AvatarSize, Button, ButtonSize, Icon, ScrollbarOverlay, StyledExt as _, count,
};

use super::image_proxy;
use crate::AppState;
use crate::markdown::{self, LinkContext, MarkdownView, Rendered, RepositoryFiles};

/// The largest README read from the clone, in bytes (the limit of the GitHub fallback too).
pub const MAX_README_BYTES: u64 = lycoris_github::MAX_README_BYTES;

/// The folders a README is looked for in, in github.com's order of preference.
const README_FOLDERS: [&str; 3] = [".github", "", "docs"];

/// What the overview shows of the README.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadmeState {
    /// Nothing was looked for yet (no commit).
    Empty,
    /// The clone is being searched.
    Reading,
    /// A README of the clone, at this path.
    Local(BString),
    /// The README as GitHub has it: the clone had none to show.
    FromGitHub,
    /// Neither the clone nor GitHub has one.
    Missing,
}

/// What the overview tells the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverviewEvent {
    /// Open this file of the shown commit (the README's heading was clicked).
    OpenFile(BString),
}

/// What searching the clone found.
enum Found {
    /// A README and its text.
    Text(BString, Vec<u8>),
    /// A README the clone names, at this path, but cannot read (not downloaded, or too
    /// large).
    Unreadable(BString),
    /// No README in the commit's tree.
    Nothing,
}

/// The scopes of the About column, one pair per repository for the whole app.
#[derive(Default)]
struct AboutHub(HashMap<RemoteRepo, AboutScopes>);

impl Global for AboutHub {}

#[derive(Clone)]
struct AboutScopes {
    about: Entity<ScopeSync<AboutScope>>,
    contributors: Entity<ScopeSync<ContributorsScope>>,
}

/// The About scopes of `repo`: the ones every overview of it shares. Making them reads the
/// cache and asks GitHub nothing; GitHub is asked once they are shown.
fn about_of(repo: &RemoteRepo, cx: &mut App) -> AboutScopes {
    if let Some(scopes) = cx.default_global::<AboutHub>().0.get(repo) {
        return scopes.clone();
    }
    let context = AppState::global(cx).github.clone();
    let reference = RepoRef::new(repo.owner.clone(), repo.name.clone());
    let about = AboutScope::new(repo.host.clone(), reference.clone());
    let contributors = ContributorsScope::new(repo.host.clone(), reference);
    let scopes = AboutScopes {
        about: cx.new(|cx| ScopeSync::new(about, context.clone(), cx)),
        contributors: cx.new(|cx| ScopeSync::new(contributors, context, cx)),
    };
    cx.default_global::<AboutHub>()
        .0
        .insert(repo.clone(), scopes.clone());
    scopes
}

/// The overview (module docs).
pub struct Overview {
    /// The repository and commit shown.
    target: Option<(Arc<Repository>, Oid)>,
    github: Option<RemoteRepo>,
    readme: ReadmeState,
    /// The README's text when it is not Markdown: shown as it is.
    plain: Option<SharedString>,
    /// The README rendered, once parsed.
    rendered: Option<Rendered>,
    about: Option<AboutScopes>,
    /// Whether the overview is on screen (the scopes ask GitHub only then).
    shown: bool,
    /// How many times GitHub was asked for a README since the overview was built.
    remote_reads: usize,
    /// Where the clone names the README shown from GitHub (`ReadmeState::FromGitHub`), when
    /// it does: its images and the proxy go by this path.
    github_path: Option<BString>,
    read: Option<Task<()>>,
    render: Option<Task<()>>,
    /// The question to GitHub for the README's images on other hosts (`image_proxy`).
    proxy: Option<Task<()>>,
    /// GitHub had no rendering to give for this README (its commit not pushed yet): the
    /// next show or refresh asks again, once `image_proxy` stops believing that answer.
    proxy_unanswered: bool,
    /// The pane's width as the last frame laid it out; `None` before the first frame.
    pane_width: Option<gpui::Pixels>,
    scroll: gpui::ScrollHandle,
    _about_events: Vec<Subscription>,
}

impl std::fmt::Debug for Overview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Overview")
            .field("readme", &self.readme)
            .field("github", &self.github)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<OverviewEvent> for Overview {}

impl Overview {
    /// An overview that shows nothing yet.
    pub fn new(_: &mut Context<'_, Self>) -> Self {
        Overview {
            target: None,
            github: None,
            readme: ReadmeState::Empty,
            plain: None,
            rendered: None,
            about: None,
            shown: false,
            remote_reads: 0,
            github_path: None,
            read: None,
            render: None,
            proxy: None,
            proxy_unanswered: false,
            pane_width: None,
            scroll: gpui::ScrollHandle::new(),
            _about_events: Vec::new(),
        }
    }

    /// The width the overview's pane was last laid out at.
    pub fn pane_width(&self) -> Option<gpui::Pixels> {
        self.pane_width
    }

    /// What is shown of the README.
    pub fn readme(&self) -> &ReadmeState {
        &self.readme
    }

    /// Whether the README's text is ready to draw (rendered Markdown or plain text).
    pub fn has_readme_text(&self) -> bool {
        self.rendered.is_some() || self.plain.is_some()
    }

    /// How many times GitHub was asked for a README since the overview was built: zero
    /// for a clone that has one.
    pub fn remote_readme_reads(&self) -> usize {
        self.remote_reads
    }

    /// The About facts shown, when GitHub (or the cache) has answered.
    pub fn about(&self, cx: &App) -> Option<RepoAbout> {
        let scopes = self.about.as_ref()?;
        scopes
            .about
            .read(cx)
            .latest()
            .map(|value| value.about.clone())
    }

    /// The contributors shown.
    pub fn contributors(&self, cx: &App) -> Vec<Contributor> {
        self.about
            .as_ref()
            .and_then(|scopes| scopes.contributors.read(cx).latest())
            .map_or_default(|value| value.contributors.clone())
    }

    /// Whether the About column is drawn: the repository has a GitHub remote.
    pub fn has_about_column(&self) -> bool {
        self.about.is_some()
    }

    /// Shows `commit` of `repository`, whose GitHub remote is `github`. The same commit
    /// again changes nothing.
    #[expect(
        clippy::used_underscore_binding,
        reason = "the subscriptions are held, never read"
    )]
    pub(crate) fn show(
        &mut self,
        target: Option<(Arc<Repository>, Oid)>,
        github: Option<RemoteRepo>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.github != github {
            self.set_about_shown(false, cx);
            self._about_events.clear();
            self.about = github.as_ref().map(|repo| about_of(repo, cx));
            if let Some(scopes) = &self.about {
                let redraw =
                    |_: &mut Self, _: Entity<_>, _: &ScopeEvent, cx: &mut Context<'_, Self>| {
                        cx.notify();
                    };
                self._about_events = vec![
                    cx.subscribe(&scopes.about, redraw),
                    cx.subscribe(&scopes.contributors, |_, _, _: &ScopeEvent, cx| cx.notify()),
                ];
            }
            self.github = github;
            let shown = self.shown;
            self.set_about_shown(shown, cx);
        }
        let same = match (&self.target, &target) {
            (Some((shown, at)), Some((repository, commit))) => {
                at == commit && shown.work_dir() == repository.work_dir()
            }
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        // Another commit of the same repository (one was just made, say): its README is most
        // often the one shown, which stays, where it is scrolled, until the new one is in.
        let same_repository = matches!(
            (&self.target, &target),
            (Some((shown, _)), Some((repository, _))) if shown.work_dir() == repository.work_dir()
        );
        self.target = target;
        self.render = None;
        self.proxy = None;
        self.proxy_unanswered = false;
        if !same_repository {
            self.clear_text(ReadmeState::Reading);
            self.scroll.set_offset(gpui::Point::default());
        }
        let Some((repository, commit)) = self.target.clone() else {
            self.readme = ReadmeState::Empty;
            self.read = None;
            cx.notify();
            return;
        };
        let finding = cx.background_spawn(async move { find_readme(&repository, commit) });
        self.read = Some(cx.spawn(async move |this, cx| {
            let found = finding.await;
            this.update(cx, |this, cx| this.found(commit, found, cx))
                .ok();
        }));
        cx.notify();
    }

    /// The overview came on screen or left it: the About scopes ask GitHub only while it
    /// is shown.
    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown != shown {
            self.shown = shown;
            self.set_about_shown(shown, cx);
            if shown {
                self.ask_image_proxy_again(cx);
            }
        }
    }

    fn set_about_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if let Some(scopes) = &self.about {
            scopes
                .about
                .update(cx, |sync, cx| sync.set_shown(shown, cx));
            scopes
                .contributors
                .update(cx, |sync, cx| sync.set_shown(shown, cx));
        }
    }

    /// F5: asks GitHub for the About facts and the contributors again, and for the README's
    /// proxied images when it last had no rendering to give.
    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(scopes) = &self.about {
            scopes.about.update(cx, ScopeSync::refresh);
            scopes.contributors.update(cx, ScopeSync::refresh);
        }
        self.ask_image_proxy_again(cx);
    }

    /// Asks the image proxy again when GitHub last had no rendering of the README.
    fn ask_image_proxy_again(&mut self, cx: &mut Context<'_, Self>) {
        if self.proxy_unanswered && self.proxy.is_none() {
            self.proxy_unanswered = false;
            self.ask_image_proxy(cx);
        }
    }

    /// Lets go of the README shown; `state` says what is known instead.
    fn clear_text(&mut self, state: ReadmeState) {
        self.plain = None;
        self.rendered = None;
        self.readme = state;
    }

    /// Takes what the clone had.
    fn found(&mut self, commit: Oid, found: Result<Found, GitError>, cx: &mut Context<'_, Self>) {
        self.read = None;
        if self.target.as_ref().map(|(_, at)| *at) != Some(commit) {
            return;
        }
        match found {
            Ok(Found::Text(path, text)) => {
                let markdown = is_markdown(path.as_bstr());
                let files = self.target.as_ref().map(|(repository, _)| {
                    RepositoryFiles::new(Arc::clone(repository), commit, &path)
                });
                self.readme = ReadmeState::Local(path);
                self.set_text(&text, markdown, files, cx);
            }
            // A read that failed is treated like a README that is not there: GitHub may
            // still have it.
            Ok(Found::Unreadable(path)) => self.ask_github(commit, Some(path), cx),
            Ok(Found::Nothing) | Err(_) => self.ask_github(commit, None, cx),
        }
        cx.notify();
    }

    /// Asks GitHub for the README of `commit`: the clone had none to show. `path` is where
    /// the clone names the README it could not read, if it does.
    fn ask_github(&mut self, commit: Oid, path: Option<BString>, cx: &mut Context<'_, Self>) {
        let client = self.github.as_ref().and_then(|repo| {
            let client = AppState::global(cx)
                .session
                .read(cx)
                .client_for_repo(repo)?;
            Some((client, RepoRef::new(repo.owner.clone(), repo.name.clone())))
        });
        let Some((client, repo)) = client else {
            self.clear_text(ReadmeState::Missing);
            return;
        };
        self.clear_text(ReadmeState::Reading);
        self.remote_reads += 1;
        let asking = cx
            .background_spawn(async move { client.readme(&repo, Some(&commit.to_string())).await });
        self.read = Some(cx.spawn(async move |this, cx| {
            let answer = asking.await;
            this.update(cx, |this, cx| {
                this.read = None;
                if this.target.as_ref().map(|(_, at)| *at) != Some(commit) {
                    return;
                }
                match answer {
                    Ok(Some(text)) => {
                        this.readme = ReadmeState::FromGitHub;
                        // GitHub does not say the file's name with the raw media type: the
                        // clone's path says it when the clone names the file; else nearly
                        // every README is Markdown, and plain text reads fine as it.
                        let markdown = path.as_ref().is_none_or(|path| is_markdown(path.as_bstr()));
                        let files = path.as_ref().and_then(|path| {
                            let (repository, _) = this.target.as_ref()?;
                            Some(RepositoryFiles::new(Arc::clone(repository), commit, path))
                        });
                        this.github_path = path;
                        this.set_text(&text, markdown, files, cx);
                    }
                    Ok(None) => this.readme = ReadmeState::Missing,
                    Err(error) => {
                        tracing::debug!(%error, "the README could not be read from GitHub");
                        this.readme = ReadmeState::Missing;
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Shows `text`: Markdown is parsed in the background, anything else is shown as it is.
    /// The images of a README read from the clone load from `files`, its commit and folder.
    fn set_text(
        &mut self,
        text: &[u8],
        markdown: bool,
        files: Option<RepositoryFiles>,
        cx: &mut Context<'_, Self>,
    ) {
        let text = text.to_str_lossy().into_owned();
        if !markdown {
            self.rendered = None;
            self.plain = Some(text.into());
            return;
        }
        let context = self
            .github
            .as_ref()
            .map_or_else(|| LinkContext::new("", "", ""), LinkContext::from);
        let rendering = match files {
            Some(files) => markdown::render_file(text, context, files, cx),
            None => markdown::render(text, context, cx),
        };
        self.render = Some(cx.spawn(async move |this, cx| {
            let rendered = rendering.await;
            this.update(cx, |this, cx| {
                this.render = None;
                this.plain = None;
                this.rendered = Some(rendered);
                this.ask_image_proxy(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Asks GitHub for the proxied addresses of the README's images on other hosts, when
    /// it has any and its path is known (the clone's README, or GitHub's copy of one the
    /// clone names; `image_proxy`); they draw once it answers.
    fn ask_image_proxy(&mut self, cx: &mut Context<'_, Self>) {
        let path = match &self.readme {
            ReadmeState::Local(path) => Some(path),
            ReadmeState::FromGitHub => self.github_path.as_ref(),
            ReadmeState::Empty | ReadmeState::Reading | ReadmeState::Missing => None,
        };
        let (Some(rendered), Some((_, commit)), Some(path)) = (&self.rendered, &self.target, path)
        else {
            return;
        };
        let commit = *commit;
        let path = path.to_str_lossy().into_owned();
        let Some(asking) =
            image_proxy::proxied_sources(rendered, self.github.as_ref(), commit, &path, cx)
        else {
            return;
        };
        self.proxy = Some(cx.spawn(async move |this, cx| {
            let answer = asking.await;
            this.update(cx, |this, cx| {
                this.proxy = None;
                if this.target.as_ref().map(|(_, at)| *at) != Some(commit) {
                    return;
                }
                let Some(sources) = answer else {
                    this.proxy_unanswered = true;
                    return;
                };
                if let Some(rendered) = this.rendered.take() {
                    this.rendered = Some(rendered.with_sources(sources));
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// The README: its heading (the path, a button that opens the file) and its text.
    fn readme_column(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let heading = match &self.readme {
            ReadmeState::Local(path) => {
                let open = path.clone();
                Some(
                    Button::new("code-readme-open", path.to_str_lossy().into_owned())
                        .ghost()
                        .flush()
                        .size(ButtonSize::Sm)
                        .icon(IconName::File)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(OverviewEvent::OpenFile(open.clone()));
                        }))
                        .into_any_element(),
                )
            }
            ReadmeState::FromGitHub => Some(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(
                        Icon::new(IconName::File)
                            .size(metrics::ICON_SM)
                            .color(colors.text_tertiary),
                    )
                    .child("README from GitHub (not in this clone)")
                    .into_any_element(),
            ),
            ReadmeState::Empty | ReadmeState::Reading | ReadmeState::Missing => None,
        };
        let body = if let Some(rendered) = &self.rendered {
            MarkdownView::new("code-readme-markdown", rendered.clone())
                .scroll_anchors(self.scroll.clone())
                .into_any_element()
        } else if let Some(plain) = &self.plain {
            div()
                .font_family(typography.code_family.clone())
                .type_style(typography.code_sm())
                .text_color(colors.text_primary)
                .child(plain.clone())
                .into_any_element()
        } else if self.readme == ReadmeState::Missing {
            div()
                .debug_selector(|| "code-readme-missing".into())
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .type_style(typography.md())
                        .text_color(colors.text_secondary)
                        .child("No README"),
                )
                .child(
                    div()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child("Pick a file in the tree, or press T to go to one."),
                )
                .into_any_element()
        } else {
            // Reading: the column keeps its place, so nothing moves when the text lands.
            div().into_any_element()
        };
        div()
            .debug_selector(|| "code-readme".into())
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .min_w_0()
            .max_w(metrics::CONVERSATION_WIDTH)
            .children(heading.map(|heading| div().flex().child(heading)))
            .child(body)
            .into_any_element()
    }

    /// The About column: the repository's facts and contributors as far as they are known.
    fn about_column(&self, beside: bool, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let about = self.about(cx);
        let contributors = self.contributors(cx);
        let title = |text: &'static str| {
            div()
                .type_style(typography.md_medium())
                .text_color(colors.text_primary)
                .child(text)
        };
        let mut column = div()
            .debug_selector(|| "code-about".into())
            .flex()
            .flex_col()
            .gap_3()
            .when(beside, |column| {
                column.flex_none().w(metrics::CODE_ABOUT_WIDTH)
            })
            .when(!beside, |column| {
                column
                    .w_full()
                    .max_w(metrics::CONVERSATION_WIDTH)
                    .pt_4()
                    .border_t(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
            })
            .child(title("About"));
        if let Some(about) = about {
            column = column.child(match &about.description {
                Some(description) => div()
                    .type_style(typography.md())
                    .text_color(colors.text_primary)
                    .child(description.clone()),
                None => div()
                    .type_style(typography.md())
                    .text_color(colors.text_tertiary)
                    .child("No description"),
            });
            if let Some(homepage) = about.homepage.clone() {
                let shown = homepage
                    .trim_start_matches("https://")
                    .trim_start_matches("http://")
                    .trim_end_matches('/')
                    .to_owned();
                column = column.child(
                    div().flex().child(
                        Button::new("code-about-homepage", shown)
                            .ghost()
                            .flush()
                            .size(ButtonSize::Sm)
                            .icon(IconName::Link)
                            .on_click(move |_, _, cx| {
                                crate::github_status::open_web(&homepage, cx);
                            }),
                    ),
                );
            }
            if !about.topics.is_empty() {
                column = column.child(
                    div()
                        .debug_selector(|| "code-about-topics".into())
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .children(about.topics.iter().map(|topic| {
                            div()
                                .flex()
                                .items_center()
                                .h(metrics::CHIP_HEIGHT)
                                .px_2()
                                .rounded(metrics::RADIUS_SM)
                                .bg(colors.chip_fill)
                                .type_style(typography.sm())
                                .text_color(colors.text_secondary)
                                .child(topic.clone())
                        })),
                );
            }
            let mut facts = vec![
                format!(
                    "{} {}",
                    count(about.stars, cx),
                    plural(about.stars, "star", "stars")
                ),
                format!("{} watching", count(about.watchers, cx)),
                format!(
                    "{} {}",
                    count(about.forks, cx),
                    plural(about.forks, "fork", "forks")
                ),
            ];
            if let Some(license) = &about.license {
                facts.push(format!("{license} licence"));
            }
            if let Some(branch) = &about.default_branch {
                facts.push(format!("Default branch {branch}"));
            }
            if about.archived {
                facts.push("Archived".to_owned());
            }
            column = column.child(
                div()
                    .debug_selector(|| "code-about-facts".into())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .type_style(typography.sm())
                    .text_color(colors.text_secondary)
                    .children(facts.into_iter().map(|fact| div().child(fact))),
            );
        }
        if !contributors.is_empty() {
            column = column.child(title("Contributors")).child(
                div()
                    .debug_selector(|| "code-about-contributors".into())
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(contributors.iter().map(|contributor| {
                        Avatar::new(contributor.login.clone())
                            .size(AvatarSize::Md)
                            .image(SharedString::from(contributor.avatar_url.clone()))
                    })),
            );
        }
        column.into_any_element()
    }
}

fn plural(n: u64, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

/// Finds and reads the README of `commit`, searching the folders github.com searches.
fn find_readme(repository: &Repository, commit: Oid) -> Result<Found, GitError> {
    for folder in README_FOLDERS {
        let entries = match repository.tree_entries(commit, folder.into()) {
            Ok(entries) => entries,
            // The commit has no such folder.
            Err(GitError::NotFound { .. }) => continue,
            Err(error) => return Err(error),
        };
        let Some(name) = best_readme(&entries) else {
            continue;
        };
        let mut path = BString::from(folder);
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(name);
        let read = repository.read_file_within(
            FileSource::Commit(commit),
            path.as_bstr(),
            MAX_README_BYTES,
        );
        return Ok(match read {
            Ok(file) => match file.bytes {
                Some(bytes) => Found::Text(path, bytes),
                None => Found::Unreadable(path),
            },
            // The tree names the file but the object is not here: a partial clone.
            Err(_) => Found::Unreadable(path),
        });
    }
    Ok(Found::Nothing)
}

/// The entry of a folder that is its README, as github.com chooses: a file named `README`
/// in any letter case, Markdown before plain text before anything else.
fn best_readme(entries: &[TreeEntry]) -> Option<&BStr> {
    entries
        .iter()
        .filter(|entry| entry.kind.is_blob())
        .filter_map(|entry| {
            let name = entry.name.as_bstr();
            let lower = name.to_ascii_lowercase();
            let rank = match lower.as_slice() {
                b"readme.md" => 0,
                b"readme.markdown" | b"readme.mdown" | b"readme.mkd" => 1,
                b"readme" => 2,
                b"readme.txt" => 3,
                other if other.starts_with(b"readme.") => 4,
                _ => return None,
            };
            Some((rank, name))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, name)| name)
}

/// Whether the README at `path` is Markdown, by its extension.
fn is_markdown(path: &BStr) -> bool {
    let lower = path.to_ascii_lowercase();
    [".md", ".markdown", ".mdown", ".mkd"]
        .iter()
        .any(|extension| lower.ends_with(extension.as_bytes()))
}

impl Render for Overview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // The pane's own width decides. Before the first layout it is estimated from the
        // window with the sidebar and the tree at their default widths; the measurement
        // below corrects it within a frame if that was wrong.
        let width = self.pane_width.unwrap_or_else(|| {
            window.viewport_size().width - metrics::SIDEBAR_WIDTH - metrics::CODE_TREE_WIDTH
        });
        let beside = width >= metrics::CODE_ABOUT_BESIDE_FROM;
        let about = self.about.is_some().then(|| self.about_column(beside, cx));
        let readme = self.readme_column(cx);
        let overview = cx.weak_entity();
        let known = self.pane_width;
        div()
            .relative()
            .size_full()
            .child(
                // Measures the pane: a width other than the one this frame was laid out
                // for is kept and drawn with in the next frame.
                canvas(
                    move |bounds, _, cx| {
                        let measured = bounds.size.width;
                        if known != Some(measured) {
                            cx.defer(move |cx| {
                                overview
                                    .update(cx, |overview, cx| {
                                        overview.pane_width = Some(measured);
                                        cx.notify();
                                    })
                                    .ok();
                            });
                        }
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .id("code-overview")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p_4()
                    .flex()
                    .when(beside, |page| page.flex_row().items_start().gap_6())
                    .when(!beside, |page| page.flex_col().gap_4())
                    .child(readme)
                    .children(about),
            )
            .child(ScrollbarOverlay::new(
                "code-overview-scrollbar",
                self.scroll.clone(),
            ))
    }
}

#[cfg(test)]
mod tests {
    use lycoris_git::TreeEntryKind;

    use super::*;

    fn entry(name: &str, kind: TreeEntryKind) -> TreeEntry {
        TreeEntry {
            name: name.into(),
            kind,
            mode: 0o100_644,
            oid: "7".repeat(40).parse().unwrap(),
        }
    }

    #[test]
    fn markdown_wins_over_text_and_a_folder_named_readme_is_no_readme() {
        let entries = [
            entry("README", TreeEntryKind::File),
            entry("Readme.MD", TreeEntryKind::File),
            entry("readme.rst", TreeEntryKind::File),
            entry("src", TreeEntryKind::Directory),
        ];
        assert_eq!(best_readme(&entries), Some("Readme.MD".into()));
        assert_eq!(
            best_readme(&[
                entry("readme.rst", TreeEntryKind::File),
                entry("README.txt", TreeEntryKind::File)
            ]),
            Some("README.txt".into())
        );
        assert_eq!(
            best_readme(&[
                entry("README.md", TreeEntryKind::Directory),
                entry("READMEs.md", TreeEntryKind::File)
            ]),
            None
        );
    }

    #[test]
    fn a_readme_is_markdown_by_its_extension_in_any_case() {
        assert!(is_markdown("docs/README.MD".into()));
        assert!(is_markdown("README.markdown".into()));
        assert!(!is_markdown("README".into()));
        assert!(!is_markdown("README.rst".into()));
    }
}
