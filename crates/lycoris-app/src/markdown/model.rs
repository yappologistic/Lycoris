//! The drawable form of a Markdown document: the render tree flattened into styled text
//! runs and links, with code highlighted, math laid out and every link resolved. Built off
//! the UI thread.

use std::{
    hash::{Hash as _, Hasher as _},
    ops::Range,
    sync::Arc,
};

use gpui::SharedString;
use lycoris_git::RemoteRepo;
use lycoris_markdown::{
    AlertKind, Alignment, Block, CommitReference, Document, Inline, TaskState,
    math::{self, MathImage},
};
use lycoris_syntax::{Highlight, Language};

use super::LinkContext;
use super::repo_files::RepositoryFiles;
use super::sources::{self, AttachmentMedia, ImageSources};

/// The character that holds an [`InlineObject`]'s place in a [`RichText`] until the view
/// replaces it with spacing as wide as the object.
pub(crate) const OBJECT_CHAR: char = '\u{FFFC}';

/// A Markdown text ready to draw with [`MarkdownView`](super::MarkdownView): parsed,
/// highlighted and with every link resolved. Cloning shares the content. The default is an
/// empty document.
#[derive(Clone, Debug, Default)]
pub struct Rendered {
    blocks: Arc<[ViewBlock]>,
    /// The host the text came from: images load through its client.
    host: SharedString,
    /// The repository the text belongs to, when it has one: its images load through the
    /// account bound to it, else the host's default.
    repository: Option<Arc<RemoteRepo>>,
    /// Where its images are fetched from.
    sources: ImageSources,
    /// For a Markdown file of a clone: where its images written as paths are read from.
    files: Option<Arc<RepositoryFiles>>,
}

/// Where an image of a [`Rendered`] comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Located {
    /// Downloaded from this URL (see [`ImageSources::fetch_url`]).
    Download(String),
    /// Read from the clone: the file at `path` of the commit `files` names, kept in the
    /// media pipeline under `key`.
    File {
        key: String,
        path: String,
        files: Arc<RepositoryFiles>,
    },
}

impl Rendered {
    /// Flattens `document` for drawing, resolving mentions and references against
    /// `context`, highlighting code blocks and laying out math. Runs on the background
    /// executor.
    pub(crate) fn new(document: &Document, context: &LinkContext) -> Self {
        Self::on_file(document, context, None)
    }

    /// [`Rendered::new`] for a review comment on a file in `language`: its suggested changes
    /// are highlighted as that file's code, as GitHub shows them.
    pub(crate) fn on_file(
        document: &Document,
        context: &LinkContext,
        language: Option<Language>,
    ) -> Self {
        let nesting = Nesting {
            suggestion: language,
            ..Nesting::default()
        };
        let mut blocks = view_blocks(&document.blocks, context, nesting);
        if !document.footnotes.is_empty() {
            blocks.push(ViewBlock::Footnotes(
                document
                    .footnotes
                    .iter()
                    .map(|footnote| ViewFootnote {
                        number: footnote.number,
                        blocks: view_blocks(&footnote.blocks, context, nesting),
                    })
                    .collect(),
            ));
        }
        Self::from_blocks(blocks, context)
    }

    /// A commit message as GitHub shows it: plain text with its lines and spaces kept, and
    /// its URLs, issue references, mentions and commit hashes as links. Quick enough to
    /// build while rendering.
    pub fn commit_message(message: &str, context: &LinkContext) -> Self {
        let content = lycoris_markdown::parse_commit_message(message);
        let mut builder = TextBuilder::new(context);
        builder.keep_spaces = true;
        builder.inlines(&content, InlineStyle::default());
        Self::from_text(builder.finish(), context)
    }

    /// A document of one paragraph, or an empty one for empty text.
    fn from_text(text: RichText, context: &LinkContext) -> Self {
        let blocks = if text.text.trim().is_empty() {
            Vec::new()
        } else {
            vec![ViewBlock::Text {
                role: TextRole::Paragraph,
                text,
            }]
        };
        Self::from_blocks(blocks, context)
    }

    /// A document of the given blocks.
    pub(crate) fn from_blocks(blocks: Vec<ViewBlock>, context: &LinkContext) -> Self {
        Self {
            blocks: blocks.into(),
            host: context.host.clone().into(),
            repository: (!context.owner.is_empty() && !context.repo.is_empty()).then(|| {
                Arc::new(RemoteRepo {
                    host: context.host.clone(),
                    owner: context.owner.clone(),
                    name: context.repo.clone(),
                })
            }),
            sources: ImageSources::default(),
            files: None,
        }
    }

    /// The same document with its images fetched as `sources` says.
    pub(crate) fn with_sources(mut self, sources: ImageSources) -> Self {
        self.sources = sources;
        self
    }

    /// The same document with its images written as paths read from `files`.
    pub(crate) fn with_files(mut self, files: RepositoryFiles) -> Self {
        self.files = Some(Arc::new(files));
        self
    }

    /// What a click on the link written as `written` opens in the Code screen: the file or
    /// folder it names, when the text is a file of a clone ([`RepositoryFiles::open_link`]).
    pub(crate) fn open_link(&self, written: &str) -> Option<crate::browse::OpenCode> {
        self.files.as_ref()?.open_link(written)
    }

    /// Where the image written as `written` comes from: a web URL downloads as
    /// [`Self::fetch_url`] says, a path loads from the clone when the text is a file of one
    /// ([`RepositoryFiles::resolve`]); `None` keeps its alt text.
    pub(crate) fn locate(&self, written: &str) -> Option<Located> {
        if lycoris_markdown::Destination::new(written)
            .web_url()
            .is_some()
        {
            return self.fetch_url(written).map(Located::Download);
        }
        let files = self.files.as_ref()?;
        let path = files.resolve(written)?;
        Some(Located::File {
            key: files.key(&path),
            path,
            files: Arc::clone(files),
        })
    }

    /// Whether an image is on a host the app never fetches from and no GitHub rendering
    /// of the text was given: only GitHub's image proxy can show it, at an address its
    /// rendering holds (`browse::image_proxy`).
    pub(crate) fn has_images_behind_a_proxy(&self) -> bool {
        if self.has_html() {
            return false;
        }
        let mut found = Vec::new();
        super::view::collect_images(self, self.blocks(), &mut found);
        found.iter().any(|image| {
            [
                Some(&image.source),
                image.dark.as_ref(),
                image.light.as_ref(),
            ]
            .into_iter()
            .flatten()
            .any(|written| {
                lycoris_markdown::Destination::new(written.as_ref())
                    .web_url()
                    .is_some()
                    && self.fetch_url(written).is_none()
            })
        })
    }

    /// Where to fetch the image written as `url` (see [`ImageSources::fetch_url`]); `None`
    /// keeps it as its alt text.
    pub(crate) fn fetch_url(&self, url: &str) -> Option<String> {
        self.sources.fetch_url(url, &self.host)
    }

    /// The signed URL to try when the attachment written as `url` could not be loaded
    /// (see [`ImageSources::signed_url`]).
    pub(crate) fn signed_url(&self, url: &str) -> Option<String> {
        self.sources.signed_url(url, &self.host)
    }

    /// What GitHub's HTML made of the attachment linked as `url`: `None` when it gave no
    /// HTML or did not show the attachment as media (see [`ImageSources::attachment`]).
    pub(crate) fn attachment(&self, url: &str) -> Option<AttachmentMedia> {
        self.sources.attachment(url, &self.host)
    }

    /// Whether the text came with GitHub's rendering of it.
    pub(crate) fn has_html(&self) -> bool {
        self.sources.is_rendered()
    }

    /// The host the text came from (`github.com`).
    pub(crate) fn host(&self) -> &SharedString {
        &self.host
    }

    /// The repository the text belongs to, when it has one.
    pub(crate) fn repository(&self) -> Option<&Arc<RemoteRepo>> {
        self.repository.as_ref()
    }

    /// Whether there is nothing to draw (an empty or whitespace-only text, or one holding
    /// only HTML comments).
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// The blocks, top to bottom.
    pub(crate) fn blocks(&self) -> &[ViewBlock] {
        &self.blocks
    }

    /// Every link in reading order: the text it covers and the URL a click opens (`None`
    /// for a link that only shows its target).
    pub fn links(&self) -> Vec<(SharedString, Option<SharedString>)> {
        let mut out = Vec::new();
        collect_links(&self.blocks, &mut out);
        out
    }
}

/// A block as the view draws it.
#[derive(Clone, Debug)]
pub(crate) enum ViewBlock {
    /// A paragraph or heading.
    Text {
        role: TextRole,
        text: RichText,
    },
    /// A code block, with highlight classes for the code's language (see [`code_classes`]).
    /// `label` names a diagram or map language GitHub draws as a picture and this view
    /// shows as code (Mermaid, `GeoJSON`, `TopoJSON`, STL), or a suggested change.
    Code {
        code: SharedString,
        highlights: Vec<(Range<usize>, CodeClass)>,
        label: Option<SharedString>,
    },
    /// Display math, centred; its source as a code block when it could not be laid out.
    Math(ViewMath),
    Quote(Vec<ViewBlock>),
    Alert {
        kind: AlertKind,
        title: SharedString,
        blocks: Vec<ViewBlock>,
    },
    List {
        tight: bool,
        items: Vec<ViewItem>,
    },
    Table(ViewTable),
    Rule,
    /// The footnotes, at the end of the document.
    Footnotes(Vec<ViewFootnote>),
    /// A paragraph holding only images (how screenshots are pasted into comments): each
    /// draws as the image once it has loaded, else as its alt text linking to the source.
    Images(Vec<ViewImage>),
    /// A paragraph some of whose lines (between `<br>`s) hold only images: a row of
    /// thumbnails over a caption, as GitHub lines them up.
    Lines(Vec<ViewLine>),
    /// A paragraph holding only a link to a file attached to a comment (an uploaded video).
    Attachment(ViewAttachment),
    /// A `<details>` section: the summary line toggles the content.
    Details {
        open: bool,
        summary: RichText,
        blocks: Vec<ViewBlock>,
    },
    /// Centred or right-aligned content (`<p align="center">`).
    Aligned {
        alignment: Alignment,
        blocks: Vec<ViewBlock>,
    },
    /// Blocks inside a heading tag (`<h6><details>…</details></h6>`), drawn in the
    /// heading's text style.
    HeadingBlocks {
        level: u8,
        blocks: Vec<ViewBlock>,
    },
}

/// Math laid out for drawing.
#[derive(Clone, Debug)]
pub(crate) struct ViewMath {
    /// The TeX source, shown as code when [`Self::image`] is `None`.
    pub(crate) tex: SharedString,
    /// The outlines, or `None` when the renderer could not draw this TeX.
    pub(crate) image: Option<Arc<MathImage>>,
    /// A key naming the drawing in GPUI's sprite cache, unique per source and style.
    pub(crate) key: SharedString,
}

impl ViewMath {
    /// Lays `tex` out in display or text style.
    fn new(tex: &str, display: bool) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        tex.hash(&mut hasher);
        display.hash(&mut hasher);
        Self {
            tex: tex.to_owned().into(),
            image: math::render(tex, display).ok().map(Arc::new),
            key: format!("lycoris-math/{:016x}.svg", hasher.finish()).into(),
        }
    }
}

/// An image of an [`ViewBlock::Images`] paragraph or an image-only table cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ViewImage {
    /// The alt text ("Image" when it has none).
    pub(crate) alt: SharedString,
    /// The source as written, shown on hover.
    pub(crate) source: SharedString,
    /// The source when it is an absolute `http`/`https` URL; only then is it loaded.
    pub(crate) url: Option<SharedString>,
    /// Where a click goes: the link around the image, else the image itself (web URLs
    /// only).
    pub(crate) link: Option<SharedString>,
    /// The width the HTML asked for, in CSS pixels.
    pub(crate) width: Option<u32>,
    /// The height the HTML asked for, in CSS pixels.
    pub(crate) height: Option<u32>,
    /// The share of the column the HTML asked for (`width="50%"`), 1 to 100.
    pub(crate) width_percent: Option<u8>,
    /// The sources a surrounding `<picture>` gives for a dark and a light theme, as written:
    /// web URLs, or paths in the repository of a Markdown file of a clone.
    pub(crate) dark: Option<SharedString>,
    pub(crate) light: Option<SharedString>,
}

impl ViewImage {
    /// What the view keeps this image's state under: its source as written.
    pub(crate) fn key(&self) -> &SharedString {
        &self.source
    }

    /// The sources to try, in order, in a dark (`dark` true) or light theme: the
    /// `<picture>` source for that scheme when there is one, then the image's own source.
    pub(crate) fn written_for(&self, dark: bool) -> impl Iterator<Item = &SharedString> {
        let themed = if dark { &self.dark } else { &self.light };
        themed.iter().chain(std::iter::once(&self.source))
    }
}

/// A file attached to a comment, linked alone in its paragraph: GitHub plays a video there
/// and shows other files as their link. The view draws a card that opens it in the browser
/// (nothing is played or downloaded in the app).
#[derive(Clone, Debug)]
pub(crate) struct ViewAttachment {
    /// The attachment's stable address (`https://<host>/user-attachments/…`).
    pub(crate) url: SharedString,
    /// The link's text when it is not the URL itself (`[demo video](…)`).
    pub(crate) label: Option<SharedString>,
    /// The file name, for a file (`…/files/<n>/<name>`); `None` for an asset, whose name
    /// only GitHub's HTML gives.
    pub(crate) file: Option<SharedString>,
    /// The paragraph as text, drawn instead when GitHub's HTML shows the link as a link.
    pub(crate) text: RichText,
}

/// What a text block is, which decides its type style.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextRole {
    Paragraph,
    /// A heading of level 1 to 6.
    Heading(u8),
}

/// One list item with its marker.
#[derive(Clone, Debug)]
pub(crate) struct ViewItem {
    pub(crate) marker: Marker,
    pub(crate) blocks: Vec<ViewBlock>,
}

/// A list item's marker. Nested lists change their markers as GitHub's do: bullets go
/// disc, circle, square; numbers go decimal, lower roman, lower alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Marker {
    /// A bullet at a nesting depth among bullet lists (0 for the outermost).
    Bullet(usize),
    /// A number, and the nesting depth among numbered lists.
    Number(u64, usize),
    /// A task checkbox, with the byte offset of its character in the source text (see
    /// `lycoris_markdown::toggle_task`).
    Task(TaskState, Option<usize>),
}

impl Marker {
    /// The marker's text, for bullets and numbers.
    pub(crate) fn text(self) -> Option<String> {
        match self {
            Self::Bullet(0) => Some("•".to_owned()),
            Self::Bullet(1) => Some("◦".to_owned()),
            Self::Bullet(_) => Some("▪".to_owned()),
            Self::Number(number, 0) => Some(format!("{number}.")),
            Self::Number(number, 1) => Some(format!("{}.", roman(number))),
            Self::Number(number, _) => Some(format!("{}.", alpha(number))),
            Self::Task(..) => None,
        }
    }
}

/// `number` in lower-case Roman numerals (decimal from 4000 on, as browsers do).
fn roman(number: u64) -> String {
    const NUMERALS: [(u64, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    if number == 0 || number >= 4000 {
        return number.to_string();
    }
    let mut rest = number;
    let mut out = String::new();
    for (value, numeral) in NUMERALS {
        while rest >= value {
            out.push_str(numeral);
            rest -= value;
        }
    }
    out
}

/// `number` in lower-case letters: a … z, aa … (decimal for 0).
fn alpha(number: u64) -> String {
    if number == 0 {
        return "0".to_owned();
    }
    let mut rest = number;
    let mut letters = Vec::new();
    while rest > 0 {
        rest -= 1;
        letters.push(char::from(b'a' + (rest % 26) as u8));
        rest /= 26;
    }
    letters.iter().rev().collect()
}

#[derive(Clone, Debug)]
pub(crate) struct ViewTable {
    pub(crate) alignments: Vec<Alignment>,
    /// The header row; empty for an HTML table without one.
    pub(crate) header: Vec<ViewCell>,
    pub(crate) rows: Vec<Vec<ViewCell>>,
}

/// A table cell: text, images only (a before-and-after screenshot table), or lines of
/// each (thumbnails over a caption).
#[derive(Clone, Debug)]
pub(crate) enum ViewCell {
    Text(RichText),
    Images(Vec<ViewImage>),
    Lines(Vec<ViewLine>),
}

/// One line of a paragraph or cell split at its `<br>`s ([`ViewBlock::Lines`]): a row of
/// images side by side, or text (consecutive text lines stay one text, with their breaks).
#[derive(Clone, Debug)]
pub(crate) enum ViewLine {
    Images(Vec<ViewImage>),
    Text(RichText),
}

#[derive(Clone, Debug)]
pub(crate) struct ViewFootnote {
    pub(crate) number: u32,
    pub(crate) blocks: Vec<ViewBlock>,
}

/// One run of text with its inline styles, links and inline objects, ready for a
/// `StyledText`.
///
/// `runs` and `links` are sorted, non-overlapping byte ranges on character boundaries of
/// `text`; text outside every run has the default style. Each object holds the bytes
/// `at..at + len` of `text`: one [`OBJECT_CHAR`] for math and scripts, the alt text for an
/// image (shown when the image is not drawn in the line).
#[derive(Clone, Debug, Default)]
pub(crate) struct RichText {
    pub(crate) text: SharedString,
    pub(crate) runs: Vec<StyleRun>,
    pub(crate) links: Arc<[LinkRun]>,
    pub(crate) objects: Arc<[InlineObject]>,
}

/// Something drawn inside a line of text that a text run cannot express: inline math,
/// superscript and subscript text (a run has one font size), and images.
#[derive(Clone, Debug)]
pub(crate) struct InlineObject {
    /// The byte offset of the text it holds.
    pub(crate) at: usize,
    /// The length of that text in bytes.
    pub(crate) len: usize,
    pub(crate) kind: ObjectKind,
}

#[derive(Clone, Debug)]
pub(crate) enum ObjectKind {
    /// Inline math on the text's baseline.
    Math(ViewMath),
    /// Smaller text raised (`<sup>`, footnote numbers) or lowered (`<sub>`).
    Script {
        text: SharedString,
        superscript: bool,
    },
    /// An image inside a line of text (a badge, an icon): drawn in the line once it has
    /// loaded when it is about as tall as the line, else its alt text stays, as a link.
    Image(ViewImage),
}

/// A styled byte range of a [`RichText`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StyleRun {
    pub(crate) range: Range<usize>,
    pub(crate) style: InlineStyle,
}

/// The inline styles of a run. The flags combine; a run is plain text or a link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags that combine, as CSS properties do"
)]
pub(crate) struct InlineStyle {
    pub(crate) kind: RunKind,
    /// Code spans, commit hashes and math shown as source: the code font on `bg.inset`.
    pub(crate) code: bool,
    /// `<kbd>`: the code font on `bg.inset`, like a key cap.
    pub(crate) keyboard: bool,
    pub(crate) emphasis: bool,
    pub(crate) strong: bool,
    pub(crate) strikethrough: bool,
    /// `<ins>`: underlined.
    pub(crate) inserted: bool,
    /// `<mark>`: highlighted.
    pub(crate) marked: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RunKind {
    #[default]
    Text,
    /// A link that opens in the browser.
    WebLink,
    /// A link that only shows its target (not `http`/`https`).
    InertLink,
}

/// A link over a byte range of a [`RichText`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkRun {
    pub(crate) range: Range<usize>,
    /// Shown on hover: the URL, or the destination as written for an inert link.
    pub(crate) target: SharedString,
    /// What a click opens; `None` for an inert link.
    pub(crate) url: Option<SharedString>,
}

/// Where a block sits: how deep in lists, which picks list markers, and in which file's
/// language a suggested change is written.
#[derive(Clone, Copy, Debug, Default)]
struct Nesting {
    bullets: usize,
    numbers: usize,
    /// The language of the file a review comment is on: its ```` ```suggestion ```` blocks
    /// are code for that file. `None` outside review comments, where GitHub shows them
    /// plain.
    suggestion: Option<Language>,
}

/// The images of one line of inline content that holds nothing else (spaces, soft breaks
/// and links around single images allowed), or `None`. A `<br>` ends the line: images on
/// both sides of one sit on two rows, as in a browser.
fn images_only(content: &[Inline]) -> Option<Vec<ViewImage>> {
    let mut images = Vec::new();
    for inline in content {
        match inline {
            Inline::Image(image) => images.push(view_image(image, None)),
            Inline::Link(link) => match link.content.as_slice() {
                [Inline::Image(image)] => {
                    images.push(view_image(image, link.destination.web_url()));
                }
                _ => return None,
            },
            Inline::SoftBreak => {}
            Inline::Text(text) if text.trim().is_empty() => {}
            _ => return None,
        }
    }
    (!images.is_empty()).then_some(images)
}

/// How inline content with images on lines of their own is drawn: [`ImageContent::Row`]
/// when it is one row of images and nothing else, [`ImageContent::Lines`] when its lines
/// (split at `<br>`) mix rows of images with text, else `None` (images inside lines of
/// text stay in the text). GitHub draws such images inline, on a line of their own; the
/// app draws that line as a row of images, so a screenshot is never squeezed into a line
/// of text. Blank lines are dropped.
fn image_content(content: &[Inline], context: &LinkContext) -> Option<ImageContent> {
    let mut lines: Vec<(Range<usize>, Option<Vec<ViewImage>>)> = Vec::new();
    let mut start = 0;
    for line in content.split(|inline| matches!(inline, Inline::LineBreak)) {
        let end = start + line.len();
        let blank = line.iter().all(|inline| match inline {
            Inline::SoftBreak => true,
            Inline::Text(text) => text.trim().is_empty(),
            _ => false,
        });
        if !blank {
            lines.push((start..end, images_only(line)));
        }
        start = end + 1;
    }
    if lines.iter().all(|(_, images)| images.is_none()) {
        return None;
    }
    if let [(_, Some(images))] = lines.as_mut_slice() {
        return Some(ImageContent::Row(std::mem::take(images)));
    }
    let mut out = Vec::new();
    let mut text: Option<Range<usize>> = None;
    for (range, images) in lines {
        match images {
            Some(images) => {
                if let Some(text) = text.take() {
                    let line = content.get(text).unwrap_or_default();
                    out.push(ViewLine::Text(rich_text(line, context)));
                }
                out.push(ViewLine::Images(images));
            }
            // Consecutive text lines stay one text, the breaks between them included.
            None => text = Some(text.map_or(range.clone(), |text| text.start..range.end)),
        }
    }
    if let Some(text) = text {
        let line = content.get(text).unwrap_or_default();
        out.push(ViewLine::Text(rich_text(line, context)));
    }
    Some(ImageContent::Lines(out))
}

/// What [`image_content`] made of inline content.
enum ImageContent {
    Row(Vec<ViewImage>),
    Lines(Vec<ViewLine>),
}

fn view_image(image: &lycoris_markdown::Image, link: Option<&str>) -> ViewImage {
    let url = image
        .destination
        .web_url()
        .map(|url| SharedString::from(url.to_owned()));
    let alt = if image.alt.trim().is_empty() {
        "Image".to_owned()
    } else {
        image.alt.clone()
    };
    ViewImage {
        alt: alt.into(),
        source: image.destination.as_str().to_owned().into(),
        link: link
            .map(|link| SharedString::from(link.to_owned()))
            .or_else(|| url.clone()),
        url,
        width: image.width,
        height: image.height,
        width_percent: image.width_percent,
        dark: themed_url(image.themed.dark.as_ref()),
        light: themed_url(image.themed.light.as_ref()),
    }
}

/// A `<picture>` source as written: the view loads a web URL, or a path when the text is a
/// file of a clone (`Rendered::locate`).
fn themed_url(source: Option<&lycoris_markdown::Destination>) -> Option<SharedString> {
    source.map(|source| SharedString::from(source.as_str().to_owned()))
}

/// The attachment a paragraph links to when the paragraph holds nothing else (spaces and
/// line breaks allowed): `https://<host>/user-attachments/assets/<id>` or
/// `…/files/<n>/<name>` on the text's own host.
fn attachment_only(content: &[Inline], context: &LinkContext) -> Option<ViewAttachment> {
    let mut found = None;
    for inline in content {
        match inline {
            Inline::Link(link) if found.is_none() => found = Some(link),
            Inline::SoftBreak | Inline::LineBreak => {}
            Inline::Text(text) if text.trim().is_empty() => {}
            _ => return None,
        }
    }
    let link = found?;
    let url = link.destination.web_url()?;
    let file = sources::attached_file(url, &context.host);
    if file.is_none() && sources::attachment_address(url, &context.host).is_none() {
        return None;
    }
    let label = plain_text(&link.content);
    let label = label.trim();
    Some(ViewAttachment {
        url: url.to_owned().into(),
        label: (!label.is_empty() && label != url).then(|| label.to_owned().into()),
        file: file.map(SharedString::from),
        text: rich_text(content, context),
    })
}

fn view_blocks(blocks: &[Block], context: &LinkContext, nesting: Nesting) -> Vec<ViewBlock> {
    blocks
        .iter()
        .map(|block| view_block(block, context, nesting))
        .collect()
}

fn view_block(block: &Block, context: &LinkContext, nesting: Nesting) -> ViewBlock {
    let text = |role, content: &[Inline]| ViewBlock::Text {
        role,
        text: rich_text(content, context),
    };
    match block {
        Block::Paragraph(content) => match image_content(content, context) {
            Some(ImageContent::Row(images)) => ViewBlock::Images(images),
            Some(ImageContent::Lines(lines)) => ViewBlock::Lines(lines),
            None => match attachment_only(content, context) {
                Some(attachment) => ViewBlock::Attachment(attachment),
                None => text(TextRole::Paragraph, content),
            },
        },
        Block::Heading { level, content } => text(TextRole::Heading(*level), content),
        Block::Code(code) => {
            let mut visible = String::with_capacity(code.code.len());
            push_visible(&mut visible, &code.code);
            let language = match code.language.as_deref() {
                Some(word) if word.eq_ignore_ascii_case("suggestion") => nesting.suggestion,
                word => word.and_then(Language::from_name),
            };
            ViewBlock::Code {
                highlights: code_classes(language, &visible),
                code: visible.into(),
                label: code.language.as_deref().and_then(diagram_label),
            }
        }
        Block::Math(tex) => ViewBlock::Math(ViewMath::new(tex, true)),
        Block::Quote(blocks) => ViewBlock::Quote(view_blocks(blocks, context, nesting)),
        Block::Alert(alert) => ViewBlock::Alert {
            kind: alert.kind,
            title: alert.kind.title().into(),
            blocks: view_blocks(&alert.blocks, context, nesting),
        },
        Block::List(list) => {
            let inner = Nesting {
                bullets: nesting.bullets + usize::from(list.start.is_none()),
                numbers: nesting.numbers + usize::from(list.start.is_some()),
                ..nesting
            };
            ViewBlock::List {
                tight: list.tight,
                items: list
                    .items
                    .iter()
                    .zip(0u64..)
                    .map(|(item, index)| ViewItem {
                        marker: match (item.task, list.start) {
                            (Some(state), _) => Marker::Task(state, item.task_offset),
                            (None, Some(start)) => {
                                Marker::Number(start.saturating_add(index), nesting.numbers)
                            }
                            (None, None) => Marker::Bullet(nesting.bullets),
                        },
                        blocks: view_blocks(&item.blocks, context, inner),
                    })
                    .collect(),
            }
        }
        Block::Table(table) => {
            let cell = |content: &Vec<Inline>| match image_content(content, context) {
                Some(ImageContent::Row(images)) => ViewCell::Images(images),
                Some(ImageContent::Lines(lines)) => ViewCell::Lines(lines),
                None => ViewCell::Text(rich_text(content, context)),
            };
            ViewBlock::Table(ViewTable {
                alignments: table.alignments.clone(),
                header: table.header.iter().map(cell).collect(),
                rows: table
                    .rows
                    .iter()
                    .map(|row| row.iter().map(cell).collect())
                    .collect(),
            })
        }
        Block::Rule => ViewBlock::Rule,
        Block::Details(details) => ViewBlock::Details {
            open: details.open,
            summary: if details.summary.is_empty() {
                rich_text(&[Inline::Text("Details".to_owned())], context)
            } else {
                rich_text(&details.summary, context)
            },
            blocks: view_blocks(&details.blocks, context, nesting),
        },
        Block::Aligned { alignment, blocks } => ViewBlock::Aligned {
            alignment: *alignment,
            blocks: view_blocks(blocks, context, nesting),
        },
        Block::HeadingBlocks { level, blocks } => ViewBlock::HeadingBlocks {
            level: *level,
            blocks: view_blocks(blocks, context, nesting),
        },
    }
}

/// The label of a code block GitHub draws as a diagram, map or model, or as a suggested
/// change.
fn diagram_label(language: &str) -> Option<SharedString> {
    let label = match language.to_ascii_lowercase().as_str() {
        "mermaid" => "Mermaid diagram",
        "geojson" => "GeoJSON map",
        "topojson" => "TopoJSON map",
        "stl" => "STL model",
        // A review comment's suggested change; GitHub draws it against the diff's old
        // lines, which the comment does not hold.
        "suggestion" => "Suggested change",
        _ => return None,
    };
    Some(label.into())
}

/// How a span of a code block is coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeClass {
    /// A syntax highlight class of the code's language.
    Syntax(Highlight),
    /// A line of a diff, coloured as a whole.
    Diff(DiffLine),
}

/// The kinds of diff line GitHub colours in a ```` ```diff ```` block: its diff grammar
/// colours whole lines by their first characters, not the code in them (checked against
/// `bodyHTML` in the paperkit corpus, December 2026: `pl-mi1`, `pl-md`, `pl-mdr`, `pl-c1`
/// and `pl-c` spans, each over the whole line or the range).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffLine {
    /// `+`, `+++` or `>`: an added line or the new file's name.
    Added,
    /// `-`, `---`, `***` or `<`: a removed line or the old file's name.
    Removed,
    /// `@@ -1,3 +1,3 @@`: a hunk's range, up to its closing `@@`.
    Range,
    /// `diff --git a/x b/x`: the command that made the diff.
    Command,
    /// `# …`: a comment.
    Comment,
}

/// The coloured spans of a code block in `language` (`None`: plain, as GitHub shows a block
/// with no language or one it does not know). A diff is coloured line by line as GitHub
/// colours it ([`DiffLine`]); every other language by its syntax highlighter. Plain text is
/// left out: the view draws it in the code colour.
fn code_classes(language: Option<Language>, code: &str) -> Vec<(Range<usize>, CodeClass)> {
    match language {
        None => Vec::new(),
        Some(Language::Diff) => diff_lines(code)
            .map(|(range, line)| (range, CodeClass::Diff(line)))
            .collect(),
        Some(language) => lycoris_syntax::highlight(language, code.as_bytes())
            .into_iter()
            .filter(|span| span.class != Highlight::Text)
            .map(|span| (span.range, CodeClass::Syntax(span.class)))
            .collect(),
    }
}

/// The coloured lines of a diff and the byte range of each (without its line break); context
/// lines, `index …` and the like are left out.
fn diff_lines(code: &str) -> impl Iterator<Item = (Range<usize>, DiffLine)> + '_ {
    let mut start = 0;
    code.split('\n').filter_map(move |line| {
        let at = start;
        start += line.len() + 1;
        let line = line.strip_suffix('\r').unwrap_or(line);
        let kind = if let Some(rest) = line.strip_prefix("@@") {
            // `@@` and the range, then the closing `@@`; a bare `@@` stays plain.
            let close = rest.trim_start().find("@@").filter(|&end| end > 0)?;
            let end = 2 + (rest.len() - rest.trim_start().len()) + close + 2;
            return Some((at..at + end, DiffLine::Range));
        } else if line.starts_with('+') || line.starts_with('>') {
            DiffLine::Added
        } else if line.starts_with('-') || line.starts_with('<') || line.starts_with("*** ") {
            DiffLine::Removed
        } else if line.starts_with("diff ") {
            DiffLine::Command
        } else if line.starts_with('#') {
            DiffLine::Comment
        } else {
            return None;
        };
        Some((at..at + line.len(), kind))
    })
}

/// Flattens inline content into one styled text.
pub(crate) fn rich_text(content: &[Inline], context: &LinkContext) -> RichText {
    let mut builder = TextBuilder::new(context);
    builder.inlines(content, InlineStyle::default());
    builder.finish()
}

/// Accumulates text, style runs, links and objects while walking inline content.
struct TextBuilder<'a> {
    context: &'a LinkContext,
    text: String,
    runs: Vec<StyleRun>,
    links: Vec<LinkRun>,
    objects: Vec<InlineObject>,
    /// Whether the content being walked is inside a link, whose range covers it: an image
    /// there adds no link of its own.
    in_link: bool,
    /// Whether runs of spaces stay as typed (a commit message) instead of collapsing as
    /// HTML shows them.
    keep_spaces: bool,
}

impl<'a> TextBuilder<'a> {
    fn new(context: &'a LinkContext) -> Self {
        Self {
            context,
            text: String::new(),
            runs: Vec::new(),
            links: Vec::new(),
            objects: Vec::new(),
            in_link: false,
            keep_spaces: false,
        }
    }

    fn finish(self) -> RichText {
        RichText {
            text: self.text.into(),
            runs: self.runs,
            links: self.links.into(),
            objects: self.objects.into(),
        }
    }

    fn inlines(&mut self, content: &[Inline], style: InlineStyle) {
        for inline in content {
            self.inline(inline, style);
        }
    }

    fn inline(&mut self, inline: &Inline, style: InlineStyle) {
        let with = |change: fn(&mut InlineStyle)| {
            let mut style = style;
            change(&mut style);
            style
        };
        match inline {
            Inline::Text(text) => self.push_prose(text, style),
            Inline::Code(code) => self.push(code, with(|s| s.code = true)),
            Inline::Math { tex, display } => {
                let math = ViewMath::new(tex, *display);
                if math.image.is_some() {
                    self.object(ObjectKind::Math(math));
                } else {
                    // The source, so nothing is lost when the renderer cannot draw it.
                    let delimiter = if *display { "$$" } else { "$" };
                    let source = format!("{delimiter}{tex}{delimiter}");
                    self.push(&source, with(|s| s.code = true));
                }
            }
            Inline::Emphasis(content) => self.inlines(content, with(|s| s.emphasis = true)),
            Inline::Strong(content) => self.inlines(content, with(|s| s.strong = true)),
            Inline::Strikethrough(content) => {
                self.inlines(content, with(|s| s.strikethrough = true));
            }
            Inline::Keyboard(content) => self.inlines(content, with(|s| s.keyboard = true)),
            Inline::Inserted(content) => self.inlines(content, with(|s| s.inserted = true)),
            Inline::Marked(content) => self.inlines(content, with(|s| s.marked = true)),
            // A script holding only images (a status badge in `<sup>`) draws the images.
            Inline::Superscript(content) | Inline::Subscript(content)
                if content
                    .iter()
                    .any(|inline| matches!(inline, Inline::Image(_)))
                    && content.iter().all(|inline| match inline {
                        Inline::Image(_) => true,
                        Inline::Text(text) => text.trim().is_empty(),
                        _ => false,
                    }) =>
            {
                self.inlines(content, style);
            }
            Inline::Superscript(content) | Inline::Subscript(content) => {
                let text = plain_text(content);
                if !text.is_empty() {
                    self.object(ObjectKind::Script {
                        text: text.into(),
                        superscript: matches!(inline, Inline::Superscript(_)),
                    });
                }
            }
            Inline::Link(link) => {
                let url = link.destination.web_url();
                let link_style = link_style(style, url.is_some());
                let start = self.text.len();
                let outer = std::mem::replace(&mut self.in_link, true);
                match shortened(link, self.context) {
                    Some(Shortened { plain, code }) => {
                        self.push(&plain, link_style);
                        self.push(
                            &code,
                            InlineStyle {
                                code: true,
                                ..link_style
                            },
                        );
                    }
                    None if link.content.is_empty() => {
                        self.push(link.destination.as_str(), link_style);
                    }
                    None => self.inlines(&link.content, link_style),
                }
                self.in_link = outer;
                if !outer {
                    self.link(start, link.destination.as_str(), url);
                }
            }
            Inline::Image(image) => {
                let view = view_image(image, None);
                let url = image.destination.web_url();
                let start = self.text.len();
                let link_style = if self.in_link {
                    style
                } else {
                    link_style(style, url.is_some())
                };
                self.push(&view.alt, link_style);
                if !self.in_link {
                    self.link(start, image.destination.as_str(), url);
                }
                // Every image holds its place: one with nowhere to load it from keeps its alt
                // text, as one that fails does.
                self.objects.push(InlineObject {
                    at: start,
                    len: view.alt.len(),
                    kind: ObjectKind::Image(view),
                });
            }
            Inline::Mention(mention) => {
                let url = self.context.mention_url(mention);
                self.web_link(&mention.to_string(), &url, style);
            }
            Inline::Issue(reference) => {
                let url = self.context.issue_url(reference);
                // GitHub drops the repository from a reference to the text's own one, and
                // the name from one to a repository of the same name (a fork).
                let shown = match &reference.repository {
                    Some(repository) if reference.prefix.is_none() => {
                        if self.is_context(&repository.owner, &repository.name) {
                            format!("#{}", reference.number)
                        } else if repository.name.eq_ignore_ascii_case(&self.context.repo) {
                            format!("{}#{}", repository.owner, reference.number)
                        } else {
                            reference.to_string()
                        }
                    }
                    _ => reference.to_string(),
                };
                self.web_link(&shown, &url, style);
            }
            Inline::Commit(commit) => {
                let url = commit_url(self.context, commit);
                // A bare hash shows 7 characters; `owner/repo@hash` shows the hash as typed,
                // after `owner/repo@` (`owner@` for a fork of the same name) in the body font.
                let (prefix, sha) = match &commit.repository {
                    None => (String::new(), commit.short_sha().to_owned()),
                    Some(repository) if self.is_context(&repository.owner, &repository.name) => {
                        (String::new(), commit.sha.clone())
                    }
                    Some(repository)
                        if repository.name.eq_ignore_ascii_case(&self.context.repo) =>
                    {
                        (format!("{}@", repository.owner), commit.sha.clone())
                    }
                    Some(repository) => (format!("{repository}@"), commit.sha.clone()),
                };
                if self.in_link {
                    self.push(&prefix, style);
                    self.push(&sha, with(|s| s.code = true));
                } else {
                    let start = self.text.len();
                    self.push(&prefix, link_style(style, true));
                    self.push(&sha, link_style(with(|s| s.code = true), true));
                    self.link(start, &url, Some(&url));
                }
            }
            Inline::FootnoteReference { number, .. } => self.object(ObjectKind::Script {
                text: number.to_string().into(),
                superscript: true,
            }),
            Inline::SoftBreak | Inline::LineBreak => self.push("\n", InlineStyle::default()),
        }
    }

    fn is_context(&self, owner: &str, repo: &str) -> bool {
        owner.eq_ignore_ascii_case(&self.context.owner)
            && repo.eq_ignore_ascii_case(&self.context.repo)
    }

    /// Appends prose, collapsing runs of spaces as GitHub's HTML shows them (a removed
    /// comment between two spaces leaves two).
    fn push_prose(&mut self, text: &str, style: InlineStyle) {
        let collapses = text.contains("  ") || (text.starts_with(' ') && self.text.ends_with(' '));
        if self.keep_spaces || !collapses {
            return self.push(text, style);
        }
        let mut collapsed = String::with_capacity(text.len());
        let mut space = self.text.ends_with(' ');
        for c in text.chars() {
            if c == ' ' && space {
                continue;
            }
            space = c == ' ';
            collapsed.push(c);
        }
        self.push(&collapsed, style);
    }

    /// Appends `text` in `style`, extending the previous run when it has the same style.
    fn push(&mut self, text: &str, style: InlineStyle) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        push_visible(&mut self.text, text);
        let end = self.text.len();
        if style == InlineStyle::default() {
            return;
        }
        match self.runs.last_mut() {
            Some(last) if last.range.end == start && last.style == style => last.range.end = end,
            _ => self.runs.push(StyleRun {
                range: start..end,
                style,
            }),
        }
    }

    /// Appends an inline object's placeholder.
    fn object(&mut self, kind: ObjectKind) {
        let at = self.text.len();
        self.text.push(OBJECT_CHAR);
        self.objects.push(InlineObject {
            at,
            len: OBJECT_CHAR.len_utf8(),
            kind,
        });
    }

    /// Records a link over the text appended since `start`.
    fn link(&mut self, start: usize, target: &str, url: Option<&str>) {
        let end = self.text.len();
        if end > start {
            self.links.push(LinkRun {
                range: start..end,
                target: target.to_owned().into(),
                url: url.map(|url| url.to_owned().into()),
            });
        }
    }

    /// Appends `shown` as a link to `url`, which the caller built from a trusted template;
    /// inside another link, as that link's text.
    fn web_link(&mut self, shown: &str, url: &str, style: InlineStyle) {
        if self.in_link {
            return self.push(shown, style);
        }
        let start = self.text.len();
        self.push(shown, link_style(style, true));
        self.link(start, url, Some(url));
    }
}

/// Appends `text` to `out` as GitHub shows it: every control character other than tab,
/// newline and form feed becomes U+FFFD (a stray `\u{7}` from pasted terminal output), and
/// a form feed, which GitHub keeps and browsers draw as nothing, is dropped.
fn push_visible(out: &mut String, text: &str) {
    if !text.contains(|c: char| c.is_control() && c != '\n' && c != '\t') {
        out.push_str(text);
        return;
    }
    out.extend(text.chars().filter(|&c| c != '\u{c}').map(|c| {
        if c.is_control() && c != '\n' && c != '\t' {
            '\u{FFFD}'
        } else {
            c
        }
    }));
}

/// The plain text of inline content (a superscript's text).
fn plain_text(content: &[Inline]) -> String {
    let mut out = String::new();
    for inline in content {
        match inline {
            Inline::Text(text) | Inline::Code(text) => out.push_str(text),
            Inline::Math { tex, .. } => out.push_str(tex),
            Inline::Emphasis(inner)
            | Inline::Strong(inner)
            | Inline::Strikethrough(inner)
            | Inline::Superscript(inner)
            | Inline::Subscript(inner)
            | Inline::Keyboard(inner)
            | Inline::Inserted(inner)
            | Inline::Marked(inner) => out.push_str(&plain_text(inner)),
            Inline::Link(link) => out.push_str(&plain_text(&link.content)),
            Inline::Image(image) => out.push_str(&image.alt),
            Inline::Mention(mention) => out.push_str(&mention.to_string()),
            Inline::Issue(reference) => out.push_str(&reference.to_string()),
            Inline::Commit(commit) => out.push_str(commit.short_sha()),
            Inline::FootnoteReference { number, .. } => out.push_str(&number.to_string()),
            Inline::SoftBreak | Inline::LineBreak => out.push(' '),
        }
    }
    out
}

/// The page of a commit.
fn commit_url(context: &LinkContext, commit: &CommitReference) -> String {
    let (owner, repo) = commit
        .repository
        .as_ref()
        .map_or((context.owner.as_str(), context.repo.as_str()), |r| {
            (r.owner.as_str(), r.name.as_str())
        });
    format!(
        "https://{}/{owner}/{repo}/commit/{}",
        context.host, commit.sha
    )
}

/// How GitHub shows an autolinked URL on its own host: plain text, then text in the code
/// font.
struct Shortened {
    plain: String,
    code: String,
}

impl Shortened {
    fn plain(plain: String) -> Self {
        Self {
            plain,
            code: String::new(),
        }
    }
}

/// How GitHub shows an autolinked URL to an issue, pull request, commit or comparison on its
/// own host: `#123`, `owner/repo#123`, `fork-owner#123` (a repository of the same name),
/// `#123 (comment)`, a short commit hash, or a compared range, the last two in the code
/// font after `owner/repo@` for another repository. `None` for any other link, and for a
/// link whose text is not its URL.
fn shortened(link: &lycoris_markdown::Link, context: &LinkContext) -> Option<Shortened> {
    let url = link.destination.web_url()?;
    match link.content.as_slice() {
        [Inline::Text(text)] if text == url => {}
        _ => return None,
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?
        .strip_prefix(context.host.as_str())?
        .strip_prefix('/')?;
    let (path, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    let [owner, repo, kind, id, tail @ ..] = parts.as_slice() else {
        return None;
    };
    let same =
        owner.eq_ignore_ascii_case(&context.owner) && repo.eq_ignore_ascii_case(&context.repo);
    // `#12` here, `fork-owner#12` in a repository of the same name, else `owner/repo#12`.
    let issue_prefix = if same {
        String::new()
    } else if repo.eq_ignore_ascii_case(&context.repo) {
        (*owner).to_owned()
    } else {
        format!("{owner}/{repo}")
    };
    // Before a commit or a range of another repository: `owner/repo@`.
    let code_prefix = if same {
        String::new()
    } else {
        format!("{owner}/{repo}@")
    };
    let is_sha =
        |text: &str| (7..=40).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit());
    let short_sha = |sha: &'_ str| sha.get(..7).unwrap_or(sha).to_owned();
    match *kind {
        "issues" | "pull" | "discussions" if id.parse::<u64>().is_ok() && !id.starts_with('0') => {
            let suffix = match (tail, fragment) {
                ([], "") => "",
                ([], fragment)
                    if fragment.starts_with("issuecomment-")
                        || fragment.starts_with("discussion_r")
                        || fragment.starts_with("discussioncomment-") =>
                {
                    " (comment)"
                }
                ([], fragment) if fragment.starts_with("pullrequestreview-") => " (review)",
                // A commit of a pull request reads as the commit.
                (["commits", sha], "") if *kind == "pull" && is_sha(sha) => {
                    return Some(Shortened {
                        plain: code_prefix,
                        code: short_sha(sha),
                    });
                }
                _ => return None,
            };
            Some(Shortened::plain(format!("{issue_prefix}#{id}{suffix}")))
        }
        "commit" if tail.is_empty() && fragment.is_empty() && is_sha(id) => Some(Shortened {
            plain: code_prefix,
            code: short_sha(id),
        }),
        "compare" if fragment.is_empty() => {
            let range = std::iter::once(*id)
                .chain(tail.iter().copied())
                .collect::<Vec<_>>()
                .join("/");
            Some(Shortened {
                plain: code_prefix,
                code: range,
            })
        }
        _ => None,
    }
}

/// `style` inside a link: the link's look replaces plain text.
fn link_style(style: InlineStyle, opens: bool) -> InlineStyle {
    InlineStyle {
        kind: if opens {
            RunKind::WebLink
        } else {
            RunKind::InertLink
        },
        ..style
    }
}

fn collect_links(blocks: &[ViewBlock], out: &mut Vec<(SharedString, Option<SharedString>)>) {
    let images = |images: &[ViewImage], out: &mut Vec<(SharedString, Option<SharedString>)>| {
        out.extend(
            images
                .iter()
                .map(|image| (image.alt.clone(), image.link.clone())),
        );
    };
    for block in blocks {
        match block {
            ViewBlock::Text { text, .. } => text_links(text, out),
            ViewBlock::Table(table) => {
                for cell in table.header.iter().chain(table.rows.iter().flatten()) {
                    match cell {
                        ViewCell::Text(text) => text_links(text, out),
                        ViewCell::Images(cell_images) => images(cell_images, out),
                        ViewCell::Lines(lines) => line_links(lines, out),
                    }
                }
            }
            ViewBlock::Quote(blocks)
            | ViewBlock::Alert { blocks, .. }
            | ViewBlock::Aligned { blocks, .. }
            | ViewBlock::HeadingBlocks { blocks, .. } => collect_links(blocks, out),
            ViewBlock::Details {
                summary, blocks, ..
            } => {
                text_links(summary, out);
                collect_links(blocks, out);
            }
            ViewBlock::List { items, .. } => {
                for item in items {
                    collect_links(&item.blocks, out);
                }
            }
            ViewBlock::Footnotes(footnotes) => {
                for footnote in footnotes {
                    collect_links(&footnote.blocks, out);
                }
            }
            ViewBlock::Images(block_images) => images(block_images, out),
            ViewBlock::Lines(lines) => line_links(lines, out),
            ViewBlock::Attachment(attachment) => text_links(&attachment.text, out),
            ViewBlock::Code { .. } | ViewBlock::Math(_) | ViewBlock::Rule => {}
        }
    }
}

/// The links of [`ViewLine`]s: each image as its alt text and link, and the text's links.
fn line_links(lines: &[ViewLine], out: &mut Vec<(SharedString, Option<SharedString>)>) {
    for line in lines {
        match line {
            ViewLine::Images(images) => out.extend(
                images
                    .iter()
                    .map(|image| (image.alt.clone(), image.link.clone())),
            ),
            ViewLine::Text(text) => text_links(text, out),
        }
    }
}

fn text_links(text: &RichText, out: &mut Vec<(SharedString, Option<SharedString>)>) {
    for link in text.links.iter() {
        let shown = text.text.get(link.range.clone()).unwrap_or_default();
        out.push((shown.to_owned().into(), link.url.clone()));
    }
}

#[cfg(test)]
mod oracle;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_markers_follow_github() {
        let markers: Vec<_> = [
            Marker::Bullet(0),
            Marker::Bullet(1),
            Marker::Bullet(2),
            Marker::Number(4, 0),
            Marker::Number(4, 1),
            Marker::Number(28, 2),
        ]
        .into_iter()
        .filter_map(Marker::text)
        .collect();
        assert_eq!(markers, ["•", "◦", "▪", "4.", "iv.", "ab."]);
        assert_eq!(roman(1994), "mcmxciv");
    }

    fn context() -> LinkContext {
        LinkContext::new("github.com", "acme", "paperkit")
    }

    /// The one paragraph of `markdown`.
    fn paragraph(markdown: &str) -> RichText {
        let rendered = Rendered::new(&lycoris_markdown::parse(markdown), &context());
        match rendered.blocks() {
            [ViewBlock::Text { text, .. }] => text.clone(),
            blocks => panic!("one paragraph: {blocks:?}"),
        }
    }

    /// Each link's text and whether it is in the code font.
    fn shown_links(text: &RichText) -> Vec<(String, bool)> {
        text.links
            .iter()
            .map(|link| {
                let shown = text.text[link.range.clone()].to_owned();
                let code = text.runs.iter().any(|run| {
                    run.style.code
                        && run.range.end > link.range.start
                        && run.range.start < link.range.end
                });
                (shown, code)
            })
            .collect()
    }

    /// Autolinked URLs on GitHub's own host read as GitHub shows them (checked against
    /// `POST /markdown` on 2026-12-04).
    #[test]
    fn github_urls_shorten_as_github_shows_them() {
        let base = "https://github.com/acme/paperkit";
        let text = paragraph(&format!(
            "{base}/pull/9 {base}/issues/9#issuecomment-1 {base}/pull/9/files \
             {base}/pull/9/commits/eb1e0f751abc {base}/compare/main...fix/a \
             https://github.com/fork/paperkit/pull/1 https://github.com/rust-lang/rust/issues/1 \
             https://github.com/other/thing/compare/a...b {base}/tree/main"
        ));
        let expected = [
            ("#9", false),
            ("#9 (comment)", false),
            ("https://github.com/acme/paperkit/pull/9/files", false),
            ("eb1e0f7", true),
            ("main...fix/a", true),
            ("fork#1", false),
            ("rust-lang/rust#1", false),
            ("other/thing@a...b", true),
            ("https://github.com/acme/paperkit/tree/main", false),
        ];
        let shown = shown_links(&text);
        let expected: Vec<_> = expected
            .iter()
            .map(|(s, c)| ((*s).to_owned(), *c))
            .collect();
        assert_eq!(shown, expected);
    }

    #[test]
    fn references_to_this_repository_and_forks_drop_the_repeated_part() {
        let text = paragraph("acme/paperkit#9 fork/paperkit#1 rust-lang/rust#2 GH-3");
        let shown: Vec<_> = shown_links(&text).into_iter().map(|(s, _)| s).collect();
        assert_eq!(shown, ["#9", "fork#1", "rust-lang/rust#2", "GH-3"]);
        assert_eq!(
            text.links[3].url.as_deref(),
            Some("https://github.com/acme/paperkit/issues/3")
        );
    }

    /// A commit in another repository keeps its hash as typed after an `owner/repo@` (or,
    /// for a fork, `owner@`) prefix; a bare hash shows seven characters.
    #[test]
    fn commit_references_show_their_repository_like_github() {
        let text = paragraph(
            "abc1234f00 acme/paperkit@abc1234f fork/paperkit@abc1234f rust-lang/rust@abc1234f",
        );
        let shown: Vec<_> = shown_links(&text).into_iter().map(|(s, _)| s).collect();
        assert_eq!(
            shown,
            [
                "abc1234",
                "abc1234f",
                "fork@abc1234f",
                "rust-lang/rust@abc1234f"
            ]
        );
    }

    #[test]
    fn control_characters_show_as_replacement_characters() {
        let text = paragraph("bell \u{7} here, form\u{c}feed");
        assert_eq!(text.text.as_ref(), "bell \u{FFFD} here, formfeed");
    }

    /// An image inside a line is an object over its alt text, which stays (with its link)
    /// until the view draws the image; a linked image adds no link inside the link.
    #[test]
    fn images_inside_lines_are_objects_over_their_alt_text() {
        let text = paragraph(
            "ok ![Passed](https://example.com/p.png) and [![b](https://example.com/b.png)](https://example.com/t)",
        );
        let objects: Vec<_> = text
            .objects
            .iter()
            .map(|object| &text.text[object.at..object.at + object.len])
            .collect();
        assert_eq!(objects, ["Passed", "b"]);
        let targets: Vec<_> = text.links.iter().map(|link| link.target.as_ref()).collect();
        assert_eq!(
            targets,
            ["https://example.com/p.png", "https://example.com/t"],
            "one link per visible link, never nested"
        );
    }

    #[test]
    fn commit_messages_render_as_github_does() {
        let message = Rendered::commit_message("Fix `x`  now\n\nCloses #12", &context());
        let [ViewBlock::Text { text, .. }] = message.blocks() else {
            panic!("{message:?}");
        };
        assert_eq!(
            text.text.as_ref(),
            "Fix `x`  now\n\nCloses #12",
            "spaces and lines kept"
        );
        assert_eq!(shown_links(text), [("#12".to_owned(), false)]);
        assert!(Rendered::commit_message("  \n", &context()).is_empty());
    }

    /// The coloured spans of each code block of `rendered`.
    fn code_spans(rendered: &Rendered) -> Vec<Vec<(Range<usize>, CodeClass)>> {
        rendered
            .blocks()
            .iter()
            .filter_map(|block| match block {
                ViewBlock::Code { highlights, .. } => Some(highlights.clone()),
                _ => None,
            })
            .collect()
    }

    /// Whether the one code block of `markdown` is highlighted as code (some span in a
    /// syntax colour).
    fn highlighted(markdown: &str) -> bool {
        let rendered = Rendered::new(&lycoris_markdown::parse(markdown), &context());
        match code_spans(&rendered).as_slice() {
            [spans] => spans
                .iter()
                .any(|(_, class)| matches!(class, CodeClass::Syntax(_))),
            blocks => panic!("one code block in {markdown:?}: {blocks:?}"),
        }
    }

    /// A fence of `info` around a line every highlighter colours something in.
    fn fence(info: &str) -> String {
        format!("```{info}\nlet x = \"a\"; // b\n```\n")
    }

    // Each test below holds one class of info string; which are highlighted and which stay
    // plain was checked against GitHub's renderer (`POST /markdown`, 2026-12-05).

    #[test]
    fn short_names_are_highlighted() {
        for info in ["sh", "bash", "shell", "js", "ts", "py", "rs", "yml"] {
            assert!(highlighted(&fence(info)), "{info}");
        }
    }

    #[test]
    fn dialects_are_highlighted_as_their_language() {
        for info in ["tsx", "jsx", "jsonc", "console", "c++", "zsh"] {
            assert!(highlighted(&fence(info)), "{info}");
        }
    }

    #[test]
    fn the_first_word_names_the_language_whatever_follows() {
        for info in [
            "rust title=\"src/lib.rs\"",
            "python {.numberLines}",
            "TypeScript",
            "js,linenums",
        ] {
            assert!(highlighted(&fence(info)), "{info}");
        }
    }

    #[test]
    fn a_pre_names_its_language_in_lang() {
        assert!(highlighted("<pre lang=\"rust\">let x = \"a\";</pre>\n"));
        // GitHub drops a `class`, so `language-…` on a `<code>` names nothing.
        assert!(!highlighted(
            "<pre><code class=\"language-rust\">let x = \"a\";</code></pre>\n"
        ));
    }

    #[test]
    fn untagged_unknown_and_attribute_only_fences_stay_plain() {
        for info in [
            "",
            "text",
            "plaintext",
            "{.python}",
            "{python}",
            "shell-session",
            "mermaid",
            "suggestion",
            "klingon",
        ] {
            assert!(!highlighted(&fence(info)), "{info:?}");
        }
    }

    #[test]
    fn a_suggestion_on_a_file_is_highlighted_in_the_files_language() {
        let document = lycoris_markdown::parse(&fence("suggestion"));
        let rendered = Rendered::on_file(&document, &context(), Some(Language::Rust));
        let [spans] = code_spans(&rendered).try_into().unwrap();
        assert!(
            spans
                .iter()
                .any(|(_, class)| *class == CodeClass::Syntax(Highlight::Keyword)),
            "{spans:?}"
        );
        // Only a suggestion: other blocks keep their own language, or none.
        let document = lycoris_markdown::parse(&format!("{}\n{}", fence(""), fence("text")));
        let rendered = Rendered::on_file(&document, &context(), Some(Language::Rust));
        assert_eq!(code_spans(&rendered), [vec![], vec![]]);
    }

    #[test]
    fn diffs_are_coloured_line_by_line_as_github_colours_them() {
        let code = "diff --git a/x.rs b/x.rs\nindex 1..2 100644\n--- a/x.rs\n+++ b/x.rs\n\
                    @@ -1,3 +1,3 @@ fn main() {\n context\n-    let a = 1;\n+    let a = 2;\n\
                    @@\n# note\n> new\n< old";
        let document = lycoris_markdown::parse(&format!("```diff\n{code}\n```\n"));
        let rendered = Rendered::new(&document, &context());
        let [spans] = code_spans(&rendered).try_into().unwrap();
        let shown: Vec<(&str, CodeClass)> = spans
            .iter()
            .map(|(range, class)| (&code[range.clone()], *class))
            .collect();
        let diff = CodeClass::Diff;
        assert_eq!(
            shown,
            [
                ("diff --git a/x.rs b/x.rs", diff(DiffLine::Command)),
                ("--- a/x.rs", diff(DiffLine::Removed)),
                ("+++ b/x.rs", diff(DiffLine::Added)),
                ("@@ -1,3 +1,3 @@", diff(DiffLine::Range)),
                ("-    let a = 1;", diff(DiffLine::Removed)),
                ("+    let a = 2;", diff(DiffLine::Added)),
                ("# note", diff(DiffLine::Comment)),
                ("> new", diff(DiffLine::Added)),
                ("< old", diff(DiffLine::Removed)),
            ]
        );
        let patch = lycoris_markdown::parse("```patch\n+ added\n```\n");
        assert_eq!(
            code_spans(&Rendered::new(&patch, &context())),
            [vec![(0..7, diff(DiffLine::Added))]],
            "a patch is a diff"
        );
    }
}
