//! `BoundedImageCache`: decoded images stay within the budget, the least recently drawn going
//! first, a failed load is asked again once its wait is over, and failures past their wait
//! are not kept. Avatars draw through the cache shared with them wherever they are drawn.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Context, Entity, ImageAssetLoader, IntoElement, Render, Resource, Styled as _, TestAppContext,
    VisualTestContext, Window, deferred, div, img, prelude::*, px, uniform_list,
};
use lycoris_ui::{Avatar, BoundedImageCache};

/// A 16×16 picture decodes to 1 KiB (four bytes a pixel).
const DECODED: usize = 16 * 16 * 4;
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// Draws the one picture at `shown` through `cache`.
struct Picture {
    cache: Entity<BoundedImageCache>,
    shown: PathBuf,
}

impl Render for Picture {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size(px(64.)).child(
            img(Arc::<Path>::from(self.shown.as_path()))
                .size(px(16.))
                .image_cache(&self.cache),
        )
    }
}

fn write_png(path: &Path, shade: u8) -> image::ImageResult<()> {
    image::RgbImage::from_pixel(16, 16, image::Rgb([shade, shade, shade])).save(path)
}

fn show(view: &Entity<Picture>, path: &Path, cx: &mut VisualTestContext) {
    let path = path.to_owned();
    view.update(cx, |view, cx| {
        view.shown = path;
        cx.notify();
    });
    cx.run_until_parked();
}

fn picture_window<'a>(
    budget: usize,
    first: &Path,
    cx: &'a mut TestAppContext,
) -> (
    Entity<BoundedImageCache>,
    Entity<Picture>,
    &'a mut VisualTestContext,
) {
    let cache = cx.update(|cx| BoundedImageCache::new(budget, RETRY_AFTER, cx));
    let shown = first.to_owned();
    let held = cache.clone();
    let (view, cx) = cx.add_window_view(move |_, _| Picture { cache: held, shown });
    cx.run_until_parked();
    (cache, view, cx)
}

#[gpui::test]
fn decoded_pictures_stay_within_the_budget_oldest_drawn_first(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = (0..4u8)
        .map(|index| {
            let path = dir.path().join(format!("{index}.png"));
            write_png(&path, index * 40).unwrap();
            path
        })
        .collect();
    // Room for two pictures, not three.
    let (cache, view, cx) = picture_window(DECODED * 2 + DECODED / 2, &paths[0], cx);
    assert_eq!(cache.read_with(cx, |cache, _| cache.bytes()), DECODED);
    for path in &paths[1..] {
        show(&view, path, cx);
        let bytes = cache.read_with(cx, |cache, _| cache.bytes());
        assert!(bytes <= DECODED * 2, "{bytes} bytes held");
    }
    assert_eq!(cache.read_with(cx, |cache, _| cache.len()), 2);
    // The newest stays: drawing it again loads nothing.
    show(&view, &paths[3], cx);
    assert_eq!(cache.read_with(cx, |cache, _| cache.bytes()), DECODED * 2);
}

#[gpui::test]
fn a_failed_picture_is_asked_again_after_the_wait(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("later.png");
    let (cache, view, cx) = picture_window(DECODED * 8, &missing, cx);
    assert_eq!(
        cache.read_with(cx, |cache, _| cache.bytes()),
        0,
        "nothing to load yet"
    );

    // The picture appears (the network came back), but the failure is kept until the wait ends.
    write_png(&missing, 200).unwrap();
    show(&view, &missing, cx);
    assert_eq!(cache.read_with(cx, |cache, _| cache.bytes()), 0);
    cx.executor().advance_clock(RETRY_AFTER / 2);
    show(&view, &missing, cx);
    assert_eq!(cache.read_with(cx, |cache, _| cache.bytes()), 0);

    cx.executor().advance_clock(RETRY_AFTER);
    show(&view, &missing, cx);
    assert_eq!(cache.read_with(cx, |cache, _| cache.bytes()), DECODED);
}

/// Failures are not kept for the session. A new failure drops those whose wait is
/// over (each would load again on its next draw), and keeps those still waiting.
#[gpui::test]
fn failures_past_their_wait_are_dropped_by_the_next_failure(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let missing = |name: &str| dir.path().join(name);
    let (cache, view, cx) = picture_window(DECODED * 8, &missing("0.png"), cx);
    for name in ["1.png", "2.png"] {
        show(&view, &missing(name), cx);
    }
    assert_eq!(cache.read_with(cx, |cache, _| cache.len()), 3);

    cx.executor().advance_clock(RETRY_AFTER / 2);
    show(&view, &missing("3.png"), cx);
    assert_eq!(
        cache.read_with(cx, |cache, _| cache.len()),
        4,
        "failures still waiting are kept"
    );
    cx.executor().advance_clock(RETRY_AFTER / 2);
    show(&view, &missing("4.png"), cx);
    assert_eq!(
        cache.read_with(cx, |cache, _| cache.len()),
        2,
        "the three failures past their wait are gone; 3.png and 4.png wait"
    );
}

/// Where a [`Person`]'s avatar is drawn.
#[derive(Clone, Copy)]
enum Place {
    /// In the window's element tree.
    Tree,
    /// In a layer drawn after the tree, as a menu's or a picker's rows are.
    Deferred,
    /// In a list row, laid out while the list is prepainted.
    ListRow,
}

/// Draws one person's avatar at `place`, through `own` when it has one.
struct Person {
    picture: PathBuf,
    place: Place,
    own: Option<Entity<BoundedImageCache>>,
}

impl Render for Person {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let mut avatar = Avatar::new("ada").image(Arc::<Path>::from(self.picture.as_path()));
        if let Some(own) = &self.own {
            avatar = avatar.image_cache(own);
        }
        div().size(px(200.)).map(|page| match self.place {
            Place::Tree => page.child(avatar),
            Place::Deferred => page.child(deferred(avatar)),
            Place::ListRow => page
                .child(uniform_list("people", 1, move |_, _, _| vec![avatar.clone()]).size_full()),
        })
    }
}

/// Whether GPUI's own session-long image cache holds `picture`.
fn held_for_the_session(picture: &Path, cx: &mut VisualTestContext) -> bool {
    let source = Resource::Path(Arc::from(picture));
    cx.update(|_, cx| cx.fetch_asset::<ImageAssetLoader>(&source))
        .is_some()
}

/// An avatar finds the shared cache itself, so it is bounded wherever it is drawn: in the
/// window's tree, in a deferred layer and in a list row, the two places a cache provided to
/// the tree does not reach. A cache of its own still wins.
#[gpui::test]
fn an_avatar_draws_through_the_shared_cache_wherever_it_is_drawn(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = (0..4u8)
        .map(|index| {
            let path = dir.path().join(format!("{index}.png"));
            write_png(&path, index * 40).unwrap();
            path
        })
        .collect();
    let shared = cx.update(|cx| {
        assert!(BoundedImageCache::of_avatars(cx).is_none());
        let shared = BoundedImageCache::new(DECODED * 8, RETRY_AFTER, cx);
        BoundedImageCache::share_with_avatars(&shared, cx);
        shared
    });
    let picture = paths[0].clone();
    let (view, cx) = cx.add_window_view(move |_, _| Person {
        picture,
        place: Place::Tree,
        own: None,
    });
    cx.run_until_parked();
    assert_eq!(shared.read_with(cx, |cache, _| cache.bytes()), DECODED);

    for (index, place) in [(1, Place::Deferred), (2, Place::ListRow)] {
        view.update(cx, |view, cx| {
            view.picture.clone_from(&paths[index]);
            view.place = place;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            shared.read_with(cx, |cache, _| cache.bytes()),
            DECODED * (index + 1),
            "picture {index} is in the shared cache"
        );
    }
    for path in &paths[..3] {
        assert!(
            !held_for_the_session(path, cx),
            "{} is held by GPUI as well",
            path.display()
        );
    }

    let own = cx.update(|_, cx| BoundedImageCache::new(DECODED * 8, RETRY_AFTER, cx));
    view.update(cx, |view, cx| {
        view.picture.clone_from(&paths[3]);
        view.place = Place::Tree;
        view.own = Some(own.clone());
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(own.read_with(cx, |cache, _| cache.bytes()), DECODED);
    assert_eq!(shared.read_with(cx, |cache, _| cache.len()), 3);
}
