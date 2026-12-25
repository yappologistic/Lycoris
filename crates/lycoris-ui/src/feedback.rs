//! Transient and persistent feedback: toasts and banners.

use std::fmt;

use gpui::{
    Animation, AnimationExt as _, App, ClickEvent, ElementId, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, Colors, Elevation, metrics, motion};

use crate::{Button, ButtonSize, Icon, IconButton, IconButtonSize, StyledExt as _, Surface};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// What a toast or banner reports, which picks its icon and colours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    /// Neutral information ("Offline. Showing data from 14:02.").
    #[default]
    Info,
    /// Something finished well. Toasts show no icon for it; success is the normal case.
    Success,
    /// Something needs attention but nothing failed.
    Warning,
    /// Something failed.
    Danger,
}

impl Tone {
    fn icon(self) -> IconName {
        match self {
            Self::Info => IconName::Info,
            Self::Success => IconName::CircleCheck,
            Self::Warning => IconName::TriangleAlert,
            Self::Danger => IconName::CircleX,
        }
    }

    fn icon_color(self, colors: &Colors) -> Hsla {
        match self {
            Self::Info => colors.icon_default,
            Self::Success => colors.success,
            Self::Warning => colors.warning,
            Self::Danger => colors.danger,
        }
    }

    fn banner_background(self, colors: &Colors) -> Hsla {
        match self {
            Self::Info => colors.bg_inset,
            Self::Success => colors.success_subtle,
            Self::Warning => colors.warning_subtle,
            Self::Danger => colors.danger_subtle,
        }
    }
}

/// The lines a toast's message takes at most: room for a refusal of some 300 characters that says
/// what to do.
const TOAST_MAX_LINES: usize = 6;

/// A short past-tense message ("Discarded changes to 3 files") on a level-1 surface, with at
/// most one ghost action ("Undo"). A message wider than the toast goes on in the next line.
///
/// It slides in when first rendered. The owner shows one at a time, anchors it 16 px above
/// the status bar at the sheet's left edge, and removes it after `motion::TOAST_DISMISS`
/// (`TOAST_DISMISS_WITH_ACTION` with an action), pausing while hovered; it may draw it
/// [`Toast::leaving`] for `motion::TOAST_EXIT` more. Errors that need
/// reading use a [`Banner`] instead.
#[derive(IntoElement)]
pub struct Toast {
    id: ElementId,
    message: SharedString,
    tone: Tone,
    action: Option<(SharedString, ClickHandler)>,
    /// How opaque it still is while it leaves.
    leaving: Option<f32>,
}

impl Toast {
    /// A toast reading `message`.
    pub fn new(id: impl Into<ElementId>, message: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            message: message.into(),
            tone: Tone::Info,
            action: None,
            leaving: None,
        }
    }

    /// Sets the tone. Only [`Tone::Danger`] and [`Tone::Warning`] show a leading icon.
    #[must_use]
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// Adds the one action, labelled with a verb ("Undo", "Open pull request").
    #[must_use]
    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.action = Some((label.into(), Box::new(handler)));
        self
    }

    /// Draws the toast as it leaves, `opacity` (0–1) of it still showing: in place, without
    /// its entrance, its button a picture that no longer acts.
    #[must_use]
    pub fn leaving(mut self, opacity: f32) -> Self {
        self.leaving = Some(opacity.clamp(0.0, 1.0));
        self
    }
}

impl fmt::Debug for Toast {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Toast")
            .field("id", &self.id)
            .field("message", &self.message)
            .field("tone", &self.tone)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for Toast {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let show_icon = matches!(self.tone, Tone::Danger | Tone::Warning);
        let leaving = self.leaving;
        let toast = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .min_h(metrics::TOAST_HEIGHT)
            .max_w(metrics::TOAST_MAX_WIDTH)
            .px_3()
            .py_2()
            .rounded(metrics::RADIUS_LG)
            // A raised fill and shadow lift it; no outline.
            .bg(colors.bg_raised)
            .shadow(Elevation::Level1.shadow(theme.appearance))
            .font_family(theme.typography.ui_family.clone())
            .type_style(theme.typography.md())
            .text_color(colors.text_primary)
            .when(show_icon, |toast| {
                toast.child(Icon::new(self.tone.icon()).color(self.tone.icon_color(&colors)))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .line_clamp(TOAST_MAX_LINES)
                    .child(self.message),
            )
            .when_some(self.action, |toast, (label, handler)| {
                // Pull the button to the edge so its fill lines up with the toast's padding.
                // The button of a leaving toast has another id: nothing finds it.
                let name = if leaving.is_some() {
                    "left"
                } else {
                    "action"
                };
                toast.child(
                    div().mr_neg_1p5().child(
                        Button::new((self.id.clone(), name), label)
                            .ghost()
                            .size(ButtonSize::Sm)
                            .surface(Surface::Raised)
                            .picture(leaving.is_some())
                            .on_click(handler),
                    ),
                )
            });
        if let Some(opacity) = leaving {
            return toast.opacity(opacity).into_any_element();
        }

        // Under reduced motion GPUI draws the end state at once.
        toast
            .with_animation(
                (self.id, "enter"),
                Animation::new(motion::TOAST_ENTER).with_easing(motion::ease_out),
                |toast, delta| {
                    toast
                        .opacity(delta)
                        .top(metrics::TOAST_ENTER_OFFSET * (1.0 - delta))
                },
            )
            .into_any_element()
    }
}

/// The most secondary buttons a [`Banner`] shows besides its primary one.
const BANNER_MAX_SECONDARY_ACTIONS: usize = 2;

/// The element-id suffixes of a banner's secondary buttons, in order.
const SECONDARY_IDS: [&str; BANNER_MAX_SECONDARY_ACTIONS] = ["action", "action-2"];

/// A persistent message across the top of a region, under its header: icon, text, its
/// buttons and a dismiss button.
///
/// For conditions that last until something changes ("Push rejected: origin has 2 commits
/// you don't have.", "Offline. Showing data from 14:02."). Most banners offer one secondary
/// button ("Pull"); an operation in progress offers its next step as the primary button and
/// up to two alternatives ("Continue rebase", "Skip commit", "Abort rebase"). The
/// primary button comes first. A double click counts once: the banner of the next step may be
/// there for the second click. Tests find the banner by its id (the debug selector) and a
/// button by the debug selector `banner-action:<label>`.
#[derive(IntoElement)]
pub struct Banner {
    id: ElementId,
    message: SharedString,
    tone: Tone,
    primary: Option<(SharedString, ClickHandler)>,
    secondary: Vec<(SharedString, ClickHandler)>,
    on_dismiss: Option<ClickHandler>,
}

impl Banner {
    /// A banner reading `message` in `tone`.
    pub fn new(id: impl Into<ElementId>, tone: Tone, message: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            message: message.into(),
            tone,
            primary: None,
            secondary: Vec::new(),
            on_dismiss: None,
        }
    }

    /// Adds a secondary button ("Pull", "Resolve", "Sign in") after those added before. A
    /// banner shows at most two; more are a bug and are left out.
    #[must_use]
    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        debug_assert!(
            self.secondary.len() < BANNER_MAX_SECONDARY_ACTIONS,
            "a banner has at most {BANNER_MAX_SECONDARY_ACTIONS} secondary buttons"
        );
        if self.secondary.len() < BANNER_MAX_SECONDARY_ACTIONS {
            self.secondary.push((label.into(), Box::new(handler)));
        }
        self
    }

    /// Sets the primary button ("Continue merge"), drawn filled before the secondary ones.
    #[must_use]
    pub fn primary_action(
        mut self,
        label: impl Into<SharedString>,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.primary = Some((label.into(), Box::new(handler)));
        self
    }

    /// Shows a dismiss button that runs `handler`.
    #[must_use]
    pub fn on_dismiss(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_dismiss = Some(Box::new(handler));
        self
    }
}

impl fmt::Debug for Banner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Banner")
            .field("id", &self.id)
            .field("message", &self.message)
            .field("tone", &self.tone)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for Banner {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let id = self.id;
        let primary = self.primary.map(|(label, handler)| {
            banner_action(
                &label,
                Button::new((id.clone(), "primary"), label.clone())
                    .primary()
                    .size(ButtonSize::Sm)
                    .on_first_click(handler),
            )
        });
        let secondary =
            self.secondary
                .into_iter()
                .zip(SECONDARY_IDS)
                .map(|((label, handler), name)| {
                    banner_action(
                        &label,
                        Button::new((id.clone(), name), label.clone())
                            .size(ButtonSize::Sm)
                            .on_first_click(handler),
                    )
                });
        let selector = id.to_string();
        div()
            .debug_selector(move || selector)
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .w_full()
            .h(metrics::BANNER_HEIGHT)
            .pl_4()
            .pr_2()
            .bg(self.tone.banner_background(&colors))
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .type_style(theme.typography.md())
            .text_color(colors.text_primary)
            .child(Icon::new(self.tone.icon()).color(self.tone.icon_color(&colors)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.message),
            )
            .children(primary)
            .children(secondary)
            .when_some(self.on_dismiss, |banner, handler| {
                banner.child(
                    IconButton::new((id, "dismiss"), IconName::X)
                        .size(IconButtonSize::Sm)
                        .surface(Surface::Panel)
                        .tooltip("Dismiss", None)
                        .on_click(handler),
                )
            })
    }
}

/// `button`, labelled `label`, findable in tests as `banner-action:<label>`.
fn banner_action(label: &SharedString, button: Button) -> impl IntoElement + use<> {
    let selector = format!("banner-action:{label}");
    div().debug_selector(move || selector).child(button)
}
