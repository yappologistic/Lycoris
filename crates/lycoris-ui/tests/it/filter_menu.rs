//! `FilterMenuButton`: free text applied on Enter, choices narrowed by typing and picked with
//! the arrows, Esc closing without a change, and Enter and Esc kept from the host.

use std::{cell::Cell, rc::Rc};

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, TestAppContext, VisualTestContext,
    Window, div, px,
};
use lycoris_ui::{FilterMenuButton, FilterMenuEvent, FilterValue, text_actions};

use crate::support::{init, record_events};

/// A host whose own Enter and Esc handlers count, as a dialog's or a screen's would.
struct Host {
    focus: FocusHandle,
    filter: Entity<FilterMenuButton>,
    keys_reached: Rc<Cell<usize>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let (confirm, cancel) = (self.keys_reached.clone(), self.keys_reached.clone());
        div()
            .size_full()
            .p(px(16.))
            .track_focus(&self.focus)
            .on_action(move |_: &text_actions::Confirm, _, _| confirm.set(confirm.get() + 1))
            .on_action(move |_: &text_actions::Cancel, _, _| cancel.set(cancel.get() + 1))
            .child(self.filter.clone())
    }
}

fn setup(
    cx: &mut TestAppContext,
    build: impl FnOnce(FilterMenuButton) -> FilterMenuButton + 'static,
    choices: Vec<SharedString>,
) -> (Entity<Host>, &mut VisualTestContext) {
    init(cx);
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let filter = cx.new(|cx| {
            let mut filter = build(FilterMenuButton::new("filter-branch", "Branch", window, cx));
            filter.set_choices(choices, cx);
            filter
        });
        Host {
            focus: cx.focus_handle(),
            filter,
            keys_reached: Rc::default(),
        }
    });
    host.update_in(cx, |host, window, cx| window.focus(&host.focus, cx));
    cx.run_until_parked();
    (host, cx)
}

/// The values the filter was set to, in order (typing is left out).
fn changes(events: &[FilterMenuEvent]) -> Vec<FilterValue> {
    events
        .iter()
        .filter_map(|event| match event {
            FilterMenuEvent::Changed(value) => Some(value.clone()),
            FilterMenuEvent::Typed(_) => None,
        })
        .collect()
}

fn open(host: &Entity<Host>, cx: &mut VisualTestContext) -> Entity<FilterMenuButton> {
    let filter = host.read_with(cx, |host, _| host.filter.clone());
    let bounds = cx
        .debug_bounds("filter-branch")
        .expect("the button is drawn");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(filter.read_with(cx, |filter, _| filter.is_open()));
    filter
}

#[gpui::test]
fn typed_text_applies_on_enter_and_an_empty_field_clears(cx: &mut TestAppContext) {
    let (host, cx) = setup(cx, FilterMenuButton::free_text, Vec::new());
    let filter = open(&host, cx);
    let events = record_events::<_, FilterMenuEvent>(&filter, cx);
    cx.simulate_input("main");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    // Each keystroke is reported, so an owner can apply the text once typing pauses;
    // Enter sets the value.
    assert_eq!(
        events.borrow().last(),
        Some(&FilterMenuEvent::Changed(FilterValue::Text("main".into())))
    );
    assert_eq!(
        changes(&events.borrow()),
        [FilterValue::Text("main".into())]
    );
    assert!(
        events
            .borrow()
            .contains(&FilterMenuEvent::Typed("main".into()))
    );
    filter.read_with(cx, |filter, _| {
        assert!(!filter.is_open());
        assert_eq!(filter.value_text().as_deref(), Some("main"));
    });
    let focus = host.read_with(cx, |host, _| host.focus.clone());
    assert!(
        cx.update(|window, _| focus.is_focused(window)),
        "focus went back to the host"
    );

    let filter = open(&host, cx);
    cx.simulate_keystrokes("ctrl-a backspace enter");
    cx.run_until_parked();
    assert_eq!(
        filter.read_with(cx, |filter, _| filter.value().clone()),
        FilterValue::Any
    );
    assert_eq!(
        host.read_with(cx, |host, _| host.keys_reached.get()),
        0,
        "Enter stays in the menu"
    );
}

#[gpui::test]
fn typing_narrows_the_choices_and_the_arrows_pick_one(cx: &mut TestAppContext) {
    let choices: Vec<SharedString> = ["Success", "Failure", "Cancelled"]
        .into_iter()
        .map(Into::into)
        .collect();
    let (host, cx) = setup(cx, |filter| filter, choices);
    let filter = open(&host, cx);
    cx.simulate_input("c");
    cx.run_until_parked();
    // "Any branch", then Success and Cancelled match; the first match is highlighted.
    assert!(cx.debug_bounds("filter-branch-choice-2").is_some());
    assert!(
        cx.debug_bounds("filter-branch-choice-3").is_none(),
        "Failure is filtered out"
    );
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(
        filter.read_with(cx, |filter, _| filter.value().clone()),
        FilterValue::Choice(2),
        "Cancelled, the second match"
    );

    let filter = open(&host, cx);
    // The highlight starts on the current choice (row 3), so three steps reach the top.
    cx.simulate_keystrokes("up up up enter");
    cx.run_until_parked();
    assert_eq!(
        filter.read_with(cx, |filter, _| filter.value().clone()),
        FilterValue::Any,
        "the first row clears the filter"
    );
}

#[gpui::test]
fn escape_closes_without_a_change_and_never_reaches_the_host(cx: &mut TestAppContext) {
    let (host, cx) = setup(cx, FilterMenuButton::free_text, Vec::new());
    let filter = open(&host, cx);
    let events = record_events::<_, FilterMenuEvent>(&filter, cx);
    cx.simulate_input("topic");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(changes(&events.borrow()), [], "Esc changes nothing");
    filter.read_with(cx, |filter, _| {
        assert!(!filter.is_open());
        assert_eq!(*filter.value(), FilterValue::Any);
    });
    assert_eq!(host.read_with(cx, |host, _| host.keys_reached.get()), 0);
}

/// Buttons in one row `width` wide.
struct Row {
    width: f32,
    buttons: Vec<Entity<FilterMenuButton>>,
}

impl Render for Row {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .w(px(self.width))
            .flex()
            .gap_1()
            .children(self.buttons.iter().cloned())
    }
}

/// The widths of buttons labelled `labels` (each set to `values`, `None` for any) drawn in a
/// row `width` wide.
fn widths(labels: &[(&str, Option<&str>)], width: f32, cx: &mut TestAppContext) -> Vec<f32> {
    let (_, cx) = cx.add_window_view(|window, cx| Row {
        width,
        buttons: labels
            .iter()
            .enumerate()
            .map(|(index, (label, value))| {
                cx.new(|cx| {
                    let mut button =
                        FilterMenuButton::new(format!("row-{index}"), *label, window, cx);
                    if let Some(value) = value {
                        button.set_value(FilterValue::Text((*value).into()), cx);
                    }
                    button
                })
            })
            .collect(),
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    (0..labels.len())
        .map(|index| {
            let selector: &'static str = Box::leak(format!("row-{index}").into_boxed_str());
            f32::from(
                cx.debug_bounds(selector)
                    .expect("the button is drawn")
                    .size
                    .width,
            )
        })
        .collect()
}

/// A set filter shows its value in place of the label ("main", not "Branch: main"); in a row
/// too narrow for every button only the set one gives up width, the others keep their whole
/// label and chevron.
#[gpui::test]
fn in_a_narrow_row_only_a_set_filter_gives_up_width(cx: &mut TestAppContext) {
    init(cx);
    let roomy = widths(
        &[
            ("Workflow", None),
            ("Branch", None),
            ("Branch", Some("main")),
        ],
        1000.,
        cx,
    );
    assert!(
        roomy[2] < roomy[1],
        "\"main\" alone is narrower than the \"Branch\" label: {roomy:?}"
    );
    let natural = widths(
        &[
            ("Workflow", None),
            ("Branch", Some("feature/a-long-branch-name")),
        ],
        1000.,
        cx,
    );
    let narrow = widths(
        &[
            ("Workflow", None),
            ("Branch", Some("feature/a-long-branch-name")),
        ],
        natural[0] + natural[1] / 2.,
        cx,
    );
    assert_eq!(narrow[0], natural[0], "the unset button keeps its width");
    assert!(
        narrow[1] < natural[1],
        "the set one shrinks: {narrow:?} from {natural:?}"
    );
}

/// Choices read again while the menu is open leave the highlight on the choice it was on.
#[gpui::test]
fn the_highlight_stays_on_its_choice_when_the_choices_change(cx: &mut TestAppContext) {
    let names = |names: &[&'static str]| -> Vec<SharedString> {
        names.iter().map(|name| SharedString::from(*name)).collect()
    };
    let (host, cx) = setup(cx, |filter| filter, names(&["build", "docs", "test"]));
    let filter = open(&host, cx);
    cx.simulate_keystrokes("down down");
    filter.update(cx, |filter, cx| {
        filter.set_choices(names(&["audit", "build", "docs", "test"]), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    filter.read_with(cx, |filter, _| {
        assert_eq!(filter.value_text().as_deref(), Some("docs"));
    });

    // Gone: Enter takes no other one.
    open(&host, cx);
    cx.simulate_keystrokes("down");
    filter.update(cx, |filter, cx| {
        filter.set_choices(names(&["audit", "build", "docs"]), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    filter.read_with(cx, |filter, _| {
        assert_eq!(filter.value_text().as_deref(), Some("docs"));
    });
}

#[gpui::test]
fn the_list_scrolls_to_the_highlighted_choice(cx: &mut TestAppContext) {
    let choices = (1..=30).map(|n| format!("branch-{n}").into()).collect();
    let (host, cx) = setup(cx, |filter| filter, choices);
    open(&host, cx);
    let rows = cx
        .debug_bounds("filter-menu-choices")
        .expect("the choices are drawn");
    for _ in 0..30 {
        cx.simulate_keystrokes("down");
    }
    let last = cx
        .debug_bounds("filter-branch-choice-30")
        .expect("the last choice is laid out");
    assert!(last.top() >= rows.top() && last.bottom() <= rows.bottom());
}
