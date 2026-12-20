//! `#`, `@` and `:` completion in the commit message, summary and description
//! alike.
//!
//! The matching is the conversation composer's ([`crate::conversation::completion`]); this
//! module holds what the commit message completes from and the list's state:
//!
//! - `@`: the repository's collaborators as the app-wide cache holds them in memory (the
//!   same list the co-author suggestions and the conversation composer use);
//! - `#`: the repository's issues and pull requests in the GitHub cache, read once on a
//!   background thread when the repository comes on screen;
//! - `:`: GitHub's emoji shortcodes. `[commit] emoji` says whether accepting one inserts
//!   `:tada:` (the default: plain text everywhere, drawn as the emoji on GitHub) or `🎉`.
//!
//! Every keystroke ranks from memory in the keystroke's frame and sends no request. With
//! nothing cached the list stays closed.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Task, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_state::RepositoryModel;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Avatar, AvatarSize, Icon, PopoverPadding, PopoverSurface, StyledExt as _};

use crate::AppState;
use crate::conversation::completion::{
    self, EmojiCandidate, PersonCandidate, Query, ReferenceCandidate, Trigger, message_query_at,
    replaced_range,
};

/// Which part of the message is being completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessageField {
    /// The one-line summary.
    Summary,
    /// The description under it.
    Description,
}

/// One entry of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Person(PersonCandidate),
    Reference(ReferenceCandidate),
    Emoji(EmojiCandidate),
}

/// What the commit message completes from, and the open list (module docs).
#[derive(Default)]
pub(crate) struct MessageCompletion {
    /// The field the list belongs to, while it is open.
    field: Option<MessageField>,
    query: Option<Query>,
    items: Vec<Item>,
    highlighted: usize,
    /// The repository's cached issues and pull requests, newest activity first.
    references: Arc<Vec<ReferenceCandidate>>,
    references_task: Option<Task<()>>,
}

impl MessageCompletion {
    /// Reads `model`'s cached issues and pull requests in the background for `#`; `owner`
    /// redraws when they arrive. Without a GitHub remote there are none.
    pub(crate) fn load_references<V: 'static>(
        &mut self,
        model: &gpui::Entity<RepositoryModel>,
        owner: &mut Context<'_, V>,
        on_loaded: fn(&mut V) -> &mut MessageCompletion,
    ) {
        self.references = Arc::default();
        let remote = model
            .read(owner)
            .snapshot()
            .and_then(|snapshot| lycoris_state::github_remote(&snapshot.remotes));
        let (Some(remote), Some(state)) = (remote, owner.try_global::<AppState>()) else {
            self.references_task = None;
            return;
        };
        let cache = state.cache.clone();
        let read = owner.background_spawn(async move {
            Arc::new(completion::cached_references(&cache, &remote))
        });
        self.references_task = Some(owner.spawn(async move |this, cx| {
            let references = read.await;
            this.update(cx, |this, cx| {
                let completion = on_loaded(this);
                completion.references = references;
                completion.references_task = None;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Whether the cached issues and pull requests are read (or being read).
    pub(crate) fn has_references(&self) -> bool {
        !self.references.is_empty() || self.references_task.is_some()
    }

    /// Recomputes the list for the word at `caret` in `text` (the `field`'s), from memory.
    /// `people` is asked for only while an `@` word is typed.
    pub(crate) fn update(
        &mut self,
        field: MessageField,
        text: &str,
        caret: usize,
        people: impl FnOnce() -> Vec<PersonCandidate>,
    ) {
        let query = message_query_at(text, caret);
        self.items = match &query {
            Some(query) => match query.trigger {
                Trigger::Person => completion::people(&query.typed, &people())
                    .into_iter()
                    .filter_map(|candidate| match candidate {
                        completion::Candidate::Person(person) => Some(Item::Person(person)),
                        completion::Candidate::Reference(_) => None,
                    })
                    .collect(),
                Trigger::Reference => completion::references(&query.typed, &self.references)
                    .into_iter()
                    .filter_map(|candidate| match candidate {
                        completion::Candidate::Reference(reference) => {
                            Some(Item::Reference(reference))
                        }
                        completion::Candidate::Person(_) => None,
                    })
                    .collect(),
                Trigger::Emoji => completion::emoji(&query.typed)
                    .into_iter()
                    .map(Item::Emoji)
                    .collect(),
            },
            None => Vec::new(),
        };
        self.field = query.is_some().then_some(field);
        self.query = query;
        self.highlighted = 0;
    }

    /// Closes the list.
    pub(crate) fn close(&mut self) {
        self.field = None;
        self.query = None;
        self.items.clear();
    }

    /// The field whose list is open, if it has anything to offer.
    pub(crate) fn open_in(&self) -> Option<MessageField> {
        self.field.filter(|_| !self.items.is_empty())
    }

    /// The listed entries.
    #[cfg(test)]
    pub(crate) fn items(&self) -> &[Item] {
        &self.items
    }

    /// Moves the highlight down (`forward`) or up, wrapping.
    pub(crate) fn step(&mut self, forward: bool) {
        let count = self.items.len();
        if count == 0 {
            return;
        }
        self.highlighted = if forward {
            (self.highlighted + 1) % count
        } else {
            (self.highlighted + count - 1) % count
        };
    }

    /// The highlighted entry's index.
    pub(crate) fn highlighted(&self) -> usize {
        self.highlighted
    }

    /// The byte range of `text` accepting entry `index` replaces and what goes there.
    /// `unicode` is the emoji setting. `None` when `text` is no longer the text the list was
    /// made for (the word is not where it was): there is nothing to replace then.
    pub(crate) fn replacement(
        &self,
        text: &str,
        index: usize,
        unicode: bool,
    ) -> Option<(Range<usize>, String)> {
        let query = self.query.as_ref()?;
        text.get(query.range.clone())?;
        let insertion = match self.items.get(index)? {
            Item::Person(person) => format!("@{} ", person.login),
            Item::Reference(reference) => format!("#{} ", reference.number),
            Item::Emoji(emoji) => emoji.insertion(unicode),
        };
        Some((replaced_range(text, query), insertion))
    }

    /// The list under the field. `on_pick` accepts the clicked entry.
    pub(crate) fn render(
        &self,
        on_pick: impl Fn(usize, &mut gpui::Window, &mut App) + Clone + 'static,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let rows = self.items.iter().enumerate().map(|(index, item)| {
            let (leading, label, secondary): (AnyElement, String, String) = match item {
                Item::Person(person) => (
                    {
                        let avatar = Avatar::new(person.login.clone()).size(AvatarSize::Xs);
                        if person.avatar_url.is_empty() {
                            avatar
                        } else {
                            avatar.image(gpui::SharedString::from(person.avatar_url.clone()))
                        }
                        .into_any_element()
                    },
                    format!("@{}", person.login),
                    person.name.clone().unwrap_or_default(),
                ),
                Item::Reference(reference) => (
                    Icon::new(if reference.is_pull {
                        IconName::GitPullRequest
                    } else {
                        IconName::CircleDot
                    })
                    .size(metrics::ICON_SM)
                    .color(colors.icon_default)
                    .into_any_element(),
                    format!("#{}", reference.number),
                    reference.title.clone(),
                ),
                Item::Emoji(emoji) => (
                    div().child(emoji.emoji).into_any_element(),
                    format!(":{}:", emoji.name),
                    String::new(),
                ),
            };
            let on_pick = on_pick.clone();
            div()
                .id(("commit-completion", index))
                .debug_selector(move || format!("commit-completion-{index}"))
                .flex()
                .items_center()
                .gap_2()
                .h(theme.list_row_height())
                .px_2()
                .rounded(metrics::RADIUS_SM)
                .cursor_pointer()
                .when(index == self.highlighted, |row| row.bg(colors.hover_raised))
                .on_click(move |_, window, cx| on_pick(index, window, cx))
                .child(leading)
                .child(
                    div()
                        .type_style(typography.md())
                        .text_color(colors.text_primary)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .type_style(typography.sm())
                        .text_color(colors.text_tertiary)
                        .child(secondary),
                )
        });
        PopoverSurface::new()
            .padding(PopoverPadding::List)
            .child(
                div()
                    .id("commit-completion-list")
                    .debug_selector(|| "commit-completion-list".into())
                    .w(metrics::COMPLETION_LIST_WIDTH)
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .into_any_element()
    }
}

/// The collaborators `@` completes in `model`'s repository, as the app-wide cache holds them
/// in memory: no request.
pub(crate) fn people(model: &gpui::Entity<RepositoryModel>, cx: &App) -> Vec<PersonCandidate> {
    let Some(repo) = model
        .read(cx)
        .snapshot()
        .and_then(|snapshot| crate::pull_requests::context::github_repo(snapshot))
    else {
        return Vec::new();
    };
    let Some(cache) = crate::pull_requests::collaborators::cache(cx) else {
        return Vec::new();
    };
    cache
        .read(cx)
        .users(&repo.host, &repo.repo, cx)
        .iter()
        .map(|user| PersonCandidate {
            login: user.login.clone(),
            name: user.name.clone(),
            avatar_url: user.avatar_url.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(number: u64) -> ReferenceCandidate {
        ReferenceCandidate {
            number,
            title: format!("Issue {number}"),
            is_pull: false,
        }
    }

    #[test]
    fn each_trigger_completes_from_its_own_source() {
        let mut completion = MessageCompletion {
            references: Arc::new(vec![reference(12), reference(120), reference(7)]),
            ..MessageCompletion::default()
        };
        let mut asked = false;
        completion.update(MessageField::Summary, "Fix #12", 7, || {
            asked = true;
            Vec::new()
        });
        assert!(!asked, "people are not read for a # word");
        assert_eq!(completion.items().len(), 2);
        assert_eq!(completion.open_in(), Some(MessageField::Summary));
        assert_eq!(
            completion.replacement("Fix #12", 0, false),
            Some((4..7, "#12 ".to_owned()))
        );

        completion.update(MessageField::Description, "Ship :tad", 9, Vec::new);
        assert_eq!(
            completion.replacement("Ship :tad", 0, false),
            Some((5..9, ":tada: ".to_owned()))
        );
        assert_eq!(
            completion.replacement("Ship :tad", 0, true),
            Some((5..9, "🎉 ".to_owned()))
        );

        completion.update(MessageField::Summary, "Fix it", 6, Vec::new);
        assert_eq!(completion.open_in(), None);
    }

    /// The field can be replaced under an open list (a commit clears it, a recalled message
    /// fills it): accepting then replaces nothing instead of cutting text that is not there.
    #[test]
    fn a_list_made_for_other_text_replaces_nothing() {
        let mut completion = MessageCompletion::default();
        completion.update(MessageField::Summary, "Ship :tad", 9, Vec::new);
        assert_eq!(completion.open_in(), Some(MessageField::Summary));
        assert_eq!(completion.replacement("", 0, false), None);
        assert_eq!(completion.replacement("Ship", 0, false), None);
        // The word would start inside the two bytes of `é`.
        assert_eq!(completion.replacement("Shipé", 0, false), None);
    }

    #[test]
    fn nothing_cached_keeps_the_list_closed() {
        let mut completion = MessageCompletion::default();
        completion.update(MessageField::Summary, "Thanks @al", 10, Vec::new);
        assert_eq!(completion.open_in(), None);
        completion.update(MessageField::Summary, "Fix #3", 6, Vec::new);
        assert_eq!(completion.open_in(), None);
    }
}
