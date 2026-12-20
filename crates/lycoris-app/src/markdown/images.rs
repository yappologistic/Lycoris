//! Images in Markdown bodies: loaded through the app's GitHub client from
//! where [`ImageSources`](super::sources::ImageSources) says (GitHub's proxy, never the image's
//! own host), checked before GPUI decodes them, kept within a memory budget, and never
//! fetched on the UI thread.
//!
//! [`known`] answers at once with what is known ([`ImageState`]), and [`request`] starts a
//! download; the view requests an image only once its place is painted on screen, so
//! images never scrolled into view are never fetched. Windows redraw when downloads land,
//! once for every batch that lands together. The token goes only to the
//! host's own `user-attachments` (see `Client::comment_image`). A URL that cannot be shown
//! is [`ImageState::Failed`] and not asked for again (the view draws a calm
//! placeholder with the alt text and a way to open it on GitHub): the download failed, more
//! than [`MAX_IMAGE_BYTES`] encoded, not a PNG, JPEG, GIF, WebP, ICO, BMP or SVG, wider or
//! taller than [`MAX_SIDE`], or more than [`MAX_DECODED_BYTES`] once decoded. Every frame of an
//! animation counts, because GPUI keeps them all: an animation over the limit whose first
//! frame is within it (a screen recording saved as a GIF: 120 frames of 560 × 800 decode to
//! 205 MB) is not decoded whole. It is kept encoded and played a few frames at a time
//! ([`Picture::stream`]), and what that holds is what counts: the encoded bytes, the first
//! frame, the player's ring of three and the decoder's canvas
//! ([`Source::held_bytes`]). When even that is over [`MAX_DECODED_BYTES`] (a frame of
//! about 9.6 MB or more, so never one over 16 MB), or the file cannot be decoded frame by
//! frame, it shows its first frame, still, rather than failing. Bytes are checked, SVGs
//! drawn and such first frames decoded on the background executor; GPUI decodes rasters on
//! its own background executor the first time one is drawn.
//!
//! An SVG (a status badge, a bot's icon) is checked and drawn to pixels by
//! [`svg`](super::svg) at the scale of the window that first asks for it, and those pixels
//! count against the same limits; it draws at the size the SVG asks for
//! ([`Picture::size`]), whatever its pixel count.
//!
//! # Memory
//!
//! GPUI decodes an image the first time it is laid out, at full size whatever box it draws
//! in, and keeps the decoded frames in its asset cache, and a copy in each window's texture
//! atlas, until told to drop them. The budget therefore counts decoded bytes
//! ([`DECODED_BUDGET`]), and evicting an image drops all three: the encoded bytes here, the
//! decoded frames and the atlas tiles. An image counts as drawn only when it is painted
//! inside what a window shows ([`touch`]), not merely because its text was rendered, so the
//! screenshots of a long description scrolled past are evicted like rows of a list. The
//! least recently drawn images go first, but never one drawn since the download before
//! last: a comment showing more than the budget at once then stays over it rather than
//! downloading its own images over and over.
//!
//! Over the budget is allowed, up to a hard cap ([`DECODED_CAP`]): no download starts
//! while the images held, plus those on their way, could pass it, and an image that lands
//! with no room is not kept (one comment of 700 one-pixel `<img>`s of a 48 MB-decoded PNG
//! each would otherwise ask for 33 GB). Such an image, like an evicted one, waits: it draws
//! as loading in the box it had, and is fetched again when it is next drawn on screen and
//! there is room, which drawing it makes by evicting images not drawn since the last time
//! room was asked for. Failed URLs and the boxes of waiting images are remembered only up to
//! [`MAX_REMEMBERED`] each; past that they are forgotten together, and asked for again when
//! next drawn.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::http_client::Url;
use gpui::{App, AppContext as _, Global, Image, ImageFormat, Pixels, Size, Task, px, size};
use lycoris_git::RemoteRepo;
use lycoris_github::MAX_IMAGE_BYTES;

use super::image_frames::Source;
use super::image_size::{ImageSize, image_size};
use super::svg;
use crate::AppState;

/// The widest or tallest image drawn, in pixels: the texture size every GPU supports.
pub(crate) const MAX_SIDE: u32 = 8192;

/// The most memory one image may take once decoded: a 4K screenshot fits, a 5K one or a
/// long animation does not.
pub(crate) const MAX_DECODED_BYTES: u64 = 48 * 1024 * 1024;

/// How many decoded bytes of images stay in memory.
pub(crate) const DECODED_BUDGET: u64 = 64 * 1024 * 1024;

/// The most decoded bytes of images held at once, however recently they were drawn.
pub(crate) const DECODED_CAP: u64 = 4 * DECODED_BUDGET;

/// What each download on its way is assumed to add once decoded, when deciding whether
/// another may start: a screenshot's worth. One that turns out larger and finds no room
/// waits ([`State::Waiting`]).
const IN_FLIGHT_ESTIMATE: u64 = 4 * 1024 * 1024;

/// The most frames of an animation GPUI is given to keep; a longer one is played from a
/// few frames at a time ([`Picture::stream`]).
pub(crate) const MAX_FRAMES: u32 = 2_000;

/// How many URLs that cannot be shown, and how many boxes of waiting images, are
/// remembered.
const MAX_REMEMBERED: usize = 1024;

enum State {
    /// Being downloaded; dropping the task cancels the download.
    Loading {
        _download: Task<()>,
    },
    Loaded(Loaded),
    /// Evicted, or downloaded when there was no room: fetched again when next drawn on
    /// screen with room. `size` is the size it had, which its box keeps meanwhile.
    Waiting {
        size: Size<Pixels>,
    },
    Unavailable,
}

/// A loaded image and the size it draws at.
#[derive(Clone, Debug)]
pub(crate) struct Picture {
    /// The encoded image GPUI decodes and draws.
    pub(crate) image: Arc<Image>,
    /// Its natural size in logical pixels: a raster image's pixel count, an SVG's own size
    /// (drawn at more pixels on a high-density display).
    pub(crate) size: Size<Pixels>,
    /// How many frames `image` has: more than one for an animated GIF or WebP.
    pub(crate) frames: u32,
    /// The whole animation, kept encoded, when it is too long for GPUI to keep decoded:
    /// `image` is then its first frame, which is all that anything but the Markdown view's
    /// player (`view/media/stream.rs`) draws.
    pub(crate) stream: Option<Arc<Source>>,
}

/// What can be drawn for an image now.
#[derive(Clone, Debug)]
pub(crate) enum ImageState {
    /// Not loaded yet (or no account is signed in to load it with yet).
    Loading,
    Ready(Picture),
    /// It cannot be shown: the download failed or the image broke a limit.
    Failed,
}

/// An image in memory.
struct Loaded {
    picture: Picture,
    /// What GPUI holds once it is decoded.
    decoded: u64,
    /// The generation it was last drawn in (or loaded in).
    drawn: u64,
}

/// The app's images, by the URL they were fetched from.
#[derive(Default)]
struct Images {
    states: HashMap<String, State>,
    /// The decoded bytes of every loaded image.
    decoded: u64,
    /// Downloads on their way.
    in_flight: u64,
    /// Advances with every image stored and every time room is made; draws are stamped
    /// with it.
    generation: u64,
    /// How many states are [`State::Unavailable`].
    failed: usize,
    /// How many states are [`State::Waiting`].
    waiting: usize,
    /// Whether a redraw of every window is already due for downloads that landed.
    refresh_due: bool,
    /// Whether making room is already due for downloads that found none.
    room_due: bool,
}

impl Global for Images {}

impl Images {
    /// What can be drawn for `url` now, or `None` when it should be fetched: never asked
    /// for, or waiting for room.
    fn shown(&self, url: &str) -> Option<ImageState> {
        match self.states.get(url)? {
            State::Loaded(loaded) => Some(ImageState::Ready(loaded.picture.clone())),
            State::Unavailable => Some(ImageState::Failed),
            State::Loading { .. } => Some(ImageState::Loading),
            State::Waiting { .. } => None,
        }
    }

    /// Stamps `url` as drawn now, when it is loaded.
    fn touch(&mut self, url: &str) {
        if let Some(State::Loaded(loaded)) = self.states.get_mut(url) {
            loaded.drawn = self.generation;
        }
    }

    /// Whether another download may start under `cap`: the images held, those on their way
    /// (estimated) and the largest image allowed still fit.
    fn has_room(&self, cap: u64) -> bool {
        self.decoded
            .saturating_add(self.in_flight.saturating_mul(IN_FLIGHT_ESTIMATE))
            .saturating_add(MAX_DECODED_BYTES)
            <= cap
    }

    /// Stores a downloaded image (or that `url` cannot be shown) and returns the images
    /// evicted to stay within `budget`: the least recently drawn first, sparing those drawn
    /// in this generation or the one before. When even then the image would take the total
    /// past `cap`, it is not kept: it waits.
    fn store(
        &mut self,
        url: String,
        image: Option<(Picture, u64)>,
        budget: u64,
        cap: u64,
    ) -> Vec<Picture> {
        self.generation += 1;
        self.in_flight = self.in_flight.saturating_sub(1);
        let Some((picture, decoded)) = image else {
            self.fail(url);
            return Vec::new();
        };
        let size = picture.size;
        self.decoded += decoded;
        self.states.insert(
            url.clone(),
            State::Loaded(Loaded {
                picture,
                decoded,
                drawn: self.generation,
            }),
        );
        let mut evicted = Vec::new();
        while self.decoded > budget {
            let Some(image) = self.evict_oldest() else {
                break;
            };
            evicted.push(image);
        }
        if self.decoded > cap {
            self.states.remove(&url);
            self.decoded = self.decoded.saturating_sub(decoded);
            self.wait(url, size);
        }
        evicted
    }

    /// Advances the generation and evicts the least recently drawn images, sparing those
    /// drawn since room was last made or an image last stored, until another download may
    /// start under `cap`; returns the images evicted.
    fn make_room(&mut self, cap: u64) -> Vec<Picture> {
        self.generation += 1;
        let mut evicted = Vec::new();
        while !self.has_room(cap) {
            let Some(image) = self.evict_oldest() else {
                break;
            };
            evicted.push(image);
        }
        evicted
    }

    /// Evicts the least recently drawn image not drawn in this generation or the one
    /// before, which then waits; `None` when there is none.
    fn evict_oldest(&mut self) -> Option<Picture> {
        let spared = self.generation.saturating_sub(1);
        let oldest = self
            .states
            .iter()
            .filter_map(|(url, state)| match state {
                State::Loaded(loaded) if loaded.drawn < spared => Some((loaded.drawn, url)),
                _ => None,
            })
            .min()
            .map(|(_, url)| url.clone())?;
        let Some(State::Loaded(loaded)) = self.states.remove(&oldest) else {
            debug_assert!(false, "the oldest image was loaded");
            return None;
        };
        self.decoded = self.decoded.saturating_sub(loaded.decoded);
        self.wait(oldest, loaded.picture.size);
        Some(loaded.picture)
    }

    /// Marks `url` as waiting for room with the box of `size`, forgetting every waiting
    /// URL first when [`MAX_REMEMBERED`] wait already.
    fn wait(&mut self, url: String, size: Size<Pixels>) {
        if self.waiting >= MAX_REMEMBERED {
            self.states
                .retain(|_, state| !matches!(state, State::Waiting { .. }));
            self.waiting = 0;
        }
        if !matches!(
            self.states.insert(url, State::Waiting { size }),
            Some(State::Waiting { .. })
        ) {
            self.waiting += 1;
        }
    }

    /// Remembers that `url` cannot be shown, forgetting every such URL first when
    /// [`MAX_REMEMBERED`] are remembered already.
    fn fail(&mut self, url: String) {
        if self.failed >= MAX_REMEMBERED {
            self.states
                .retain(|_, state| !matches!(state, State::Unavailable));
            self.failed = 0;
        }
        match self.states.insert(url, State::Unavailable) {
            Some(State::Unavailable) => {}
            Some(State::Waiting { .. }) => {
                self.waiting = self.waiting.saturating_sub(1);
                self.failed += 1;
            }
            _ => self.failed += 1,
        }
    }
}

/// What can be drawn for the image at `url` now, or `None` when it should be fetched
/// ([`request`]): never asked for, or waiting for room after an eviction. `url` is where to
/// fetch it (`ImageSources::fetch_url`); one that is not `https` can never be fetched and is
/// [`ImageState::Failed`] at once. Asking does not count as drawing ([`touch`]).
pub(crate) fn known(url: &str, cx: &mut App) -> Option<ImageState> {
    if let Some(images) = cx.try_global::<Images>()
        && images.states.contains_key(url)
    {
        return images.shown(url);
    }
    if Url::parse(url).is_ok_and(|parsed| parsed.scheme() == "https") {
        return None;
    }
    cx.default_global::<Images>().fail(url.to_owned());
    Some(ImageState::Failed)
}

/// The size an image waiting for room had when it was loaded, for its box to keep while
/// it loads again.
pub(crate) fn reserved(url: &str, cx: &App) -> Option<Size<Pixels>> {
    match cx.try_global::<Images>()?.states.get(url)? {
        State::Waiting { size } => Some(*size),
        _ => None,
    }
}

/// Counts the loaded image at `url` as drawn now, so the budget keeps it. Called while
/// painting, only for images inside what the window shows.
pub(crate) fn touch(url: &str, cx: &mut App) {
    if let Some(images) = cx.try_global::<Images>()
        && matches!(images.states.get(url), Some(State::Loaded(_)))
    {
        cx.default_global::<Images>().touch(url);
    }
}

/// Starts downloading the image at `url` (an `https` URL [`known`] did not know, or one
/// waiting for room) through the client of `repository` (the text's, by the account bound to
/// it) or else of `host` (where the text came from), unless it is
/// known by now. Without a client signed in, nothing happens and the next request tries
/// again; without room under [`DECODED_CAP`], room is made once the current updates are
/// done (module docs) and the next request tries again. `scale` is the asking window's
/// scale factor: an SVG is drawn at it.
pub(crate) fn request(
    url: &str,
    host: &str,
    repository: Option<&RemoteRepo>,
    scale: f32,
    cx: &mut App,
) {
    if let Some(images) = cx.try_global::<Images>() {
        if images
            .states
            .get(url)
            .is_some_and(|state| !matches!(state, State::Waiting { .. }))
        {
            return;
        }
        if !images.has_room(DECODED_CAP) {
            make_room_soon(cx);
            return;
        }
    }
    let Some(parsed) = Url::parse(url)
        .ok()
        .filter(|parsed| parsed.scheme() == "https")
    else {
        return;
    };
    let Some(client) = cx.try_global::<AppState>().and_then(|state| {
        let session = state.session.read(cx);
        match repository {
            Some(repository) => session.client_for_repo(repository),
            None => session.client_for(host),
        }
    }) else {
        return;
    };
    let download = cx.background_spawn(async move {
        let bytes = client.comment_image(&parsed).await?;
        Ok::<_, lycoris_github::ApiError>(bytes.and_then(|bytes| checked(&bytes, scale)))
    });
    let key = url.to_owned();
    let task = cx.spawn(async move |cx| {
        let answer = download.await;
        cx.update(|cx| {
            let image = answer.unwrap_or_else(|error| {
                tracing::debug!(%error, "a comment image could not be loaded");
                None
            });
            store(cx, key, image);
            refresh_soon(cx);
        });
    });
    let images = cx.default_global::<Images>();
    images.in_flight += 1;
    if let Some(State::Waiting { .. }) = images
        .states
        .insert(url.to_owned(), State::Loading { _download: task })
    {
        images.waiting = images.waiting.saturating_sub(1);
    }
}

/// What can be drawn for the image [`provide`] keeps under `key` now, or `None` when it
/// should be provided: never asked for, or waiting for room after an eviction. Unlike
/// [`known`], `key` is a name, not a URL (a git blob, one side of a pull request's file).
pub(crate) fn provided(key: &str, cx: &App) -> Option<ImageState> {
    cx.try_global::<Images>()?.shown(key)
}

/// Loads an image whose bytes come from `load` rather than a download (a diff's media
/// view: a git blob, a pull request's file through the contents API) and keeps it under
/// `key`, through the same checks, budget and hard cap as downloads: a key [`provided`]
/// answers or one already loading is left alone, and without room under [`DECODED_CAP`]
/// room is made and the next call tries again. `load` runs on the background executor and
/// answers `None` when there are no bytes to show; `scale` is the asking window's scale
/// factor, which an SVG is drawn at.
pub(crate) fn provide(
    key: &str,
    scale: f32,
    load: impl Future<Output = Option<Vec<u8>>> + Send + 'static,
    cx: &mut App,
) {
    if let Some(images) = cx.try_global::<Images>() {
        if images
            .states
            .get(key)
            .is_some_and(|state| !matches!(state, State::Waiting { .. }))
        {
            return;
        }
        if !images.has_room(DECODED_CAP) {
            make_room_soon(cx);
            return;
        }
    }
    let checking = cx.background_spawn(async move {
        let bytes = load.await?;
        checked(&bytes, scale)
    });
    let stored = key.to_owned();
    let task = cx.spawn(async move |cx| {
        let image = checking.await;
        cx.update(|cx| {
            store(cx, stored, image);
            refresh_soon(cx);
        });
    });
    let images = cx.default_global::<Images>();
    images.in_flight += 1;
    if let Some(State::Waiting { .. }) = images
        .states
        .insert(key.to_owned(), State::Loading { _download: task })
    {
        images.waiting = images.waiting.saturating_sub(1);
    }
}

/// Makes room for downloads once the current batch of updates is done (once for every
/// batch of requests that found none), and redraws every window when it evicted anything,
/// so the images waiting on screen ask again.
fn make_room_soon(cx: &mut App) {
    let images = cx.default_global::<Images>();
    if images.room_due {
        return;
    }
    images.room_due = true;
    cx.defer(|cx| {
        let images = cx.default_global::<Images>();
        images.room_due = false;
        let evicted = images.make_room(DECODED_CAP);
        if evicted.is_empty() {
            return;
        }
        for picture in evicted {
            forget(&picture, cx);
        }
        cx.refresh_windows();
    });
}

/// Redraws every window once the current batch of updates is done: downloads that land
/// together cause one redraw, not one each.
fn refresh_soon(cx: &mut App) {
    let images = cx.default_global::<Images>();
    if images.refresh_due {
        return;
    }
    images.refresh_due = true;
    cx.defer(|cx| {
        cx.default_global::<Images>().refresh_due = false;
        cx.refresh_windows();
    });
}

/// Stores a downloaded image and drops the ones evicted for it from GPUI too.
fn store(cx: &mut App, url: String, image: Option<(Picture, u64)>) {
    let evicted = cx
        .default_global::<Images>()
        .store(url, image, DECODED_BUDGET, DECODED_CAP);
    for picture in evicted {
        forget(&picture, cx);
    }
}

/// Drops `picture`'s decoded frames from GPUI's asset cache and its tiles from every
/// window's atlas, and stops its stream if it is one. The decoded frames are asked for
/// through any window (the cache is the app's); an image never drawn has none, and asking
/// starts no decode that outlives the removal.
fn forget(picture: &Picture, cx: &mut App) {
    if let Some(source) = &picture.stream {
        super::view::forget_stream(source, cx);
    }
    let image = picture.image.clone();
    let decoded = cx.windows().into_iter().find_map(|window| {
        window
            .update(cx, |_, window, cx| {
                image.clone().get_render_image(window, cx)
            })
            .ok()
            .flatten()
    });
    if let Some(decoded) = decoded {
        cx.drop_image(decoded, None);
    }
    image.remove_asset(cx);
}

/// The image in `bytes` with what it takes decoded, when it can be shown: a PNG, JPEG, GIF,
/// WebP, icon (`.ico`) or bitmap (`.bmp`) by its signature, or an SVG that
/// [`svg::rasterize`] accepts, drawn at `scale` (the server's content type is not
/// trusted), within every limit of the module docs. Runs on the background executor.
#[expect(
    clippy::cast_precision_loss,
    reason = "image sides are at most MAX_SIDE, exact in f32"
)]
pub(in crate::markdown) fn checked(bytes: &[u8], scale: f32) -> Option<(Picture, u64)> {
    let within = u64::try_from(bytes.len()).is_ok_and(|len| len <= MAX_IMAGE_BYTES);
    if !within {
        return None;
    }
    let Some(format) = format_of(bytes) else {
        let raster = svg::looks_like_svg(bytes)
            .then(|| svg::rasterize(bytes, scale, fits))
            .flatten()?;
        let picture = Picture {
            image: Arc::new(Image::from_bytes(ImageFormat::Png, raster.png)),
            size: size(px(raster.width), px(raster.height)),
            frames: 1,
            stream: None,
        };
        return Some((picture, raster.pixels.decoded_bytes()));
    };
    let pixels = image_size(format, bytes)?;
    if !fits(pixels) {
        let still = ImageSize {
            frames: 1,
            ..pixels
        };
        if pixels.frames > 1 && fits(still) {
            return first_frame(format, bytes, still);
        }
        tracing::debug!(?pixels, "a comment image is too large to show");
        return None;
    }
    let picture = Picture {
        image: Arc::new(Image::from_bytes(format, bytes.to_vec())),
        size: size(px(pixels.width as f32), px(pixels.height as f32)),
        frames: pixels.frames.max(1),
        stream: None,
    };
    Some((picture, pixels.decoded_bytes()))
}

/// An animation too large to keep whole, as its first frame of `size` (the frame's):
/// decoded alone, then encoded as a PNG for GPUI. With it comes the animation itself as a
/// [`Source`] to play a few frames at a time, when it decodes frame by frame and what
/// playing it holds is within [`MAX_DECODED_BYTES`]; the bytes counted are then those, else
/// the still's. `None` when the first frame does not decode to that size.
#[expect(
    clippy::cast_precision_loss,
    reason = "image sides are at most MAX_SIDE, exact in f32"
)]
fn first_frame(format: ImageFormat, bytes: &[u8], size: ImageSize) -> Option<(Picture, u64)> {
    let decoder = match format {
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Webp => image::ImageFormat::WebP,
        _ => return None,
    };
    // Decoding an animated GIF or WebP as one image reads its first frame only.
    let frame = image::load_from_memory_with_format(bytes, decoder).ok()?;
    if (frame.width(), frame.height()) != (size.width, size.height) {
        return None;
    }
    let mut png = Vec::new();
    frame
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    let picture = Picture {
        image: Arc::new(Image::from_bytes(ImageFormat::Png, png)),
        size: gpui::size(px(size.width as f32), px(size.height as f32)),
        frames: 1,
        stream: None,
    };
    let stream = Source::open(format, bytes, size)
        .filter(|source| source.held_bytes() <= MAX_DECODED_BYTES)
        .map(Arc::new);
    let counted = stream
        .as_ref()
        .map_or(size.decoded_bytes(), |source| source.held_bytes());
    Some((Picture { stream, ..picture }, counted))
}

/// Whether an image of `size` may be decoded.
fn fits(size: ImageSize) -> bool {
    size.width > 0
        && size.height > 0
        && size.width <= MAX_SIDE
        && size.height <= MAX_SIDE
        && size.frames <= MAX_FRAMES
        && size.decoded_bytes() <= MAX_DECODED_BYTES
}

fn format_of(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        Some(ImageFormat::Webp)
    } else if bytes.starts_with(&[0, 0, 1, 0])
        && bytes.get(4..6).is_some_and(|count| count != [0, 0])
    {
        Some(ImageFormat::Ico)
    } else if bytes.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, div, img, px,
    };

    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::new(width, height)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    #[test]
    fn only_raster_images_are_recognized_by_their_signature() {
        assert_eq!(format_of(b"\x89PNG\r\n\x1a\nrest"), Some(ImageFormat::Png));
        assert_eq!(
            format_of(&[0xff, 0xd8, 0xff, 0xe0]),
            Some(ImageFormat::Jpeg)
        );
        assert_eq!(format_of(b"GIF89a.."), Some(ImageFormat::Gif));
        assert_eq!(format_of(b"RIFF\0\0\0\0WEBPVP8 "), Some(ImageFormat::Webp));
        assert_eq!(format_of(&[0, 0, 1, 0, 1, 0]), Some(ImageFormat::Ico));
        assert_eq!(format_of(&[0, 0, 1, 0, 0, 0]), None, "an icon of no image");
        assert_eq!(format_of(b"BM\0\0"), Some(ImageFormat::Bmp));
        assert_eq!(
            format_of(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
            None
        );
        assert_eq!(format_of(b"<html>"), None);
        assert_eq!(format_of(b""), None);
    }

    #[test]
    fn images_too_large_to_decode_are_refused() {
        let (picture, decoded) = checked(&png(1920, 1080), 2.0).expect("a screenshot is shown");
        assert_eq!(decoded, 1920 * 1080 * 4);
        assert_eq!(
            picture.size,
            size(px(1920.), px(1080.)),
            "a raster draws at its pixels"
        );
        assert!(
            checked(&png(3840, 2160), 1.0).is_some(),
            "a 4K screenshot fits"
        );
        assert!(
            checked(&png(5120, 2880), 1.0).is_none(),
            "too many bytes decoded"
        );
        assert!(
            checked(&png(MAX_SIDE + 1, 16), 1.0).is_none(),
            "too wide for the GPU"
        );
        assert!(
            checked(&png(16, MAX_SIDE + 1), 1.0).is_none(),
            "too tall for the GPU"
        );
        let animation = ImageSize {
            width: 480,
            height: 270,
            frames: 300,
        };
        assert!(!fits(animation), "every frame of an animation counts");
    }

    /// A `width` × `height` GIF of `frames` frames, each one colour.
    fn gif(width: u16, height: u16, frames: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            let frames = (0..frames).map(|index| {
                let shade = u8::try_from(index % 256).unwrap();
                let buffer = image::RgbaImage::from_pixel(
                    u32::from(width),
                    u32::from(height),
                    image::Rgba([shade, 0, 0, 255]),
                );
                image::Frame::new(buffer)
            });
            encoder.encode_frames(frames).unwrap();
        }
        bytes
    }

    #[test]
    fn an_animation_too_large_to_keep_whole_is_streamed_from_its_first_frame() {
        // 1000 × 1000 × 4 × 13 frames is over MAX_DECODED_BYTES; one frame is 4 MB.
        let bytes = gif(1000, 1000, 13);
        let (picture, counted) = checked(&bytes, 1.0).expect("its first frame");
        assert_eq!(picture.frames, 1, "the image is the still");
        assert_eq!(picture.image.format(), ImageFormat::Png);
        assert_eq!(picture.size, size(px(1000.), px(1000.)));
        let stream = picture
            .stream
            .expect("the animation, to play a few frames at a time");
        let encoded = u64::try_from(bytes.len()).unwrap();
        assert_eq!(
            counted,
            encoded + 5 * 4_000_000,
            "the file, the still, a ring of three and the decoder's canvas"
        );
        assert_eq!(counted, stream.held_bytes());
        // Within the limit, an animation plays whole: every frame kept, nothing streamed.
        let (picture, _) = checked(&gif(100, 100, 13), 1.0).unwrap();
        assert_eq!(picture.frames, 13);
        assert!(picture.stream.is_none());
    }

    /// A favicon and a bitmap, as a repository holds them, draw as themselves: their header
    /// sizes them and the decoder GPUI draws with reads them.
    #[test]
    fn icons_and_bitmaps_are_shown() {
        for (format, decoder) in [
            (ImageFormat::Ico, image::ImageFormat::Ico),
            (ImageFormat::Bmp, image::ImageFormat::Bmp),
        ] {
            let mut bytes = Vec::new();
            image::RgbaImage::new(48, 32)
                .write_to(&mut std::io::Cursor::new(&mut bytes), decoder)
                .unwrap();
            let (picture, counted) = checked(&bytes, 1.0).expect("shown");
            assert_eq!(picture.image.format(), format);
            assert_eq!(picture.size, size(px(48.), px(32.)));
            assert_eq!(counted, 48 * 32 * 4);
            let decoded = image::load_from_memory_with_format(&bytes, decoder).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (48, 32));
        }
    }

    /// An icon whose directory lists a 256 × 256 bitmap that its own header makes 12,000
    /// pixels a side: the decoder GPUI draws with takes the header's size (576 MB decoded),
    /// so the icon is refused like any image over the limits, not let through as 262 KB.
    #[test]
    fn an_icon_larger_than_its_directory_says_is_refused() {
        let side = 12_000_i32;
        let mut bitmap = 40_u32.to_le_bytes().to_vec();
        bitmap.extend(side.to_le_bytes());
        // The height counts the image and its mask.
        bitmap.extend((2 * side).to_le_bytes());
        bitmap.extend([1, 0, 32, 0]);
        bitmap.resize(40, 0);
        let mut icon = vec![0, 0, 1, 0, 1, 0];
        // The directory: 0 × 0 (256 × 256), one plane, 32 bits, the data's length and place.
        icon.extend([0, 0, 0, 0, 1, 0, 32, 0]);
        icon.extend(40_u32.to_le_bytes());
        icon.extend(22_u32.to_le_bytes());
        icon.extend(&bitmap);

        assert_eq!(format_of(&icon), Some(ImageFormat::Ico));
        let decoder = image::ImageReader::with_format(
            std::io::Cursor::new(icon.as_slice()),
            image::ImageFormat::Ico,
        )
        .into_decoder()
        .expect("the decoder takes the header");
        assert_eq!(
            image::ImageDecoder::dimensions(&decoder),
            (12_000, 12_000),
            "what the decoder would allocate"
        );
        assert!(
            checked(&icon, 1.0).is_none(),
            "an icon over the size limits is not shown"
        );
    }

    /// A frame over 16 MB decoded is never streamed, and the limit comes sooner: what a stream
    /// holds is five frames and the file, which must fit `MAX_DECODED_BYTES` like any image.
    #[test]
    fn an_animation_whose_ring_would_not_fit_stays_a_still() {
        // 2100 × 2000 is 16.8 MB a frame: three frames are over the limit whole.
        let (picture, counted) = checked(&gif(2100, 2000, 3), 1.0).expect("its first frame");
        assert!(
            picture.stream.is_none(),
            "a frame over 16 MB is never streamed"
        );
        assert_eq!(picture.frames, 1);
        assert_eq!(counted, 2100 * 2000 * 4, "only the still counts");
        // 1600 × 1600 is 10.24 MB a frame: five of them are over the limit too.
        let (picture, counted) = checked(&gif(1600, 1600, 5), 1.0).expect("its first frame");
        assert!(picture.stream.is_none());
        assert_eq!(counted, 1600 * 1600 * 4);
        // 1500 × 1500 is 9 MB a frame: five and the file fit.
        let (picture, counted) = checked(&gif(1500, 1500, 6), 1.0).expect("its first frame");
        assert!(picture.stream.is_some());
        assert!(counted > 5 * 9_000_000 && counted <= MAX_DECODED_BYTES);
    }

    fn loaded(images: &Images) -> Vec<&str> {
        let mut urls: Vec<&str> = images
            .states
            .iter()
            .filter(|(_, state)| matches!(state, State::Loaded(_)))
            .map(|(url, _)| url.as_str())
            .collect();
        urls.sort_unstable();
        urls
    }

    fn some_image() -> Picture {
        Picture {
            image: Arc::new(Image::from_bytes(ImageFormat::Png, png(1, 1))),
            size: size(px(1.), px(1.)),
            frames: 1,
            stream: None,
        }
    }

    /// An SVG of `width` × `height` logical pixels.
    fn svg_of(width: u32, height: u32) -> Vec<u8> {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}"><rect width="{width}" height="{height}" fill="red"/></svg>"#
        )
        .into_bytes()
    }

    #[test]
    fn svgs_draw_at_their_own_size_with_pixels_for_the_display() {
        let (picture, decoded) = checked(&svg_of(83, 20), 2.0).expect("a badge is shown");
        assert_eq!(picture.size, size(px(83.), px(20.)));
        assert_eq!(picture.image.format(), ImageFormat::Png);
        assert_eq!(decoded, 166 * 40 * 4, "drawn at twice the pixels");
        let (_, decoded) = checked(&svg_of(83, 20), 1.0).unwrap();
        assert_eq!(decoded, 83 * 20 * 4);
    }

    #[test]
    fn svgs_obey_the_same_pixel_limits() {
        // 4000 × 2000 is within MAX_SIDE at 1x, but at 2x it is too wide and too many bytes.
        assert!(checked(&svg_of(4000, 2000), 1.0).is_some());
        assert!(checked(&svg_of(4000, 2000), 2.0).is_none());
        assert!(checked(&svg_of(MAX_SIDE + 1, 1), 1.0).is_none());
        // Not an SVG, only text.
        assert!(checked(b"<html><body>hi</body></html>", 1.0).is_none());
    }

    /// No hard cap: these tests are about the budget alone.
    const NO_CAP: u64 = u64::MAX;

    #[test]
    fn the_budget_evicts_the_least_recently_drawn_images() {
        let mut images = Images::default();
        let budget = 30;
        for url in ["a", "b", "c"] {
            let evicted = images.store(url.into(), Some((some_image(), 10)), budget, NO_CAP);
            assert_eq!(evicted.len(), 0, "{url} fits the budget");
        }
        // `a` is drawn again, so `b` is now the least recently drawn although `a` loaded
        // first.
        images.touch("a");
        let evicted = images.store("d".into(), Some((some_image(), 10)), budget, NO_CAP);
        assert_eq!(evicted.len(), 1);
        assert_eq!(loaded(&images), ["a", "c", "d"]);
        assert_eq!(images.decoded, 30);
        // The evicted image waits in the box it had, and is fetched again when drawn.
        assert!(images.shown("b").is_none(), "asked for again");
        assert!(
            matches!(images.states.get("b"), Some(State::Waiting { size }) if *size == some_image().size)
        );
    }

    #[test]
    fn images_drawn_since_the_download_before_last_are_spared() {
        let mut images = Images::default();
        images.store("a".into(), Some((some_image(), 20)), 25, NO_CAP);
        images.store("b".into(), Some((some_image(), 20)), 25, NO_CAP);
        // Both are on screen: over budget, but nothing is evicted.
        assert_eq!(loaded(&images), ["a", "b"]);
        images.touch("a");
        images.touch("b");
        let evicted = images.store("c".into(), Some((some_image(), 20)), 25, NO_CAP);
        assert!(evicted.is_empty(), "every image was just drawn");
        assert_eq!(images.decoded, 60);
    }

    /// Rendering a body asks for every image of it; only painting one on
    /// screen counts as drawing it, so a long body's images scrolled past are evicted.
    #[test]
    fn asking_for_an_image_does_not_count_as_drawing_it() {
        let mut images = Images::default();
        for url in ["a", "b", "c"] {
            images.store(url.into(), Some((some_image(), 10)), 100, NO_CAP);
        }
        // The body renders again and again (asking for every image), but only `c` is on
        // screen.
        for _ in 0..3 {
            for url in ["a", "b", "c"] {
                assert!(matches!(images.shown(url), Some(ImageState::Ready(_))));
            }
            images.touch("c");
            images.make_room(NO_CAP);
        }
        let evicted = images.store("d".into(), Some((some_image(), 10)), 25, NO_CAP);
        assert_eq!(evicted.len(), 2);
        assert_eq!(loaded(&images), ["c", "d"]);
    }

    /// Images shown at once have a hard cap on what they take decoded. No
    /// download starts without room for the largest image, an image landing without room is
    /// not kept, and room is made from images not drawn lately, never from those on screen.
    #[test]
    fn decoded_images_never_pass_the_hard_cap() {
        let cap = 4 * MAX_DECODED_BYTES;
        let big = MAX_DECODED_BYTES;
        let mut images = Images::default();
        // The hostile page: hundreds of one-pixel boxes, each a different URL of an image
        // that takes the most allowed once decoded, all on screen. Requests start only
        // while there is room.
        let mut started = 0_usize;
        while images.has_room(cap) {
            images.in_flight += 1;
            started += 1;
        }
        assert!(
            started > 1 && started < 64,
            "{started} downloads started at once"
        );
        for index in 0..started {
            images.store(
                format!("z{index}"),
                Some((some_image(), big)),
                DECODED_BUDGET,
                cap,
            );
            // Each landing redraws the window, which paints every image on screen.
            for url in loaded(&images)
                .iter()
                .map(|url| (*url).to_owned())
                .collect::<Vec<_>>()
            {
                images.touch(&url);
            }
        }
        assert!(images.decoded <= cap, "{} bytes held", images.decoded);
        assert_eq!(loaded(&images).len(), 4, "four fit under the cap");
        assert!(!images.has_room(cap), "no more downloads start");
        assert_eq!(images.in_flight, 0);
        // Everything held is on screen: making room evicts nothing.
        for url in loaded(&images)
            .iter()
            .map(|url| (*url).to_owned())
            .collect::<Vec<_>>()
        {
            images.touch(&url);
        }
        assert_eq!(images.make_room(cap).len(), 0, "nothing is evicted");
        // Scrolled away (drawn no more): the next time room is asked for, an image not
        // drawn since the time before is evicted, and waits in its box.
        let evicted = images.make_room(cap);
        assert_eq!(evicted.len(), 1);
        assert!(images.has_room(cap));
        assert_eq!(images.decoded, cap - big);
        assert_eq!(images.waiting, started - 4 + 1);
    }

    /// A view drawing one image.
    struct OneImage(Arc<Image>);

    impl Render for OneImage {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<'_, Self>,
        ) -> impl IntoElement {
            div()
                .size(px(100.))
                .child(img(self.0.clone()).size(px(64.)))
        }
    }

    #[gpui::test]
    fn forgetting_an_image_drops_its_decoded_frames(cx: &mut TestAppContext) {
        let image = Arc::new(Image::from_bytes(ImageFormat::Png, png(64, 64)));
        let shown = image.clone();
        let (_, cx) = cx.add_window_view(|_, _| OneImage(shown));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(
            cx.update(|_, cx| image.is_asset_cached(cx)),
            "drawn, so decoded"
        );

        let picture = Picture {
            image: image.clone(),
            ..some_image()
        };
        cx.update(|_, cx| forget(&picture, cx));

        assert!(!cx.update(|_, cx| image.is_asset_cached(cx)));
    }
}
