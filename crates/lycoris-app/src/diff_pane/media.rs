//! [`MediaView`]: a binary file's change shown the way github.com shows it, in
//! every diff pane: a pull request's Files tab, Changes and a commit in History.
//!
//! - **Images** (PNG, JPEG, GIF, WebP, and SVG drawn through the guarded SVG path): a
//!   changed image shows "2-up" (before and after side by side, the default), "Swipe" (one
//!   stage; the new image right of a handle the pointer drags) or "Onion skin" (the new image
//!   over the old one, its opacity on a slider), picked on a small segmented control. Each
//!   side is captioned with its dimensions and size. An added or deleted image shows alone.
//!   Animated GIF and WebP images play under the media pipeline's frame and wake rules.
//! - **Videos** draw as a calm card, "Video file" with its size and "Open file" (the file on
//!   disk, or its page on GitHub): github.com plays no video in a diff, and neither does the
//!   app.
//! - **Anything else** says "Binary file not shown" with its sizes, as github.com does; so
//!   does an image that cannot be previewed (too large, not decodable), in its frame.
//!
//! # Loading
//!
//! Nothing is read until the view is drawn ([`load`] module: size first, contents only for an
//! image the pipeline does not hold, never past its byte cap), and everything happens off the
//! UI thread. The images go through `markdown::provide`: the same signature checks, size and
//! frame limits, decoded-memory budget and hard cap as images in comments, so there is one
//! decode path. Showing a file again finds its images in the pipeline and its sizes in
//! [`load::Facts`]: no read, no decode ([`media_loads`] counts both).
//!
//! # Layout
//!
//! The stages fill the pane, so their size never depends on the images, and each picture's
//! box comes from its header ([`stage`] module): the first frame draws the box at its final
//! size and the pixels land in it later. Switching modes redraws what is held.

mod cards;
mod load;
mod stage;

use std::cell::Cell;
use std::rc::Rc;

use bstr::{BString, ByteSlice as _};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Global, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement as _, Pixels, Render,
    SharedString, Styled as _, Task, Window, canvas, div, prelude::FluentBuilder as _, relative,
};
use lycoris_diff::FileStatus;
use lycoris_git::RemoteRepo;
use lycoris_theme::{ActiveTheme as _, Colors, Typography, metrics};
use lycoris_ui::{Segmented, StyledExt as _};

use crate::markdown::{ImageState, Picture, provide, provided};
pub use stage::DrawnBox;
use stage::{Checker, Layer, StageReport};

use load::{Facts, Located, Missing};
pub(crate) use load::{GitVersion, OpenTarget, Origin};

/// What kind of file a binary change is, from its extension (as github.com decides).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKind {
    /// A PNG, JPEG, GIF, WebP, icon (`.ico`) or bitmap (`.bmp`) image.
    Image,
    /// An SVG image (a text file to git: shown drawn, with the source a toggle away).
    Svg,
    /// A video (`.mp4`, `.mov`, `.webm`, `.m4v`, `.mkv`, `.avi`).
    Video,
    /// Any other binary file.
    Other,
}

impl MediaKind {
    /// The kind of the file at `path`.
    pub fn of(path: &[u8]) -> MediaKind {
        let extension = path
            .rsplit(|&byte| byte == b'/')
            .next()
            .and_then(|name| name.rsplit_once_str("."))
            .map(|(_, extension)| extension.to_ascii_lowercase());
        match extension.as_deref() {
            Some(b"png" | b"jpg" | b"jpeg" | b"gif" | b"webp" | b"ico" | b"bmp") => {
                MediaKind::Image
            }
            Some(b"svg") => MediaKind::Svg,
            Some(b"mp4" | b"mov" | b"webm" | b"m4v" | b"mkv" | b"avi") => MediaKind::Video,
            _ => MediaKind::Other,
        }
    }

    /// Whether the kind is drawn as an image.
    pub fn is_image(self) -> bool {
        matches!(self, MediaKind::Image | MediaKind::Svg)
    }
}

/// How a changed image is compared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompareMode {
    /// Before and after side by side.
    #[default]
    TwoUp,
    /// One stage; the new image right of a handle.
    Swipe,
    /// The new image over the old one with an opacity.
    OnionSkin,
}

impl CompareMode {
    const ALL: [CompareMode; 3] = [
        CompareMode::TwoUp,
        CompareMode::Swipe,
        CompareMode::OnionSkin,
    ];

    fn label(self) -> &'static str {
        match self {
            CompareMode::TwoUp => "2-up",
            CompareMode::Swipe => "Swipe",
            CompareMode::OnionSkin => "Onion skin",
        }
    }
}

/// The binary file a [`MediaView`] shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MediaFile {
    pub(crate) kind: MediaKind,
    pub(crate) status: FileStatus,
    /// Where the old side is; `None` for an added file.
    pub(crate) old: Option<Origin>,
    /// Where the new side is; `None` for a deleted file.
    pub(crate) new: Option<Origin>,
    /// The clone's GitHub repository, for "Open file" on a commit's side.
    pub(crate) github: Option<RemoteRepo>,
}

/// How many sides were read and how many images were handed to the media pipeline's
/// decode path, since the app started: what the re-show guard counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaLoads {
    /// Sides located (sizes read) or read (bytes).
    pub reads: usize,
    /// Images handed to `markdown::provide` (checked, and decoded once drawn).
    pub decodes: usize,
}

impl Global for MediaLoads {}

/// The reads and decodes the media views started so far ([`MediaLoads`]).
pub fn media_loads(cx: &App) -> MediaLoads {
    cx.try_global::<MediaLoads>().copied().unwrap_or_default()
}

/// One side of the file and how far it is.
#[derive(Clone, Debug)]
struct Side {
    origin: Origin,
    located: Option<Located>,
    missing: Option<Missing>,
    /// Larger than the media pipeline's byte cap: shown as its size, never read.
    too_large: bool,
    /// A read is under way.
    busy: bool,
}

impl Side {
    fn new(origin: Origin) -> Side {
        Side {
            origin,
            located: None,
            missing: None,
            too_large: false,
            busy: false,
        }
    }

    fn size(&self) -> Option<u64> {
        self.located.as_ref().and_then(|located| located.size)
    }

    fn key(&self) -> Option<&str> {
        self.located.as_ref().map(|located| located.key.as_str())
    }
}

/// What one side's frame draws.
enum Frame {
    Picture(String, Picture),
    Loading,
    Note(SharedString),
}

/// A pointer drag on the swipe stage or the onion-skin slider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    Swipe,
    Onion,
}

/// A binary file's change, drawn as the module docs describe.
pub struct MediaView {
    file: Option<MediaFile>,
    old: Option<Side>,
    new: Option<Side>,
    mode: CompareMode,
    /// Where the swipe handle is, as a fraction of the picture box's width.
    swipe: f32,
    /// The new image's opacity in onion skin.
    onion: f32,
    drag: Option<Drag>,
    stage: StageReport,
    /// The onion-skin slider's track, as last painted.
    track: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// At most one in-flight locate/read task per side (`[Old, New]`).
    tasks: [Option<Task<()>>; 2],
    /// Whether the view shows one file of a commit (the Code screen's viewer) rather than
    /// a change: its caption then names no change ("Added").
    pub(super) browsing: bool,
}

impl std::fmt::Debug for MediaView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaView")
            .field("file", &self.file)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl MediaView {
    /// An empty view.
    pub fn new(_: &mut Context<'_, Self>) -> MediaView {
        MediaView {
            file: None,
            old: None,
            new: None,
            mode: CompareMode::default(),
            swipe: 0.5,
            onion: 0.5,
            drag: None,
            stage: StageReport::default(),
            track: Rc::new(Cell::new(None)),
            tasks: [None, None],
            browsing: false,
        }
    }

    /// Shows `file`. The same file again keeps what was read for it, except for sides that
    /// can change (the working tree, the index, `HEAD`), which are located again when drawn.
    pub(crate) fn show(&mut self, file: MediaFile, cx: &mut Context<'_, Self>) {
        self.browsing = false;
        if self.file.as_ref() == Some(&file) {
            for side in [&mut self.old, &mut self.new].into_iter().flatten() {
                if side.origin.fixed_key().is_none() && !side.busy {
                    side.located = None;
                    side.missing = None;
                    side.too_large = false;
                }
            }
        } else {
            self.tasks = [None, None];
            self.old = file.old.clone().map(Side::new);
            self.new = file.new.clone().map(Side::new);
            self.drag = None;
            self.file = Some(file);
        }
        cx.notify();
    }

    /// The kind of file shown.
    pub fn kind(&self) -> Option<MediaKind> {
        self.file.as_ref().map(|file| file.kind)
    }

    /// The compare mode.
    pub fn mode(&self) -> CompareMode {
        self.mode
    }

    /// Switches the compare mode; what is held is drawn again, nothing is read.
    pub fn set_mode(&mut self, mode: CompareMode, cx: &mut Context<'_, Self>) {
        if self.mode != mode {
            self.mode = mode;
            self.drag = None;
            cx.notify();
        }
    }

    /// The picture boxes painted lately, oldest first (the layout-jump check).
    pub fn drawn_boxes(&self) -> Vec<DrawnBox> {
        self.stage.drawn.borrow().clone()
    }

    /// The sizes of the old and new sides, as far as they are known.
    pub fn sizes(&self) -> (Option<u64>, Option<u64>) {
        (
            self.old.as_ref().and_then(Side::size),
            self.new.as_ref().and_then(Side::size),
        )
    }

    /// Starts what the drawn file still needs: locating each side, then reading the images
    /// the pipeline does not hold. Called while rendering, so nothing is read for a file never
    /// drawn.
    fn load(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        let Some(kind) = self.kind() else {
            return;
        };
        let scale = window.scale_factor();
        for which in [Which::Old, Which::New] {
            let Some(side) = self.side_mut(which) else {
                continue;
            };
            if side.busy || side.missing.is_some() || side.too_large {
                continue;
            }
            if side.located.is_none() {
                if let Some(located) = side.origin.fixed_key().and_then(|key| Facts::get(&key, cx))
                {
                    side.located = Some(located);
                } else if side.origin.fixed_key().is_some() && kind.is_image() {
                    // On GitHub an image's key needs no request and its size comes with its
                    // bytes; in the clone a commit's key needs no lookup either.
                    let key = side.origin.fixed_key().unwrap_or_default();
                    side.located = Some(Located { size: None, key });
                } else {
                    self.start_locate(which, kind, cx);
                    continue;
                }
            }
            let Some(side) = self.side_mut(which) else {
                continue;
            };
            let needs_bytes =
                kind.is_image() && side.key().is_some_and(|key| provided(key, cx).is_none());
            let needs_size = side.size().is_none();
            if needs_bytes || (kind.is_image() && needs_size) {
                self.start_read(which, needs_bytes, scale, cx);
            }
        }
    }

    fn side_mut(&mut self, which: Which) -> Option<&mut Side> {
        match which {
            Which::Old => self.old.as_mut(),
            Which::New => self.new.as_mut(),
        }
    }

    fn side(&self, which: Which) -> Option<&Side> {
        match which {
            Which::Old => self.old.as_ref(),
            Which::New => self.new.as_ref(),
        }
    }

    /// Locates one side off the UI thread (its size and key).
    fn start_locate(&mut self, which: Which, kind: MediaKind, cx: &mut Context<'_, Self>) {
        let Some(side) = self.side_mut(which) else {
            return;
        };
        side.busy = true;
        let origin = side.origin.clone();
        let client = load::client_for(&origin, cx);
        count(cx, |loads| loads.reads += 1);
        let wants_size = !kind.is_image();
        let locating = cx.background_spawn(async move {
            let located = load::locate(&origin, client.as_ref(), wants_size).await;
            (origin, located)
        });
        *which.slot(&mut self.tasks) = Some(cx.spawn(async move |view, cx| {
            let (origin, located) = locating.await;
            view.update(cx, |view, cx| {
                *which.slot(&mut view.tasks) = None;
                let Some(side) = view.side_mut(which).filter(|side| side.origin == origin) else {
                    return;
                };
                side.busy = false;
                match located {
                    Ok(located) => {
                        if origin.fixed_key().is_some() && located.size.is_some() {
                            Facts::remember(&located, cx);
                        }
                        side.located = Some(located);
                    }
                    Err(missing) => side.missing = Some(missing),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Reads one side's bytes off the UI thread and hands an image to the media pipeline
    /// (`with_bytes`), or learns its size alone.
    fn start_read(
        &mut self,
        which: Which,
        with_bytes: bool,
        scale: f32,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(side) = self.side_mut(which) else {
            return;
        };
        side.busy = true;
        let origin = side.origin.clone();
        let client = load::client_for(&origin, cx);
        count(cx, |loads| loads.reads += 1);
        let reading = cx.background_spawn(async move {
            let read = load::read_bytes(&origin, client.as_ref()).await;
            (origin, read)
        });
        *which.slot(&mut self.tasks) = Some(cx.spawn(async move |view, cx| {
            let (origin, read) = reading.await;
            view.update(cx, |view, cx| {
                *which.slot(&mut view.tasks) = None;
                let Some(side) = view.side_mut(which).filter(|side| side.origin == origin) else {
                    return;
                };
                side.busy = false;
                match read {
                    Ok((size, bytes)) => {
                        if let Some(located) = side.located.as_mut() {
                            located.size = located.size.or(size);
                            if origin.fixed_key().is_some() && located.size.is_some() {
                                Facts::remember(located, cx);
                            }
                        }
                        match (bytes, side.key().map(str::to_owned)) {
                            (Some(bytes), Some(key)) if with_bytes => {
                                count(cx, |loads| loads.decodes += 1);
                                provide(&key, scale, async move { Some(bytes) }, cx);
                            }
                            (None, _) => side.too_large = true,
                            _ => {}
                        }
                    }
                    Err(missing) => side.missing = Some(missing),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// What one side's frame draws now.
    fn frame(&self, which: Which, cx: &App) -> Frame {
        let Some(side) = self.side(which) else {
            return Frame::Note("Not in this version".into());
        };
        if let Some(missing) = &side.missing {
            return Frame::Note(match missing {
                Missing::NotFound => "Not in this version".into(),
                Missing::Failed(_) => "Couldn't load this image".into(),
            });
        }
        if side.too_large {
            return Frame::Note("Too large to preview".into());
        }
        match side.key().and_then(|key| provided(key, cx)) {
            Some(ImageState::Ready(picture)) => {
                Frame::Picture(side.key().unwrap_or_default().to_owned(), picture)
            }
            Some(ImageState::Failed) => Frame::Note("This image can't be previewed".into()),
            Some(ImageState::Loading) | None => Frame::Loading,
        }
    }

    fn on_stage_down(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.drag = Some(Drag::Swipe);
        self.move_handle(event.position.x, cx);
    }

    fn on_track_down(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.drag = Some(Drag::Onion);
        self.move_handle(event.position.x, cx);
    }

    fn on_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.drag.is_some() && event.pressed_button == Some(MouseButton::Left) {
            self.move_handle(event.position.x, cx);
        } else if self.drag.is_some() {
            self.drag = None;
        }
    }

    /// Moves the dragged handle to the pointer at `x`.
    fn move_handle(&mut self, x: Pixels, cx: &mut Context<'_, Self>) {
        let bounds = match self.drag {
            Some(Drag::Swipe) => self.stage.picture.get(),
            Some(Drag::Onion) => self.track.get(),
            None => None,
        };
        let Some(bounds) = bounds.filter(|bounds| bounds.size.width > Pixels::ZERO) else {
            return;
        };
        let fraction = ((x - bounds.origin.x) / bounds.size.width).clamp(0., 1.);
        match self.drag {
            Some(Drag::Swipe) => self.swipe = fraction,
            Some(Drag::Onion) => self.onion = fraction,
            None => {}
        }
        cx.notify();
    }
}

/// The old or the new side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    Old,
    New,
}

impl Which {
    /// This side's slot in a pair of tasks kept as `[old, new]`.
    fn slot(self, tasks: &mut [Option<Task<()>>; 2]) -> &mut Option<Task<()>> {
        let [old, new] = tasks;
        match self {
            Which::Old => old,
            Which::New => new,
        }
    }
}

fn count(cx: &mut App, change: impl FnOnce(&mut MediaLoads)) {
    change(cx.default_global::<MediaLoads>());
}

/// What the view draws with: the theme values it needs.
struct Look<'a> {
    colors: &'a Colors,
    typography: &'a Typography,
}

impl Render for MediaView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.load(window, cx);
        let theme = cx.theme().clone();
        let look = Look {
            colors: &theme.colors,
            typography: &theme.typography,
        };
        let Some(file) = self.file.clone() else {
            return div().id("diff-media").size_full().into_any_element();
        };
        let body = if file.kind.is_image() {
            self.render_images(&look, cx)
        } else {
            let open = self
                .new
                .as_ref()
                .or(self.old.as_ref())
                .and_then(|side| side.origin.open_target(file.github.as_ref()));
            cards::card(&file, self.sizes(), open, look.colors, look.typography)
        };
        div()
            .id("diff-media")
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(look.colors.bg_panel)
            .on_mouse_move(cx.listener(Self::on_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, _| view.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, _, _| view.drag = None),
            )
            .child(body)
            .into_any_element()
    }
}

impl MediaView {
    /// The word that captions an image shown alone: what happened to it in the change
    /// ("Added", "Deleted"), or `None` when the view shows one file of a commit (the Code
    /// screen's viewer), where nothing was added.
    pub fn alone_label(&self) -> Option<&'static str> {
        if self.browsing {
            return None;
        }
        Some(if self.new.is_some() {
            "Added"
        } else {
            "Deleted"
        })
    }

    fn render_images(&self, look: &Look<'_>, cx: &mut Context<'_, Self>) -> AnyElement {
        let compare = self.old.is_some() && self.new.is_some();
        let checker = Checker {
            base: look.colors.bg_inset,
            square: look.colors.hover_panel,
        };
        // One side only: an added or a deleted image, shown alone.
        let alone = !compare;
        let content = if alone {
            let (which, tone) = if self.new.is_some() {
                (Which::New, look.colors.success)
            } else {
                (Which::Old, look.colors.danger)
            };
            let label = self.alone_label();
            let frame = self.frame(which, cx);
            let caption = caption(
                label,
                tone,
                &frame,
                self.side(which).and_then(Side::size),
                look,
            );
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_2()
                .child(self.single_stage(frame, checker, look))
                .child(caption)
                .into_any_element()
        } else {
            let old = self.frame(Which::Old, cx);
            let new = self.frame(Which::New, cx);
            let old_size = self.old.as_ref().and_then(Side::size);
            let new_size = self.new.as_ref().and_then(Side::size);
            let before = caption(Some("Before"), look.colors.danger, &old, old_size, look);
            let after = caption(Some("After"), look.colors.success, &new, new_size, look);
            match self.mode {
                CompareMode::TwoUp => div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .child(self.single_stage(old, checker, look))
                            .child(before),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .child(self.single_stage(new, checker, look))
                            .child(after),
                    )
                    .into_any_element(),
                CompareMode::Swipe | CompareMode::OnionSkin => {
                    let stage = self.compare_stage(old, new, checker, look, cx);
                    let slider =
                        (self.mode == CompareMode::OnionSkin).then(|| self.slider(look, cx));
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .gap_2()
                        .child(stage)
                        .children(slider)
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .gap_4()
                                .child(before)
                                .child(after),
                        )
                        .into_any_element()
                }
            }
        };
        let modes = compare.then(|| {
            let view = cx.weak_entity();
            let selected = CompareMode::ALL
                .iter()
                .position(|mode| *mode == self.mode)
                .unwrap_or(0);
            let control = CompareMode::ALL
                .iter()
                .fold(Segmented::new("diff-media-mode"), |control, mode| {
                    control.segment(mode.label())
                })
                .selected(selected)
                .on_select(move |index, _, cx| {
                    let mode = CompareMode::ALL.get(index).copied().unwrap_or_default();
                    view.update(cx, |view, cx| view.set_mode(mode, cx)).ok();
                });
            // Centred by auto margins, which fall to zero when the control is wider than the
            // pane: then it starts at the left edge, its first segment never clipped.
            div()
                .flex()
                .debug_selector(|| "diff-media-modes".into())
                .child(div().flex_none().mx_auto().child(control))
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .p(metrics::DIFF_HUNK_INSET)
            .children(modes)
            .child(content)
            .into_any_element()
    }

    /// One side's stage: its picture, or a note in its place.
    fn single_stage(&self, frame: Frame, checker: Checker, look: &Look<'_>) -> AnyElement {
        let inner = match frame {
            Frame::Picture(key, picture) => stage::stage(
                vec![Layer::new(key, picture)],
                checker,
                None,
                self.stage.clone(),
            )
            .into_any_element(),
            Frame::Loading => note("Loading…", look).into_any_element(),
            Frame::Note(text) => note(text, look).into_any_element(),
        };
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .rounded(metrics::RADIUS_MD)
            .bg(look.colors.bg_field)
            .overflow_hidden()
            .child(inner)
            .into_any_element()
    }

    /// The swipe or onion-skin stage: both pictures at one scale.
    fn compare_stage(
        &self,
        old: Frame,
        new: Frame,
        checker: Checker,
        look: &Look<'_>,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let swipe = self.mode == CompareMode::Swipe;
        let mut layers = Vec::new();
        let mut notes = Vec::new();
        for (frame, is_new) in [(old, false), (new, true)] {
            match frame {
                Frame::Picture(key, picture) => {
                    let mut layer = Layer::new(key, picture);
                    if is_new && swipe {
                        layer.clip = (self.swipe, 1.);
                    } else if is_new {
                        layer.opacity = self.onion;
                    }
                    layers.push(layer);
                }
                Frame::Loading => notes.push(SharedString::from("Loading…")),
                Frame::Note(text) => notes.push(text),
            }
        }
        let handle = (swipe && layers.len() == 2).then_some((self.swipe, look.colors.accent_solid));
        let stage = if notes.is_empty() {
            stage::stage(layers, checker, handle, self.stage.clone()).into_any_element()
        } else {
            let text: Vec<_> = notes.iter().map(SharedString::as_ref).collect();
            note(text.join(" · "), look).into_any_element()
        };
        div()
            .id("diff-media-stage")
            .relative()
            .flex_1()
            .min_h_0()
            .rounded(metrics::RADIUS_MD)
            .bg(look.colors.bg_field)
            .overflow_hidden()
            .when(swipe, |stage| {
                stage
                    .cursor_col_resize()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_stage_down))
            })
            .child(stage)
            .into_any_element()
    }

    /// The onion-skin slider: the new image's opacity.
    fn slider(&self, look: &Look<'_>, cx: &mut Context<'_, Self>) -> AnyElement {
        let track = Rc::clone(&self.track);
        let knob = metrics::TOGGLE_KNOB;
        div()
            .flex()
            .items_center()
            .justify_center()
            .gap_3()
            .type_style(look.typography.sm())
            .text_color(look.colors.text_secondary)
            .child("Before")
            .child(
                div()
                    .id("diff-media-onion")
                    .relative()
                    .w(metrics::SETTINGS_CONTROL_WIDTH)
                    .h(metrics::CONTROL_HEIGHT_SM)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_track_down))
                    .child(
                        canvas(
                            move |bounds, _, _| track.set(Some(bounds)),
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(metrics::PROGRESS_HEIGHT)
                            .rounded(metrics::PROGRESS_HEIGHT)
                            .bg(look.colors.bg_field),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(relative(self.onion))
                            .ml(-knob / 2.)
                            .size(knob)
                            .rounded(knob)
                            .bg(look.colors.accent_solid),
                    ),
            )
            .child("After")
            .into_any_element()
    }
}

/// A side's caption: its label in the side's colour, then dimensions and size.
fn caption(
    label: Option<&'static str>,
    tone: gpui::Hsla,
    frame: &Frame,
    size: Option<u64>,
    look: &Look<'_>,
) -> AnyElement {
    let dimensions = match frame {
        Frame::Picture(_, picture) => Some(format!(
            "{} × {} px",
            picture.size.width.as_f32().round(),
            picture.size.height.as_f32().round()
        )),
        Frame::Loading | Frame::Note(_) => None,
    };
    let facts: Vec<String> = dimensions
        .into_iter()
        .chain(size.map(cards::format_size))
        .collect();
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .min_w_0()
        .h(metrics::LABEL_HEIGHT)
        .type_style(look.typography.sm())
        .font_features(Typography::tabular_features())
        .when_some(label, |row, label| {
            row.child(div().flex_none().text_color(tone).child(label))
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(look.colors.text_secondary)
                .child(facts.join(" · ")),
        )
        .into_any_element()
}

/// Muted words centred in a stage.
fn note(text: impl Into<SharedString>, look: &Look<'_>) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_3()
        .type_style(look.typography.sm())
        .text_color(look.colors.text_tertiary)
        .child(text.into())
}

/// The media file for a diff from `origins`, when the file at `path` is shown as media:
/// any binary file, and an SVG unless its source was asked for.
pub(crate) fn media_file(
    path: &BString,
    status: FileStatus,
    old: Option<Origin>,
    new: Option<Origin>,
    github: Option<RemoteRepo>,
) -> MediaFile {
    let kind = MediaKind::of(path.as_bytes());
    let (old, new) = match status {
        FileStatus::Added => (None, new),
        FileStatus::Deleted => (old, None),
        _ => (old, new),
    };
    MediaFile {
        kind,
        status,
        old,
        new,
        github,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_comes_from_the_extension() {
        assert_eq!(MediaKind::of(b"assets/logo.PNG"), MediaKind::Image);
        assert_eq!(MediaKind::of(b"a.jpeg"), MediaKind::Image);
        assert_eq!(MediaKind::of(b"spin.gif"), MediaKind::Image);
        assert_eq!(MediaKind::of(b"public/favicon.ico"), MediaKind::Image);
        assert_eq!(MediaKind::of(b"res/splash.BMP"), MediaKind::Image);
        assert_eq!(MediaKind::of(b"icon.svg"), MediaKind::Svg);
        assert_eq!(MediaKind::of(b"demo.mov"), MediaKind::Video);
        assert_eq!(MediaKind::of(b"guide.pdf"), MediaKind::Other);
        assert_eq!(
            MediaKind::of(b"dir.png/blob"),
            MediaKind::Other,
            "the name's extension"
        );
        assert_eq!(MediaKind::of(b"Makefile"), MediaKind::Other);
    }

    #[gpui::test]
    fn repeated_refreshes_of_a_working_tree_file_never_accumulate_tasks(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Arc;

        let repo = lycoris_testkit::TestRepo::script("write a.bin hello\ncommit init");
        let git_repo = Arc::new(
            lycoris_git::Repository::discover_with(
                repo.path(),
                lycoris_git::RepositoryOptions {
                    env: lycoris_git::GitEnv::hermetic(repo.home()),
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let file = media_file(
            &BString::from("a.bin"),
            FileStatus::Modified,
            Some(Origin::Git {
                repository: git_repo.clone(),
                version: GitVersion::Index,
                path: BString::from("a.bin"),
            }),
            Some(Origin::Git {
                repository: git_repo,
                version: GitVersion::Worktree,
                path: BString::from("a.bin"),
            }),
            None,
        );
        let (view, cx) = cx.add_window_view(|_, cx| MediaView::new(cx));
        for _ in 0..5 {
            view.update(cx, |v, cx| v.show(file.clone(), cx));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
        }
        view.read_with(cx, |v, _| {
            assert!(
                v.tasks.iter().all(Option::is_none),
                "completed locate/read tasks must clear their slots instead of accumulating"
            );
        });
    }
}
