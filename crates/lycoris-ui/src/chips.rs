//! Small labels and indicators: state chips, GitHub labels, ref chips, inline branch names,
//! counters, status dots, file status letters, avatars, progress bars and empty states.
//!
//! Semantic colour never appears alone: every coloured chip, dot or letter comes with a
//! glyph, a letter or a word that says the same thing.

use gpui::{
    App, ElementId, Entity, Hsla, ImageSource, IntoElement, ParentElement as _, RenderOnce,
    Resource, SharedString, Styled as _, StyledImage as _, Window, div, img,
    prelude::FluentBuilder as _, relative,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, Colors, Typography, metrics, motion};

use crate::{BoundedImageCache, Icon, StyledExt as _, avatar_url, motion::ease_unless};

/// The meaning a coloured indicator carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StateTone {
    /// Open, passed, approved, added.
    Success,
    /// Closed, failed, changes requested, removed.
    Danger,
    /// Pending, modified, needs attention.
    Warning,
    /// Merged, or an issue closed as completed.
    Merged,
    /// Draft, skipped, cancelled, not planned.
    #[default]
    Neutral,
}

impl StateTone {
    /// The tone's foreground colour.
    pub fn color(self, colors: &Colors) -> Hsla {
        match self {
            Self::Success => colors.success,
            Self::Danger => colors.danger,
            Self::Warning => colors.warning,
            Self::Merged => colors.state_merged,
            Self::Neutral => colors.state_neutral,
        }
    }

    /// The tone's quiet background. The neutral state has no subtle token, so it
    /// takes the neutral selection fill, the step that stays visible on the sheet in both
    /// themes (`bg.inset` would vanish on the light sheet).
    pub fn subtle(self, colors: &Colors) -> Hsla {
        match self {
            Self::Success => colors.success_subtle,
            Self::Danger => colors.danger_subtle,
            Self::Warning => colors.warning_subtle,
            Self::Merged => colors.merged_subtle,
            Self::Neutral => colors.sel_panel,
        }
    }
}

/// The one state chip of a detail header: icon and word in the state's colour on its subtle
/// background ("Open", "Merged", "Draft").
#[derive(Clone, Debug, IntoElement)]
pub struct StateChip {
    icon: IconName,
    label: SharedString,
    tone: StateTone,
}

impl StateChip {
    /// A chip reading `label` with `icon`, coloured by `tone`.
    pub fn new(icon: IconName, label: impl Into<SharedString>, tone: StateTone) -> Self {
        Self {
            icon,
            label: label.into(),
            tone,
        }
    }
}

impl RenderOnce for StateChip {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let color = self.tone.color(&colors);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(metrics::CHIP_HEIGHT)
            .pl_1p5()
            .pr_2()
            .rounded(metrics::RADIUS_MD)
            .bg(self.tone.subtle(&colors))
            .type_style(theme.typography.sm_medium())
            .text_color(color)
            .whitespace_nowrap()
            .child(Icon::new(self.icon).size(metrics::ICON_SM).color(color))
            .child(self.label)
    }
}

/// A GitHub label: its name in a neutral outlined chip, with an 8 px dot in the label's own
/// colour. The label colour never fills the chip.
#[derive(Clone, Debug, IntoElement)]
pub struct LabelChip {
    name: SharedString,
    color: Hsla,
}

impl LabelChip {
    /// A label named `name` whose GitHub colour is `color`.
    pub fn new(name: impl Into<SharedString>, color: Hsla) -> Self {
        Self {
            name: name.into(),
            color,
        }
    }
}

impl RenderOnce for LabelChip {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(metrics::LABEL_HEIGHT)
            .px_1p5()
            .rounded(metrics::RADIUS_SM)
            .bg(colors.chip_fill)
            .type_style(theme.typography.sm())
            .text_color(colors.text_secondary)
            .whitespace_nowrap()
            .child(
                div()
                    .flex_none()
                    .size(metrics::LABEL_DOT)
                    .rounded_full()
                    .bg(self.color),
            )
            .child(self.name)
    }
}

/// What a [`RefChip`] points at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RefKind {
    /// A local branch.
    #[default]
    Branch,
    /// The checked-out branch: drawn stronger.
    Head,
    /// A remote-tracking branch (`origin/main`).
    Remote,
    /// A tag: gets a tag icon.
    Tag,
}

/// A ref name on a commit row in History, in the code font.
#[derive(Clone, Debug, IntoElement)]
pub struct RefChip {
    name: SharedString,
    kind: RefKind,
}

impl RefChip {
    /// A chip for the ref `name`.
    pub fn new(name: impl Into<SharedString>, kind: RefKind) -> Self {
        Self {
            name: name.into(),
            kind,
        }
    }
}

impl RenderOnce for RefChip {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        // A tinted chip, no outline; the checked-out branch is told apart by
        // its brighter name.
        let text = if self.kind == RefKind::Head {
            colors.text_primary
        } else {
            colors.text_secondary
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(metrics::REF_CHIP_HEIGHT)
            .px_1p5()
            .rounded(metrics::RADIUS_SM)
            .bg(colors.chip_fill)
            .font_family(theme.typography.code_family.clone())
            .type_style(theme.typography.xs())
            .text_color(text)
            .whitespace_nowrap()
            .when(self.kind == RefKind::Tag, |chip| {
                chip.child(Icon::new(IconName::Tag).size(metrics::ICON_XS).color(text))
            })
            .child(self.name)
    }
}

/// A branch name inside a sentence ("Merge `feature/graph` into `main`").
#[derive(Clone, Debug, IntoElement)]
pub struct BranchName {
    name: SharedString,
}

impl BranchName {
    /// The branch `name`.
    pub fn new(name: impl Into<SharedString>) -> Self {
        Self { name: name.into() }
    }
}

impl RenderOnce for BranchName {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        div()
            .flex_none()
            .px_1p5()
            .py_px()
            .rounded(metrics::RADIUS_SM)
            .bg(colors.chip_fill)
            .font_family(theme.typography.code_family.clone())
            .type_style(theme.typography.code_sm())
            .text_color(colors.text_primary)
            .whitespace_nowrap()
            .child(self.name)
    }
}

/// A count beside a label: plain tabular figures in `text.tertiary`, or a keycap-shaped badge
/// inside a button ("Review 2").
#[derive(Clone, Debug, IntoElement)]
pub struct Counter {
    count: usize,
    badge: bool,
}

impl Counter {
    /// A plain count.
    pub fn new(count: usize) -> Self {
        Self {
            count,
            badge: false,
        }
    }

    /// Draws the count as an 18 px badge, for use inside a button.
    #[must_use]
    pub fn badge(mut self) -> Self {
        self.badge = true;
        self
    }
}

impl RenderOnce for Counter {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let text = SharedString::from(self.count.to_string());
        let counter = div()
            .flex_none()
            .font_features(Typography::tabular_features())
            .whitespace_nowrap();
        if self.badge {
            counter
                .flex()
                .items_center()
                .justify_center()
                .h(metrics::KEYCAP_SIZE)
                .min_w(metrics::KEYCAP_SIZE)
                .px_1()
                .rounded(metrics::RADIUS_SM)
                .bg(colors.sel_panel)
                .type_style(theme.typography.xs())
                .text_color(colors.text_primary)
                .child(text)
        } else {
            counter
                .type_style(theme.typography.sm())
                .text_color(colors.text_tertiary)
                .child(text)
        }
    }
}

/// A 6 px dot that colours the text beside it (never on its own).
#[derive(Clone, Copy, Debug, IntoElement)]
pub struct StatusDot {
    tone: StateTone,
}

impl StatusDot {
    /// A dot in `tone`'s colour.
    pub fn new(tone: StateTone) -> Self {
        Self { tone }
    }
}

impl RenderOnce for StatusDot {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .flex_none()
            .size(metrics::STATUS_DOT)
            .rounded_full()
            .bg(self.tone.color(&cx.theme().colors))
    }
}

/// How a file changed, as shown by its [`StatusLetter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    /// A (added).
    Added,
    /// M (modified).
    Modified,
    /// D (deleted).
    Deleted,
    /// R (renamed).
    Renamed,
    /// C (copied).
    Copied,
    /// U (unmerged: a conflict), with a warning icon.
    Unmerged,
    /// ? (untracked).
    Untracked,
}

impl FileChange {
    fn letter(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::Unmerged => "U",
            Self::Untracked => "?",
        }
    }

    fn color(self, colors: &Colors) -> Hsla {
        match self {
            Self::Added => colors.success,
            Self::Modified => colors.warning,
            Self::Deleted | Self::Unmerged => colors.danger,
            Self::Renamed | Self::Copied => colors.text_secondary,
            Self::Untracked => colors.text_tertiary,
        }
    }
}

/// The status letter at the right end of a file row, in a 12 px column.
#[derive(Clone, Copy, Debug, IntoElement)]
pub struct StatusLetter {
    change: FileChange,
}

impl StatusLetter {
    /// The letter for `change`.
    pub fn new(change: FileChange) -> Self {
        Self { change }
    }
}

impl RenderOnce for StatusLetter {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let color = self.change.color(&theme.colors);
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .gap_1()
            .min_w(metrics::STATUS_LETTER_WIDTH)
            .font_family(theme.typography.code_family.clone())
            .type_style(theme.typography.xs())
            .text_color(color)
            .when(self.change == FileChange::Unmerged, |letter| {
                letter.child(
                    Icon::new(IconName::TriangleAlert)
                        .size(metrics::ICON_XS)
                        .color(color),
                )
            })
            .child(self.change.letter())
    }
}

/// The size of an [`Avatar`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AvatarSize {
    /// 16 px, inline with text.
    Xs,
    /// 20 px, in list rows.
    #[default]
    Sm,
    /// 24 px, in comment threads.
    Md,
    /// 32 px, in the profile popover.
    Lg,
}

/// A person's GitHub avatar, round, or their initial on `avatar.bg` until (or unless) the
/// image loads.
///
/// A picture given as an avatar address is asked for at the size drawn, in device pixels
/// (`avatar_url`), and is kept in the cache shared with every avatar
/// ([`BoundedImageCache::share_with_avatars`]) unless [`Avatar::image_cache`] names another,
/// so a session that shows thousands of people holds only the pictures drawn most recently.
#[derive(Clone, IntoElement)]
pub struct Avatar {
    login: SharedString,
    image: Option<ImageSource>,
    image_cache: Option<Entity<BoundedImageCache>>,
    size: AvatarSize,
}

impl Avatar {
    /// The avatar of `login`, showing its initial.
    pub fn new(login: impl Into<SharedString>) -> Self {
        Self {
            login: login.into(),
            image: None,
            image_cache: None,
            size: AvatarSize::Sm,
        }
    }

    /// Shows `image` (usually the avatar URL) once it has loaded.
    #[must_use]
    pub fn image(mut self, image: impl Into<ImageSource>) -> Self {
        self.image = Some(image.into());
        self
    }

    /// Keeps the loaded image in `cache` rather than the one shared by every avatar.
    #[must_use]
    pub fn image_cache(mut self, cache: &Entity<BoundedImageCache>) -> Self {
        self.image_cache = Some(cache.clone());
        self
    }

    /// Sets the size.
    #[must_use]
    pub fn size(mut self, size: AvatarSize) -> Self {
        self.size = size;
        self
    }
}

impl std::fmt::Debug for Avatar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Avatar")
            .field("login", &self.login)
            .field("has_image", &self.image.is_some())
            .field("size", &self.size)
            .field(
                "image_cache",
                &self.image_cache.as_ref().map(Entity::entity_id),
            )
            .finish()
    }
}

impl RenderOnce for Avatar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let image_cache = self
            .image_cache
            .or_else(|| BoundedImageCache::of_avatars(cx));
        let theme = cx.theme();
        let colors = theme.colors;
        let (side, style) = match self.size {
            AvatarSize::Xs => (metrics::AVATAR_XS, theme.typography.xs()),
            AvatarSize::Sm => (metrics::AVATAR_SM, theme.typography.xs()),
            AvatarSize::Md => (metrics::AVATAR_MD, theme.typography.sm()),
            AvatarSize::Lg => (metrics::AVATAR_LG, theme.typography.md()),
        };
        let initial: SharedString = self
            .login
            .chars()
            .next()
            .map_or_else(String::new, |first| first.to_uppercase().collect())
            .into();
        let initials = move || {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(colors.avatar_bg)
                .type_style(style)
                .text_color(colors.text_secondary)
                .child(initial.clone())
        };
        div()
            .flex_none()
            .size(side)
            .rounded_full()
            .overflow_hidden()
            .map(|avatar| match self.image {
                Some(image) => {
                    let fallback = initials.clone();
                    let image = at_drawn_size(image, side, window);
                    let picture = match &image_cache {
                        Some(cache) => img(image).image_cache(cache),
                        None => img(image),
                    };
                    avatar.child(
                        picture
                            .size_full()
                            .rounded_full()
                            .with_fallback(move || fallback().into_any_element())
                            .with_loading(move || initials().into_any_element()),
                    )
                }
                None => avatar.child(initials()),
            })
    }
}

/// `image` asking for a picture `side` wide on this window's display, when it is an avatar
/// address that takes a size; any other source as it is.
fn at_drawn_size(image: ImageSource, side: gpui::Pixels, window: &Window) -> ImageSource {
    let ImageSource::Resource(Resource::Uri(uri)) = &image else {
        return image;
    };
    let px = avatar_url::device_pixels(side, window.scale_factor());
    match avatar_url::sized(uri.as_ref(), px) {
        Some(sized) => ImageSource::from(sized),
        None => image,
    }
}

/// A determinate progress bar, neutral rather than the accent (progress is not a selection),
/// with an optional label above it ("Receiving objects 1,204 of 3,118").
///
/// The bar eases to each new fraction. It never runs backwards: a lower fraction is the next
/// phase of the work starting over, and shows at once. So does a step too small to see, which
/// keeps long work that creeps forward from drawing the window at the display's full rate.
#[derive(Clone, Debug, IntoElement)]
pub struct ProgressBar {
    id: ElementId,
    fraction: f32,
    label: Option<SharedString>,
}

impl ProgressBar {
    /// A bar filled to `fraction` (clamped to 0–1). Keep the same `id` while the work runs.
    pub fn new(id: impl Into<ElementId>, fraction: f32) -> Self {
        Self {
            id: id.into(),
            fraction: fraction.clamp(0.0, 1.0),
            label: None,
        }
    }

    /// Shows `label` above the bar.
    #[must_use]
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }
}

/// The least a progress bar moves by easing: two pixels of a bar in a dialog.
const PROGRESS_MIN_STEP: f32 = 0.005;

impl RenderOnce for ProgressBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let fraction = self.fraction;
        let drawn = ease_unless(
            self.id,
            fraction,
            |last, arrived| fraction < last || (arrived && fraction - last < PROGRESS_MIN_STEP),
            motion::PROGRESS,
            motion::ease_out,
            window,
            cx,
        );
        let theme = cx.theme();
        let colors = theme.colors;
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .w_full()
            .children(self.label.map(|label| {
                div()
                    .type_style(theme.typography.sm())
                    .text_color(colors.text_secondary)
                    .font_features(Typography::tabular_features())
                    .child(label)
            }))
            .child(
                div()
                    .w_full()
                    .h(metrics::PROGRESS_HEIGHT)
                    .rounded(metrics::RADIUS_XS)
                    .bg(colors.pressed)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(relative(drawn))
                            .rounded(metrics::RADIUS_XS)
                            .bg(colors.text_secondary),
                    ),
            )
    }
}

/// What an empty list or view says: a title, a sentence and the next useful action, each
/// line centred. No illustration. A region shows it inside a [`crate::Placeholder`], which
/// centres it in the space the content would take.
#[derive(IntoElement)]
pub struct EmptyState {
    title: SharedString,
    description: Option<SharedString>,
    action: Option<gpui::AnyElement>,
}

impl EmptyState {
    /// An empty state titled `title` ("No local changes").
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            description: None,
            action: None,
        }
    }

    /// Adds the sentence under the title ("Edits you make in lycoris appear here.").
    #[must_use]
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Adds the next useful action, usually a secondary button.
    #[must_use]
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl std::fmt::Debug for EmptyState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmptyState")
            .field("title", &self.title)
            .field("description", &self.description)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        div()
            .flex()
            .flex_col()
            .items_center()
            // A description that wraps stays centred line by line.
            .text_center()
            .gap_1()
            .max_w(metrics::HELP_TEXT_WIDTH)
            .child(
                div()
                    .type_style(theme.typography.md_medium())
                    .text_color(colors.text_primary)
                    .child(self.title),
            )
            .children(self.description.map(|description| {
                div()
                    .type_style(theme.typography.md())
                    .text_color(colors.text_secondary)
                    .child(description)
            }))
            .children(self.action.map(|action| div().pt_3().child(action)))
    }
}
