//! Form controls: checkboxes, radios, the toggle, the segmented control, tabs, the select and
//! the splitter, driven by the mouse and the keyboard.

use gpui::{
    Axis, Context, Entity, IntoElement, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
    ParentElement as _, Pixels, Render, Styled as _, TestAppContext, VisualTestContext, WeakEntity,
    Window, div, point, px,
};
use lycoris_ui::{CheckState, Checkbox, Radio, Segmented, Select, Splitter, Tabs, Toggle};

use crate::support::{init, press, tab};

/// Every control in its own 40 px row from the top-left corner, in this order (rows 0–7),
/// then a 100 px pane row with the splitter after a pane `pane` wide.
struct Form {
    check: CheckState,
    radio: usize,
    toggle: bool,
    segment: usize,
    tab: usize,
    choice: Option<usize>,
    pane: Pixels,
    resets: usize,
}

const ROW: f32 = 40.;
const SPLIT_TOP: f32 = ROW * 8.;

/// A handler that updates the form with `apply`.
fn update<T: 'static>(
    form: &WeakEntity<Form>,
    apply: fn(&mut Form, T),
) -> impl Fn(T, &mut Window, &mut gpui::App) + 'static {
    let form = form.clone();
    move |value, _, cx| {
        form.update(cx, |form, cx| {
            apply(form, value);
            cx.notify();
        })
        .ok();
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let row = || div().h(px(ROW)).flex().items_center();
        let pick_a = this.clone();
        let pick_b = this.clone();
        let reset = this.clone();
        div()
            .flex()
            .flex_col()
            .child(
                row().child(
                    Checkbox::new("check", self.check)
                        .label("Sign the commit")
                        .on_change(update(&this, |form, state| form.check = state)),
                ),
            )
            .child(
                row().child(
                    Checkbox::new("locked", CheckState::Mixed)
                        .label("Locked")
                        .disabled(true)
                        .on_change(update(&this, |form, state| form.check = state)),
                ),
            )
            .child(
                row().child(
                    Radio::new("merge", self.radio == 0)
                        .label("Merge")
                        .on_select(move |window, cx| {
                            update(&pick_a, |form, ()| form.radio = 0)((), window, cx);
                        }),
                ),
            )
            .child(
                row().child(
                    Radio::new("rebase", self.radio == 1)
                        .label("Rebase")
                        .on_select(move |window, cx| {
                            update(&pick_b, |form, ()| form.radio = 1)((), window, cx);
                        }),
                ),
            )
            .child(
                row().child(
                    Toggle::new("toggle", self.toggle)
                        .label("Fetch automatically")
                        .on_change(update(&this, |form, on| form.toggle = on)),
                ),
            )
            .child(
                row().child(
                    Segmented::new("density")
                        .segment("Compact")
                        .segment("Default")
                        .segment("Comfortable")
                        .selected(self.segment)
                        .on_select(update(&this, |form, index| form.segment = index)),
                ),
            )
            .child(
                row().child(
                    Tabs::new("tabs")
                        .tab("Conversation", None)
                        .tab("Commits", Some(3))
                        .tab("Files", Some(12))
                        .selected(self.tab)
                        .on_select(update(&this, |form, index| form.tab = index)),
                ),
            )
            .child(
                row().child(
                    Select::new("strategy")
                        .width(px(200.))
                        .placeholder("Pull behaviour")
                        .option("Merge")
                        .option("Rebase")
                        .option("Fast-forward only")
                        .selected(self.choice)
                        .on_select(update(&this, |form, index| form.choice = Some(index))),
                ),
            )
            .child(
                div()
                    .h(px(100.))
                    .flex()
                    .child(div().w(self.pane).h_full())
                    .child(
                        Splitter::new("split", Axis::Horizontal, self.pane)
                            .range(px(100.), px(300.))
                            .on_resize(update(&this, |form, size| form.pane = size))
                            .on_reset(move |window, cx| {
                                update(&reset, |form, ()| form.resets += 1)((), window, cx);
                            }),
                    )
                    .child(div().flex_1()),
            )
    }
}

fn setup(cx: &mut TestAppContext) -> (Entity<Form>, &mut VisualTestContext) {
    init(cx);
    let (form, cx) = cx.add_window_view(|_, _| Form {
        check: CheckState::Unchecked,
        radio: 0,
        toggle: false,
        segment: 1,
        tab: 0,
        choice: Some(0),
        pane: px(150.),
        resets: 0,
    });
    cx.run_until_parked();
    (form, cx)
}

/// The middle of row `row`, `x` pixels from the left.
fn at(x: f32, row: f32) -> gpui::Point<Pixels> {
    point(px(x), px(ROW * row + ROW / 2.))
}

fn read<T>(form: &Entity<Form>, cx: &mut VisualTestContext, get: fn(&Form) -> T) -> T {
    form.read_with(cx, |form, _| get(form))
}

#[gpui::test]
fn checkboxes_toggle_by_click_and_space_unless_disabled(cx: &mut TestAppContext) {
    let (form, cx) = setup(cx);
    cx.simulate_click(at(6., 0.), Modifiers::none());
    assert_eq!(read(&form, cx, |f| f.check), CheckState::Checked);

    cx.simulate_click(at(6., 1.), Modifiers::none());
    assert_eq!(
        read(&form, cx, |f| f.check),
        CheckState::Checked,
        "the disabled checkbox is inert"
    );

    // Start the Tab order from the top: the checkbox is the first stop.
    cx.update(Window::blur);
    tab(cx);
    press(cx, "space");
    assert_eq!(read(&form, cx, |f| f.check), CheckState::Unchecked);
    assert_eq!(
        CheckState::Mixed.toggled(),
        CheckState::Checked,
        "mixed checks everything"
    );
}

#[gpui::test]
fn radios_select_and_the_toggle_flips(cx: &mut TestAppContext) {
    let (form, cx) = setup(cx);
    cx.simulate_click(at(6., 3.), Modifiers::none());
    assert_eq!(read(&form, cx, |f| f.radio), 1);
    cx.simulate_click(at(6., 2.), Modifiers::none());
    assert_eq!(read(&form, cx, |f| f.radio), 0);

    cx.simulate_click(at(6., 4.), Modifiers::none());
    assert!(read(&form, cx, |f| f.toggle));
    cx.simulate_click(at(6., 4.), Modifiers::none());
    assert!(!read(&form, cx, |f| f.toggle));
}

#[gpui::test]
fn arrows_move_the_segmented_control_and_tabs(cx: &mut TestAppContext) {
    let (form, cx) = setup(cx);
    // Tab order: checkbox, merge, rebase, toggle, segmented, tabs, select.
    for _ in 0..5 {
        tab(cx);
    }
    press(cx, "right");
    assert_eq!(read(&form, cx, |f| f.segment), 2);
    cx.run_until_parked();
    press(cx, "right");
    assert_eq!(
        read(&form, cx, |f| f.segment),
        2,
        "no wrap past the last segment"
    );
    press(cx, "left");
    assert_eq!(read(&form, cx, |f| f.segment), 1);

    tab(cx);
    press(cx, "right");
    assert_eq!(read(&form, cx, |f| f.tab), 1);
    press(cx, "left");
    assert_eq!(read(&form, cx, |f| f.tab), 0);
}

#[gpui::test]
fn the_select_opens_on_press_and_picks_from_the_keyboard(cx: &mut TestAppContext) {
    let (form, cx) = setup(cx);
    cx.simulate_mouse_down(at(20., 7.), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at(20., 7.), MouseButton::Left, Modifiers::none());
    // The list starts on the current choice, so ↓ moves to the one after it.
    cx.simulate_keystrokes("down enter");
    assert_eq!(read(&form, cx, |f| f.choice), Some(1));

    // Focus is back on the trigger: ↓ opens the list again; Esc closes it unchanged.
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    cx.simulate_keystrokes("down escape");
    assert_eq!(read(&form, cx, |f| f.choice), Some(1));
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    cx.simulate_keystrokes("up enter");
    assert_eq!(read(&form, cx, |f| f.choice), Some(0));
}

#[gpui::test]
fn a_press_on_the_open_select_closes_it(cx: &mut TestAppContext) {
    let (form, cx) = setup(cx);
    cx.simulate_click(at(20., 7.), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_click(at(20., 7.), Modifiers::none());
    cx.run_until_parked();
    // Closed: Enter on the focused trigger opens it rather than picking an item.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter");
    assert_eq!(read(&form, cx, |f| f.choice), Some(1));
}

#[gpui::test]
fn dragging_the_splitter_resizes_within_range_and_double_click_resets(cx: &mut TestAppContext) {
    let (form, cx) = setup(cx);
    let y = px(SPLIT_TOP + 50.);
    let line = |x: f32| point(px(x), y);

    cx.simulate_mouse_down(line(151.), MouseButton::Left, Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_mouse_move(line(201.), Some(MouseButton::Left), Modifiers::none());
    assert_eq!(read(&form, cx, |f| f.pane), px(200.));
    cx.simulate_mouse_move(line(600.), Some(MouseButton::Left), Modifiers::none());
    assert_eq!(
        read(&form, cx, |f| f.pane),
        px(300.),
        "clamped to the maximum"
    );
    cx.simulate_mouse_up(line(600.), MouseButton::Left, Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_mouse_move(line(100.), None, Modifiers::none());
    assert_eq!(
        read(&form, cx, |f| f.pane),
        px(300.),
        "released: moving does nothing"
    );

    let on_line = line(301.);
    for click_count in 1..=2 {
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: on_line,
            modifiers: Modifiers::none(),
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: on_line,
            modifiers: Modifiers::none(),
            click_count,
        });
    }
    assert_eq!(read(&form, cx, |f| f.resets), 1);
}

#[test]
fn nudging_the_splitter_steps_within_its_range_on_either_side() {
    let before = Splitter::new("split", Axis::Horizontal, px(150.)).range(px(100.), px(300.));
    assert_eq!(
        before.nudge(px(16.)),
        px(166.),
        "a positive step grows the pane"
    );
    assert_eq!(
        before.nudge(px(-16.)),
        px(134.),
        "a negative step shrinks it"
    );
    assert_eq!(
        before.nudge(px(400.)),
        px(300.),
        "growth stops at the maximum"
    );
    assert_eq!(
        before.nudge(px(-400.)),
        px(100.),
        "shrinking stops at the minimum"
    );

    let after = Splitter::new("split", Axis::Vertical, px(150.))
        .range(px(100.), px(300.))
        .resizes_following();
    assert_eq!(
        after.nudge(px(16.)),
        px(166.),
        "a step grows the resized pane even when it follows the splitter"
    );
}
