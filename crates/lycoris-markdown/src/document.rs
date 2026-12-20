//! The render tree: plain blocks and inlines with everything a view needs and nothing it
//! must not interpret.

/// The deepest a [`Document`] nests: blocks inside blocks (quotes, lists, details, HTML
/// elements) and inlines inside inlines (emphasis, links, inline HTML) together, counted from
/// the top-level blocks.
///
/// comrak and the HTML GitHub allows nest without a limit, and code that walks the tree
/// (this crate's own conversion, dropping the tree, the app's view) recurses once per level:
/// a hostile comment of `<i>` or `>` repeated thousands of times would overflow the stack of
/// whoever opens it. Below this depth, content keeps its structure; at it, deeper elements
/// are unwrapped (their tags dropped, their content kept in the element at the limit) and
/// deeper Markdown containers become their plain text. GitHub's own bodies nest a dozen
/// levels at most.
pub const MAX_DEPTH: usize = 64;

/// A parsed Markdown document: its blocks in order, then its footnotes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    /// The body, top to bottom.
    pub blocks: Vec<Block>,
    /// Footnote definitions that are referenced, numbered in the order of their first
    /// reference (the order they are listed in). Unreferenced definitions are dropped.
    pub footnotes: Vec<Footnote>,
}

/// A block-level element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// A paragraph of inline content.
    Paragraph(Vec<Inline>),
    /// A heading, `level` 1 to 6.
    Heading {
        /// 1 for `#`, up to 6 for `######`.
        level: u8,
        /// The heading text.
        content: Vec<Inline>,
    },
    /// A fenced or indented code block.
    Code(CodeBlock),
    /// A block quote (`>`).
    Quote(Vec<Block>),
    /// A GitHub alert (`> [!NOTE]` and its kin).
    Alert(Alert),
    /// A bullet, ordered or task list.
    List(List),
    /// A GFM table.
    Table(Table),
    /// A thematic break (`---`, or `<hr>`).
    Rule,
    /// Display math: a paragraph that is exactly `$$ … $$`, or a ```` ```math ```` block. The
    /// TeX source as GitHub hands it to its math renderer (see [`parse`](crate::parse)).
    Math(String),
    /// A collapsible section (`<details>` with its `<summary>`).
    Details(Details),
    /// Blocks in a `<p align>` or `<div align>` other than start-aligned: GitHub keeps the
    /// `align` attribute, which READMEs use to centre a banner image or a row of badges.
    Aligned {
        /// [`Alignment::Center`] or [`Alignment::Right`].
        alignment: Alignment,
        /// The aligned content.
        blocks: Vec<Block>,
    },
    /// A heading tag holding blocks, drawn in the heading's style. GitHub's HTML parser
    /// does not end a heading at `<details>` or a list as it ends a paragraph, so bots wrap
    /// a `<details>` in `<h6>` to show it small and muted.
    HeadingBlocks {
        /// 1 for `<h1>`, up to 6 for `<h6>`.
        level: u8,
        /// The heading's content: paragraphs for its text, and the blocks it holds.
        blocks: Vec<Block>,
    },
}

/// A `<details>` section: a summary line that shows or hides its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Details {
    /// Whether it starts expanded (the `open` attribute).
    pub open: bool,
    /// The `<summary>` text; empty when there was none (GitHub then shows "Details").
    pub summary: Vec<Inline>,
    /// The hidden content.
    pub blocks: Vec<Block>,
}

/// A code block's text and the language its info string names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeBlock {
    /// The first word of the info string (`rust` for ```` ```rust title="x" ````), or the
    /// `lang` attribute of a `<pre>`, if any. Not validated: `suggestion`, `mermaid` or an
    /// unknown language are kept as written. ```` ```math ```` is [`Block::Math`] instead.
    pub language: Option<String>,
    /// The code without its final line break.
    pub code: String,
}

/// A GitHub alert: a block quote whose first line is only `[!NOTE]` (or one of the other
/// four markers). GitHub shows the kind's own title; a quote with text after the marker
/// (`> [!NOTE] Heads up`) is an ordinary quote there, and so it is here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    /// Which of the five alerts this is.
    pub kind: AlertKind,
    /// The alert's content.
    pub blocks: Vec<Block>,
}

/// The five GitHub alert kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlertKind {
    /// `[!NOTE]`: information worth noticing.
    Note,
    /// `[!TIP]`: optional advice.
    Tip,
    /// `[!IMPORTANT]`: information needed to succeed.
    Important,
    /// `[!WARNING]`: something that needs attention now.
    Warning,
    /// `[!CAUTION]`: risks and negative outcomes.
    Caution,
}

impl AlertKind {
    /// The default title GitHub shows: "Note", "Tip", "Important", "Warning", "Caution".
    pub fn title(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Tip => "Tip",
            Self::Important => "Important",
            Self::Warning => "Warning",
            Self::Caution => "Caution",
        }
    }
}

/// A list and its items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
    /// The first number of an ordered list; `None` for a bullet list.
    pub start: Option<u64>,
    /// A tight list has no blank lines between its items; views space its items closer.
    pub tight: bool,
    /// The items, in order.
    pub items: Vec<ListItem>,
}

/// One list item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    /// The checkbox of a task list item (`- [ ]`, `- [x]`); `None` for a plain item.
    pub task: Option<TaskState>,
    /// Where the task's checkbox character sits in the parsed text: the byte offset of the
    /// character between `[` and `]`. [`toggle_task`](crate::toggle_task) flips it. `None`
    /// for a plain item.
    pub task_offset: Option<usize>,
    /// The item's content.
    pub blocks: Vec<Block>,
}

/// The state of a task list item's checkbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskState {
    /// `[ ]`.
    Open,
    /// `[x]` (or any other character in the brackets).
    Done,
}

/// A GFM table, or an HTML `<table>`. Every row has as many cells as there are columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    /// The alignment of each column, from the delimiter row (or the `align` attributes of an
    /// HTML table's first row).
    pub alignments: Vec<Alignment>,
    /// The header row. Empty for an HTML table whose first row is not all `<th>` cells.
    pub header: Vec<Cell>,
    /// The body rows.
    pub rows: Vec<Vec<Cell>>,
}

/// The inline content of one table cell.
pub type Cell = Vec<Inline>;

/// How a table column aligns its cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Alignment {
    /// No alignment given (`---`): start-aligned.
    None,
    /// `:--`.
    Left,
    /// `:-:`.
    Center,
    /// `--:`.
    Right,
}

/// A footnote definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Footnote {
    /// The label as written (`[^note]` has the label `note`).
    pub label: String,
    /// The number shown for it, starting at 1.
    pub number: u32,
    /// The footnote's content.
    pub blocks: Vec<Block>,
}

/// An inline element. Adjacent [`Inline::Text`] runs are always merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inline {
    /// Plain text. Emoji shortcodes GitHub knows (`:tada:`) are already replaced by the
    /// emoji; unknown ones and GitHub's custom image emoji (`:octocat:`) stay as written.
    Text(String),
    /// A code span.
    Code(String),
    /// `*emphasis*`.
    Emphasis(Vec<Inline>),
    /// `**strong**`.
    Strong(Vec<Inline>),
    /// `~~strikethrough~~` (or `<del>`, `<s>`, `<strike>`).
    Strikethrough(Vec<Inline>),
    /// `<sup>`.
    Superscript(Vec<Inline>),
    /// `<sub>`.
    Subscript(Vec<Inline>),
    /// `<kbd>`: a key to press.
    Keyboard(Vec<Inline>),
    /// `<ins>`: inserted text, underlined.
    Inserted(Vec<Inline>),
    /// `<mark>`: highlighted text.
    Marked(Vec<Inline>),
    /// A link, including autolinked URLs and `www.` addresses.
    Link(Link),
    /// An image, kept as its alt text and source; nothing is fetched.
    Image(Image),
    /// An `@user` or `@org/team` mention.
    Mention(Mention),
    /// A `#123` or `owner/repo#123` issue or pull request reference.
    Issue(IssueReference),
    /// A commit named by its hash in text (`a1b2c3d`, `owner/repo@a1b2c3d`).
    Commit(CommitReference),
    /// A reference to a footnote (`[^label]`).
    FootnoteReference {
        /// The footnote's label.
        label: String,
        /// The footnote's number, matching [`Footnote::number`].
        number: u32,
    },
    /// Inline math (`$…$`, `` $`…`$ ``, or `$$…$$` inside a line), kept as its TeX source.
    Math {
        /// The TeX source between the delimiters.
        tex: String,
        /// `$$…$$` within a line: TeX's display style, still drawn inline.
        display: bool,
    },
    /// A line break in the source that is not a hard break. GitHub comments show it as a
    /// line break, rendered files as a space; the view decides.
    SoftBreak,
    /// A hard line break (two trailing spaces or a backslash).
    LineBreak,
}

/// A link's destination and content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Where the link points.
    pub destination: Destination,
    /// The link title (`[a](url "title")`), if any.
    pub title: Option<String>,
    /// The link text.
    pub content: Vec<Inline>,
}

/// An image: Markdown `![alt](src)` or an HTML `<img>` (also the `<img>` inside a
/// `<picture>`). Nothing here fetches it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// The image's source.
    pub destination: Destination,
    /// The alt text, flattened to plain text.
    pub alt: String,
    /// The `width` attribute of an HTML image in CSS pixels, which GitHub honours.
    pub width: Option<u32>,
    /// The `height` attribute of an HTML image in CSS pixels.
    pub height: Option<u32>,
    /// A `width` attribute written as a percentage (`width="50%"`), from 1 to 100: the image
    /// is that share of the column wide (a browser caps it at the column, as GitHub's
    /// `max-width: 100%` does). [`Self::width`] is then `None`.
    pub width_percent: Option<u8>,
    /// The sources a surrounding `<picture>` gives for each colour scheme
    /// (`<source media="(prefers-color-scheme: dark)" srcset="…">`), which a browser picks
    /// over [`Self::destination`] when the reader's theme matches: badges and bot icons
    /// drawn for dark and light backgrounds.
    pub themed: ThemedSources,
}

/// The images a `<picture>` offers per colour scheme; the `<img>` inside is the fallback.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThemedSources {
    /// The source for a dark theme (`prefers-color-scheme: dark`).
    pub dark: Option<Destination>,
    /// The source for a light theme (`prefers-color-scheme: light`).
    pub light: Option<Destination>,
}

/// A link or image destination, classified by whether it may open in a browser.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Destination {
    /// An absolute `http` or `https` URL: the only kind a view may open.
    Web(String),
    /// Anything else (relative paths, fragments, `mailto:`, other schemes), kept so a view
    /// can show it but never opened.
    Other(String),
}

impl Destination {
    /// Classifies a destination as written in the Markdown source.
    pub fn new(url: impl Into<String>) -> Self {
        let url = url.into();
        if is_web_url(&url) {
            Self::Web(url)
        } else {
            Self::Other(url)
        }
    }

    /// Whether GitHub's sanitizer keeps a link to `url`: `http`, `https` and `mailto` URLs,
    /// and URLs without a protocol (relative paths, `#anchors`). Like the sanitizer, it takes
    /// whatever comes before a `:` that has no `/` or `#` before it as the protocol, so a
    /// link to `file:`, `javascript:` or `` `path:line` `` shows only its text.
    pub fn is_kept(url: &str) -> bool {
        match url.trim_start().split_once(':') {
            Some((protocol, _)) if !protocol.contains(['/', '#']) => ["http", "https", "mailto"]
                .iter()
                .any(|kept| protocol.eq_ignore_ascii_case(kept)),
            _ => true,
        }
    }

    /// The URL to open in a browser, for [`Destination::Web`] only.
    pub fn web_url(&self) -> Option<&str> {
        match self {
            Self::Web(url) => Some(url),
            Self::Other(_) => None,
        }
    }

    /// The destination as written, for showing on hover.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Web(url) | Self::Other(url) => url,
        }
    }
}

/// Whether `url` is an absolute `http` or `https` URL with a host: the scheme (in any case)
/// followed by `//` and at least one character, with no whitespace or control characters.
fn is_web_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    let web_scheme = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
    web_scheme
        && rest.len() > 2
        && rest.starts_with("//")
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// An `@` mention.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Mention {
    /// `@login`: a user or an organization.
    User(String),
    /// `@org/team`.
    Team {
        /// The organization's login.
        org: String,
        /// The team's slug.
        team: String,
    },
}

/// A commit named by its hash.
///
/// GitHub links a hash only when the commit exists. [`parse`](crate::parse) keeps the hashes
/// that [look like one](Self::looks_like_hash); [`parse_unverified`](crate::parse_unverified)
/// keeps every 7 to 40 digit hexadecimal word for a caller that can look the commits up
/// ([`Document::retain_commits`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CommitReference {
    /// `owner/repo` for `owner/repo@sha`; `None` for the repository the text belongs to.
    pub repository: Option<RepositoryName>,
    /// The hash as written, lowercase, 7 to 40 characters.
    pub sha: String,
}

/// A reference to an issue or pull request by number.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IssueReference {
    /// `owner/repo` for a cross-repository reference; `None` for `#123`, which means the
    /// repository the text belongs to.
    pub repository: Option<RepositoryName>,
    /// The issue or pull request number.
    pub number: u64,
    /// `GH-` or `gh-` as written for a reference in that form (`GH-123`, always to the
    /// repository the text belongs to); `None` for `#123` and `owner/repo#123`.
    pub prefix: Option<String>,
}

/// A repository named as `owner/name`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RepositoryName {
    /// The owner's login.
    pub owner: String,
    /// The repository's name.
    pub name: String,
}

impl std::fmt::Display for Mention {
    /// `@login` or `@org/team`, as written.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User(login) => write!(f, "@{login}"),
            Self::Team { org, team } => write!(f, "@{org}/{team}"),
        }
    }
}

impl std::fmt::Display for IssueReference {
    /// `#123`, `owner/repo#123` or `GH-123`, as written.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.repository, &self.prefix) {
            (_, Some(prefix)) => write!(f, "{prefix}{}", self.number),
            (None, None) => write!(f, "#{}", self.number),
            (Some(repository), None) => write!(f, "{repository}#{}", self.number),
        }
    }
}

impl std::fmt::Display for RepositoryName {
    /// `owner/name`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

impl CommitReference {
    /// The hash as GitHub shows a commit link: its first seven characters.
    pub fn short_sha(&self) -> &str {
        self.sha.get(..7).unwrap_or(&self.sha)
    }

    /// Whether the hash is worth linking when nothing can say whether the commit exists:
    /// it mixes letters and digits.
    ///
    /// GitHub links a 7 to 40 digit hexadecimal word only when it names an existing commit,
    /// whatever its shape, and documents nothing narrower ("Autolinked references and
    /// URLs", docs.github.com). Without a clone to ask, this is the rule that agrees with
    /// GitHub most often: almost every real abbreviated hash has both letters and digits
    /// (a 7-digit hash is all digits with probability (10/16)^7 ≈ 4%, all letters with
    /// (6/16)^7 ≈ 0.1%), while the hexadecimal words of prose are numbers (`1234567`,
    /// dates, counts) or English words (`deadbeef`, `defaced`), which this leaves as text.
    /// Measured over 59,000 bodies of a busy repository, it disagrees with GitHub in 738
    /// (1.3%): mixed hashes that name no commit there, and digit-only hashes of real
    /// commits. A local clone settles part of the second kind (644 remain); no offline rule
    /// can tell either apart.
    pub fn looks_like_hash(&self) -> bool {
        let bytes = self.sha.as_bytes();
        bytes.iter().any(u8::is_ascii_digit) && bytes.iter().any(u8::is_ascii_alphabetic)
    }
}

impl std::fmt::Display for CommitReference {
    /// `sha` or `owner/repo@sha`, as written.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.repository {
            Some(repository) => write!(f, "{repository}@{}", self.sha),
            None => f.write_str(&self.sha),
        }
    }
}

impl Document {
    /// Every commit reference in the document (footnotes included), in document order.
    pub fn commits(&self) -> Vec<&CommitReference> {
        let mut out = Vec::new();
        for block in self
            .blocks
            .iter()
            .chain(self.footnotes.iter().flat_map(|f| &f.blocks))
        {
            block_commits(block, &mut out);
        }
        out
    }

    /// Keeps the commit references `keep` accepts and turns every other one back into the
    /// text it was written as (`sha`, `owner/repo@sha`), merged with the text around it, as
    /// GitHub shows a hash that names no commit.
    pub fn retain_commits(&mut self, mut keep: impl FnMut(&CommitReference) -> bool) {
        let footnotes = self.footnotes.iter_mut().flat_map(|f| &mut f.blocks);
        for block in self.blocks.iter_mut().chain(footnotes) {
            retain_in_block(block, &mut keep);
        }
    }
}

/// The inline lists directly inside `block` and the blocks nested in it.
fn block_parts(block: &Block) -> (Vec<&Vec<Inline>>, Vec<&Block>) {
    match block {
        Block::Paragraph(content) | Block::Heading { content, .. } => (vec![content], vec![]),
        Block::Quote(blocks)
        | Block::Alert(Alert { blocks, .. })
        | Block::Aligned { blocks, .. }
        | Block::HeadingBlocks { blocks, .. } => (vec![], blocks.iter().collect()),
        Block::List(list) => (vec![], list.items.iter().flat_map(|i| &i.blocks).collect()),
        Block::Table(table) => (
            table
                .header
                .iter()
                .chain(table.rows.iter().flatten())
                .collect(),
            vec![],
        ),
        Block::Details(details) => (vec![&details.summary], details.blocks.iter().collect()),
        Block::Code(_) | Block::Rule | Block::Math(_) => (vec![], vec![]),
    }
}

fn block_commits<'d>(block: &'d Block, out: &mut Vec<&'d CommitReference>) {
    let (inlines, blocks) = block_parts(block);
    for content in inlines {
        inline_commits(content, out);
    }
    for block in blocks {
        block_commits(block, out);
    }
}

fn inline_commits<'d>(content: &'d [Inline], out: &mut Vec<&'d CommitReference>) {
    for inline in content {
        match inline {
            Inline::Commit(commit) => out.push(commit),
            Inline::Link(link) => inline_commits(&link.content, out),
            Inline::Emphasis(inner)
            | Inline::Strong(inner)
            | Inline::Strikethrough(inner)
            | Inline::Superscript(inner)
            | Inline::Subscript(inner)
            | Inline::Keyboard(inner)
            | Inline::Inserted(inner)
            | Inline::Marked(inner) => inline_commits(inner, out),
            _ => {}
        }
    }
}

fn retain_in_block(block: &mut Block, keep: &mut dyn FnMut(&CommitReference) -> bool) {
    match block {
        Block::Paragraph(content) | Block::Heading { content, .. } => retain(content, keep),
        Block::Quote(blocks)
        | Block::Alert(Alert { blocks, .. })
        | Block::Aligned { blocks, .. }
        | Block::HeadingBlocks { blocks, .. } => {
            for block in blocks {
                retain_in_block(block, keep);
            }
        }
        Block::List(list) => {
            for block in list.items.iter_mut().flat_map(|item| &mut item.blocks) {
                retain_in_block(block, keep);
            }
        }
        Block::Table(table) => {
            for cell in table
                .header
                .iter_mut()
                .chain(table.rows.iter_mut().flatten())
            {
                retain(cell, keep);
            }
        }
        Block::Details(details) => {
            retain(&mut details.summary, keep);
            for block in &mut details.blocks {
                retain_in_block(block, keep);
            }
        }
        Block::Code(_) | Block::Rule | Block::Math(_) => {}
    }
}

/// [`Document::retain_commits`] over one inline list, keeping adjacent text merged.
pub(crate) fn retain(content: &mut Vec<Inline>, keep: &mut dyn FnMut(&CommitReference) -> bool) {
    let mut out: Vec<Inline> = Vec::with_capacity(content.len());
    for mut inline in content.drain(..) {
        match &mut inline {
            Inline::Commit(commit) if !keep(commit) => {
                crate::references::push_text(&mut out, &commit.to_string());
                continue;
            }
            Inline::Text(text) => {
                crate::references::push_text(&mut out, text);
                continue;
            }
            Inline::Link(link) => retain(&mut link.content, keep),
            Inline::Emphasis(inner)
            | Inline::Strong(inner)
            | Inline::Strikethrough(inner)
            | Inline::Superscript(inner)
            | Inline::Subscript(inner)
            | Inline::Keyboard(inner)
            | Inline::Inserted(inner)
            | Inline::Marked(inner) => retain(inner, keep),
            _ => {}
        }
        out.push(inline);
    }
    *content = out;
}
