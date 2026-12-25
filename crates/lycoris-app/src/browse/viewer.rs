//! [`FileViewer`]: one file of a commit, shown the way github.com shows a blob.
//!
//! - **Text** draws in a [`CodeView`]: line numbers, selection, a line cursor, and syntax
//!   colours that arrive after the plain text without moving it.
//! - **Markdown** opens rendered (a 760 px reading column), with its source one click away
//!   ("Preview" / "Code", [`TogglePreview`](super::actions::TogglePreview)). The source is handed to the code view the
//!   moment it is read; the rendering is a second, later step, so the text never waits for
//!   the Markdown parser or for the highlighting of its code blocks. Its images written as
//!   paths (`./docs/shot.png`) are read from the shown commit, as github.com shows them
//!   (`markdown::RepositoryFiles`).
//! - **Images** draw through the diff pane's media view, alone: the same decode path,
//!   limits and checkerboard as an image in a diff. An SVG opens drawn, with its source
//!   under "Code".
//! - **Binary files**, **Git LFS pointers** and files above [`MAX_VIEW_BYTES`] say what
//!   they are and how large, as a diff does, and never read or decode more than that needs.
//!
//! **Find and go to line.** `Ctrl+F` opens a find field under the header: every match in
//! the file is marked as the text is typed, Enter and `F3` go to the next match, Shift+Enter
//! and Shift+`F3` to the previous one, Esc closes the field and clears the marks. `Ctrl+G`
//! opens a line field: Enter moves the cursor to the typed line. Both are the row a
//! conversation's find uses (a field, a count, the steps, a close button), and both work on
//! the source: a Markdown file or an SVG shown rendered switches to "Code" first, since
//! matches and lines are the source's.
//!
//! The header acts on the shown file: "Blame" and "History" open their sheets at the
//! shown commit, "Open in editor" starts the editor at the cursor's line (only while the
//! shown commit is the checkout, where the file on disk is that file), and "Copy
//! permalink" (`Ctrl+Alt+C`) copies the file's page on GitHub at the full commit id with
//! the selected lines.
//!
//! # Threading
//!
//! Nothing here blocks the UI thread. The file is read in the background (an in-process
//! object read: size first, contents only within the limit); Markdown is parsed in the
//! background by `markdown::render`. Showing another file replaces both tasks (latest
//! wins).

use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;

use bstr::{BStr, BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{FileSource, GitError, Oid, RemoteRepo, Repository};
use lycoris_state::NewNotice;
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::diff_actions::{NextMatch, PreviousMatch};
use lycoris_ui::{
    Banner, Button, ButtonSize, CodeView, CodeViewEvent, IconButton, IconButtonSize,
    ScrollbarOverlay, Segmented, StyledExt as _, Surface, TextInput, TextInputEvent, Tone,
    text_actions,
};

use super::actions::{Blame, CopyPermalink, FileHistory, Find, GoToLine, OpenInEditor};
use super::image_proxy;
use super::permalink::{self, COPIED, COPIED_NOT_PUSHED};
use crate::diff_pane::{BIDI_WARNING, MediaKind, MediaView, shortcut_text};
use crate::markdown::{self, LinkContext, MarkdownView, Rendered, RepositoryFiles};
use crate::{AppState, notices};

/// The largest file whose contents are read and shown as text, in bytes. A larger file
/// shows its size instead.
pub const MAX_VIEW_BYTES: u64 = 5 * 1024 * 1024;

/// How many leading bytes decide whether a file is text: a NUL among them means binary,
/// which is git's own test.
const BINARY_PROBE_BYTES: usize = 8000;

/// The first line of a Git LFS pointer file (git-lfs spec v1).
const LFS_VERSION_LINE: &[u8] = b"version https://git-lfs.github.com/spec/v1";

/// The key context of the open find or go-to-line row: Shift+Enter steps back in it.
const BAR_CONTEXT: &str = "CodeFind";

/// The field open under the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    /// The find field (`Ctrl+F`).
    Find,
    /// The line field (`Ctrl+G`).
    GoToLine,
}

/// The file a [`FileViewer`] shows.
#[derive(Clone, Debug)]
pub(crate) struct ViewTarget {
    /// The repository the file is read from.
    pub(crate) repository: Arc<Repository>,
    /// The commit shown.
    pub(crate) commit: Oid,
    /// The file, relative to the repository's root.
    pub(crate) path: BString,
    /// Whether `commit` is the checkout's `HEAD`, so the file on disk is this file (unless
    /// edited since) and the editor can open it.
    pub(crate) checked_out: bool,
    /// The repository's GitHub remote, for the permalink.
    pub(crate) github: Option<RemoteRepo>,
}

/// What the viewer shows of its file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileContent {
    /// No file is shown.
    Empty,
    /// The file is being read.
    Reading,
    /// Text, in the code view.
    Text,
    /// Markdown: rendered or as source ([`FileViewer::is_preview`]).
    Markdown,
    /// A raster image, drawn.
    Image,
    /// An SVG: drawn, or as source ([`FileViewer::is_preview`]).
    Svg,
    /// A binary file of this many bytes.
    Binary(u64),
    /// A Git LFS pointer to an object of this many bytes.
    LfsPointer(u64),
    /// A text file too large to show, of this many bytes.
    TooLarge(u64),
    /// The file could not be shown: the sentence that says why.
    Unavailable(SharedString),
}

/// What the viewer tells the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileViewerEvent {
    /// The file's content arrived (or failed): the screen redraws its header.
    Loaded,
}

/// What a background read found.
enum Read {
    /// The text, and whether it holds bidirectional formatting characters.
    Text(Arc<[u8]>, bool),
    Binary,
    Lfs(u64),
    TooLarge,
    /// An image: the media view reads it itself.
    Image,
}

/// One file of a commit (module docs).
pub struct FileViewer {
    focus_handle: FocusHandle,
    code: Entity<CodeView>,
    media: Entity<MediaView>,
    target: Option<ViewTarget>,
    content: FileContent,
    /// The file's size in bytes, once read.
    size: Option<u64>,
    /// Markdown and SVG: whether the rendering is shown instead of the source.
    preview: bool,
    /// The Markdown file's rendering, once parsed.
    rendered: Option<Rendered>,
    /// The line to show once the text is in.
    pending_line: Option<u32>,
    /// Whether the text holds bidirectional formatting characters: the code view then
    /// carries [`BIDI_WARNING`].
    bidi: bool,
    read: Option<Task<()>>,
    render: Option<Task<()>>,
    /// The question to GitHub for a Markdown file's images on other hosts
    /// (`image_proxy`).
    proxy: Option<Task<()>>,
    /// GitHub had no rendering of the file to give (most often a commit not pushed yet): the
    /// next show or refresh asks again, once `image_proxy` stops believing that answer.
    proxy_unanswered: bool,
    copy: Option<Task<()>>,
    launch: Option<Task<()>>,
    preview_scroll: gpui::ScrollHandle,
    /// The field open under the header.
    bar: Option<Bar>,
    find: Entity<TextInput>,
    go_to: Entity<TextInput>,
    _subscriptions: [Subscription; 3],
}

impl std::fmt::Debug for FileViewer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileViewer")
            .field("path", &self.target.as_ref().map(|target| &target.path))
            .field("content", &self.content)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<FileViewerEvent> for FileViewer {}

impl FileViewer {
    /// A viewer that shows nothing yet.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let tab_width = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .diff
            .tab_width;
        let code = cx.new(CodeView::new);
        code.update(cx, |code, cx| {
            code.set_tab_width(usize::try_from(tab_width).unwrap_or(4), cx);
        });
        let find = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder("Find in file")
                .search()
        });
        let go_to = cx.new(|cx| TextInput::new(window, cx).placeholder("Line number"));
        let subscriptions = [
            cx.subscribe(&find, |this, _, event, cx| this.on_find_event(event, cx)),
            cx.subscribe(&go_to, |_, field, event, cx| {
                // A new number is a new try: the last one's complaint goes.
                if matches!(event, TextInputEvent::Changed) {
                    field.update(cx, |field, cx| field.set_error(None, cx));
                }
            }),
            // The count beside the find field follows the search.
            cx.subscribe(&code, |_, _, event, cx| {
                if matches!(event, CodeViewEvent::FindChanged) {
                    cx.notify();
                }
            }),
        ];
        FileViewer {
            focus_handle: cx.focus_handle(),
            code,
            media: cx.new(MediaView::new),
            target: None,
            content: FileContent::Empty,
            size: None,
            preview: true,
            rendered: None,
            pending_line: None,
            bidi: false,
            read: None,
            render: None,
            proxy: None,
            proxy_unanswered: false,
            copy: None,
            launch: None,
            preview_scroll: gpui::ScrollHandle::new(),
            bar: None,
            find,
            go_to,
            _subscriptions: subscriptions,
        }
    }

    /// The field open under the header, if one is.
    pub fn bar(&self) -> Option<Bar> {
        self.bar
    }

    /// The find field (shown while [`Bar::Find`] is open).
    pub fn find_field(&self) -> &Entity<TextInput> {
        &self.find
    }

    /// The line field (shown while [`Bar::GoToLine`] is open).
    pub fn line_field(&self) -> &Entity<TextInput> {
        &self.go_to
    }

    /// What is shown of the file.
    pub fn content(&self) -> &FileContent {
        &self.content
    }

    /// The shown file's path, if a file is shown.
    pub fn path(&self) -> Option<&BStr> {
        self.target.as_ref().map(|target| target.path.as_bstr())
    }

    /// The commit the shown file is read at.
    pub fn commit(&self) -> Option<Oid> {
        self.target.as_ref().map(|target| target.commit)
    }

    /// The shown file's size in bytes, once read.
    pub fn size(&self) -> Option<u64> {
        self.size
    }

    /// The code view holding the file's text.
    pub fn code(&self) -> &Entity<CodeView> {
        &self.code
    }

    /// The media view drawing the file when it is an image.
    pub fn media(&self) -> &Entity<MediaView> {
        &self.media
    }

    /// Whether a Markdown file or an SVG shows its rendering (not its source).
    pub fn is_preview(&self) -> bool {
        self.preview
    }

    /// Whether the Markdown file's rendering has been parsed.
    pub fn has_rendering(&self) -> bool {
        self.rendered.is_some()
    }

    /// Shows nothing: lets go of the file and of every read in flight.
    pub(crate) fn clear(&mut self, cx: &mut Context<'_, Self>) {
        self.target = None;
        self.content = FileContent::Empty;
        self.size = None;
        self.rendered = None;
        self.pending_line = None;
        self.read = None;
        self.render = None;
        self.proxy = None;
        self.proxy_unanswered = false;
        self.reset_bar(cx);
        cx.notify();
    }

    /// Shows `target`, at 1-based `line` when given. The header is drawn at once; the
    /// contents follow from the background read.
    pub(crate) fn show(
        &mut self,
        target: ViewTarget,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let same = self.target.as_ref().is_some_and(|shown| {
            shown.commit == target.commit
                && shown.path == target.path
                && shown.repository.work_dir() == target.repository.work_dir()
        });
        if same && !matches!(self.content, FileContent::Unavailable(_)) {
            // The file is already here (or on its way): only the line moves.
            self.target = Some(target);
            self.pending_line = line;
            self.apply_line(cx);
            return;
        }
        // The open file at another commit (a new commit was made, another branch chosen): what
        // is shown stays until the new version is in, and the reader stays where they were.
        let again = self.has_text()
            && self.target.as_ref().is_some_and(|shown| {
                shown.path == target.path
                    && shown.repository.work_dir() == target.repository.work_dir()
            });
        if !again {
            self.content = FileContent::Reading;
            self.size = None;
            self.bidi = false;
            self.rendered = None;
            self.preview = true;
            self.preview_scroll.set_offset(gpui::Point::default());
        }
        self.render = None;
        self.proxy = None;
        self.proxy_unanswered = false;
        self.pending_line = line;
        let kind = MediaKind::of(target.path.as_bytes());
        let repository = Arc::clone(&target.repository);
        let (commit, path) = (target.commit, target.path.clone());
        self.target = Some(target);
        let reading = cx.background_spawn(async move {
            let source = FileSource::Commit(commit);
            if kind == MediaKind::Image {
                // Size only: the media pipeline reads and decodes the image itself.
                let file = repository.read_file_within(source, path.as_bstr(), 0)?;
                return Ok((file.size, Read::Image));
            }
            let file = repository.read_file_within(source, path.as_bstr(), MAX_VIEW_BYTES)?;
            Ok::<_, GitError>((file.size, classify(file.bytes)))
        });
        self.read = Some(cx.spawn_in(window, async move |this, cx| {
            let read = reading.await;
            this.update_in(cx, |this, window, cx| this.loaded(read, again, window, cx))
                .ok();
        }));
        cx.notify();
    }

    /// Takes what the background read found; `again` when it is another version of the file
    /// already shown.
    fn loaded(
        &mut self,
        read: Result<(u64, Read), GitError>,
        again: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.read = None;
        let Some(target) = self.target.clone() else {
            return;
        };
        let name = target.path.to_str_lossy().into_owned();
        let (size, read) = match read {
            Ok(read) => read,
            Err(GitError::NotFound { .. }) => {
                self.content = FileContent::Unavailable(
                    format!("{name} doesn't exist in {}.", target.commit.short(7)).into(),
                );
                cx.emit(FileViewerEvent::Loaded);
                cx.notify();
                return;
            }
            Err(error) => {
                self.content =
                    FileContent::Unavailable(format!("Couldn't read the file: {error}").into());
                cx.emit(FileViewerEvent::Loaded);
                cx.notify();
                return;
            }
        };
        self.size = Some(size);
        let kind = MediaKind::of(target.path.as_bytes());
        self.content = match read {
            Read::Image => {
                self.show_picture(&target, cx);
                FileContent::Image
            }
            Read::Binary => FileContent::Binary(size),
            Read::Lfs(object_size) => FileContent::LfsPointer(object_size),
            Read::TooLarge => FileContent::TooLarge(size),
            Read::Text(text, bidi) => {
                self.bidi = bidi;
                // The text first: it is on screen before anything is parsed or highlighted.
                let ligatures = super::code_ligatures(cx);
                self.code.update(cx, |code, cx| {
                    code.set_ligatures(ligatures, cx);
                    if again {
                        code.update_source(Path::new(&name), Arc::clone(&text), cx);
                    } else {
                        code.set_source(Path::new(&name), Arc::clone(&text), cx);
                    }
                });
                if kind == MediaKind::Svg {
                    self.show_picture(&target, cx);
                    FileContent::Svg
                } else if is_markdown(target.path.as_bstr()) {
                    self.start_rendering(&text, &target, cx);
                    FileContent::Markdown
                } else {
                    FileContent::Text
                }
            }
        };
        // A line was asked for: the source is what has lines.
        if self.pending_line.is_some() {
            self.preview = false;
        }
        if !self.has_text() {
            // Nothing to find in, and no lines: an open field would act on nothing.
            self.reset_bar(cx);
        }
        self.apply_line(cx);
        if self.focus_handle.is_focused(window) && self.shows_code() {
            window.focus(&self.code.focus_handle(cx), cx);
        }
        cx.emit(FileViewerEvent::Loaded);
        cx.notify();
    }

    /// Draws the target as a picture, alone, through the media view.
    fn show_picture(&mut self, target: &ViewTarget, cx: &mut Context<'_, Self>) {
        let (repository, commit, github) = (
            Arc::clone(&target.repository),
            target.commit,
            target.github.clone(),
        );
        self.media.update(cx, |media, cx| {
            media.show_file_at(repository, commit, &target.path, github, cx);
        });
    }

    /// Parses the Markdown `text` in the background; the rendering replaces the source
    /// when it is done (while "Preview" is chosen).
    fn start_rendering(&mut self, text: &[u8], target: &ViewTarget, cx: &mut Context<'_, Self>) {
        let context = target
            .github
            .as_ref()
            .map_or_else(|| LinkContext::new("", "", ""), LinkContext::from);
        let files =
            RepositoryFiles::new(Arc::clone(&target.repository), target.commit, &target.path);
        let rendering = markdown::render_file(text.to_str_lossy().into_owned(), context, files, cx);
        self.render = Some(cx.spawn(async move |this, cx| {
            let rendered = rendering.await;
            this.update(cx, |this, cx| {
                this.render = None;
                this.rendered = Some(rendered);
                this.ask_image_proxy(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Asks GitHub for the proxied addresses of the Markdown file's images on other
    /// hosts, when it has any (`image_proxy`); they draw once it answers.
    fn ask_image_proxy(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(rendered), Some(target)) = (&self.rendered, &self.target) else {
            return;
        };
        let (commit, path) = (target.commit, target.path.to_str_lossy().into_owned());
        let Some(asking) =
            image_proxy::proxied_sources(rendered, target.github.as_ref(), commit, &path, cx)
        else {
            return;
        };
        self.proxy = Some(cx.spawn(async move |this, cx| {
            let answer = asking.await;
            this.update(cx, |this, cx| {
                this.proxy = None;
                let same = this.target.as_ref().is_some_and(|target| {
                    target.commit == commit && target.path.to_str_lossy() == path
                });
                if !same {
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

    /// The file is shown again, or F5 was pressed, while it stays open: asks the image proxy
    /// again when GitHub last had no rendering of the file, as the README overview does. A
    /// file open across the push of its commit gets its badges this way.
    pub(crate) fn ask_image_proxy_again(&mut self, cx: &mut Context<'_, Self>) {
        if self.proxy_unanswered && self.proxy.is_none() {
            self.proxy_unanswered = false;
            self.ask_image_proxy(cx);
        }
    }

    /// Moves the code view to the pending line, once there is text.
    fn apply_line(&mut self, cx: &mut Context<'_, Self>) {
        if !self.has_text() {
            return;
        }
        let Some(line) = self.pending_line.take() else {
            return;
        };
        self.preview = false;
        let line = usize::try_from(line).unwrap_or(usize::MAX).max(1);
        self.code.update(cx, |code, cx| {
            let last = code.line_count();
            if last > 0 {
                code.go_to_line(line.min(last), cx);
            }
        });
        cx.notify();
    }

    /// Whether the file's text is in the code view.
    fn has_text(&self) -> bool {
        matches!(
            self.content,
            FileContent::Text | FileContent::Markdown | FileContent::Svg
        )
    }

    /// Whether the viewer warns that the file's text holds bidirectional formatting
    /// characters (the `code-bidi-warning` banner), while the code view is drawn.
    pub fn warns_of_bidi(&self) -> bool {
        self.bidi && self.shows_code()
    }

    /// Whether the code view is what is drawn.
    fn shows_code(&self) -> bool {
        match self.content {
            FileContent::Text => true,
            FileContent::Markdown | FileContent::Svg => !self.preview,
            _ => false,
        }
    }

    /// Whether the file has a rendering and a source to switch between.
    fn has_preview(&self) -> bool {
        matches!(self.content, FileContent::Markdown | FileContent::Svg)
    }

    /// Switches a Markdown file or an SVG between its rendering and its source
    /// ([`TogglePreview`](super::actions::TogglePreview)); nothing happens for other files.
    pub(crate) fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.set_preview(!self.preview, window, cx);
    }

    fn set_preview(&mut self, preview: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.has_preview() || self.preview == preview {
            return;
        }
        self.preview = preview;
        if preview {
            // The rendering has no matches to mark and no lines to go to.
            self.reset_bar(cx);
            window.focus(&self.focus_handle, cx);
        } else {
            window.focus(&self.code.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Opens the find or the line field ([`Find`], [`GoToLine`]) and gives it the keyboard,
    /// its text selected. A file without text (an image, a binary file, one still being
    /// read) has nothing to find and no lines: nothing happens. A rendered Markdown file or
    /// SVG switches to its source, where the matches and the lines are.
    pub(crate) fn open_bar(&mut self, bar: Bar, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.has_text() {
            return;
        }
        self.preview = false;
        self.bar = Some(bar);
        let field = match bar {
            Bar::Find => &self.find,
            Bar::GoToLine => &self.go_to,
        };
        field.update(cx, TextInput::select_all);
        window.focus(&field.focus_handle(cx), cx);
        cx.notify();
    }

    /// Closes the open field, clears the find marks and returns the keyboard to the file.
    fn close_bar(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.bar.is_none() {
            return;
        }
        self.reset_bar(cx);
        let focus = self.focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Forgets the open field and what was typed in it, without moving the focus.
    fn reset_bar(&mut self, cx: &mut Context<'_, Self>) {
        if self.bar.take().is_none() {
            return;
        }
        self.find.update(cx, |find, cx| find.set_text("", cx));
        self.go_to.update(cx, |field, cx| {
            field.set_text("", cx);
            field.set_error(None, cx);
        });
        self.code.update(cx, |code, cx| code.find("", cx));
    }

    /// The find field's text changed: the file is searched for it (in the background, by
    /// the code view; the latest query wins).
    fn on_find_event(&mut self, event: &TextInputEvent, cx: &mut Context<'_, Self>) {
        // Enter and Esc arrive as actions on the row (`render_bar`), which end the key
        // there: the field's own events would also reach the screen's Esc.
        if matches!(event, TextInputEvent::Changed) {
            let query = SharedString::from(self.find.read(cx).text().to_owned());
            self.code.update(cx, |code, cx| code.find(query, cx));
        }
    }

    /// Goes to the next match (`forward`) or the previous one, around the ends.
    fn find_step(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        if !self.shows_code() {
            return;
        }
        self.code.update(cx, |code, cx| {
            if forward {
                code.find_next(cx);
            } else {
                code.find_previous(cx);
            }
        });
    }

    /// Enter in the open field: the next match, or the typed line (clamped to the file's
    /// lines; anything but a number is said under the field and the field stays).
    fn confirm_bar(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match self.bar {
            Some(Bar::Find) => self.find_step(true, cx),
            Some(Bar::GoToLine) => {
                let line = self.go_to.read(cx).text().trim().parse::<usize>().ok();
                let count = self.code.read(cx).line_count();
                match line {
                    Some(line) if count > 0 => {
                        let line = line.clamp(1, count);
                        self.code.update(cx, |code, cx| code.go_to_line(line, cx));
                        self.close_bar(window, cx);
                    }
                    _ => self.go_to.update(cx, |field, cx| {
                        field.set_error(Some("Type a line number".into()), cx);
                    }),
                }
            }
            None => {}
        }
    }

    /// The find or go-to-line row under the header: the row a conversation's find draws.
    fn render_bar(&self, bar: Bar, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let (field, status) = match bar {
            Bar::Find => (
                self.find.clone(),
                match self.code.read(cx).find_status() {
                    Some((_, 0)) => SharedString::from("No matches"),
                    Some((current, total)) => format!("{current} of {total}").into(),
                    None => SharedString::default(),
                },
            ),
            Bar::GoToLine => (
                self.go_to.clone(),
                format!(
                    "of {}",
                    crate::numbers::count_of(self.code.read(cx).line_count(), cx)
                )
                .into(),
            ),
        };
        let steps = (bar == Bar::Find).then(|| {
            [
                IconButton::new("code-find-previous", IconName::ArrowUp)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Previous match", Some("Shift+Enter".into()))
                    .on_click(cx.listener(|this, _, _, cx| this.find_step(false, cx))),
                IconButton::new("code-find-next", IconName::ArrowDown)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Next match", Some("Enter".into()))
                    .on_click(cx.listener(|this, _, _, cx| this.find_step(true, cx))),
            ]
        });
        div()
            .debug_selector(|| "code-find".into())
            .key_context(BAR_CONTEXT)
            // Enter and Esc end here: past this row Esc is the screen's "back to the tree".
            .on_action(cx.listener(|this, _: &text_actions::Confirm, window, cx| {
                this.confirm_bar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &text_actions::Cancel, window, cx| {
                this.close_bar(window, cx);
            }))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .py_1p5()
            .px_3()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(div().w_64().child(field))
            .child(
                div()
                    .debug_selector(|| "code-find-status".into())
                    .type_style(theme.typography.sm())
                    .font_features(Typography::tabular_features())
                    .text_color(colors.text_secondary)
                    .child(status),
            )
            .child(div().flex_1())
            .children(steps.into_iter().flatten())
            .child(
                IconButton::new("code-find-close", IconName::X)
                    .size(IconButtonSize::Sm)
                    .surface(Surface::Panel)
                    .tooltip("Close", Some("Esc".into()))
                    .on_click(cx.listener(|this, _, window, cx| this.close_bar(window, cx))),
            )
            .into_any_element()
    }

    /// The lines the header's commands act on: the code view's selection or cursor, else
    /// line 1. 1-based, both ends included.
    fn lines(&self, cx: &App) -> RangeInclusive<u32> {
        let selected = self
            .shows_code()
            .then(|| self.code.read(cx).selected_lines())
            .flatten();
        let one_based = |row: usize| u32::try_from(row + 1).unwrap_or(u32::MAX);
        match selected {
            Some(rows) => one_based(*rows.start())..=one_based(*rows.end()),
            None => 1..=1,
        }
    }

    /// The link [`CopyPermalink`] copies, when the repository has a GitHub remote and the
    /// file has lines. With no line chosen the link names the file alone.
    pub fn permalink(&self, cx: &App) -> Option<String> {
        let target = self.target.as_ref()?;
        let remote = target.github.as_ref()?;
        let lines = (self.shows_code() && self.code.read(cx).cursor_line().is_some())
            .then(|| self.lines(cx));
        Some(permalink::blob_link(
            remote,
            target.commit,
            target.path.as_bstr(),
            lines.as_ref(),
        ))
    }

    fn copy_permalink(&mut self, cx: &mut Context<'_, Self>) {
        let Some(target) = self.target.clone() else {
            return;
        };
        let Some(link) = self.permalink(cx) else {
            notices::post(
                NewNotice::info("This repository has no GitHub remote to link to"),
                cx,
            );
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(link));
        let repository = Arc::clone(&target.repository);
        let commit = target.commit;
        let pushed = cx.background_spawn(async move { repository.is_on_remote(commit) });
        self.copy = Some(cx.spawn(async move |this, cx| {
            // A failed check leaves the plain message: the link itself is right either way.
            let pushed = pushed.await.unwrap_or(true);
            this.update(cx, |this, cx| {
                this.copy = None;
                let said = if pushed { COPIED } else { COPIED_NOT_PUSHED };
                notices::post(NewNotice::info(said), cx);
            })
            .ok();
        }));
    }

    fn open_in_editor(&mut self, cx: &mut Context<'_, Self>) {
        let Some(target) = self.target.as_ref().filter(|target| target.checked_out) else {
            return;
        };
        let file = target
            .repository
            .work_dir()
            .join(target.path.to_path_lossy());
        let line = self.shows_code().then(|| *self.lines(cx).start());
        let launching = crate::integrations::open_in_editor(&file, line, cx);
        // The launcher posts its own failure notice.
        self.launch = Some(cx.background_spawn(async move {
            let _ = launching.await;
        }));
    }

    fn blame(&mut self, cx: &mut Context<'_, Self>) {
        let Some(target) = &self.target else {
            return;
        };
        let line = self
            .shows_code()
            .then(|| usize::try_from(*self.lines(cx).start()).unwrap_or(1));
        crate::blame::open(target.path.clone(), Some(target.commit), line, cx);
    }

    fn file_history(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(target) = &self.target {
            crate::file_history::open(target.path.clone(), Some(target.commit), cx);
        }
    }

    /// The header's right side: the file's facts and the commands on it.
    fn header(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let Some(target) = &self.target else {
            return div().into_any_element();
        };
        let focus = self.code.focus_handle(cx);
        let facts = self.facts(cx);
        let is_file = !matches!(
            self.content,
            FileContent::Empty | FileContent::Reading | FileContent::Unavailable(_)
        );
        let has_text = self.has_text();
        let mode = self.has_preview().then(|| {
            let viewer = cx.weak_entity();
            Segmented::new("code-view-mode")
                .segment("Preview")
                .segment("Code")
                .selected(usize::from(!self.preview))
                .on_select(move |index, window, cx| {
                    viewer
                        .update(cx, |viewer, cx| viewer.set_preview(index == 0, window, cx))
                        .ok();
                })
        });
        let editor_tip: SharedString = if target.checked_out {
            "Open in editor".into()
        } else {
            "Only the checked-out commit's files are on disk".into()
        };
        let link_tip: SharedString = if target.github.is_some() {
            "Copy permalink".into()
        } else {
            "No GitHub remote to link to".into()
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(theme.panel_header_height())
            .px_3()
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .children(mode)
            .child(
                div()
                    .debug_selector(|| "code-file-facts".into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(typography.sm())
                    .text_color(colors.text_secondary)
                    .child(facts),
            )
            .child(
                Button::new("code-blame", "Blame")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .disabled(!has_text)
                    .on_click(cx.listener(|this, _, _, cx| this.blame(cx))),
            )
            .child(
                Button::new("code-history", "History")
                    .ghost()
                    .size(ButtonSize::Sm)
                    .icon(IconName::History)
                    .disabled(!is_file)
                    .on_click(cx.listener(|this, _, _, cx| this.file_history(cx))),
            )
            .child(
                IconButton::new("code-open-editor", IconName::ExternalLink)
                    .size(IconButtonSize::Sm)
                    .disabled(!target.checked_out || !is_file)
                    .tooltip(editor_tip, shortcut_text(&OpenInEditor, &focus, window, cx))
                    .on_click(cx.listener(|this, _, _, cx| this.open_in_editor(cx))),
            )
            .child(
                IconButton::new("code-copy-permalink", IconName::Link)
                    .size(IconButtonSize::Sm)
                    .disabled(target.github.is_none() || !is_file)
                    .tooltip(link_tip, shortcut_text(&CopyPermalink, &focus, window, cx))
                    .on_click(cx.listener(|this, _, _, cx| this.copy_permalink(cx))),
            )
            .into_any_element()
    }

    /// "214 lines · 6.1 KB", as github.com heads a blob.
    fn facts(&self, cx: &App) -> String {
        let size = self.size.map(super::size_text);
        let lines = self.has_text().then(|| {
            let count = self.code.read(cx).line_count();
            format!(
                "{} {}",
                lycoris_ui::count(u64::try_from(count).unwrap_or(u64::MAX), cx),
                if count == 1 { "line" } else { "lines" }
            )
        });
        match (lines, size) {
            (Some(lines), Some(size)) => format!("{lines} · {size}"),
            (None, Some(size)) => size,
            (Some(lines), None) => lines,
            (None, None) => String::new(),
        }
    }

    /// A centred note for a file that is not drawn: what it is, then its size.
    fn note(
        title: impl Into<SharedString>,
        detail: impl Into<SharedString>,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        div()
            .debug_selector(|| "code-file-note".into())
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .p_4()
            .child(
                div()
                    .type_style(theme.typography.md())
                    .text_color(theme.colors.text_secondary)
                    .child(title.into()),
            )
            .child(
                div()
                    .type_style(theme.typography.sm())
                    .text_color(theme.colors.text_tertiary)
                    .child(detail.into()),
            )
            .into_any_element()
    }

    fn body(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        match &self.content {
            FileContent::Empty => div().into_any_element(),
            FileContent::Reading => div().size_full().into_any_element(),
            FileContent::Image => self.media.clone().into_any_element(),
            FileContent::Svg if self.preview => self.media.clone().into_any_element(),
            FileContent::Markdown if self.preview => self.preview_body(),
            FileContent::Text | FileContent::Markdown | FileContent::Svg => {
                self.code.clone().into_any_element()
            }
            FileContent::Binary(size) => {
                Self::note("Binary file not shown", super::size_text(*size), cx)
            }
            FileContent::LfsPointer(size) => {
                Self::note("Stored with Git LFS", super::size_text(*size), cx)
            }
            FileContent::TooLarge(size) => Self::note(
                "This file is too large to show",
                super::size_text(*size),
                cx,
            ),
            FileContent::Unavailable(reason) => Self::note(reason.clone(), "", cx),
        }
    }

    /// The Markdown rendering in its reading column; empty until the parse is done (the
    /// column keeps its place, so nothing moves when the text lands).
    fn preview_body(&self) -> AnyElement {
        let rendered = self.rendered.clone().map(|rendered| {
            div()
                .debug_selector(|| "code-markdown-text".into())
                .w_full()
                .max_w(metrics::CONVERSATION_WIDTH)
                .child(
                    MarkdownView::new("code-markdown", rendered)
                        .scroll_anchors(self.preview_scroll.clone()),
                )
        });
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("code-markdown-scroll")
                    .debug_selector(|| "code-markdown".into())
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.preview_scroll)
                    .p_4()
                    .children(rendered),
            )
            .child(ScrollbarOverlay::new(
                "code-markdown-scrollbar",
                self.preview_scroll.clone(),
            ))
            .into_any_element()
    }
}

/// What the bytes of a file are; `None` when the file was above the size limit.
fn classify(bytes: Option<Vec<u8>>) -> Read {
    let Some(bytes) = bytes else {
        return Read::TooLarge;
    };
    if let Some(size) = lfs_object_size(&bytes) {
        return Read::Lfs(size);
    }
    let probe = bytes.get(..BINARY_PROBE_BYTES).unwrap_or(&bytes);
    if probe.contains(&0) {
        return Read::Binary;
    }
    let bidi = lycoris_git::has_bidi_controls(&bytes);
    Read::Text(Arc::from(bytes), bidi)
}

/// The size of the object a Git LFS pointer file names (git-lfs spec v1: a `version` line,
/// then `oid` and `size` lines), or `None` when `bytes` is not a pointer.
fn lfs_object_size(bytes: &[u8]) -> Option<u64> {
    // A pointer is a few short lines; anything long is not one.
    if bytes.len() > 1024 || !bytes.starts_with(LFS_VERSION_LINE) {
        return None;
    }
    let mut has_oid = false;
    let mut size = None;
    for line in bytes.lines().skip(1) {
        if line.starts_with(b"oid sha256:") {
            has_oid = true;
        } else if let Some(digits) = line.strip_prefix(b"size ") {
            size = digits.to_str().ok()?.parse().ok();
        }
    }
    size.filter(|_| has_oid)
}

/// Whether `path` is a Markdown file by its extension, as github.com decides.
fn is_markdown(path: &BStr) -> bool {
    let name = path.rsplit(|&byte| byte == b'/').next().unwrap_or(path);
    name.rsplit_once_str(".").is_some_and(|(_, extension)| {
        matches!(
            extension.to_ascii_lowercase().as_slice(),
            b"md" | b"markdown" | b"mdown" | b"mkd"
        )
    })
}

impl Focusable for FileViewer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.shows_code() {
            self.code.focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}

impl Render for FileViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let header = self.header(window, cx);
        let bar = self
            .bar
            .filter(|_| self.shows_code())
            .map(|bar| self.render_bar(bar, cx));
        let body = self.body(cx);
        let bidi = self
            .warns_of_bidi()
            .then(|| Banner::new("code-bidi-warning", Tone::Warning, BIDI_WARNING));
        div()
            .id("code-file-viewer")
            .key_context("CodeFile")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.bg_panel)
            .on_action(cx.listener(|this, _: &CopyPermalink, _, cx| this.copy_permalink(cx)))
            .on_action(cx.listener(|this, _: &OpenInEditor, _, cx| this.open_in_editor(cx)))
            .on_action(cx.listener(|this, _: &Blame, _, cx| this.blame(cx)))
            .on_action(cx.listener(|this, _: &FileHistory, _, cx| this.file_history(cx)))
            .on_action(cx.listener(|this, _: &Find, window, cx| {
                this.open_bar(Bar::Find, window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoToLine, window, cx| {
                this.open_bar(Bar::GoToLine, window, cx);
            }))
            // F3 and Shift+F3 with the keyboard in the find field (in the file itself the
            // code view takes them).
            .on_action(cx.listener(|this, _: &NextMatch, _, cx| this.find_step(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousMatch, _, cx| this.find_step(false, cx)))
            .when(self.target.is_some(), |viewer| viewer.child(header))
            .children(bar)
            .children(bidi)
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_file_names_its_objects_size_and_nothing_else_is_a_pointer() {
        let pointer = b"version https://git-lfs.github.com/spec/v1\n\
            oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n\
            size 12345\n";
        assert_eq!(lfs_object_size(pointer), Some(12345));
        assert_eq!(
            lfs_object_size(b"version https://git-lfs.github.com/spec/v1\nsize 9\n"),
            None,
            "no oid line"
        );
        assert_eq!(lfs_object_size(b"size 9\noid sha256:ab\n"), None);
        let mut long = pointer.to_vec();
        long.extend(std::iter::repeat_n(b'x', 2000));
        assert_eq!(lfs_object_size(&long), None);
    }

    #[test]
    fn a_nul_near_the_start_means_binary_and_no_bytes_means_too_large() {
        assert!(matches!(
            classify(Some(b"fn main() {}\n".to_vec())),
            Read::Text(_, false)
        ));
        assert!(matches!(
            classify(Some(b"PK\x03\x04\0\0".to_vec())),
            Read::Binary
        ));
        assert!(matches!(classify(None), Read::TooLarge));
        // A NUL after the probe does not make a long text file binary (git's rule).
        let mut text = vec![b'a'; BINARY_PROBE_BYTES + 10];
        text.push(0);
        assert!(matches!(classify(Some(text)), Read::Text(_, false)));
        assert!(matches!(
            classify(Some("a\u{2067}b".as_bytes().to_vec())),
            Read::Text(_, true)
        ));
    }

    #[test]
    fn markdown_is_recognized_by_extension_in_any_case() {
        for path in ["README.md", "docs/Guide.MARKDOWN", "a/b.mkd"] {
            assert!(is_markdown(BStr::new(path)), "{path}");
        }
        for path in ["README", "notes.txt", "md", "src/md.rs"] {
            assert!(!is_markdown(BStr::new(path)), "{path}");
        }
    }
}
