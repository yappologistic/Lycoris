//! The reactions row draws its emoji in colour.
//!
//! The emoji are bundled images, so a headless render with no emoji font draws them as a
//! desktop does. The test finds them by Noto's own colours: the yellow of the faces and
//! the red of the heart, which no theme token has.

use lycoris_store::ThemeSetting;
use serde_json::{Value, json};

use super::{can_render, save};

/// Whether `pixel` is the yellow of a Noto face.
fn is_face_yellow(pixel: image::Rgba<u8>) -> bool {
    let [red, green, blue, _] = pixel.0;
    red > 225 && (150..=225).contains(&green) && blue < 110
}

/// Whether `pixel` is the red of the Noto heart.
fn is_heart_red(pixel: image::Rgba<u8>) -> bool {
    let [red, green, blue, _] = pixel.0;
    red > 215 && green < 100 && blue < 100
}

/// The box around the pixels `wanted` picks in `image`, `None` when it picks none.
fn bounds_of(
    image: &image::RgbaImage,
    area: (std::ops::Range<u32>, std::ops::Range<u32>),
    wanted: fn(image::Rgba<u8>) -> bool,
) -> Option<(u32, u32, u32, u32)> {
    let mut found: Option<(u32, u32, u32, u32)> = None;
    for y in area.1 {
        for x in area.0.clone() {
            if wanted(*image.get_pixel(x, y)) {
                let (left, top, right, bottom) = found.unwrap_or((x, y, x, y));
                found = Some((left.min(x), top.min(y), right.max(x), bottom.max(y)));
            }
        }
    }
    found
}

/// The columns of `image` in `area` holding a pixel `wanted` picks, as runs of neighbours.
fn runs(
    image: &image::RgbaImage,
    area: (std::ops::Range<u32>, std::ops::Range<u32>),
    wanted: fn(image::Rgba<u8>) -> bool,
) -> Vec<std::ops::RangeInclusive<u32>> {
    let mut runs: Vec<std::ops::RangeInclusive<u32>> = Vec::new();
    for x in area.0 {
        if !area.1.clone().any(|y| wanted(*image.get_pixel(x, y))) {
            continue;
        }
        match runs.last_mut() {
            Some(run) if *run.end() + 1 == x => *run = *run.start()..=x,
            _ => runs.push(x..=x),
        }
    }
    runs
}

/// Issue #231 with 😄 😕 ❤️ on its description, the heart the viewer's own.
fn render(theme: ThemeSetting) -> image::RgbaImage {
    let mut value: Value = serde_json::from_str(&super::issues::rich_detail()).unwrap();
    value["response"]["body"]["data"]["repository"]["issue"]["reactionGroups"] = json!([
        { "content": "LAUGH", "viewerHasReacted": false, "reactors": { "totalCount": 4 } },
        { "content": "CONFUSED", "viewerHasReacted": false, "reactors": { "totalCount": 1 } },
        { "content": "HEART", "viewerHasReacted": true, "reactors": { "totalCount": 2 } }
    ]);
    super::issues::render_issue_from(theme, value.to_string())
}

#[test]
fn the_reactions_row_draws_its_emoji_in_colour() {
    if !can_render() {
        return;
    }
    for (name, theme) in [
        ("reactions-emoji-dark", ThemeSetting::Dark),
        ("reactions-emoji-light", ThemeSetting::Light),
    ] {
        let image = render(theme);
        save(name, &image);
        let whole = (0..image.width(), 0..image.height());

        // The two faces: the only yellow on the page, side by side, each an emoji wide.
        let faces = runs(&image, whole.clone(), is_face_yellow);
        assert_eq!(faces.len(), 2, "{name}: {faces:?} are not two yellow faces");
        for face in &faces {
            let width = face.end() - face.start() + 1;
            assert!(
                (9..=16).contains(&width),
                "{name}: the yellow at x {face:?} is not a face"
            );
        }
        let (_, top, right, bottom) = bounds_of(&image, whole, is_face_yellow)
            .unwrap_or_else(|| panic!("{name}: no yellow face is drawn"));
        assert!(bottom - top < 16, "{name}: the faces are not on one row");

        // The heart: on the faces' row in the next pill, one red shape an emoji wide and
        // high (a label's red dot elsewhere on the page is neither there nor that large).
        let next_pill = (right + 1..right + 60, top.saturating_sub(4)..bottom + 4);
        let (left, top, right, bottom) = bounds_of(&image, next_pill, is_heart_red)
            .unwrap_or_else(|| panic!("{name}: no red heart follows the faces"));
        let (width, height) = (right - left + 1, bottom - top + 1);
        assert!(
            (10..=16).contains(&width) && (9..=16).contains(&height),
            "{name}: the red at ({left}, {top}) is {width} × {height}, not a heart"
        );
    }
}
