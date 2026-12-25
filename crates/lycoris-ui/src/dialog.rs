//! Modal dialogs and their `dialog::*` actions, bound to Enter, Esc,
//! Tab and Shift+Tab in the `Dialog` key context.
//!
//! # Keyboard
//!
//! - Enter runs the dialog's confirm handler, including from a focused text field inside,
//!   except where the focused control takes Enter itself: a focused button activates (Tab to
//!   Cancel, Enter cancels) and a focused select opens its list. Ctrl+Enter always confirms
//!   (a text area breaks the line on Enter).
//! - Esc runs the cancel handler.
//! - Tab and Shift+Tab move focus through the dialog's controls (fields, checkboxes, selects,
//!   segmented controls, buttons) in the order they are drawn, wrapping around inside the
//!   dialog: what lies behind the scrim never takes focus while it is open.
//!
//! A field or picker inside a dialog that acts on Enter or Esc itself (a picker adding the
//! highlighted person) handles the field's `text::Confirm` or `text::Cancel` action on an
//! element around the field and stops it there; otherwise the key reaches the dialog. It
//! never acts on the field's `Confirmed` or `Cancelled` event as well, which would run the
//! dialog's handler a second time.
//!
//! # Motion
//!
//! The scrim belongs to the window, not to one dialog: it fades in with the first dialog, stays
//! put while one [`Dialog`] replaces another, and fades out after the last one closed
//! ([`closing_scrim`]). A view with a scrim of its own takes no part in this. The sheet fades in
//! over the scrim. A closed sheet is gone at once: its view, and any work it owns, ends with it,
//! and nothing of it can be clicked again.

use std::{fmt, rc::Rc, time::Duration};

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, ElementId, FocusHandle, Global,
    InteractiveElement as _, IntoElement, ParentElement, Pixels, RenderOnce, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, actions, deferred, div,
    prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, Elevation, metrics, motion};

use crate::{Eased, ScrollbarOverlay, StyledExt as _, button, select};

actions!(
    dialog,
    [
        /// Runs the dialog's primary action (Enter, or Ctrl+Enter from a text area where Enter
        /// breaks the line).
        Confirm,
        /// Closes the dialog without acting (Esc).
        Cancel,
        /// Moves focus to the dialog's next control, after the last one back to the first
        /// (Tab).
        FocusNext,
        /// Moves focus to the dialog's previous control, before the first one to the last
        /// (Shift+Tab).
        FocusPrevious,
    ]
);

/// The default bindings in the `Dialog` context.
pub(crate) fn bindings() -> Vec<gpui::KeyBinding> {
    let context = Some("Dialog");
    // A focused button or select handles Enter itself (activates, opens its list).
    let enter_context = format!(
        "Dialog && !{} && !{}",
        button::KEY_CONTEXT,
        select::KEY_CONTEXT
    );
    vec![
        gpui::KeyBinding::new("enter", Confirm, Some(enter_context.as_str())),
        gpui::KeyBinding::new("ctrl-enter", Confirm, context),
        gpui::KeyBinding::new("escape", Cancel, context),
        gpui::KeyBinding::new("tab", FocusNext, context),
        gpui::KeyBinding::new("shift-tab", FocusPrevious, context),
    ]
}

type Handler = Rc<dyn Fn(&mut Window, &mut App) + 'static>;

/// The width of a [`Dialog`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DialogWidth {
    /// 480 px: confirmations and simple prompts.
    #[default]
    Sm,
    /// 560 px: clone, add and create repository.
    Md,
    /// 720 px: larger forms.
    Lg,
    /// The whole window inside the scrim's padding, in height too: an editor whose panes
    /// scroll on their own. The body fills the sheet, so a `flex_1` child takes what is left.
    Window,
}

impl DialogWidth {
    /// The fixed width; `None` fills the window.
    fn pixels(self) -> Option<Pixels> {
        match self {
            Self::Sm => Some(metrics::DIALOG_WIDTH_SM),
            Self::Md => Some(metrics::DIALOG_WIDTH_MD),
            Self::Lg => Some(metrics::DIALOG_WIDTH_LG),
            Self::Window => None,
        }
    }
}

/// A modal dialog: a scrim over the window and a centred level-2 sheet with a title, a body
/// and right-aligned footer buttons (Cancel, then the primary on the right).
///
/// Mount it as the last child of the window's root element while it is open, never inside a
/// pane: the scrim fills the dialog's parent, so inside a pane it would dim only that pane
/// and leave the rest of the window clickable. Enter runs [`Dialog::on_confirm`]
/// and Esc runs [`Dialog::on_cancel`], including from a focused text field inside, and Tab
/// moves between its controls (see the module docs); the owning view moves focus to the
/// first field when it opens the dialog. Dialogs never stack.
///
/// The sheet is never taller than the window: on a small window the body scrolls between the
/// title and the footer, which stay in view, with a scrollbar in the sheet's right padding.
#[derive(IntoElement)]
pub struct Dialog {
    id: ElementId,
    title: SharedString,
    width: DialogWidth,
    body: Vec<AnyElement>,
    footer: Vec<AnyElement>,
    on_confirm: Option<Handler>,
    on_cancel: Option<Handler>,
}

impl Dialog {
    /// An empty small dialog titled `title`.
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            width: DialogWidth::Sm,
            body: Vec::new(),
            footer: Vec::new(),
            on_confirm: None,
            on_cancel: None,
        }
    }

    /// Sets the width.
    #[must_use]
    pub fn width(mut self, width: DialogWidth) -> Self {
        self.width = width;
        self
    }

    /// Adds a footer button (or any element); add Cancel first and the primary last.
    #[must_use]
    pub fn footer(mut self, element: impl IntoElement) -> Self {
        self.footer.push(element.into_any_element());
        self
    }

    /// Runs `handler` on Enter.
    #[must_use]
    pub fn on_confirm(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_confirm = Some(Rc::new(handler));
        self
    }

    /// Runs `handler` on Esc and on a click on the scrim.
    #[must_use]
    pub fn on_cancel(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Rc::new(handler));
        self
    }
}

impl ParentElement for Dialog {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.body.extend(elements);
    }
}

impl fmt::Debug for Dialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dialog")
            .field("id", &self.id)
            .field("title", &self.title)
            .field("width", &self.width)
            .finish_non_exhaustive()
    }
}

/// How much of the scrim shows (module docs).
struct Scrim(Eased);

impl Global for Scrim {}

impl Scrim {
    /// Heads for `target` and returns how much shows in this frame, asking for the next one
    /// while it moves.
    fn ease_to(target: f32, duration: Duration, window: &Window, cx: &mut App) -> f32 {
        let now = cx.background_executor().now();
        let still = cx.reduce_motion();
        if !cx.has_global::<Self>() {
            cx.set_global(Self(Eased::at(0.0)));
        }
        let scrim = &mut cx.global_mut::<Self>().0;
        if still {
            scrim.jump(target);
        } else {
            scrim.retarget(target, now, duration, motion::ease_out);
        }
        if !scrim.is_settled(now) {
            window.request_animation_frame();
        }
        scrim.value(now)
    }
}

/// The rest of the scrim after the last dialog closed, fading out, or `None` once it is gone.
///
/// The window's root view draws it whenever no dialog is open, where the dialog would be. It
/// takes no clicks: what lies under it works from the moment the dialog closed.
pub fn closing_scrim(window: &Window, cx: &mut App) -> Option<AnyElement> {
    if !cx.has_global::<Scrim>() {
        return None;
    }
    let shown = Scrim::ease_to(0.0, motion::DIALOG_CLOSE, window, cx);
    (shown > 0.0).then(|| {
        let scrim = cx.theme().colors.scrim;
        deferred(
            div()
                .debug_selector(|| "closing-scrim".into())
                .absolute()
                .inset_0()
                .bg(scrim.opacity(shown)),
        )
        .into_any_element()
    })
}

impl RenderOnce for Dialog {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scrim = Scrim::ease_to(1.0, motion::DIALOG_OPEN, window, cx);
        // Never a Tab stop itself: it only tells whether focus is inside the dialog.
        let focus = window
            .use_keyed_state((self.id.clone(), "focus"), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let (next_trap, previous_trap) = (focus.clone(), focus.clone());
        let scroll = window
            .use_keyed_state((self.id.clone(), "body-scroll"), cx, |_, _| {
                ScrollHandle::new()
            })
            .read(cx)
            .clone();
        let theme = cx.theme();
        let colors = theme.colors;
        let on_confirm = self.on_confirm;
        let on_cancel = self.on_cancel;
        let scrim_cancel = on_cancel.clone();
        // The body scrolls when the window is too short for it: it shrinks first (a list
        // inside with `flex_shrink` + `min_h_0` still shrinks to fit), the title and footer
        // keep their place. It spans the sheet's padding, so focus rings are not clipped and
        // the scrollbar sits in the right padding.
        let width = self.width.pixels();
        let fills = width.is_none();
        let body = div()
            .relative()
            .flex()
            .flex_col()
            .flex_shrink_1()
            .when(fills, gpui::Styled::flex_1)
            .min_h_0()
            .mx_neg_5()
            .my_neg_1()
            .child(
                div()
                    .id((self.id.clone(), "body"))
                    .flex()
                    .flex_col()
                    .flex_shrink_1()
                    .when(fills, gpui::Styled::flex_1)
                    .min_h_0()
                    .gap_4()
                    .px_5()
                    .py_1()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .children(self.body),
            )
            .child(ScrollbarOverlay::new((self.id.clone(), "body-scrollbar"), scroll).persistent());

        let sheet = div()
            .id((self.id.clone(), "sheet"))
            .flex()
            .flex_col()
            .map(|sheet| match width {
                Some(width) => sheet.w(width),
                None => sheet.size_full(),
            })
            .max_w_full()
            // Never taller than the window (inside the overlay's padding): a body with a
            // scrolling list lets it shrink (`flex_shrink` + `min_h_0`) to fit.
            .max_h_full()
            .p_5()
            .gap_4()
            .rounded(metrics::RADIUS_DIALOG)
            // A raised fill and shadow lift it; no outline.
            .bg(colors.bg_raised)
            .shadow(Elevation::Level2.shadow(theme.appearance))
            .font_family(theme.typography.ui_family.clone())
            .type_style(theme.typography.md())
            .text_color(colors.text_primary)
            // Clicks inside the sheet never reach the scrim.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .type_style(theme.typography.lg())
                    .text_color(colors.text_primary)
                    .child(self.title),
            )
            .child(body)
            .when(!self.footer.is_empty(), |sheet| {
                sheet.child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .pt_1()
                        .children(self.footer),
                )
            });

        let overlay = div()
            .id(self.id.clone())
            .key_context("Dialog")
            .track_focus(&focus)
            .on_action(move |_: &FocusNext, window, cx| {
                cycle_focus(&next_trap, true, window, cx);
            })
            .on_action(move |_: &FocusPrevious, window, cx| {
                cycle_focus(&previous_trap, false, window, cx);
            })
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .bg(colors.scrim.opacity(scrim))
            .occlude()
            .when_some(on_confirm, |overlay, handler| {
                overlay.on_action(move |_: &Confirm, window, cx| handler(window, cx))
            })
            .when_some(on_cancel, |overlay, handler| {
                overlay.on_action(move |_: &Cancel, window, cx| handler(window, cx))
            })
            .when_some(scrim_cancel, |overlay, handler| {
                overlay.on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                    handler(window, cx);
                })
            })
            // Under reduced motion GPUI draws the end state at once.
            .child(sheet.with_animation(
                (self.id, "open"),
                Animation::new(motion::DIALOG_OPEN).with_easing(motion::ease_out),
                gpui::Styled::opacity,
            ));

        deferred(overlay)
    }
}

/// Moves focus to the next (`forward`) or previous Tab stop inside the dialog whose own
/// focus handle is `dialog`, wrapping around inside it. The window's Tab order runs over
/// every control; stops outside the dialog are stepped over. With no stop inside, focus
/// stays where it was.
fn cycle_focus(dialog: &FocusHandle, forward: bool, window: &mut Window, cx: &mut App) {
    let origin = window.focused(cx);
    let mut first_outside: Option<FocusHandle> = None;
    loop {
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        let Some(focused) = window.focused(cx) else {
            break;
        };
        if dialog.contains_focused(window, cx) {
            return;
        }
        // Back where the walk left the dialog: the whole order has no stop inside it.
        if first_outside.as_ref() == Some(&focused) || origin.as_ref() == Some(&focused) {
            break;
        }
        first_outside.get_or_insert(focused);
    }
    if let Some(origin) = origin {
        window.focus(&origin, cx);
    }
}
