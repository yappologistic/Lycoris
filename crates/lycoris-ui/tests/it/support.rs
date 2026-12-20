//! Shared test helpers.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui::{
    App, ClickEvent, Entity, EventEmitter, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
    TestAppContext, VisualTestContext, Window,
};

/// Registers the component key bindings.
pub(crate) fn init(cx: &mut TestAppContext) {
    cx.update(lycoris_ui::init);
}

/// Records every event `entity` emits, in order.
pub(crate) fn record_events<T, E>(
    entity: &Entity<T>,
    cx: &mut VisualTestContext,
) -> Rc<RefCell<Vec<E>>>
where
    T: EventEmitter<E> + 'static,
    E: Clone + 'static,
{
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    cx.update(|_, cx| {
        cx.subscribe(entity, move |_, event: &E, _| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
    });
    events
}

/// Counts the clicks a component reports.
#[derive(Clone, Debug, Default)]
pub(crate) struct ClickCounter(Rc<Cell<usize>>);

impl ClickCounter {
    /// A click handler that adds one to the count.
    pub(crate) fn handler(&self) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let count = self.0.clone();
        move |_, _, _| count.set(count.get() + 1)
    }

    /// The clicks so far.
    pub(crate) fn count(&self) -> usize {
        self.0.get()
    }
}

/// Moves focus to the next Tab stop and paints, so the focused control's key handlers are in
/// place for the next keystroke.
pub(crate) fn tab(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.focus_next(cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Presses and releases `key`: buttons activate on release, as on every desktop.
pub(crate) fn press(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = Keystroke {
        modifiers: Modifiers::none(),
        key: key.into(),
        key_char: None,
    };
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
}
