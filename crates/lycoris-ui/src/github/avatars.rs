//! [`AvatarStack`]: a few people as overlapping avatars, then "+N" (reviewers in a list row,
//! assignees).

use gpui::{
    App, Hsla, IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};

use crate::{Avatar, AvatarSize, StyledExt as _};

/// Someone shown by an avatar: a GitHub login and, when known, the avatar image URL. Without a
/// URL (or until it loads) the avatar shows the login's initial.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    /// The login (`mkovac`).
    pub login: SharedString,
    /// The avatar image, sized for where it is drawn (GraphQL `avatarUrl(size:)`).
    pub avatar_url: Option<SharedString>,
}

impl Person {
    /// `login` with the avatar at `avatar_url`.
    pub fn new(login: impl Into<SharedString>, avatar_url: Option<SharedString>) -> Self {
        Self {
            login: login.into(),
            avatar_url,
        }
    }
}

/// Up to three avatars overlapping by 4 px, then "+N" for the others. Each avatar after
/// the first can sit in a ring of the row's own fill, which keeps the circles apart; the
/// caller passes that fill because a row's background changes with hover and selection.
#[derive(Clone, Debug, IntoElement)]
pub struct AvatarStack {
    people: Vec<Person>,
    max: usize,
    size: AvatarSize,
    ring: Option<Hsla>,
}

impl AvatarStack {
    /// `people` in order, three at most, 16 px.
    pub fn new(people: impl IntoIterator<Item = Person>) -> Self {
        Self {
            people: people.into_iter().collect(),
            max: 3,
            size: AvatarSize::Xs,
            ring: None,
        }
    }

    /// Shows at most `max` avatars (at least one) before the "+N".
    #[must_use]
    pub fn max(mut self, max: usize) -> Self {
        self.max = max.max(1);
        self
    }

    /// Sets the avatars' size.
    #[must_use]
    pub fn size(mut self, size: AvatarSize) -> Self {
        self.size = size;
        self
    }

    /// Rings every overlapping avatar in `fill`, the colour behind the stack.
    #[must_use]
    pub fn ring(mut self, fill: Hsla) -> Self {
        self.ring = Some(fill);
        self
    }

    /// How many people the "+N" stands for.
    pub fn hidden(&self) -> usize {
        self.people.len().saturating_sub(self.max)
    }
}

impl RenderOnce for AvatarStack {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let hidden = self.hidden();
        let (size, ring) = (self.size, self.ring);
        let avatars =
            self.people
                .into_iter()
                .take(self.max)
                .enumerate()
                .map(move |(index, person)| {
                    let avatar = Avatar::new(person.login)
                        .size(size)
                        .when_some(person.avatar_url, Avatar::image);
                    div()
                        .flex_none()
                        .rounded_full()
                        .when(index > 0, |slot| {
                            slot.ml(-metrics::AVATAR_STACK_OVERLAP)
                                .when_some(ring, |slot, fill| {
                                    slot.border(metrics::HAIRLINE).border_color(fill).bg(fill)
                                })
                        })
                        .child(avatar)
                });
        div()
            .flex()
            .flex_none()
            .items_center()
            .children(avatars)
            .children((hidden > 0).then(|| {
                div()
                    .pl_1()
                    .type_style(theme.typography.sm())
                    .font_features(Typography::tabular_features())
                    .text_color(theme.colors.text_tertiary)
                    .child(SharedString::from(format!("+{hidden}")))
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn people(n: usize) -> impl Iterator<Item = Person> {
        (0..n).map(|i| Person::new(format!("user{i}"), None))
    }

    #[test]
    fn people_beyond_the_maximum_fold_into_a_count() {
        assert_eq!(AvatarStack::new(people(5)).hidden(), 2);
        assert_eq!(AvatarStack::new(people(3)).hidden(), 0);
        assert_eq!(AvatarStack::new(people(0)).hidden(), 0);
        assert_eq!(AvatarStack::new(people(5)).max(1).hidden(), 4);
        assert_eq!(AvatarStack::new(people(2)).max(0).hidden(), 1);
    }
}
