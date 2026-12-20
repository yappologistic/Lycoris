//! [`ThreadFilterBar`]: the filters of a pull request's review threads as one row:
//! "Unresolved", "Mine" and "Outdated" toggles, then a "Reviewer" menu ([`FilterMenuButton`])
//! listing whoever started a thread. It edits the [`ReviewThreads`]' [`ThreadFilter`], so
//! every view drawing those threads (the conversation, the Files tab) follows at once.
//!
//! A host places the bar above its threads; tests find the toggles by
//! `<id>-unresolved`, `<id>-mine` and `<id>-outdated`, the menu by `<id>-reviewer`.

use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _,
};
use lycoris_ui::{Button, ButtonSize, FilterMenuButton, FilterMenuEvent, FilterValue, Interaction};

use super::{ReviewThreads, ThreadFilter};

/// One of the bar's toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Toggle {
    Unresolved,
    Mine,
    Outdated,
}

impl Toggle {
    const ALL: [Toggle; 3] = [Toggle::Unresolved, Toggle::Mine, Toggle::Outdated];

    fn label(self) -> &'static str {
        match self {
            Toggle::Unresolved => "Unresolved",
            Toggle::Mine => "Mine",
            Toggle::Outdated => "Outdated",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Toggle::Unresolved => "unresolved",
            Toggle::Mine => "mine",
            Toggle::Outdated => "outdated",
        }
    }

    fn is_on(self, filter: &ThreadFilter) -> bool {
        match self {
            Toggle::Unresolved => filter.unresolved,
            Toggle::Mine => filter.mine,
            Toggle::Outdated => filter.outdated,
        }
    }

    fn flip(self, filter: &mut ThreadFilter) {
        match self {
            Toggle::Unresolved => filter.unresolved = !filter.unresolved,
            Toggle::Mine => filter.mine = !filter.mine,
            Toggle::Outdated => filter.outdated = !filter.outdated,
        }
    }
}

/// The thread filters of one pull request. See the module docs.
pub struct ThreadFilterBar {
    id: SharedString,
    threads: Entity<ReviewThreads>,
    reviewer: Entity<FilterMenuButton>,
    /// The reviewer menu's choices, in order (logins).
    reviewers: Vec<String>,
    /// Whether the first filter's label lines up with the column the bar starts.
    flush: bool,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for ThreadFilterBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadFilterBar")
            .field("id", &self.id)
            .field("reviewers", &self.reviewers)
            .finish_non_exhaustive()
    }
}

impl ThreadFilterBar {
    /// The filters of `threads`; `id` names the bar's controls for tests.
    pub fn new(
        id: impl Into<SharedString>,
        threads: Entity<ReviewThreads>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let id = id.into();
        let reviewer = cx.new(|cx| {
            FilterMenuButton::new(format!("{id}-reviewer"), "Reviewer", window, cx)
                .any_label("Any reviewer")
        });
        let subscriptions = vec![
            cx.observe(&threads, |this, _, cx| {
                this.follow_threads(cx);
                cx.notify();
            }),
            cx.subscribe(&reviewer, |this, _, event: &FilterMenuEvent, cx| {
                if let FilterMenuEvent::Changed(value) = event {
                    let login = match value {
                        FilterValue::Choice(index) => this.reviewers.get(*index).cloned(),
                        FilterValue::Any | FilterValue::Text(_) => None,
                    };
                    this.threads.update(cx, |threads, cx| {
                        let filter = ThreadFilter {
                            reviewer: login,
                            ..threads.filter().clone()
                        };
                        threads.set_filter(filter, cx);
                    });
                }
            }),
        ];
        let mut bar = Self {
            id,
            threads,
            reviewer,
            reviewers: Vec::new(),
            flush: false,
            _subscriptions: subscriptions,
        };
        bar.follow_threads(cx);
        bar
    }

    /// For a bar that starts a column of text (the conversation's page column): the first
    /// filter's padding hangs into the margin ([`Button::flush`]), so its label lines up with
    /// the column.
    #[must_use]
    pub fn flush(mut self) -> Self {
        self.flush = true;
        self
    }

    /// The reviewer menu's choices and value from the threads and their filter.
    fn follow_threads(&mut self, cx: &mut Context<'_, Self>) {
        let threads = self.threads.read(cx);
        let reviewers = threads.reviewers();
        let value = threads
            .filter()
            .reviewer
            .as_ref()
            .and_then(|login| {
                reviewers
                    .iter()
                    .position(|candidate| candidate.eq_ignore_ascii_case(login))
            })
            .map_or(FilterValue::Any, FilterValue::Choice);
        let choices = reviewers.iter().cloned().map(SharedString::from).collect();
        self.reviewers = reviewers;
        self.reviewer.update(cx, |menu, cx| {
            menu.set_choices(choices, cx);
            if *menu.value() != value {
                menu.set_value(value, cx);
            }
        });
    }

    fn flip(&mut self, toggle: Toggle, cx: &mut Context<'_, Self>) {
        self.threads.update(cx, |threads, cx| {
            let mut filter = threads.filter().clone();
            toggle.flip(&mut filter);
            threads.set_filter(filter, cx);
        });
    }
}

impl Render for ThreadFilterBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let filter = self.threads.read(cx).filter().clone();
        let flush = self.flush;
        let toggles = Toggle::ALL.map(|toggle| {
            let id = SharedString::from(format!("{}-{}", self.id, toggle.suffix()));
            let selector = id.clone();
            div().debug_selector(move || selector.to_string()).child(
                Button::new(id, toggle.label())
                    .size(ButtonSize::Sm)
                    .ghost()
                    .interaction(toggle.is_on(&filter).then_some(Interaction::Pressed))
                    .when(flush && toggle == Toggle::ALL[0], Button::flush)
                    .on_click(cx.listener(move |this, _, _, cx| this.flip(toggle, cx))),
            )
        });
        div()
            .debug_selector({
                let id = self.id.clone();
                move || id.to_string()
            })
            .flex()
            .items_center()
            .gap_1()
            .children(toggles)
            .child(self.reviewer.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_toggle_flips_only_its_own_part_of_the_filter() {
        for toggle in Toggle::ALL {
            let mut filter = ThreadFilter::default();
            toggle.flip(&mut filter);
            assert!(toggle.is_on(&filter));
            let others = Toggle::ALL.iter().filter(|other| **other != toggle);
            assert!(others.into_iter().all(|other| !other.is_on(&filter)));
            toggle.flip(&mut filter);
            assert!(filter.is_empty());
        }
    }
}
