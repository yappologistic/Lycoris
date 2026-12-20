//! Avatars: the app gives GPUI an HTTP client at start, so an avatar URL loads as an image
//! through the app's image transport (GPUI's default client fetches nothing) and lands in the
//! GitHub cache's avatar directory, from where a later load is served without a request.
//! Decoded, avatars stay within the app's one avatar cache wherever they are drawn.

use std::io::Cursor;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::http_client::http::{HeaderMap, StatusCode};
use gpui::{
    Context, ImageAssetLoader, IntoElement, ParentElement as _, Render, Resource, SharedUri,
    Styled as _, TestAppContext, Window, div, prelude::FluentBuilder as _,
};
use lycoris_github::{Request, Response, Transport, TransportError};
use lycoris_store::{CacheDb, Paths};
use lycoris_ui::Avatar;
use parking_lot::Mutex;

use crate::support::test_services;

const AVATAR: &str = "https://avatars.githubusercontent.com/u/9919?s=64";

/// A PNG of `width` × `height` pixels.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(width, height, image::Rgba([200, 80, 40, 255]))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

/// Serves one PNG at [`AVATAR`] and a 404 for anything else, recording every URL asked for.
#[derive(Default)]
struct AvatarServer {
    asked: Mutex<Vec<String>>,
}

impl Transport for AvatarServer {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        let url = request.url().to_string();
        self.asked.lock().push(url.clone());
        let (status, body) = if url == AVATAR {
            (StatusCode::OK, png(3, 2))
        } else {
            (StatusCode::NOT_FOUND, Vec::new())
        };
        futures::future::ready(Ok(Response {
            status,
            headers: HeaderMap::new(),
            body: body.into(),
        }))
        .boxed()
    }
}

/// Loads [`AVATAR`] the way an `img` element does and returns the decoded image's size.
fn load_avatar(cx: &mut TestAppContext) -> (i32, i32) {
    let source = Resource::Uri(SharedUri::from(AVATAR));
    // A fresh load: the first call starts it, and once the executor has run it the result
    // is kept in GPUI's asset cache.
    cx.update(|cx| cx.remove_asset::<ImageAssetLoader>(&source));
    let started = cx.update(|cx| cx.fetch_asset::<ImageAssetLoader>(&source));
    assert!(started.is_none(), "the image is fetched in the background");
    cx.run_until_parked();
    let image = cx
        .update(|cx| cx.fetch_asset::<ImageAssetLoader>(&source))
        .expect("the load finished")
        .expect("the avatar decodes as an image");
    let size = image.size(0);
    (size.width.0, size.height.0)
}

#[gpui::test]
fn an_avatar_url_loads_as_an_image_through_the_app_image_transport(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::under(root.path());
    let server = Arc::new(AvatarServer::default());
    cx.update(|cx| {
        let mut services = test_services(Some(paths.clone()), None, cx);
        services.images = server.clone();
        lycoris_app::init(services, cx);
    });

    assert_eq!(load_avatar(cx), (3, 2));

    assert_eq!(
        *server.asked.lock(),
        [AVATAR],
        "one request, to the avatar URL"
    );
    let cached = CacheDb::open(&paths).unwrap().avatar_dir().to_owned();
    let files: Vec<_> = std::fs::read_dir(&cached)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "the image is cached: {files:?}");
    assert_eq!(std::fs::read(&files[0]).unwrap(), png(3, 2));

    // Loaded again (a later run, or after GPUI dropped it), it comes from the disk cache.
    assert_eq!(load_avatar(cx), (3, 2));
    assert_eq!(server.asked.lock().len(), 1, "no second request");
}

/// A picture this wide and high decodes to 256 KiB, so the avatar cache has room for 64.
const WIDE: u32 = 256;
const WIDE_DECODED: usize = (WIDE * WIDE * 4) as usize;
/// How many people a page of [`People`] shows.
const PAGE: usize = 20;

/// Answers every address with one [`WIDE`] picture, as a server that ignores the size asked
/// for would, recording the addresses.
struct WidePictures {
    picture: Vec<u8>,
    asked: Mutex<Vec<String>>,
}

impl Transport for WidePictures {
    fn send(&self, request: Request) -> BoxFuture<'static, Result<Response, TransportError>> {
        self.asked.lock().push(request.url().to_string());
        futures::future::ready(Ok(Response {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            body: self.picture.clone().into(),
        }))
        .boxed()
    }
}

/// One page of people: [`PAGE`] avatars from `first` on, in the window's element tree or in
/// a layer drawn deferred, as a picker's or a menu's are.
struct People {
    first: usize,
    deferred: bool,
}

impl Render for People {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let avatars = div()
            .flex()
            .flex_wrap()
            .children((self.first..self.first + PAGE).map(|person| {
                Avatar::new(format!("person-{person}")).image(format!(
                    "https://avatars.githubusercontent.com/u/{person}?v=4"
                ))
            }));
        div().size_full().map(|page| {
            if self.deferred {
                page.child(gpui::deferred(avatars))
            } else {
                page.child(avatars)
            }
        })
    }
}

/// Avatars outside History were kept for the whole session: every person a list, a
/// conversation or a picker ever showed stayed decoded. They draw through the app's one
/// avatar cache now, wherever they are drawn, so 300 people shown page after page hold no
/// more than its budget, and each picture is asked for at the size drawn.
#[gpui::test]
fn avatars_drawn_anywhere_stay_within_the_avatar_cache_budget(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = Arc::new(WidePictures {
        picture: png(WIDE, WIDE),
        asked: Mutex::default(),
    });
    cx.update(|cx| {
        let mut services = test_services(Some(Paths::under(root.path())), None, cx);
        services.images = server.clone();
        lycoris_app::init(services, cx);
    });
    let cache = cx.update(lycoris_app::avatar_images::images);
    let budget = lycoris_app::avatar_images::DECODED_BUDGET;
    let people = 300;
    assert!(
        people * WIDE_DECODED > 4 * budget,
        "the people shown would take several budgets if they were all kept"
    );

    let (view, cx) = cx.add_window_view(|_, _| People {
        first: 0,
        deferred: false,
    });
    cx.run_until_parked();
    for page in 0..people / PAGE {
        view.update(cx, |view, cx| {
            view.first = page * PAGE;
            // Every other page is drawn the way a picker's rows are.
            view.deferred = page % 2 == 1;
            cx.notify();
        });
        cx.run_until_parked();
        let (bytes, held) = cache.read_with(cx, |cache, _| (cache.bytes(), cache.len()));
        assert!(
            bytes <= budget,
            "page {page}: {bytes} bytes of avatars held"
        );
        assert!(
            held >= PAGE,
            "page {page}: the avatars on screen are in the cache ({held} held)"
        );
    }
    let (bytes, held) = cache.read_with(cx, |cache, _| (cache.bytes(), cache.len()));
    assert_eq!(bytes, held * WIDE_DECODED, "every picture held is loaded");
    assert_eq!(
        held,
        budget / WIDE_DECODED,
        "the cache is full and no fuller: the people shown first were let go"
    );

    // A 20-pixel avatar on the test window's display (scale 2) is 40 device pixels. Loads
    // finish in any order.
    let mut asked = server.asked.lock().clone();
    asked.sort();
    let mut expected: Vec<String> = (0..people)
        .map(|person| format!("https://avatars.githubusercontent.com/u/{person}?v=4&s=40"))
        .collect();
    expected.sort();
    assert_eq!(
        asked, expected,
        "each picture is asked for once, at the size drawn"
    );
}
