//! Drawing a [`Rendered`] document with the theme's tokens.

// `#heading` anchors and links into the clone.
mod anchors;
mod media;
mod media_layout;
mod objects;
mod scroll_x;

/// The animation player, for the media view of a diff (`diff_pane::media`).
pub(crate) use media::animated::image as animated_image;
// An evicted image's stream stops playing (`images::forget`).
pub(in crate::markdown) use media::stream::forget as forget_stream;
/// The player of an animation too long to keep decoded, for the media view of a diff too.
pub(crate) use media::stream::image as stream_image;
#[cfg(test)]
pub(crate) use media::stream::{
    playing as stream_playing,
    tests::{counting_gif as test_counting_gif, stream as test_stream},
};

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Bounds, Div, Element, ElementId, FontFeatures, FontStyle,
    FontWeight, GlobalElementId, HighlightStyle, Hsla, InspectorElementId, InteractiveElement as _,
    InteractiveText, IntoElement, LayoutId, ParentElement as _, Pixels, RenderOnce, SharedString,
    Size, StatefulInteractiveElement as _, StrikethroughStyle, Styled as _, StyledText, TextRun,
    TextStyle, TransformationMatrix, UnderlineStyle, Window, canvas, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_markdown::{AlertKind, Alignment, TaskState};
use lycoris_theme::{ActiveTheme as _, Appearance, Colors, TypeStyle, Typography, metrics};
use lycoris_ui::{
    CheckState, Checkbox, Icon, StyledExt as _, Tooltip, syntax_color, syntax_weight,
};

use super::images::{self, ImageState, Picture};
use super::model::{
    CodeClass, DiffLine, InlineStyle, LinkRun, Located, Marker, ObjectKind, Rendered, RichText,
    RunKind, TextRole, ViewAttachment, ViewBlock, ViewCell, ViewFootnote, ViewImage, ViewItem,
    ViewLine, ViewMath, ViewTable,
};
use super::sources::AttachmentMedia;
use anchors::{Anchors, HeadingBounds, LinkAction};
use media::{CardKind, Fetch, MediaStyle};

/// What can be drawn now for each image of `rendered`, by the source written in the text
/// ([`ViewImage::key`]), and where to fetch the rest once they are on screen. In a `dark`
/// theme an image in a `<picture>` loads its dark source, else its light one, else its own
/// (`Rendered::locate`: a web URL is downloaded, a path in a clone's Markdown file is read
/// from the clone). An image with nowhere to load it from has failed; an attachment whose
/// stable address fails is tried at the signed URL GitHub's HTML gave it
/// (`ImageSources::signed_url`).
fn image_states(rendered: &Rendered, dark: bool, cx: &mut App) -> HashMap<SharedString, Shown> {
    let mut found = Vec::new();
    collect_images(rendered, rendered.blocks(), &mut found);
    let host = rendered.host().clone();
    let repository = rendered.repository().cloned();
    let look_up = |url: String, cx: &mut App| match images::known(&url, cx) {
        Some(state) => Shown {
            drawn: matches!(state, ImageState::Ready(_)).then(|| url.clone()),
            state,
            fetch: None,
            reserved: None,
        },
        None => Shown {
            state: ImageState::Loading,
            reserved: images::reserved(&url, cx),
            fetch: Some(Fetch::Download {
                url,
                host: host.clone(),
                repository: repository.clone(),
            }),
            drawn: None,
        },
    };
    let read = |key: String, path: String, files, cx: &mut App| match images::provided(&key, cx) {
        Some(state) => Shown {
            drawn: matches!(state, ImageState::Ready(_)).then(|| key.clone()),
            state,
            fetch: None,
            reserved: None,
        },
        None => Shown {
            state: ImageState::Loading,
            reserved: images::reserved(&key, cx),
            fetch: Some(Fetch::File { key, path, files }),
            drawn: None,
        },
    };
    found
        .into_iter()
        .map(|image| {
            let located = image
                .written_for(dark)
                .find_map(|written| rendered.locate(written));
            let mut shown = match located {
                Some(Located::Download(url)) => look_up(url, cx),
                Some(Located::File { key, path, files }) => read(key, path, files, cx),
                None => Shown::failed(),
            };
            if matches!(shown.state, ImageState::Failed)
                && let Some(signed) = rendered.signed_url(&image.source)
            {
                shown = look_up(signed, cx);
            }
            (image.key().clone(), shown)
        })
        .collect()
}

/// What can be drawn for one image now, and what painting it on screen does.
#[derive(Clone, Debug)]
struct Shown {
    state: ImageState,
    /// The download to start once it is on screen (none when it was already asked for).
    fetch: Option<Fetch>,
    /// The URL to count as drawn ([`images::touch`]) when it is painted on screen loaded.
    drawn: Option<String>,
    /// The size it had before it was evicted, for its box to keep while it loads again.
    reserved: Option<Size<Pixels>>,
}

impl Shown {
    fn failed() -> Shown {
        Shown {
            state: ImageState::Failed,
            fetch: None,
            drawn: None,
            reserved: None,
        }
    }
}

/// Every image of `blocks`, inside lines too, and the attachments GitHub's HTML shows as
/// images.
pub(super) fn collect_images(rendered: &Rendered, blocks: &[ViewBlock], out: &mut Vec<ViewImage>) {
    for block in blocks {
        match block {
            ViewBlock::Images(block_images) => out.extend(block_images.iter().cloned()),
            ViewBlock::Lines(lines) => line_images(lines, out),
            ViewBlock::Attachment(attachment) => {
                if let Some(image) = attachment_image(rendered, attachment) {
                    out.push(image);
                }
            }
            ViewBlock::Text { text, .. } => inline_images(text, out),
            ViewBlock::Table(table) => {
                for cell in table.header.iter().chain(table.rows.iter().flatten()) {
                    match cell {
                        ViewCell::Images(cell_images) => out.extend(cell_images.iter().cloned()),
                        ViewCell::Text(text) => inline_images(text, out),
                        ViewCell::Lines(lines) => line_images(lines, out),
                    }
                }
            }
            ViewBlock::Details {
                summary, blocks, ..
            } => {
                inline_images(summary, out);
                collect_images(rendered, blocks, out);
            }
            ViewBlock::Quote(blocks)
            | ViewBlock::Alert { blocks, .. }
            | ViewBlock::Aligned { blocks, .. }
            | ViewBlock::HeadingBlocks { blocks, .. } => collect_images(rendered, blocks, out),
            ViewBlock::List { items, .. } => {
                for item in items {
                    collect_images(rendered, &item.blocks, out);
                }
            }
            ViewBlock::Footnotes(footnotes) => {
                for footnote in footnotes {
                    collect_images(rendered, &footnote.blocks, out);
                }
            }
            ViewBlock::Code { .. } | ViewBlock::Math(_) | ViewBlock::Rule => {}
        }
    }
}

/// The images of [`ViewLine`]s: each row's, and those inside the text.
fn line_images(lines: &[ViewLine], out: &mut Vec<ViewImage>) {
    for line in lines {
        match line {
            ViewLine::Images(images) => out.extend(images.iter().cloned()),
            ViewLine::Text(text) => inline_images(text, out),
        }
    }
}

/// An attachment linked alone in its paragraph that GitHub's HTML shows as an image, as
/// that image (alt text: the link's text, else "Image").
fn attachment_image(rendered: &Rendered, attachment: &ViewAttachment) -> Option<ViewImage> {
    (rendered.attachment(&attachment.url) == Some(AttachmentMedia::Image)).then(|| ViewImage {
        alt: attachment.label.clone().unwrap_or_else(|| "Image".into()),
        source: attachment.url.clone(),
        url: Some(attachment.url.clone()),
        link: Some(attachment.url.clone()),
        width: None,
        height: None,
        width_percent: None,
        dark: None,
        light: None,
    })
}

/// The images inside the lines of `text`.
fn inline_images(text: &RichText, out: &mut Vec<ViewImage>) {
    out.extend(text.objects.iter().filter_map(|object| match &object.kind {
        ObjectKind::Image(image) => Some(image.clone()),
        ObjectKind::Math(_) | ObjectKind::Script { .. } => None,
    }));
}

/// Draws a [`Rendered`] Markdown document as a column of blocks that fills its width.
///
/// Stateless apart from what GPUI keeps per element (open `<details>`, sideways scroll
/// positions): build it from the stored [`Rendered`] in every `render`. It does not scroll
/// vertically; the host provides the scrolling column. Element ids inside are scoped by
/// `id`, so two views on one screen need different ids.
#[derive(IntoElement)]
pub struct MarkdownView {
    id: ElementId,
    rendered: Rendered,
    ligatures: bool,
    on_toggle_task: Option<TaskToggle>,
    /// Find: the matches to mark in the document's texts.
    marks: Option<Rc<super::find::FindMarks>>,
    /// The host's scrolling column, which `#heading` links scroll (`anchors`).
    scroll: Option<gpui::ScrollHandle>,
}

/// What a click on a task checkbox runs, with the checkbox's offset in the source text.
type TaskToggle = Rc<dyn Fn(usize, &mut Window, &mut App)>;

impl MarkdownView {
    /// A view of `rendered`, its elements scoped by `id`. Code draws without ligatures until
    /// [`Self::ligatures`] says otherwise.
    pub fn new(id: impl Into<ElementId>, rendered: Rendered) -> Self {
        Self {
            id: id.into(),
            rendered,
            ligatures: false,
            on_toggle_task: None,
            marks: None,
            scroll: None,
        }
    }

    /// Marks the matches of a search in the document's texts (`markdown::find`).
    #[must_use]
    pub(crate) fn marks(mut self, marks: Option<Rc<super::find::FindMarks>>) -> Self {
        self.marks = marks;
        self
    }

    /// Makes task checkboxes clickable: a click runs `handler` with the byte offset of the
    /// checkbox's character in the source text, which `lycoris_markdown::toggle_task` flips.
    /// Without a handler the checkboxes are read-only.
    #[must_use]
    pub fn on_toggle_task(
        mut self,
        handler: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle_task = Some(Rc::new(handler));
        self
    }

    /// Lets `#heading` links scroll `scroll`, the host's column that holds this view, to the
    /// heading they name, as on github.com (`anchors`). Without it they only show their target.
    #[must_use]
    pub fn scroll_anchors(mut self, scroll: gpui::ScrollHandle) -> Self {
        self.scroll = Some(scroll);
        self
    }

    /// Whether code blocks and inline code draw the code font's ligatures: the host passes
    /// the `appearance.ligatures` setting, so code reads character for character by default.
    #[must_use]
    pub fn ligatures(mut self, ligatures: bool) -> Self {
        self.ligatures = ligatures;
        self
    }
}

impl std::fmt::Debug for MarkdownView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MarkdownView")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for MarkdownView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let dark = cx.theme().appearance == Appearance::Dark;
        let states = image_states(&self.rendered, dark, cx);
        let images = states
            .iter()
            .filter_map(|(url, shown)| match &shown.state {
                ImageState::Ready(picture) => Some((url.clone(), picture.clone())),
                ImageState::Loading | ImageState::Failed => None,
            })
            .collect();
        // Where the headings were drawn, kept across frames for the anchors to scroll to.
        let anchors = self.scroll.clone().map(|scroll| {
            let headings = window
                .use_keyed_state((self.id.clone(), "anchors"), cx, |_, _| {
                    HeadingBounds::default()
                })
                .read(cx)
                .clone();
            Rc::new(Anchors::new(scroll, headings))
        });
        let selector = format!("{}-document", self.id);
        let theme = cx.theme();
        crate::conversation::note_fonts(&theme.typography);
        let draw = Draw {
            anchors,
            colors: theme.colors,
            typography: theme.typography.clone(),
            underline_links: cx
                .try_global::<crate::settings::UnderlineLinks>()
                .is_some_and(|underline| underline.0),
            code_features: Typography::code_features(self.ligatures),
            images: Rc::new(images),
            states: Rc::new(states),
            rendered: self.rendered.clone(),
            on_toggle_task: self.on_toggle_task,
            marks: self.marks,
            selector: self.id.to_string().into(),
            next_state: Cell::new(0),
            next_text: Cell::new(0),
        };
        let content = draw.blocks(self.rendered.blocks(), true, window, cx);
        div()
            .id(self.id)
            .debug_selector(move || selector)
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .font_family(draw.typography.ui_family.clone())
            .type_style(draw.typography.md())
            .text_color(draw.colors.text_primary)
            .child(content)
    }
}

/// The theme values every block needs.
struct Draw {
    colors: Colors,
    typography: Typography,
    /// Whether web links are underlined as well as coloured (the "Underline links" setting).
    underline_links: bool,
    /// The code font's features, with or without ligatures.
    code_features: FontFeatures,
    /// The document's images that have loaded, by URL; shared with the text elements that
    /// draw images inside their lines.
    images: Rc<HashMap<SharedString, Picture>>,
    /// What can be drawn for each of the document's images, and where to fetch it, by URL.
    states: Rc<HashMap<SharedString, Shown>>,
    /// The document, for what GitHub's HTML made of its attachments.
    rendered: Rendered,
    on_toggle_task: Option<TaskToggle>,
    /// Find: the matches to mark in the document's texts.
    marks: Option<Rc<super::find::FindMarks>>,
    /// The headings' anchors, when the host lets `#heading` links scroll it.
    anchors: Option<Rc<Anchors>>,
    /// The view's id, which prefixes the debug selectors of its task checkboxes
    /// (`<id>-task-<offset>`) so tests can click one, and the keys of per-element state.
    selector: SharedString,
    /// The next number for per-element state (open details, scroll positions), counted in
    /// document order so each element finds its state again on the next frame.
    next_state: Cell<usize>,
    /// The next number for a text element's key in the cross-frame store of shaped lines
    /// (`conversation::keep_shaped`), counted in document order like `next_state`.
    next_text: Cell<usize>,
}

impl Draw {
    /// A key for state that belongs to the next stateful element in document order.
    fn state_key(&self, kind: &'static str) -> ElementId {
        let number = self.next_state.get();
        self.next_state.set(number + 1);
        ElementId::from(SharedString::from(format!(
            "{}-{kind}-{number}",
            self.selector
        )))
    }

    /// The key the next text element in document order keeps its shaped lines under
    /// (`conversation::keep_shaped`): the view's id and the element's number, so a text
    /// laid out again (a new width, an edit) replaces its old lines, and lines measured off
    /// screen are not shaped again when the text scrolls into view.
    fn text_key(&self) -> (SharedString, usize) {
        let number = self.next_text.get();
        self.next_text.set(number + 1);
        (self.selector.clone(), number)
    }

    /// A column of blocks: 12 px between blocks, 4 px between the paragraphs of a tight
    /// list item (which are its lines). Headings after the first block get more room above,
    /// as on GitHub.
    fn blocks(
        &self,
        blocks: &[ViewBlock],
        loose: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let children: Vec<AnyElement> = blocks
            .iter()
            .enumerate()
            .map(|(index, block)| {
                let room_above = match block {
                    ViewBlock::Text {
                        role: TextRole::Heading(level),
                        ..
                    }
                    | ViewBlock::HeadingBlocks { level, .. }
                        if index > 0 =>
                    {
                        Some(*level)
                    }
                    _ => None,
                };
                div()
                    .id(index)
                    .min_w_0()
                    .map(|cell| match room_above {
                        Some(..=2) => cell.pt_4(),
                        Some(_) => cell.pt_2(),
                        None => cell,
                    })
                    .child(self.block(block, window, cx))
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .map(|column| {
                if loose {
                    column.gap_3()
                } else {
                    column.gap_1()
                }
            })
            .children(children)
            .into_any_element()
    }

    fn block(&self, block: &ViewBlock, window: &mut Window, cx: &mut App) -> AnyElement {
        match block {
            ViewBlock::Text { role, text } => self.text_block(*role, text),
            ViewBlock::Code {
                code,
                highlights,
                label,
            } => self.code(code, highlights, label.as_ref(), window, cx),
            ViewBlock::Math(math) => self.display_math(math, window, cx),
            ViewBlock::Quote(blocks) => div()
                .pl_3()
                .border_l_2()
                .border_color(self.colors.border_default)
                .text_color(self.colors.text_secondary)
                .child(self.blocks(blocks, true, window, cx))
                .into_any_element(),
            ViewBlock::Alert {
                kind,
                title,
                blocks,
            } => div()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2()
                .rounded(metrics::RADIUS_LG)
                .border_1()
                .border_color(self.colors.border_default)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .type_style(self.typography.md_medium())
                        .child(
                            Icon::new(alert_icon(*kind))
                                .size(metrics::ICON_SM)
                                .color(alert_color(*kind, &self.colors)),
                        )
                        .child(title.clone()),
                )
                .child(self.blocks(blocks, true, window, cx))
                .into_any_element(),
            ViewBlock::List { tight, items } => {
                let items: Vec<AnyElement> = items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| self.item(index, item, !tight, window, cx))
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .map(|list| if *tight { list.gap_1() } else { list.gap_3() })
                    .children(items)
                    .into_any_element()
            }
            ViewBlock::Table(table) => self.table(table, window, cx),
            ViewBlock::Rule => self.rule(),
            ViewBlock::Footnotes(footnotes) => self.footnotes(footnotes, window, cx),
            ViewBlock::Images(images) => self.images(images, Alignment::None),
            ViewBlock::Lines(lines) => self.lines(lines, Alignment::None),
            ViewBlock::Attachment(attachment) => self.attachment(attachment),
            ViewBlock::Details {
                open,
                summary,
                blocks,
            } => self.details(*open, summary, blocks, window, cx),
            ViewBlock::Aligned { alignment, blocks } => {
                let children: Vec<AnyElement> = blocks
                    .iter()
                    .map(|block| match block {
                        ViewBlock::Images(images) => self.images(images, *alignment),
                        ViewBlock::Lines(lines) => self.lines(lines, *alignment),
                        block => self.block(block, window, cx),
                    })
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .min_w_0()
                    .map(|column| match alignment {
                        Alignment::Center => column.text_center(),
                        Alignment::Right => column.text_right(),
                        Alignment::None | Alignment::Left => column,
                    })
                    .children(children)
                    .into_any_element()
            }
            ViewBlock::HeadingBlocks { level, blocks } => self
                .heading_box(*level)
                .child(self.blocks(blocks, true, window, cx))
                .into_any_element(),
        }
    }

    /// A code block in the code font on `bg.inset`, scrolling sideways when a line is wider
    /// than the column. A diagram language GitHub draws as a picture gets a small label.
    fn code(
        &self,
        code: &SharedString,
        highlights: &[(std::ops::Range<usize>, CodeClass)],
        label: Option<&SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let highlights = highlights
            .iter()
            .map(|(range, class)| (range.clone(), self.code_style(*class)));
        let styled = StyledText::new(code.clone()).with_highlights(highlights);
        crate::conversation::keep_shaped(self.text_key(), styled.layout(), code.len());
        let text = div().p_3().whitespace_nowrap().child(styled);
        let key = self.state_key("code");
        div()
            .rounded(metrics::RADIUS_MD)
            .border_1()
            .border_color(self.colors.border_subtle)
            .bg(self.colors.bg_inset)
            .min_w_0()
            .when_some(label, |block, label| {
                block.child(
                    div()
                        .px_3()
                        .pt_2()
                        .type_style(self.typography.xs())
                        .font_family(self.typography.ui_family.clone())
                        .text_color(self.colors.text_tertiary)
                        .child(label.clone()),
                )
            })
            .font_family(self.typography.code_family.clone())
            .font_features(self.code_features.clone())
            .type_style(self.typography.code_md())
            .text_color(self.colors.syn_text)
            .child(scroll_x::scroller(key, text, &self.colors, window, cx))
            .into_any_element()
    }

    /// The colours of a span of code: a syntax class in its `syn.*` colour, a diff line as
    /// GitHub draws it (an added or removed line in the diff colours on their tint, the
    /// colour-blind palette when that setting is on).
    fn code_style(&self, class: CodeClass) -> HighlightStyle {
        let colors = &self.colors;
        let (color, background, weight) = match class {
            CodeClass::Syntax(class) => (syntax_color(class, colors), None, syntax_weight(class)),
            CodeClass::Diff(line) => {
                let (color, background) = match line {
                    DiffLine::Added => (colors.diff_marker_add, Some(colors.diff_add_bg)),
                    DiffLine::Removed => (colors.diff_marker_del, Some(colors.diff_del_bg)),
                    DiffLine::Range => (colors.diff_hunk_text, None),
                    DiffLine::Command => (colors.syn_constant, None),
                    DiffLine::Comment => (colors.syn_comment, None),
                };
                (color, background, FontWeight::NORMAL)
            }
        };
        HighlightStyle {
            color: Some(color),
            background_color: background,
            font_weight: Some(weight),
            ..HighlightStyle::default()
        }
    }

    /// Display math, centred and scrolling sideways when wider than the column; its source
    /// as a code block when the renderer could not draw it.
    fn display_math(&self, math: &ViewMath, window: &mut Window, cx: &mut App) -> AnyElement {
        let Some(image) = math.image.clone() else {
            return self.code(&math.tex, &[], None, window, cx);
        };
        let em = objects::math_em(self.typography.md().size, &image, objects::DISPLAY_MATH_MAX);
        let width = em * image.width;
        let height = em * (image.height + image.depth);
        let key = math.key.clone();
        let color = self.colors.text_primary;
        let drawing = canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, (), window, cx| {
                let _ = window.paint_svg(
                    bounds,
                    key,
                    Some(image.svg.as_bytes()),
                    TransformationMatrix::unit(),
                    color,
                    cx,
                );
            },
        )
        .flex_none()
        .w(width)
        .h(height);
        let row = div()
            .flex()
            .justify_center()
            .min_w_full()
            .py_1()
            .child(drawing);
        let key = self.state_key("math");
        scroll_x::scroller(key, row, &self.colors, window, cx)
    }

    /// A `<details>` section: a summary row with a chevron that shows or hides the content.
    fn details(
        &self,
        open: bool,
        summary: &RichText,
        blocks: &[ViewBlock],
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let key = self.state_key("details");
        let state = window.use_keyed_state(key.clone(), cx, |_, _| open);
        let is_open = *state.read(cx);
        let toggle = state;
        let header = div()
            .id(key)
            .flex()
            .items_start()
            .gap_1p5()
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                toggle.update(cx, |open, cx| {
                    *open = !*open;
                    cx.notify();
                });
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(self.typography.md().line_height)
                    .child(
                        Icon::new(if is_open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(metrics::ICON_SM)
                        .color(self.colors.text_tertiary),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.rich_text("summary", summary)),
            );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .min_w_0()
            .child(header)
            .when(is_open, |details| {
                details.child(self.blocks(blocks, true, window, cx))
            })
            .into_any_element()
    }

    /// A paragraph of images, each as `media` draws it: at the size its HTML or its pixels
    /// ask for, narrowed to the column; a reserved box while it loads; a calm card when it
    /// cannot be shown. A click opens the link around the image, or the image. They stand
    /// side by side as a browser's line holds them (`media_layout::image_row`).
    fn images(&self, images: &[ViewImage], alignment: Alignment) -> AnyElement {
        self.image_row(images, alignment).into_any_element()
    }

    /// A paragraph linking only to an attached file: the image GitHub's HTML shows it as;
    /// else a card for a video (what GitHub plays when the HTML says so, and what an
    /// uploaded video is when there is no HTML) or a file; else, when the HTML shows the
    /// link as a plain link, the paragraph as text.
    fn attachment(&self, attachment: &ViewAttachment) -> AnyElement {
        if let Some(image) = attachment_image(&self.rendered, attachment) {
            return self.images(&[image], Alignment::None);
        }
        let style = self.media_style();
        let id = self.state_key("attachment");
        if let Some(file) = &attachment.file {
            let name = attachment.label.clone().unwrap_or_else(|| file.clone());
            return media::attachment_card(
                &CardKind::File,
                name,
                attachment.url.clone(),
                id,
                &style,
            );
        }
        let name = match self.rendered.attachment(&attachment.url) {
            Some(AttachmentMedia::Video { name }) => name.map(SharedString::from),
            None if self.rendered.has_html() => {
                return self.text_block(TextRole::Paragraph, &attachment.text);
            }
            Some(AttachmentMedia::Image) | None => None,
        };
        let name = name
            .or_else(|| attachment.label.clone())
            .unwrap_or_else(|| "Video".into());
        media::attachment_card(&CardKind::Video, name, attachment.url.clone(), id, &style)
    }

    /// The theme values `media` draws with.
    fn media_style(&self) -> MediaStyle<'_> {
        MediaStyle {
            colors: &self.colors,
            typography: &self.typography,
            host: self.rendered.host(),
        }
    }

    /// A paragraph takes the type and colour of where it sits (body, quote, table cell,
    /// footnote); headings set their own size, and the two largest get a hairline under
    /// them, as on GitHub.
    ///
    /// With anchors, a heading also records where it was drawn under its slug, and carries
    /// the debug selector `<id>-heading-<slug>`.
    fn text_block(&self, role: TextRole, text: &RichText) -> AnyElement {
        let block = match role {
            TextRole::Paragraph => div(),
            TextRole::Heading(level) => self.heading_box(level),
        };
        let block = block.child(self.rich_text("text", text));
        match (role, &self.anchors) {
            (TextRole::Heading(_), Some(anchors)) => {
                let slug = anchors.next_slug(&text.text);
                let selector = format!("{}-heading-{slug}", self.selector);
                div()
                    .debug_selector(move || selector)
                    .on_children_prepainted(anchors.recorder(slug))
                    .child(block)
                    .into_any_element()
            }
            _ => block.into_any_element(),
        }
    }

    /// What a click on `link` does: a web address opens (in the app when it can), a
    /// `#heading` scrolls when the host allows it, and a path opens the clone's file or
    /// folder when the text is a file of a clone; anything else only shows its target.
    fn link_action(&self, link: &LinkRun) -> Option<LinkAction> {
        if let Some(url) = &link.url {
            return Some(LinkAction::Web(url.clone()));
        }
        if let Some(fragment) = link.target.strip_prefix('#') {
            return self
                .anchors
                .as_ref()
                .map(|_| LinkAction::Anchor(fragment.to_owned().into()));
        }
        self.rendered.open_link(&link.target).map(LinkAction::Code)
    }

    /// The element a heading's content sits in: its type, colour and, for the two largest,
    /// the hairline under it. Text inside inherits the style, so blocks inside a heading tag
    /// (`<h6><details>`) take it too, as on GitHub.
    fn heading_box(&self, level: u8) -> Div {
        div()
            .type_style(self.heading_style(level))
            .text_color(if level >= 6 {
                self.colors.text_secondary
            } else {
                self.colors.text_primary
            })
            .when(level <= 2, |heading| {
                heading
                    .pb_1p5()
                    .border_b_1()
                    .border_color(self.colors.border_subtle)
            })
    }

    /// Headings follow GitHub's sizes (2em, 1.5em, 1.25em, 1em of the body) as closely as
    /// the app's type scale allows: `type.md.title` (twice the body) for level 1, `type.xxl`
    /// for 2, `type.xl` for 3, `type.lg` for 4 and the body size in medium below that.
    fn heading_style(&self, level: u8) -> TypeStyle {
        match level {
            ..=1 => self.typography.md_title(),
            2 => self.typography.xxl(),
            3 => self.typography.xl(),
            4 => self.typography.lg(),
            _ => self.typography.md_medium(),
        }
    }

    /// Styled text whose web links open on click; every link shows its target on hover;
    /// inline math, scripts and loaded images draw in place, and images not yet loaded are
    /// fetched once the text is on screen.
    ///
    /// The runs are built at layout time from the text style the paragraph inherits (its
    /// size, weight and colour depend on where it sits), because inline code changes more
    /// than a highlight can (the code font together with its features), and inline objects
    /// need the font to be measured.
    fn rich_text(&self, id: impl Into<ElementId>, text: &RichText) -> AnyElement {
        let id = id.into();
        let text = text.clone();
        let actions: Vec<Option<LinkAction>> = text
            .links
            .iter()
            .map(|link| self.link_action(link))
            .collect();
        // A link that stays in the app (an anchor, a file of the clone) looks like a link.
        let in_app: Vec<std::ops::Range<usize>> = text
            .links
            .iter()
            .zip(&actions)
            .filter(|(link, action)| link.url.is_none() && action.is_some())
            .map(|(link, _)| link.range.clone())
            .collect();
        let styles: Vec<_> = text
            .runs
            .iter()
            .map(|run| {
                let mut style = run.style;
                if style.kind == RunKind::InertLink
                    && in_app
                        .iter()
                        .any(|range| range.start <= run.range.start && run.range.end <= range.end)
                {
                    style.kind = RunKind::WebLink;
                }
                (run.range.clone(), self.highlight(style), style)
            })
            .collect();
        let anchors = self.anchors.clone();
        let code_family = self.typography.code_family.clone();
        let code_features = self.code_features.clone();
        let images = self.images.clone();
        let shown: Vec<&Shown> = text
            .objects
            .iter()
            .filter_map(|object| match &object.kind {
                ObjectKind::Image(image) => self.states.get(image.key()),
                ObjectKind::Math(_) | ObjectKind::Script { .. } => None,
            })
            .collect();
        let fetches = shown
            .iter()
            .filter_map(|shown| shown.fetch.clone())
            .collect();
        let drawn = shown
            .iter()
            .filter_map(|shown| shown.drawn.clone())
            .collect();
        let key = self.text_key();
        // Find: this text's matches, painted behind its glyphs (no run changes).
        let fills = (self.colors.find_match, self.colors.find_match_current);
        let found = self
            .marks
            .as_ref()
            .and_then(|marks| marks.of(&text.text, fills));
        WithTextStyle::new(fetches, drawn, move |base, window, cx| {
            let mut expanded = objects::expand(&text, base, &images, window, cx);
            let styles: Vec<_> = styles
                .iter()
                .map(|(range, highlight, style)| {
                    (
                        expanded.map(range.start)..expanded.map(range.end),
                        *highlight,
                        *style,
                    )
                })
                .collect();
            let runs = text_runs(
                expanded.text.len(),
                &styles,
                base,
                &code_family,
                &code_features,
            );
            let font_size = base.font_size.to_pixels(window.rem_size());
            crate::conversation::note_glyphs(&expanded.text, font_size, &runs);
            let styled = StyledText::new(expanded.text.clone()).with_runs(runs);
            let layout = styled.layout().clone();
            crate::conversation::keep_shaped(&key, &layout, expanded.text.len());
            let color = base.color;
            let found = found.map(|found| found.shifted(|offset| expanded.map(offset)));
            let drawn_text = expanded.text.clone();
            let overlay: Option<Overlay> = (!expanded.placed.is_empty()).then(|| {
                let placed = std::mem::take(&mut expanded.placed);
                let layout = layout.clone();
                Box::new(move |window: &mut Window, cx: &mut App| {
                    objects::paint(&placed, &layout, color, window, cx);
                }) as Overlay
            });
            if text.links.is_empty() {
                let element = styled.into_any_element();
                let element = super::find::marked(found, element, &layout, &drawn_text);
                return (element, overlay);
            }
            let links: Vec<_> = text
                .links
                .iter()
                .map(|link| {
                    let range = expanded.map(link.range.start)..expanded.map(link.range.end);
                    (range, link.target.clone(), link.url.clone())
                })
                .collect();
            let (clickable, clicks): (Vec<_>, Vec<_>) = links
                .iter()
                .zip(&actions)
                .filter_map(|((range, ..), action)| Some((range.clone(), action.clone()?)))
                .unzip();
            // Resting on a reference to an item or a person shows its hover card.
            let cards = clickable
                .iter()
                .zip(&clicks)
                .filter_map(|(range, action)| match action {
                    LinkAction::Web(url) => Some((range.clone(), url.clone())),
                    LinkAction::Code(_) | LinkAction::Anchor(_) => None,
                })
                .collect();
            let anchors = anchors.clone();
            let element = InteractiveText::new(id, styled)
                .on_click(clickable, move |index, window, cx| {
                    match clicks.get(index) {
                        // A pull request, issue or run opens in the app; the rest in the browser.
                        Some(LinkAction::Web(url)) => {
                            crate::navigation::links::open(url, window, cx);
                        }
                        Some(LinkAction::Code(place)) => {
                            window.dispatch_action(Box::new(place.clone()), cx);
                        }
                        Some(LinkAction::Anchor(fragment)) => {
                            if let Some(anchors) = &anchors {
                                anchors.scroll_to(fragment, window);
                            }
                        }
                        None => {}
                    }
                })
                .tooltip(move |index, _, cx| {
                    let (_, target, url) =
                        links.iter().find(|(range, ..)| range.contains(&index))?;
                    // A reference with a hover card needs no tooltip naming its address.
                    if url
                        .as_ref()
                        .is_some_and(|url| crate::hovercards::has_card(url, cx))
                    {
                        return None;
                    }
                    let target = target.clone();
                    Some(cx.new(|_| Tooltip::new(target, None)).into())
                })
                .into_any_element();
            let element = crate::hovercards::anchored(element, &layout, cards);
            let element = super::find::marked(found, element, &layout, &drawn_text);
            (element, overlay)
        })
        .into_any_element()
    }

    fn highlight(&self, style: InlineStyle) -> HighlightStyle {
        let colors = &self.colors;
        let mut highlight = HighlightStyle {
            font_weight: style.strong.then_some(FontWeight::SEMIBOLD),
            font_style: style.emphasis.then_some(FontStyle::Italic),
            strikethrough: style.strikethrough.then_some(StrikethroughStyle {
                thickness: metrics::HAIRLINE,
                color: None,
            }),
            underline: style.inserted.then_some(UnderlineStyle {
                thickness: metrics::HAIRLINE,
                color: None,
                wavy: false,
            }),
            ..HighlightStyle::default()
        };
        if style.code || style.keyboard {
            highlight.background_color = Some(colors.bg_inset);
        }
        if style.marked {
            highlight.background_color = Some(colors.warning.opacity(0.25));
        }
        match style.kind {
            RunKind::Text => {}
            RunKind::WebLink => {
                highlight.color = Some(colors.accent_text);
                if self.underline_links {
                    highlight.underline = Some(UnderlineStyle {
                        thickness: metrics::HAIRLINE,
                        color: Some(colors.accent_text),
                        wavy: false,
                    });
                }
            }
            RunKind::InertLink => {
                highlight.color = Some(colors.text_secondary);
                highlight.underline = Some(UnderlineStyle {
                    thickness: metrics::HAIRLINE,
                    color: Some(colors.text_tertiary),
                    wavy: false,
                });
            }
        }
        highlight
    }

    /// A list item: the marker right-aligned in a narrow column, close to the content beside
    /// it, as GitHub sets bullets.
    fn item(
        &self,
        index: usize,
        item: &ViewItem,
        loose: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let line_height = self.typography.md().line_height;
        let marker = match item.marker {
            Marker::Task(state, offset) => {
                let toggle = offset.zip(self.on_toggle_task.clone());
                let checkbox = Checkbox::new("task", task_check(state));
                let checkbox = match toggle {
                    Some((offset, toggle)) => {
                        checkbox.on_change(move |_, window, cx| toggle(offset, window, cx))
                    }
                    // Read-only: changing a task means editing the text it came from.
                    None => checkbox.disabled(true),
                };
                let selector = offset.map(|offset| format!("{}-task-{offset}", self.selector));
                div()
                    .when_some(selector, |cell, selector| {
                        cell.debug_selector(move || selector)
                    })
                    .flex()
                    .items_center()
                    .h(line_height)
                    .child(checkbox)
                    .into_any_element()
            }
            marker => div()
                .min_w_4()
                .text_right()
                .text_color(match marker {
                    Marker::Bullet(_) => self.colors.text_tertiary,
                    _ => self.colors.text_secondary,
                })
                .font_features(Typography::tabular_features())
                .child(marker.text().unwrap_or_default())
                .into_any_element(),
        };
        div()
            .id(index)
            .flex()
            .items_start()
            .gap_1p5()
            .child(div().flex_none().child(marker))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.blocks(&item.blocks, loose, window, cx)),
            )
            .into_any_element()
    }

    /// A table in `type.sm`: columns sized to their content, hairlines under every row, and
    /// sideways scrolling when it is wider than the column. A table holding images on lines
    /// of their own shares its columns out as GitHub's browser does, its images narrowed to
    /// their cells (`media_layout::media_table`).
    fn table(&self, table: &ViewTable, window: &mut Window, cx: &mut App) -> AnyElement {
        if media_layout::has_media(table) {
            return self.media_table(table, window);
        }
        let columns = u16::try_from(table.alignments.len()).unwrap_or(u16::MAX);
        let cell = |index: usize, content: &ViewCell, column: usize, header: bool| {
            let alignment = table
                .alignments
                .get(column)
                .copied()
                .unwrap_or(Alignment::None);
            let content = match content {
                ViewCell::Text(text) => self.rich_text("text", text),
                ViewCell::Images(images) => self.images(images, alignment),
                ViewCell::Lines(lines) => self.lines(lines, alignment),
            };
            div()
                .id(index)
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(self.colors.border_subtle)
                .map(|cell| match alignment {
                    Alignment::None | Alignment::Left => cell,
                    Alignment::Center => cell.text_center(),
                    Alignment::Right => cell.text_right(),
                })
                .map(|cell| {
                    if header {
                        cell.type_style(self.typography.sm_medium())
                            .text_color(self.colors.text_secondary)
                    } else {
                        cell.type_style(self.typography.sm())
                    }
                })
                .child(content)
        };
        let header = table
            .header
            .iter()
            .enumerate()
            .map(|(column, content)| cell(column, content, column, true));
        let body = table
            .rows
            .iter()
            .flatten()
            .enumerate()
            .map(|(index, content)| {
                let column = index % table.alignments.len().max(1);
                cell(table.header.len() + index, content, column, false)
            });
        let grid = div()
            .grid()
            .grid_cols_max_content(columns)
            .children(header)
            .children(body);
        let key = self.state_key("table");
        scroll_x::scroller(key, grid, &self.colors, window, cx)
    }

    fn rule(&self) -> AnyElement {
        div()
            .h(metrics::HAIRLINE)
            .my_1()
            .bg(self.colors.border_subtle)
            .into_any_element()
    }

    /// The footnotes under a rule, in `type.sm` and the secondary text colour.
    fn footnotes(
        &self,
        footnotes: &[ViewFootnote],
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let notes: Vec<AnyElement> = footnotes
            .iter()
            .enumerate()
            .map(|(index, footnote)| {
                div()
                    .id(index)
                    .flex()
                    .items_start()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_none()
                            .min_w_4()
                            .text_right()
                            .text_color(self.colors.text_tertiary)
                            .font_features(Typography::tabular_features())
                            .child(format!("{}.", footnote.number)),
                    )
                    .child(div().flex_1().min_w_0().child(self.blocks(
                        &footnote.blocks,
                        false,
                        window,
                        cx,
                    )))
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .type_style(self.typography.sm())
            .text_color(self.colors.text_secondary)
            .child(self.rule())
            .children(notes)
            .into_any_element()
    }
}

/// The text runs covering `len` bytes: `base` (the inherited style) between the styled
/// ranges, `base` with each range's highlight inside them, and the code font with its own
/// features on code and key ranges. `styles` are sorted and do not overlap, as the model
/// builds them.
fn text_runs(
    len: usize,
    styles: &[(std::ops::Range<usize>, HighlightStyle, InlineStyle)],
    base: &TextStyle,
    code_family: &SharedString,
    code_features: &FontFeatures,
) -> Vec<TextRun> {
    let mut runs = Vec::with_capacity(styles.len() * 2 + 1);
    let mut at = 0;
    for (range, highlight, style) in styles {
        if range.start < at || range.end > len {
            debug_assert!(false, "style runs overlap or overrun the text");
            continue;
        }
        if range.start > at {
            runs.push(base.to_run(range.start - at));
        }
        let mut run = base.clone().highlight(*highlight).to_run(range.len());
        if style.code || style.keyboard {
            run.font.family = code_family.clone();
            run.font.features = code_features.clone();
        }
        runs.push(run);
        at = range.end;
    }
    if at < len {
        runs.push(base.to_run(len - at));
    }
    runs
}

/// Paints inline objects over a laid-out text, after the text.
type Overlay = Box<dyn FnOnce(&mut Window, &mut App)>;

/// An element built at layout time from the text style it inherits from its ancestors.
///
/// `StyledText` resolves highlights against the inherited style but can only change a run's
/// font family on top of it; text that needs whole fonts per run (family and features), or
/// inline objects measured in its font, has to see the inherited style first, which only
/// exists once layout reaches it. The builder may return an overlay, painted after the
/// element.
struct WithTextStyle {
    build: Option<BuildWithStyle>,
    /// The downloads of the text's images, started once it is painted on screen.
    fetches: Vec<Fetch>,
    /// The URLs of the text's loaded images, counted as drawn when it is painted on screen.
    drawn: Vec<String>,
}

/// Builds an element (and an optional overlay) once the inherited text style is known.
type BuildWithStyle =
    Box<dyn FnOnce(&TextStyle, &mut Window, &mut App) -> (AnyElement, Option<Overlay>)>;

impl WithTextStyle {
    fn new(
        fetches: Vec<Fetch>,
        drawn: Vec<String>,
        build: impl FnOnce(&TextStyle, &mut Window, &mut App) -> (AnyElement, Option<Overlay>) + 'static,
    ) -> Self {
        Self {
            build: Some(Box::new(build)),
            fetches,
            drawn,
        }
    }
}

impl Element for WithTextStyle {
    /// The element `build` made, laid out and painted in place of this one, and its overlay.
    type RequestLayoutState = (AnyElement, Option<Overlay>);
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = window.text_style();
        let (mut element, overlay) = if let Some(build) = self.build.take() {
            build(&style, window, cx)
        } else {
            debug_assert!(false, "an element is laid out once per frame");
            (div().into_any_element(), None)
        };
        (element.request_layout(window, cx), (element, overlay))
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (element, _): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        element.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (element, overlay): &mut Self::RequestLayoutState,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        media::request_if_visible(&self.fetches, bounds, window, cx);
        media::touch_if_visible(&self.drawn, bounds, window, cx);
        element.paint(window, cx);
        if let Some(overlay) = overlay.take() {
            overlay(window, cx);
        }
    }
}

fn task_check(state: TaskState) -> CheckState {
    match state {
        TaskState::Open => CheckState::Unchecked,
        TaskState::Done => CheckState::Checked,
    }
}

/// GitHub's alert icons, in Lucide.
fn alert_icon(kind: AlertKind) -> IconName {
    match kind {
        AlertKind::Note => IconName::Info,
        AlertKind::Tip => IconName::Lightbulb,
        AlertKind::Important => IconName::MessageSquareWarning,
        AlertKind::Warning => IconName::TriangleAlert,
        AlertKind::Caution => IconName::OctagonAlert,
    }
}

/// The semantic colour of an alert's icon; the box itself stays neutral.
fn alert_color(kind: AlertKind, colors: &Colors) -> Hsla {
    match kind {
        AlertKind::Note => colors.accent_text,
        AlertKind::Tip => colors.success,
        AlertKind::Important => colors.state_merged,
        AlertKind::Warning => colors.warning,
        AlertKind::Caution => colors.danger,
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TextStyle, px};
    use lycoris_theme::Typography;

    use super::*;

    fn draw(ligatures: bool) -> Draw {
        Draw {
            colors: Colors::dark(),
            typography: Typography::default(),
            underline_links: false,
            code_features: Typography::code_features(ligatures),
            images: Rc::default(),
            states: Rc::default(),
            rendered: Rendered::default(),
            on_toggle_task: None,
            marks: None,
            anchors: None,
            selector: "test".into(),
            next_state: Cell::new(0),
            next_text: Cell::new(0),
        }
    }

    /// "a `->` b": inline code between two plain words.
    fn runs(ligatures: bool) -> Vec<TextRun> {
        let draw = draw(ligatures);
        let code = InlineStyle {
            code: true,
            ..InlineStyle::default()
        };
        let base = TextStyle {
            font_family: draw.typography.ui_family.clone(),
            font_features: Typography::ui_features(),
            ..TextStyle::default()
        };
        text_runs(
            "a -> b".len(),
            &[(2..4, draw.highlight(code), code)],
            &base,
            &draw.typography.code_family,
            &draw.code_features,
        )
    }

    #[test]
    fn inline_code_takes_the_code_font_and_its_features() {
        let typography = Typography::default();
        let plain = runs(false);
        let lengths: Vec<_> = plain.iter().map(|run| run.len).collect();
        assert_eq!(lengths, [2, 2, 2], "plain, code, plain cover the text");
        let [before, code, after] = &plain[..] else {
            panic!("three runs");
        };
        assert_eq!(code.font.family, typography.code_family);
        assert_eq!(
            code.font.features,
            Typography::code_features(false),
            "code reads character for character while ligatures are off (A50)"
        );
        assert_eq!(code.background_color, Some(Colors::dark().bg_inset));
        for plain in [before, after] {
            assert_eq!(plain.font.family, typography.ui_family);
            assert_eq!(plain.font.features, Typography::ui_features());
        }
        assert_eq!(
            runs(true)[1].font.features,
            Typography::code_features(true),
            "the ligature setting reaches inline code"
        );
    }

    #[test]
    fn headings_step_down_in_size_like_githubs() {
        let draw = draw(false);
        let typography = &draw.typography;
        assert_eq!(draw.heading_style(1), typography.md_title());
        assert_eq!(
            draw.heading_style(1).size,
            typography.md().size * 2.0,
            "2em"
        );
        assert_eq!(draw.heading_style(2), typography.xxl());
        assert_eq!(draw.heading_style(3), typography.xl());
        assert_eq!(draw.heading_style(4), typography.lg());
        for level in 5..=6 {
            assert_eq!(draw.heading_style(level), typography.md_medium());
        }
        let sizes: Vec<_> = (1..=4)
            .map(|level| draw.heading_style(level).size)
            .collect();
        assert!(
            sizes.windows(2).all(|pair| pair[0] > pair[1]),
            "each level is smaller than the one above: {sizes:?}"
        );
        assert!(draw.heading_style(2).size >= px(16.));
    }
    /// The "Underline links" setting: a web link is coloured either way and underlined in
    /// its own colour only when the setting is on, so it no longer relies on colour alone.
    #[test]
    fn web_links_are_underlined_only_when_the_setting_asks() {
        let link = InlineStyle {
            kind: RunKind::WebLink,
            ..InlineStyle::default()
        };
        let by_colour = draw(false);
        let accent = by_colour.colors.accent_text;
        assert_eq!(by_colour.highlight(link).color, Some(accent));
        assert_eq!(by_colour.highlight(link).underline, None);

        let underlined = Draw {
            underline_links: true,
            ..draw(false)
        };
        assert_eq!(underlined.highlight(link).color, Some(accent));
        assert_eq!(
            underlined.highlight(link).underline,
            Some(UnderlineStyle {
                thickness: metrics::HAIRLINE,
                color: Some(accent),
                wavy: false,
            })
        );
        assert_eq!(
            underlined.highlight(InlineStyle::default()).underline,
            None,
            "plain text is never underlined"
        );
    }
}
