//! The stage an image is drawn on: a box that fills its place in the layout, with the
//! picture scaled down to fit (never up), centred, over a checkerboard (04 l.989: `bg_inset`
//! and `hover_panel` squares) that shows through transparent pixels.
//!
//! The stage's size comes from the layout alone and the picture's box from its natural size
//! (read from the image's header before GPUI decodes it), so the box is drawn at its final
//! size in the first frame, empty until the decoded pixels land in it: nothing moves when
//! they do. Compare modes draw two pictures on one stage at one scale: swipe clips the new
//! one to the right of a handle, onion skin draws it over the old one with an opacity.
//!
//! Painting a loaded picture inside what the window shows counts it as drawn for the media
//! pipeline's memory budget (`markdown::touch`), as Markdown images do.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Hsla, IntoElement, ObjectFit,
    ParentElement as _, Pixels, Size, Styled as _, StyledImage as _, Window, canvas, div, fill,
    img, point, size,
};
use lycoris_theme::metrics;

use crate::markdown::{Picture, animated_image, stream_image, touch};

/// The side of a checkerboard square (8 px).
fn checker_side() -> Pixels {
    metrics::IMAGE_CHECKER_SQUARE
}

/// How many draws of picture boxes are kept for [`DrawnBox`] checks.
const MAX_DRAWN: usize = 64;

/// One picture on a stage.
#[derive(Clone)]
pub(super) struct Layer {
    /// The media pipeline's key, counted as drawn while painted on screen.
    pub(super) key: String,
    pub(super) picture: Picture,
    /// 1 for opaque; onion skin draws the new picture lighter.
    pub(super) opacity: f32,
    /// The part of the stage's picture box it is drawn in, as fractions of its width:
    /// swipe draws the new picture right of the handle only.
    pub(super) clip: (f32, f32),
}

impl Layer {
    /// `picture` under `key`, opaque and whole.
    pub(super) fn new(key: String, picture: Picture) -> Layer {
        Layer {
            key,
            picture,
            opacity: 1.,
            clip: (0., 1.),
        }
    }
}

/// A picture box as it was painted: what the layout-jump check reads.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawnBox {
    /// The media pipeline's key of the picture.
    pub key: String,
    /// Where its box was painted.
    pub bounds: Bounds<Pixels>,
    /// Whether GPUI had decoded its pixels by then.
    pub decoded: bool,
}

/// Where the last stage put its pictures, and the boxes painted lately.
#[derive(Clone, Default)]
pub(super) struct StageReport {
    /// The box of the stage's pictures (their common box in compare modes).
    pub(super) picture: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The last [`MAX_DRAWN`] picture boxes painted.
    pub(super) drawn: Rc<RefCell<Vec<DrawnBox>>>,
}

/// The colours of the checkerboard.
#[derive(Clone, Copy)]
pub(super) struct Checker {
    pub(super) base: Hsla,
    pub(super) square: Hsla,
}

/// `natural` scaled down to fit `within` (never up), centred, on whole pixels: two pictures
/// of one height on one stage share their top and bottom rows exactly, so neither peeks out
/// from under the other.
pub(super) fn fit(natural: Size<Pixels>, within: Bounds<Pixels>) -> Bounds<Pixels> {
    if natural.width <= Pixels::ZERO || natural.height <= Pixels::ZERO {
        return Bounds::new(within.center(), Size::default());
    }
    let scale = (within.size.width / natural.width)
        .min(within.size.height / natural.height)
        .min(1.);
    let shown = size(
        (natural.width * scale).round(),
        (natural.height * scale).round(),
    );
    Bounds::new(
        point(
            (within.origin.x + (within.size.width - shown.width) / 2.).round(),
            (within.origin.y + (within.size.height - shown.height) / 2.).round(),
        ),
        shown,
    )
}

/// A stage filling its parent with `layers` drawn at one scale (module docs). The common
/// box is the smallest that holds every layer at its natural size; each layer is centred in
/// it.
/// `handle` draws swipe's handle at that fraction of the common box, in that colour.
pub(super) fn stage(
    layers: Vec<Layer>,
    checker: Checker,
    handle: Option<(f32, Hsla)>,
    report: StageReport,
) -> impl IntoElement {
    let paint_layers = layers.clone();
    canvas(
        move |bounds, window, cx| prepaint(&layers, bounds, &report, window, cx),
        move |_, prepainted: Prepainted, window, cx| {
            paint(&paint_layers, prepainted, checker, handle, window, cx);
        },
    )
    .size_full()
}

/// The stage laid out: the common picture box and each layer's element and box.
struct Prepainted {
    common: Option<Bounds<Pixels>>,
    layers: Vec<(AnyElement, Bounds<Pixels>, Bounds<Pixels>)>,
}

fn prepaint(
    layers: &[Layer],
    bounds: Bounds<Pixels>,
    report: &StageReport,
    window: &mut Window,
    cx: &mut App,
) -> Prepainted {
    let union = layers
        .iter()
        .fold(Size::<Pixels>::default(), |union, layer| {
            size(
                union.width.max(layer.picture.size.width),
                union.height.max(layer.picture.size.height),
            )
        });
    if layers.is_empty() || union.width <= Pixels::ZERO || union.height <= Pixels::ZERO {
        report.picture.set(None);
        return Prepainted {
            common: None,
            layers: Vec::new(),
        };
    }
    let common = fit(union, bounds);
    report.picture.set(Some(common));
    let scale = common.size.width / union.width;
    let mut drawn = report.drawn.borrow_mut();
    let prepared = layers
        .iter()
        .map(|layer| {
            let natural = layer.picture.size;
            let shown = fit(size(natural.width * scale, natural.height * scale), common);
            let clip = Bounds::from_corners(
                point(
                    common.origin.x + common.size.width * layer.clip.0,
                    common.origin.y,
                ),
                point(
                    common.origin.x + common.size.width * layer.clip.1,
                    common.bottom_right().y,
                ),
            );
            if drawn.len() >= MAX_DRAWN {
                drawn.remove(0);
            }
            drawn.push(DrawnBox {
                key: layer.key.clone(),
                bounds: shown,
                decoded: layer
                    .picture
                    .image
                    .clone()
                    .get_render_image(window, cx)
                    .is_some(),
            });
            let mut element = picture_element(layer);
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                element.prepaint_as_root(
                    shown.origin,
                    size(
                        AvailableSpace::Definite(shown.size.width),
                        AvailableSpace::Definite(shown.size.height),
                    ),
                    window,
                    cx,
                );
            });
            (element, shown, clip)
        })
        .collect();
    Prepainted {
        common: Some(common),
        layers: prepared,
    }
}

/// The element drawing `layer`'s picture filling its box: GPUI's `img`, or the animation
/// player for an animated GIF or WebP (one wake per window, only while visible): the
/// streaming one for an animation too long to keep decoded, as the Markdown view does.
fn picture_element(layer: &Layer) -> AnyElement {
    let picture = &layer.picture;
    let content = if let Some(source) = &picture.stream {
        stream_image(source.clone(), picture.image.clone(), metrics::RADIUS_NONE).into_any_element()
    } else if picture.frames > 1 {
        animated_image(picture.image.clone(), metrics::RADIUS_NONE).into_any_element()
    } else {
        img(picture.image.clone())
            .size_full()
            .object_fit(ObjectFit::Fill)
            .into_any_element()
    };
    div()
        .size_full()
        .opacity(layer.opacity)
        .child(content)
        .into_any_element()
}

fn paint(
    layers: &[Layer],
    prepainted: Prepainted,
    checker: Checker,
    handle: Option<(f32, Hsla)>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(common) = prepainted.common else {
        return;
    };
    paint_checker(common, checker, window);
    let visible = window.content_mask().bounds;
    for (layer, (mut element, shown, clip)) in layers.iter().zip(prepainted.layers) {
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            element.paint(window, cx);
        });
        if visible.intersects(&shown) {
            touch(&layer.key, cx);
        }
    }
    if let Some((fraction, color)) = handle {
        let width = metrics::HAIRLINE * 2.;
        let x = common.origin.x + common.size.width * fraction - width / 2.;
        window.paint_quad(fill(
            Bounds::new(point(x, common.origin.y), size(width, common.size.height)),
            color,
        ));
    }
}

/// The checkerboard over `bounds`: the base colour, then every other square, only where
/// the window shows it.
fn paint_checker(bounds: Bounds<Pixels>, checker: Checker, window: &mut Window) {
    let side = checker_side();
    window.paint_quad(fill(bounds, checker.base));
    let Some(visible) = Some(bounds.intersect(&window.content_mask().bounds))
        .filter(|visible| visible.size.width > Pixels::ZERO && visible.size.height > Pixels::ZERO)
    else {
        return;
    };
    let first_column = ((visible.origin.x - bounds.origin.x) / side)
        .floor()
        .max(0.);
    let first_row = ((visible.origin.y - bounds.origin.y) / side)
        .floor()
        .max(0.);
    let mut row = first_row;
    loop {
        let top = bounds.origin.y + side * row;
        if top >= visible.bottom_right().y {
            break;
        }
        let mut column = first_column;
        loop {
            let left = bounds.origin.x + side * column;
            if left >= visible.bottom_right().x {
                break;
            }
            if (row + column) % 2. > 0.5 {
                let square = Bounds::from_corners(point(left, top), point(left + side, top + side))
                    .intersect(&bounds);
                window.paint_quad(fill(square, checker.square));
            }
            column += 1.;
        }
        row += 1.;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    fn stage_box() -> Bounds<Pixels> {
        Bounds::new(point(px(10.), px(20.)), size(px(400.), px(300.)))
    }

    #[test]
    fn a_small_picture_keeps_its_size_and_is_centred() {
        let shown = fit(size(px(64.), px(32.)), stage_box());
        assert_eq!(shown.size, size(px(64.), px(32.)), "never scaled up");
        assert_eq!(shown.origin, point(px(10. + 168.), px(20. + 134.)));
    }

    /// One layer on a 200 × 200 stage.
    struct OneLayer {
        layer: Layer,
    }

    impl gpui::Render for OneLayer {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<'_, Self>) -> impl IntoElement {
            let checker = Checker {
                base: gpui::black(),
                square: gpui::white(),
            };
            div().size(px(200.)).child(stage(
                vec![self.layer.clone()],
                checker,
                None,
                StageReport::default(),
            ))
        }
    }

    /// An animation too long to keep decoded (`Picture::stream`) plays on the stage from
    /// its ring of frames, as in the Markdown view; it no longer stays on its first frame.
    #[gpui::test]
    fn a_streamed_animation_plays_on_the_stage(cx: &mut gpui::TestAppContext) {
        let bytes = crate::markdown::test_counting_gif(32, 24, 20, 5, false);
        let (source, still) = crate::markdown::test_stream(&bytes);
        let picture = Picture {
            image: still,
            size: size(px(32.), px(24.)),
            frames: 20,
            stream: Some(source.clone()),
        };
        let layer = Layer::new("https://example.com/long.gif".to_owned(), picture);
        let (_, cx) = cx.add_window_view(|_, _| OneLayer { layer });
        cx.update(|window, _| window.activate_window());
        for _ in 0..2 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        assert!(
            cx.update(|_, cx| crate::markdown::stream_playing(&source, cx)),
            "the stage's paint started the stream's player"
        );
    }

    #[test]
    fn a_large_picture_scales_down_with_its_proportions() {
        let wide = fit(size(px(1600.), px(400.)), stage_box());
        assert_eq!(wide.size, size(px(400.), px(100.)));
        let tall = fit(size(px(300.), px(1200.)), stage_box());
        assert_eq!(tall.size, size(px(75.), px(300.)));
        assert_eq!(
            fit(size(px(0.), px(10.)), stage_box()).size,
            Size::default(),
            "a picture without a size has no box"
        );
    }
}
