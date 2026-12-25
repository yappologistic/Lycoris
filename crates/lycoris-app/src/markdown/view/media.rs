//! Images, videos and attached files in a Markdown body, drawn the way github.com lays them
//! out, with a calm stand-in whenever the media itself cannot be drawn.
//!
//! # Size (GitHub's CSS: `img { max-width: 100% }` plus the `width`/`height` attributes)
//!
//! [`natural_size`] gives the size an image asks for: the HTML `width` and `height` when both
//! are written (GitHub's uploads always write both), one of them with the other from the
//! image's own proportions, or the image's own size (an image's pixels are CSS pixels, as in
//! a browser; an SVG's own size). The image then draws at that size, narrowed to the column
//! with its proportions kept, and never stretched: a `width` and `height` in other
//! proportions than the image's own fit it inside the box they ask for ([`fit_within`]). A
//! percentage `width` (`width="50%"`) is that share of the column instead. When the size is
//! known before the image arrives, the box is reserved at that size so the page does not
//! move when it lands; when only the `width` is known, the loading box is already that
//! wide, so the line and the table column it sits in keep their widths.
//!
//! # States
//!
//! - Loading: the reserved box filled with the field colour, the alt text inside, muted.
//! - Loaded: the image, rounded; a click opens the link around it, or the image itself, in
//!   the browser, and hovering shows where a click goes. An animated GIF or WebP
//!   plays ([`animated`]; one too long to keep decoded, from a few frames at a time:
//!   [`stream`]).
//! - Failed: a compact card with an `image-off` icon, the alt text and "Open on GitHub" (or
//!   "Open in browser" for an image on another host); never a blank.
//!
//! # Fetching
//!
//! An image is downloaded only once its place is painted inside what the window shows
//! ([`request_if_visible`]): a body's images below the fold, or in a row of a list that was
//! never scrolled to, cost nothing. Likewise a loaded image counts as drawn for the memory
//! budget only while it is painted on screen ([`touch_if_visible`]); an image evicted
//! meanwhile keeps its box while it loads again.
//!
//! A video (an uploaded file GitHub plays) and any other attached file draw as a card with
//! a play or file icon and the file's name that opens it in the browser: GPUI plays no
//! video, and the app downloads nothing a user did not ask for.

pub(super) mod animated;
pub(in crate::markdown) mod stream;

use std::sync::Arc;

use gpui::http_client::Url;
use gpui::{
    AnyElement, App, Bounds, Div, ElementId, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, Pixels, Rems, SharedString, Size, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Window, canvas, div, img, prelude::FluentBuilder as _, px,
    relative, rems, size,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_theme::{Colors, Typography, metrics};
use lycoris_ui::{HoverFill as _, Icon, StyledExt as _, Tooltip};

use super::Shown;
use crate::markdown::images::{self, ImageState, Picture};
use crate::markdown::model::ViewImage;
use crate::markdown::repo_files::RepositoryFiles;

/// The size an image asks for before the column narrows it (module docs), or `None` while
/// it is not known: no complete pair of attributes and the image not loaded yet. Neither
/// side is more than [`images::MAX_SIDE`] pixels (the largest image decoded), its
/// proportions kept: the attributes are the author's to choose, and a box four billion
/// pixels tall would break the layout of the page around it. A side narrowed below a pixel
/// leaves the size unknown.
#[expect(
    clippy::cast_precision_loss,
    reason = "HTML sizes in pixels are far below f32's exact integer range"
)]
pub(super) fn natural_size(
    width: Option<u32>,
    height: Option<u32>,
    loaded: Option<Size<Pixels>>,
) -> Option<Size<Pixels>> {
    let width = width
        .filter(|width| *width > 0)
        .map(|width| px(width as f32));
    let height = height
        .filter(|height| *height > 0)
        .map(|height| px(height as f32));
    let loaded =
        loaded.filter(|loaded| loaded.width > Pixels::ZERO && loaded.height > Pixels::ZERO);
    let asked = match (width, height, loaded) {
        (Some(width), Some(height), _) => Some(size(width, height)),
        (Some(width), None, Some(loaded)) => {
            Some(size(width, loaded.height * (width / loaded.width)))
        }
        (None, Some(height), Some(loaded)) => {
            Some(size(loaded.width * (height / loaded.height), height))
        }
        (None, None, Some(loaded)) => Some(loaded),
        (_, _, None) => None,
    }?;
    let largest = px(images::MAX_SIDE as f32);
    let shrink = (largest / asked.width).min(largest / asked.height).min(1.);
    let shown = size(asked.width * shrink, asked.height * shrink);
    (shown.width.as_f32() >= 1. && shown.height.as_f32() >= 1.).then_some(shown)
}

/// The horizontal padding of a loading box and of a failed card, each side.
pub(super) const BOX_PADDING_X: Rems = rems(0.75);

/// The space between a failed card's icon, alt text and action.
pub(super) const CARD_GAP: Rems = rems(0.5);

/// The width of `image`'s loading box when it is known before the image arrives: its size
/// from its attributes or `reserved` (the size it had before it was evicted), or its
/// `width` attribute alone (the height waits for the image). `None` for a box sized by
/// its alt text.
///
/// It is the width the loaded image is measured at, so a media table's columns do not move
/// when the picture lands. A percentage width is measured at the image's own size once
/// loaded, so it too is known here when the image was loaded before (it was
/// refused, and every reload after an eviction jumped). Before the first load, an image with
/// only a `height` or a percentage width has no width yet; nothing but its header can give
/// one.
#[expect(
    clippy::cast_precision_loss,
    reason = "a width of at most `MAX_SIDE` pixels is exact in f32"
)]
pub(super) fn loading_width(image: &ViewImage, reserved: Option<Size<Pixels>>) -> Option<Pixels> {
    natural_size(image.width, image.height, reserved)
        .map(|size| size.width)
        .or_else(|| {
            let width = image.width.filter(|width| *width > 0)?;
            Some(px(width.min(images::MAX_SIDE) as f32))
        })
}

/// An image load to start once its place is on screen.
#[derive(Clone, Debug)]
pub(in crate::markdown) enum Fetch {
    /// A download.
    Download {
        /// Where to fetch it from.
        url: String,
        /// The host the text came from, whose client fetches it.
        host: SharedString,
        /// The repository the text belongs to: its bound account's client fetches it then.
        repository: Option<Arc<RemoteRepo>>,
    },
    /// A file of the clone a Markdown file was read from, read off the UI thread.
    File {
        /// What the media pipeline keeps it under.
        key: String,
        /// The file, relative to the repository's root.
        path: String,
        /// The clone and commit.
        files: Arc<RepositoryFiles>,
    },
}

/// Starts the downloads of `fetches` when `bounds`, where their images are drawn, are
/// inside what the window shows (its content mask, which a scrolled list or column narrows
/// to what is visible). Called while painting.
pub(in crate::markdown) fn request_if_visible(
    fetches: &[Fetch],
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    if fetches.is_empty() || !window.content_mask().bounds.intersects(&bounds) {
        return;
    }
    let scale = window.scale_factor();
    for fetch in fetches {
        match fetch {
            Fetch::Download {
                url,
                host,
                repository,
            } => images::request(url, host, repository.as_deref(), scale, cx),
            Fetch::File { key, path, files } => {
                let (files, path) = (Arc::clone(files), path.clone());
                images::provide(key, scale, async move { files.read(&path) }, cx);
            }
        }
    }
}

/// Counts the loaded images at `urls` as drawn ([`images::touch`]) when `bounds`, where they
/// are drawn, are inside what the window shows. Called while painting.
pub(in crate::markdown) fn touch_if_visible(
    urls: &[String],
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    if urls.is_empty() || !window.content_mask().bounds.intersects(&bounds) {
        return;
    }
    for url in urls {
        images::touch(url, cx);
    }
}

/// A box filling its parent that runs `paint` with its bounds while painting: how a
/// loading or loaded image learns whether it is on screen.
///
/// Pinned to the parent's top left corner: an absolute box without insets sits where the
/// flow would put it, after its siblings, so beside a full-size image it lay wholly below
/// the image's clipped box and never counted as on screen.
fn on_paint(
    paint: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| paint(bounds, window, cx),
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// What a block image draws with: the theme values it needs.
pub(super) struct MediaStyle<'a> {
    pub(super) colors: &'a Colors,
    pub(super) typography: &'a Typography,
    /// The host the text came from, which decides "Open on GitHub" or "Open in browser".
    pub(super) host: &'a str,
}

/// An image of an image paragraph or an image-only table cell as `shown` says (module
/// docs): downloaded once it is on screen, counted as drawn while it is. `id` is its
/// element id, unique in the document.
pub(super) fn block_image(
    image: &ViewImage,
    shown: Shown,
    id: ElementId,
    style: &MediaStyle<'_>,
) -> AnyElement {
    let (frame, state) = match &shown.state {
        ImageState::Ready(picture) => (loaded(image, picture, shown.drawn), "loaded"),
        ImageState::Loading => (
            loading(image, style, shown.fetch, shown.reserved),
            "loading",
        ),
        ImageState::Failed => return failed(image, id, style),
    };
    let link = image.link.clone();
    let selector = format!("{id} {state}");
    frame
        .id(id)
        .debug_selector(move || selector)
        .rounded(metrics::RADIUS_MD)
        .tooltip(Tooltip::builder(hover_target(image), None))
        .when_some(link, |element, link| {
            element
                .cursor_pointer()
                .on_click(move |_, _, cx| crate::github_status::open_web(&link, cx))
        })
        .into_any_element()
}

/// What hovering an image shows: where a click goes (the link around it, else the image),
/// so a linked image never hovers as one address and opens another.
fn hover_target(image: &ViewImage) -> SharedString {
    image.link.clone().unwrap_or_else(|| image.source.clone())
}

/// The loaded image at its size, narrowed to the column with its proportions kept; painting
/// it on screen counts `drawn` as drawn.
fn loaded(image: &ViewImage, picture: &Picture, drawn: Option<String>) -> Div {
    let asked = natural_size(image.width, image.height, Some(picture.size)).unwrap_or(picture.size);
    let shown = fit_within(asked, picture.size);
    let content = if let Some(source) = &picture.stream {
        stream::image(source.clone(), picture.image.clone(), metrics::RADIUS_MD).into_any_element()
    } else if picture.frames > 1 {
        animated::image(picture.image.clone(), metrics::RADIUS_MD).into_any_element()
    } else {
        img(picture.image.clone())
            .size_full()
            .object_fit(ObjectFit::Fill)
            .rounded(metrics::RADIUS_MD)
            .into_any_element()
    };
    sized_box(shown, image.width_percent)
        .relative()
        .child(content)
        .when_some(drawn, |frame, url| {
            frame.child(on_paint(move |bounds, window, cx| {
                touch_if_visible(&[url], bounds, window, cx);
            }))
        })
}

/// The largest size with `own`'s proportions that fits in `asked`: an image is never
/// stretched. A `width` and `height` written in other proportions than the image's own
/// (`<img width="200" height="50">` of a square logo) draw it as large as fits in that box,
/// as `object-fit: contain` would, where a browser would distort it. A size in the image's
/// own proportions comes back unchanged.
pub(super) fn fit_within(asked: Size<Pixels>, own: Size<Pixels>) -> Size<Pixels> {
    if own.width <= Pixels::ZERO || own.height <= Pixels::ZERO {
        return asked;
    }
    let scale = (asked.width / own.width).min(asked.height / own.height);
    let fitted = size(own.width * scale, own.height * scale);
    // Within half a pixel the asked size already has the image's proportions, but for
    // rounding in the written attributes: keep it as written.
    let close = |a: Pixels, b: Pixels| (a - b).abs().as_f32() < 0.5;
    if close(fitted.width, asked.width) && close(fitted.height, asked.height) {
        asked
    } else {
        fitted
    }
}

/// The box an image of `shown` size takes: that wide at most (or `percent` of the column),
/// narrowed to the column (it never grows or shrinks as a flex item otherwise), and as tall
/// as its proportions make it.
fn sized_box(shown: Size<Pixels>, percent: Option<u8>) -> Div {
    width_box(shown.width, percent)
        .aspect_ratio(shown.width / shown.height)
        .overflow_hidden()
}

/// A box `width` wide, or `percent` of the column, narrowed to the column.
fn width_box(width: Pixels, percent: Option<u8>) -> Div {
    let frame = div().flex_none();
    match percent {
        Some(percent) => frame.w(relative(f32::from(percent) / 100.)),
        None => frame.w(width),
    }
    .max_w_full()
}

/// An image still loading: its reserved box when its size is known (from its attributes,
/// or `reserved`, the size it had before it was evicted), else a line-high strip as wide as
/// its `width` attribute asks, or as its alt text, with the alt text inside so the place is
/// never a silent blank. Painting it on screen starts `fetch`.
fn loading(
    image: &ViewImage,
    style: &MediaStyle<'_>,
    fetch: Option<Fetch>,
    reserved: Option<Size<Pixels>>,
) -> Div {
    let frame = match natural_size(image.width, image.height, reserved) {
        Some(shown) => sized_box(shown, image.width_percent).justify_center().p_2(),
        None => match loading_width(image, None) {
            Some(width) => width_box(width, None),
            None if image.width_percent.is_some() => width_box(Pixels::ZERO, image.width_percent),
            None => div().min_w_0(),
        }
        .px(BOX_PADDING_X)
        .py_2(),
    };
    frame
        .relative()
        .when_some(fetch, |frame, fetch| {
            frame.child(on_paint(move |bounds, window, cx| {
                request_if_visible(&[fetch], bounds, window, cx);
            }))
        })
        .flex()
        .items_center()
        .bg(style.colors.bg_field)
        .type_style(style.typography.sm())
        .text_color(style.colors.text_tertiary)
        .child(div().min_w_0().truncate().child(image.alt.clone()))
}

/// The calm card of an image that cannot be shown: its alt text and a way to open it.
fn failed(image: &ViewImage, id: ElementId, style: &MediaStyle<'_>) -> AnyElement {
    let colors = style.colors;
    let action = image.link.as_ref().map(|link| open_label(link, style.host));
    let selector = format!("{id} failed");
    div()
        .id(id)
        .debug_selector(move || selector)
        .flex()
        .items_center()
        .gap(CARD_GAP)
        .min_w_0()
        .px(BOX_PADDING_X)
        .py_2()
        .rounded(metrics::RADIUS_MD)
        .bg(colors.bg_field)
        .type_style(style.typography.sm())
        .child(
            Icon::new(IconName::ImageOff)
                .size(metrics::ICON_MD)
                .color(colors.text_tertiary),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(colors.text_secondary)
                .child(image.alt.clone()),
        )
        .when_some(action, |card, action| {
            card.child(
                div()
                    .flex_none()
                    .text_color(colors.accent_text)
                    .child(action),
            )
        })
        .hover_fill(image.link.is_some().then_some(colors.field_hover))
        .when_some(image.link.clone(), |card, link| {
            card.cursor_pointer()
                .tooltip(Tooltip::builder(hover_target(image), None))
                .on_click(move |_, _, cx| crate::github_status::open_web(&link, cx))
        })
        .into_any_element()
}

/// "Open on GitHub" for a link to the text's host (or its subdomains and GitHub's content
/// hosts), else "Open in browser".
pub(super) fn open_label(link: &str, host: &str) -> &'static str {
    let on_github = Url::parse(link).is_ok_and(|url| {
        url.host_str().is_some_and(|name| {
            let within = |domain: &str| {
                name == domain
                    || name
                        .strip_suffix(domain)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            };
            within(host) || (host == "github.com" && within("githubusercontent.com"))
        })
    });
    if on_github {
        "Open on GitHub"
    } else {
        "Open in browser"
    }
}

/// What an attachment card shows.
pub(super) enum CardKind {
    /// A video GitHub plays.
    Video,
    /// Any other attached file, which GitHub shows as a link.
    File,
}

/// The card of an attached video or file: an icon, its name and what a click does; a click
/// opens `url` in the browser.
pub(super) fn attachment_card(
    kind: &CardKind,
    name: SharedString,
    url: SharedString,
    id: ElementId,
    style: &MediaStyle<'_>,
) -> AnyElement {
    let colors = style.colors;
    let (icon, what) = match kind {
        CardKind::Video => (IconName::CirclePlay, "Video · plays in your browser"),
        CardKind::File => (IconName::File, "File · opens in your browser"),
    };
    let open = url.clone();
    let selector = format!(
        "{id} {}",
        match kind {
            CardKind::Video => "video",
            CardKind::File => "file",
        }
    );
    div()
        .id(id)
        .debug_selector(move || selector)
        .flex()
        .items_center()
        .gap_3()
        .min_w_0()
        .px_3()
        .py_3()
        .rounded(metrics::RADIUS_LG)
        .bg(colors.bg_field)
        .cursor_pointer()
        .hover_fill(colors.field_hover)
        .tooltip(Tooltip::builder(url, None))
        .on_click(move |_, _, cx| crate::github_status::open_web(&open, cx))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(metrics::ICON_MD * 2.)
                .rounded(metrics::RADIUS_MD)
                .bg(colors.chip_fill)
                .child(
                    Icon::new(icon)
                        .size(metrics::ICON_MD)
                        .color(colors.icon_strong),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(div().truncate().text_color(colors.text_primary).child(name))
                .child(
                    div()
                        .type_style(style.typography.sm())
                        .text_color(colors.text_secondary)
                        .child(what),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_is_never_stretched_by_attributes_in_other_proportions() {
        let square = size(px(192.), px(192.));
        // The T3 Code README draws its 192-pixel logo at width="80" height="80".
        assert_eq!(
            fit_within(size(px(80.), px(80.)), square),
            size(px(80.), px(80.))
        );
        assert_eq!(
            fit_within(size(px(200.), px(50.)), square),
            size(px(50.), px(50.)),
            "a square logo asked to be 200 by 50 is 50 by 50, not squashed"
        );
        assert_eq!(
            fit_within(size(px(40.), px(300.)), size(px(120.), px(60.))),
            size(px(40.), px(20.)),
            "a wide badge asked to be tall stays wide"
        );
        let photo = size(px(1920.), px(1080.));
        assert_eq!(
            fit_within(size(px(960.), px(540.2)), photo),
            size(px(960.), px(540.2)),
            "a size in the image's own proportions is kept as asked"
        );
        assert_eq!(
            fit_within(size(px(10.), px(10.)), size(Pixels::ZERO, px(4.))),
            size(px(10.), px(10.))
        );
    }

    #[test]
    fn an_image_asks_for_its_attributes_then_its_own_proportions() {
        let photo = Some(size(px(1920.), px(1080.)));
        assert_eq!(
            natural_size(Some(800), Some(600), photo),
            Some(size(px(800.), px(600.))),
            "both attributes win, as in a browser"
        );
        assert_eq!(
            natural_size(Some(960), None, photo),
            Some(size(px(960.), px(540.)))
        );
        assert_eq!(
            natural_size(None, Some(32), Some(size(px(120.), px(64.)))),
            Some(size(px(60.), px(32.))),
            "a button drawn 32 tall"
        );
        assert_eq!(natural_size(None, None, photo), photo);
        assert_eq!(
            natural_size(Some(1675), Some(860), None),
            Some(size(px(1675.), px(860.))),
            "known before it loads: the box is reserved"
        );
        assert_eq!(natural_size(Some(300), None, None), None);
        assert_eq!(natural_size(Some(0), Some(0), None), None);
    }

    #[test]
    fn absurd_attributes_are_bounded_with_their_proportions() {
        let side = px(f32::from(u16::try_from(images::MAX_SIDE).unwrap()));
        assert_eq!(
            natural_size(Some(4_000_000_000), Some(2_000_000_000), None),
            Some(size(side, side / 2.))
        );
        assert_eq!(
            natural_size(Some(1), Some(4_000_000_000), None),
            None,
            "a sliver too thin to draw is not drawn"
        );
        let tall = natural_size(Some(1_000), Some(1_000_000), None).unwrap();
        assert_eq!(tall, size(side / 1_000., side));
    }

    /// Whenever the loading box's width is known, it is the width the
    /// loaded picture is measured at (`natural_size` of the picture, as the media table
    /// measures a loaded image), whatever the attributes: a reload after an eviction
    /// (`reserved` is the loaded size) and a first load with a `width` never move a column.
    #[test]
    fn a_known_loading_width_is_the_loaded_width() {
        let loaded = size(px(640.), px(480.));
        let attributes = [
            (None, None, None),
            (Some(230), None, None),
            (None, Some(200), None),
            (Some(230), Some(100), None),
            (None, None, Some(50)),
            (None, Some(200), Some(50)),
        ];
        for (width, height, width_percent) in attributes {
            let image = ViewImage {
                alt: "Screenshot".into(),
                source: "https://example.com/shot.png".into(),
                url: Some("https://example.com/shot.png".into()),
                link: None,
                width,
                height,
                width_percent,
                dark: None,
                light: None,
            };
            let at_load = natural_size(width, height, Some(loaded)).map(|shown| shown.width);
            assert_eq!(
                loading_width(&image, Some(loaded)),
                at_load,
                "{width:?} {height:?} {width_percent:?}: a reload keeps the loaded width"
            );
            if let Some(first) = loading_width(&image, None) {
                assert_eq!(
                    Some(first),
                    at_load,
                    "{width:?} {height:?} {width_percent:?}: a first load keeps its width"
                );
            }
        }
    }

    /// A linked image hovers as the link a click opens, not its source.
    #[test]
    fn hovering_an_image_shows_where_a_click_goes() {
        let image = |link: Option<&str>| ViewImage {
            alt: "Fix in Cursor".into(),
            source: "https://cursor.com/fix.png".into(),
            url: Some("https://cursor.com/fix.png".into()),
            link: link.map(SharedString::from),
            width: None,
            height: None,
            width_percent: None,
            dark: None,
            light: None,
        };
        assert_eq!(
            hover_target(&image(Some("https://evil.example/login"))),
            "https://evil.example/login"
        );
        assert_eq!(hover_target(&image(None)), "https://cursor.com/fix.png");
    }

    #[test]
    fn failed_images_open_on_github_or_in_the_browser() {
        let host = "github.com";
        assert_eq!(
            open_label("https://github.com/user-attachments/assets/1", host),
            "Open on GitHub"
        );
        assert_eq!(
            open_label("https://raw.githubusercontent.com/o/r/a.png", host),
            "Open on GitHub"
        );
        assert_eq!(
            open_label("https://i.imgur.com/a.png", host),
            "Open in browser"
        );
        assert_eq!(
            open_label("https://notgithub.com/a.png", host),
            "Open in browser"
        );
    }
}
