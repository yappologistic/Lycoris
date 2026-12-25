//! The reactions row under a comment: an add-reaction button and one pill per
//! reaction with its emoji and count. The viewer's own reactions have the `accent.subtle`
//! fill; clicking a pill adds or removes the viewer's reaction. Reactions are content, so
//! emoji are allowed here.
//!
//! The emoji are the bundled colour images ([`Emoji`]), not text: the interface fonts have
//! no colour emoji, and what a desktop's fonts draw instead differs from one machine to the
//! next (often a grey outline, or nothing). Each image is made once for the app
//! ([`EmojiImages`]) and GPUI decodes it once, the first time it is drawn; a frame only
//! paints it.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, ElementId, Global, Image, ImageFormat, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, img, prelude::FluentBuilder as _,
};
use lycoris_assets::{Emoji, IconName};
use lycoris_github::{Reaction, ReactionContent};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{
    HoverFill as _, IconButton, IconButtonSize, PopoverAnchor, PopoverPadding, PopoverSurface,
    StyledExt as _, Tooltip,
};

/// Adds (`true`) or removes the viewer's reaction.
pub(crate) type ToggleReaction = Rc<dyn Fn(ReactionContent, bool, &mut Window, &mut App)>;

/// Opens (`true`) or closes the add-reaction popover.
pub(crate) type OpenPicker = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// The colour image of every reaction, made the first time a reactions row is drawn.
struct EmojiImages {
    images: Vec<(Emoji, Arc<Image>)>,
}

impl Global for EmojiImages {}

impl EmojiImages {
    fn new() -> Self {
        let images = Emoji::ALL
            .into_iter()
            .map(|emoji| {
                let image = Image::from_bytes(ImageFormat::Png, emoji.png().to_vec());
                (emoji, Arc::new(image))
            })
            .collect();
        Self { images }
    }
}

/// The bundled emoji a reaction is drawn as.
fn emoji_of(content: ReactionContent) -> Emoji {
    match content {
        ReactionContent::ThumbsUp => Emoji::ThumbsUp,
        ReactionContent::ThumbsDown => Emoji::ThumbsDown,
        ReactionContent::Laugh => Emoji::Laugh,
        ReactionContent::Hooray => Emoji::Hooray,
        ReactionContent::Confused => Emoji::Confused,
        ReactionContent::Heart => Emoji::Heart,
        ReactionContent::Rocket => Emoji::Rocket,
        ReactionContent::Eyes => Emoji::Eyes,
    }
}

/// The images of the reactions, by emoji: the same ones on every call.
fn emoji_images(cx: &mut App) -> Rc<[(Emoji, Arc<Image>)]> {
    if !cx.has_global::<EmojiImages>() {
        cx.set_global(EmojiImages::new());
    }
    cx.global::<EmojiImages>().images.as_slice().into()
}

/// `content`'s emoji as an element `side` wide and high; nothing when `images` lacks it
/// (they hold every emoji, so it never does).
fn emoji(
    content: ReactionContent,
    side: gpui::Pixels,
    images: &[(Emoji, Arc<Image>)],
) -> Option<gpui::Img> {
    let wanted = emoji_of(content);
    let (_, image) = images.iter().find(|(emoji, _)| *emoji == wanted)?;
    Some(img(image.clone()).flex_none().size(side))
}

/// The reactions row of one comment, review or description.
#[derive(IntoElement)]
pub(crate) struct ReactionBar {
    id: ElementId,
    reactions: Vec<Reaction>,
    can_react: bool,
    picker_open: bool,
    on_toggle: ToggleReaction,
    on_picker: OpenPicker,
}

impl ReactionBar {
    /// The row for `reactions`; `can_react` shows the add button and makes pills clickable.
    pub(crate) fn new(
        id: impl Into<ElementId>,
        reactions: Vec<Reaction>,
        can_react: bool,
        on_toggle: ToggleReaction,
        on_picker: OpenPicker,
    ) -> Self {
        Self {
            id: id.into(),
            reactions,
            can_react,
            picker_open: false,
            on_toggle,
            on_picker,
        }
    }

    /// Shows the add-reaction popover.
    #[must_use]
    pub(crate) fn picker_open(mut self, open: bool) -> Self {
        self.picker_open = open;
        self
    }

    /// Whether the row draws anything.
    pub(crate) fn is_empty(&self) -> bool {
        self.reactions.is_empty() && !self.can_react
    }
}

impl RenderOnce for ReactionBar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let images = emoji_images(cx);
        let can_react = self.can_react;
        let mut row = div().id(self.id).flex().flex_wrap().items_center().gap_1();
        if can_react {
            let open = self.picker_open;
            let on_picker = self.on_picker.clone();
            let trigger = IconButton::new("add-reaction", IconName::ReactionAdd)
                .size(IconButtonSize::Sm)
                .toggled(open)
                .tooltip("Add a reaction", None)
                .on_click(move |_, window, cx| on_picker(!open, window, cx));
            let popover = open.then(|| {
                let on_picker = self.on_picker.clone();
                let on_toggle = self.on_toggle.clone();
                let images = images.clone();
                let reacted: Vec<ReactionContent> = self
                    .reactions
                    .iter()
                    .filter(|reaction| reaction.viewer_reacted)
                    .map(|reaction| reaction.content)
                    .collect();
                PopoverSurface::new().padding(PopoverPadding::List).child(
                    div()
                        .id("reaction-choices")
                        .flex()
                        .gap_1()
                        .on_mouse_down_out({
                            let on_picker = on_picker.clone();
                            move |_, window, cx| on_picker(false, window, cx)
                        })
                        .children(ReactionContent::ALL.iter().map(move |&content| {
                            let mine = reacted.contains(&content);
                            let on_toggle = on_toggle.clone();
                            let on_picker = on_picker.clone();
                            div()
                                .id(SharedString::from(content.label()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(metrics::CONTROL_HEIGHT)
                                .rounded(metrics::RADIUS_MD)
                                .cursor_pointer()
                                .when(mine, |choice| choice.bg(colors.accent_subtle))
                                .hover(|choice| choice.bg(colors.hover_raised))
                                .tooltip(Tooltip::builder(content.label(), None))
                                .children(emoji(content, metrics::ICON_MD, &images))
                                .on_click(move |_, window, cx| {
                                    on_toggle(content, !mine, window, cx);
                                    on_picker(false, window, cx);
                                })
                        })),
                )
            });
            row = row.child(PopoverAnchor::new(trigger).popover(popover));
        }
        row.children(self.reactions.into_iter().map(|reaction| {
            let on_toggle = self.on_toggle.clone();
            let content = reaction.content;
            let mine = reaction.viewer_reacted;
            let tooltip = if mine {
                format!("{}, yours: click to remove it", content.label())
            } else {
                content.label().to_owned()
            };
            div()
                .id(SharedString::from(format!("reaction-{}", content.label())))
                .flex()
                .items_center()
                .gap_1()
                .h(metrics::REACTION_PILL_HEIGHT)
                .px_1p5()
                .rounded(metrics::RADIUS_MD)
                .bg(colors.chip_fill)
                .type_style(typography.sm())
                .font_features(Typography::tabular_features())
                .text_color(colors.text_secondary)
                .when(mine, |pill| {
                    pill.bg(colors.accent_subtle).text_color(colors.accent_text)
                })
                .tooltip(Tooltip::builder(tooltip, None))
                .children(emoji(content, metrics::ICON_SM, &images))
                .child(reaction.count.to_string())
                .hover_fill((can_react && !mine).then_some(colors.field_hover))
                .when(can_react, |pill| {
                    pill.cursor_pointer()
                        .on_click(move |_, window, cx| on_toggle(content, !mine, window, cx))
                })
        }))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Context, Render, RenderImage, TestAppContext, VisualTestContext, px};

    use super::*;

    /// A reactions row with three reactions and its picker open: every emoji is on screen,
    /// three of them twice.
    struct Row;

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            let reactions = [
                ReactionContent::Laugh,
                ReactionContent::Confused,
                ReactionContent::Heart,
            ]
            .into_iter()
            .map(|content| Reaction {
                content,
                count: 2,
                viewer_reacted: content == ReactionContent::Heart,
            })
            .collect();
            let bar = ReactionBar::new(
                "reactions",
                reactions,
                true,
                Rc::new(|_, _, _, _| {}),
                Rc::new(|_, _, _| {}),
            );
            div().size(px(400.)).child(bar.picker_open(true))
        }
    }

    fn images(cx: &mut VisualTestContext) -> Vec<Arc<Image>> {
        cx.update(|_, cx| {
            emoji_images(cx)
                .iter()
                .map(|(_, image)| image.clone())
                .collect()
        })
    }

    fn decoded(images: &[Arc<Image>], cx: &mut VisualTestContext) -> Vec<Arc<RenderImage>> {
        cx.update(|window, cx| {
            images
                .iter()
                .map(|image| {
                    image
                        .clone()
                        .get_render_image(window, cx)
                        .expect("an emoji on screen is decoded")
                })
                .collect()
        })
    }

    #[test]
    fn every_reaction_has_its_own_emoji() {
        let emoji: Vec<Emoji> = ReactionContent::ALL
            .iter()
            .map(|&content| emoji_of(content))
            .collect();
        assert_eq!(emoji, Emoji::ALL, "in GitHub's order, none twice");
    }

    /// Speed: drawing reactions makes eight images once and decodes each once; the frames
    /// after that make nothing and decode nothing.
    #[gpui::test]
    fn the_emoji_are_made_once_and_decoded_once(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Row);
        // The first frame asks for the decodes; the next ones draw them.
        for _ in 0..2 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        let made = images(cx);
        assert_eq!(made.len(), ReactionContent::ALL.len());
        let drawn = decoded(&made, cx);

        for _ in 0..5 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }

        let after = images(cx);
        assert!(
            made.iter().zip(&after).all(|(a, b)| Arc::ptr_eq(a, b)),
            "a frame made an emoji image again"
        );
        let drawn_after = decoded(&after, cx);
        assert!(
            drawn
                .iter()
                .zip(&drawn_after)
                .all(|(a, b)| Arc::ptr_eq(a, b)),
            "a frame decoded an emoji again"
        );
        cx.update(|window, _| {
            for frame in &drawn_after {
                assert!(window.has_image_atlas_entry(frame), "it is painted");
            }
        });
    }
}
