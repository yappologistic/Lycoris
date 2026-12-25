//! Motion: transitions run between the right looks, continue from where they are when turned
//! round, and stop asking for frames once settled.

use std::time::Duration;

use gpui::{
    AppContext as _, Context, ElementId, Hsla, InteractiveElement as _, IntoElement, Modifiers,
    ParentElement as _, Pixels, Point, Render, Rgba, Styled as _, TestAppContext,
    VisualTestContext, Window, div, point, px,
};
use lycoris_theme::motion;
use lycoris_ui::{
    Button, Dialog, HoverFill as _, ProgressBar, Toast, Toggle, Tooltip, TooltipExt as _,
    dialog::closing_scrim,
};

use crate::support::init;

/// One frame of a 60 Hz display.
const FRAME: Duration = Duration::from_millis(16);

/// A window drawing whatever `draw` makes of `T`.
struct Scene<T: Copy + 'static> {
    state: T,
    draw: fn(T, &mut Window, &mut Context<'_, Scene<T>>) -> gpui::AnyElement,
}

impl<T: Copy + 'static> Render for Scene<T> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let child = (self.draw)(self.state, window, cx);
        div().size_full().child(child)
    }
}

type Draw<T> = fn(T, &mut Window, &mut Context<'_, Scene<T>>) -> gpui::AnyElement;

fn open<T: Copy + 'static>(
    state: T,
    draw: Draw<T>,
    cx: &mut TestAppContext,
) -> (gpui::Entity<Scene<T>>, &mut VisualTestContext) {
    init(cx);
    let (scene, cx) = cx.add_window_view(|_, _| Scene { state, draw });
    cx.run_until_parked();
    (scene, cx)
}

/// Delivers the next frame `after` this one; whether anything had asked for it.
fn frame_after(after: Duration, cx: &mut VisualTestContext) -> bool {
    cx.executor().advance_clock(after);
    let asked = cx.update(Window::simulate_next_frame) > 0;
    cx.run_until_parked();
    asked
}

/// The frames that are asked for from here until nothing asks for one more.
fn frames_until_settled(cx: &mut VisualTestContext) -> usize {
    let mut frames = 0;
    while frame_after(FRAME, cx) {
        frames += 1;
        assert!(frames < 100, "it never settles");
    }
    frames
}

/// The fill of the topmost quad painted exactly over `selector`, if there is one.
fn fill_of(selector: &'static str, cx: &mut VisualTestContext) -> Option<Hsla> {
    let bounds = cx.debug_bounds(selector)?;
    cx.update(|window, _| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .iter()
            .rev()
            .find(|quad| quad.bounds == bounds.scale(scale))
            .and_then(|quad| quad.background.as_solid())
    })
}

fn center(selector: &'static str, cx: &mut VisualTestContext) -> Point<Pixels> {
    cx.debug_bounds(selector).unwrap().center()
}

fn point_at(position: Point<Pixels>, cx: &mut VisualTestContext) {
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.run_until_parked();
}

const AWAY: Point<Pixels> = point(px(790.), px(590.));

fn red() -> Hsla {
    Rgba {
        r: 1.,
        g: 0.,
        b: 0.,
        a: 1.,
    }
    .into()
}

/// Two rows, one above the other, with a red hover fill.
fn rows((): (), _: &mut Window, _: &mut Context<'_, Scene<()>>) -> gpui::AnyElement {
    div()
        .children(["row-0", "row-1"].map(|name| {
            div()
                .id(name)
                .debug_selector(|| name.into())
                .w(px(200.))
                .h(px(30.))
                .hover_fill(red())
        }))
        .into_any_element()
}

#[gpui::test]
fn a_hover_fill_grows_for_its_80_ms_and_leaves_at_once(cx: &mut TestAppContext) {
    let (_, cx) = open((), rows, cx);
    point_at(AWAY, cx);
    frames_until_settled(cx);
    assert_eq!(fill_of("row-0", cx), None);
    assert!(!frame_after(FRAME, cx), "a window at rest asks for frames");

    let row = center("row-0", cx);
    point_at(row, cx);
    let mut shown = vec![fill_of("row-0", cx).unwrap().a];
    let mut frames = 0;
    while frame_after(FRAME, cx) {
        frames += 1;
        shown.push(fill_of("row-0", cx).unwrap().a);
    }
    assert!(shown[0] > 0. && shown[0] < 0.6, "{shown:?}");
    assert!(shown.is_sorted(), "{shown:?}");
    assert_eq!(shown.last(), Some(&1.), "{shown:?}");
    assert!((3..=5).contains(&frames), "{frames} frames for 80 ms");

    // Moving on inside the row draws nothing new; the next row starts its own fade while
    // this one's fill is gone in the same frame.
    let next = center("row-1", cx);
    point_at(next, cx);
    assert_eq!(fill_of("row-0", cx), None);
    assert!(fill_of("row-1", cx).unwrap().a < 0.6);
    point_at(AWAY, cx);
    assert_eq!(fill_of("row-1", cx), None);
    frame_after(FRAME, cx);
    assert!(!frame_after(FRAME, cx), "nothing is under the pointer");
}

/// A window whose rows are a view of their own that reuses its last drawing until it is
/// notified.
struct CachedRows(gpui::Entity<Scene<()>>);

impl Render for CachedRows {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().child(
            gpui::AnyView::from(self.0.clone())
                .cached(gpui::StyleRefinement::default().size_full()),
        )
    }
}

#[gpui::test]
fn a_hover_fill_grows_inside_a_view_that_reuses_its_last_drawing(cx: &mut TestAppContext) {
    init(cx);
    let (_, cx) = cx.add_window_view(|_, cx| {
        CachedRows(cx.new(|_| Scene {
            state: (),
            draw: rows as Draw<()>,
        }))
    });
    cx.run_until_parked();
    point_at(AWAY, cx);
    frames_until_settled(cx);
    let row = center("row-0", cx);
    point_at(row, cx);
    assert!(fill_of("row-0", cx).unwrap().a < 0.6);
    let frames = frames_until_settled(cx);
    assert!((3..=5).contains(&frames), "{frames} frames for 80 ms");
    assert_eq!(fill_of("row-0", cx), Some(red()));
    point_at(AWAY, cx);
    assert_eq!(fill_of("row-0", cx), None);
}

#[gpui::test]
fn under_reduced_motion_the_hover_fill_is_there_in_the_first_frame(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (_, cx) = open((), rows, cx);
    let row = center("row-0", cx);
    point_at(row, cx);
    assert_eq!(fill_of("row-0", cx).unwrap().a, 1.);
    assert!(!frame_after(FRAME, cx));
}

/// A button whose fill at rest is not transparent.
fn button((): (), _: &mut Window, _: &mut Context<'_, Scene<()>>) -> gpui::AnyElement {
    div()
        .flex()
        .child(Button::new("save", "Save").on_click(|_, _, _| {}))
        .into_any_element()
}

#[gpui::test]
fn a_filled_button_moves_from_its_fill_to_its_hover_fill(cx: &mut TestAppContext) {
    let (_, cx) = open((), button, cx);
    let rest = Rgba::from(fill_of("save", cx).unwrap());
    let button = center("save", cx);
    point_at(button, cx);
    let first = Rgba::from(fill_of("save", cx).unwrap());
    frames_until_settled(cx);
    let hover = Rgba::from(fill_of("save", cx).unwrap());
    assert_ne!(rest, hover);
    // Opaque all the way: what lies behind never shines through.
    assert_eq!((rest.a, first.a, hover.a), (1., 1., 1.));
    let between = |low: f32, value: f32, high: f32| {
        value >= low.min(high) - 1e-3 && value <= low.max(high) + 1e-3
    };
    assert!(between(rest.r, first.r, hover.r) && first != hover);
}

fn progress(fraction: f32, _: &mut Window, _: &mut Context<'_, Scene<f32>>) -> gpui::AnyElement {
    div()
        .w(px(400.))
        .child(ProgressBar::new("bar", fraction))
        .into_any_element()
}

/// The width of the bar's filled part, in pixels of the window.
fn progress_width(cx: &mut VisualTestContext) -> f32 {
    cx.update(|window, _| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .last()
            .map_or(0., |quad| quad.bounds.size.width.0 / scale)
    })
}

#[gpui::test]
fn a_progress_bar_eases_forward_and_never_slides_back(cx: &mut TestAppContext) {
    let (scene, cx) = open(0.25, progress, cx);
    assert!(
        (progress_width(cx) - 100.).abs() < 1.,
        "it appears where it is"
    );
    assert!(!frame_after(FRAME, cx));

    let set = |fraction: f32, cx: &mut VisualTestContext| {
        scene.update(cx, |scene, cx| {
            scene.state = fraction;
            cx.notify();
        });
        cx.run_until_parked();
    };
    set(0.5, cx);
    frame_after(FRAME, cx);
    let width = progress_width(cx);
    assert!(width > 101. && width < 199., "{width}");
    // More progress on the way: it goes on from there.
    set(0.75, cx);
    assert!((progress_width(cx) - width).abs() < 1.);
    frames_until_settled(cx);
    assert!((progress_width(cx) - 300.).abs() < 1.);
    // Another phase starts over.
    set(0.1, cx);
    assert!((progress_width(cx) - 40.).abs() < 1.);
    assert!(!frame_after(FRAME, cx));
}

fn toggle(on: bool, _: &mut Window, _: &mut Context<'_, Scene<bool>>) -> gpui::AnyElement {
    div()
        .flex()
        .child(Toggle::new("toggle", on))
        .into_any_element()
}

/// Where the toggle's knob, the last quad painted, starts.
fn knob_left(cx: &mut VisualTestContext) -> f32 {
    cx.update(|window, _| {
        let scale = window.scale_factor();
        window.painted_quads().last().unwrap().bounds.origin.x.0 / scale
    })
}

#[gpui::test]
fn a_toggle_turned_back_on_the_way_continues_from_there(cx: &mut TestAppContext) {
    let (scene, cx) = open(false, toggle, cx);
    let off = knob_left(cx);
    let flip = |cx: &mut VisualTestContext| {
        scene.update(cx, |scene, cx| {
            scene.state = !scene.state;
            cx.notify();
        });
        cx.run_until_parked();
    };
    flip(cx);
    frame_after(FRAME, cx);
    let partly = knob_left(cx);
    assert!(partly > off, "it moves");
    flip(cx);
    assert!((knob_left(cx) - partly).abs() < 0.51, "the knob jumped");
    frames_until_settled(cx);
    assert!((knob_left(cx) - off).abs() < 0.51);
    assert!(!frame_after(FRAME, cx));
}

/// Which dialog is open, if any, over a window that draws the scrim's rest as the app does.
fn dialogs(
    name: Option<&'static str>,
    window: &mut Window,
    cx: &mut Context<'_, Scene<Option<&'static str>>>,
) -> gpui::AnyElement {
    let content = match name {
        Some(name) => Some(
            Dialog::new(ElementId::from(name), name)
                .child("Body")
                .into_any_element(),
        ),
        None => closing_scrim(window, cx),
    };
    div().size_full().children(content).into_any_element()
}

/// How opaque the scrim, the only quad over the whole window with an alpha, is.
fn scrim(cx: &mut VisualTestContext) -> f32 {
    cx.update(|window, _| {
        let size = window.viewport_size().scale(window.scale_factor());
        window
            .painted_quads()
            .iter()
            .filter(|quad| quad.bounds.size == size)
            .filter_map(|quad| quad.background.as_solid())
            .map(|fill| fill.a)
            .fold(0., f32::max)
    })
}

#[gpui::test]
fn the_scrim_stays_put_while_one_dialog_replaces_another(cx: &mut TestAppContext) {
    let (scene, cx) = open(None, dialogs, cx);
    let show = |name: Option<&'static str>, cx: &mut VisualTestContext| {
        scene.update(cx, |scene, cx| {
            scene.state = name;
            cx.notify();
        });
        cx.run_until_parked();
    };
    assert_eq!(scrim(cx), 0.);
    show(Some("first"), cx);
    frames_until_settled(cx);
    let full = scrim(cx);
    assert!(full > 0.2, "{full}");

    show(Some("second"), cx);
    assert_eq!(scrim(cx), full, "the scrim flashed");
    frames_until_settled(cx);

    // Closed: it fades from where it is, and then nothing is left to draw.
    show(None, cx);
    assert!(scrim(cx) > full * 0.9);
    frame_after(FRAME, cx);
    let fading = scrim(cx);
    assert!(fading > 0. && fading < full, "{fading}");
    // A dialog opened meanwhile turns it round.
    show(Some("third"), cx);
    assert!((scrim(cx) - fading).abs() < 0.01);
    frames_until_settled(cx);
    show(None, cx);
    frames_until_settled(cx);
    assert_eq!(scrim(cx), 0.);
    assert!(!frame_after(FRAME, cx));
}

fn toast(
    opacity: Option<f32>,
    _: &mut Window,
    _: &mut Context<'_, Scene<Option<f32>>>,
) -> gpui::AnyElement {
    let toast = Toast::new("toast", "Saved").action("Open", |_, _, _| panic!("it still acts"));
    match opacity {
        Some(opacity) => toast.leaving(opacity),
        None => toast,
    }
    .into_any_element()
}

#[gpui::test]
fn a_leaving_toast_keeps_its_place_and_does_nothing(cx: &mut TestAppContext) {
    let (scene, cx) = open(None, toast, cx);
    frames_until_settled(cx);
    let quads = |cx: &mut VisualTestContext| {
        cx.update(|window, _| {
            window
                .painted_quads()
                .iter()
                .map(|quad| quad.bounds)
                .collect::<Vec<_>>()
        })
    };
    let (shown, button) = (quads(cx), center("toast-action", cx));
    scene.update(cx, |scene, cx| {
        scene.state = Some(0.5);
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(quads(cx), shown);
    assert!(cx.debug_bounds("toast-action").is_none());
    point_at(button, cx);
    assert_eq!(quads(cx), shown, "it does not light up");
    cx.simulate_click(button, Modifiers::none());
    cx.update(|window, cx| {
        window.focus_next(cx);
        assert_eq!(window.focused(cx), None, "Tab passes it by");
    });
}

/// Two buttons with tooltips.
fn hints((): (), _: &mut Window, cx: &mut Context<'_, Scene<()>>) -> gpui::AnyElement {
    div()
        .flex()
        .children(["one", "two"].map(|name| {
            div()
                .id(name)
                .debug_selector(|| name.into())
                .size(px(30.))
                .hint(Tooltip::new(name, None), cx)
        }))
        .into_any_element()
}

/// Whether a tooltip shows: the hosts of these tests paint nothing else.
fn tooltip_shows(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| !window.painted_quads().is_empty())
}

#[gpui::test]
fn after_the_first_tooltip_the_next_one_shows_at_once(cx: &mut TestAppContext) {
    let (_, cx) = open((), hints, cx);
    let (one, two) = (center("one", cx), center("two", cx));
    let wait = |time: Duration, cx: &mut VisualTestContext| {
        cx.executor().advance_clock(time);
        cx.run_until_parked();
    };

    // The first waits, then fades in.
    point_at(one, cx);
    wait(motion::TOOLTIP_DELAY.saturating_sub(FRAME), cx);
    assert!(!tooltip_shows(cx));
    wait(FRAME * 2, cx);
    assert!(frame_after(FRAME, cx), "it fades in");
    frames_until_settled(cx);
    assert!(tooltip_shows(cx));

    // The next is there with the pointer, whole.
    point_at(two, cx);
    wait(Duration::from_millis(1), cx);
    assert!(tooltip_shows(cx));
    assert!(!frame_after(FRAME, cx), "it does not fade");

    // Also when that one was read for longer than the first is remembered.
    wait(motion::TOOLTIP_WARM * 2, cx);
    point_at(one, cx);
    wait(Duration::from_millis(1), cx);
    assert!(tooltip_shows(cx), "after a long look at the second");

    // After a pause the wait is back.
    point_at(AWAY, cx);
    assert!(!tooltip_shows(cx));
    wait(motion::TOOLTIP_WARM + FRAME, cx);
    point_at(one, cx);
    wait(FRAME * 4, cx);
    assert!(!tooltip_shows(cx));
}

#[gpui::test]
fn a_click_ends_the_reading_of_tooltips(cx: &mut TestAppContext) {
    let (_, cx) = open((), hints, cx);
    let (one, two) = (center("one", cx), center("two", cx));
    let wait = |time: Duration, cx: &mut VisualTestContext| {
        cx.executor().advance_clock(time);
        cx.run_until_parked();
    };
    point_at(one, cx);
    wait(motion::TOOLTIP_DELAY + FRAME, cx);
    point_at(two, cx);
    wait(Duration::from_millis(1), cx);
    assert!(tooltip_shows(cx));

    cx.simulate_click(two, Modifiers::none());
    point_at(two + point(px(1.), px(0.)), cx);
    wait(FRAME * 4, cx);
    assert!(!tooltip_shows(cx), "it came straight back after the click");
    wait(motion::TOOLTIP_DELAY, cx);
    assert!(tooltip_shows(cx), "it waits as the first one does");
}
