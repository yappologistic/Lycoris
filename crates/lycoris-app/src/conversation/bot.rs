//! "bot" beside a bot account's name, wherever a pull request or an issue
//! names who wrote, reviewed or was asked to review: the detail headers, the reviewers in the
//! sidebar, and the conversation's cards. GitHub labels these accounts the same way, so a
//! review bot is never read as a person.

use gpui::{AnyElement, InteractiveElement as _, IntoElement as _, ParentElement as _, div};
use lycoris_github::Actor;
use lycoris_ui::github::BotChip;

/// A [`BotChip`] for `actor` when it is a bot ([`Actor::is_bot`]); `None` for a person or a
/// deleted account. Tests find it by the debug selector `bot-<place>-<login>`.
pub(crate) fn chip(place: &str, actor: Option<&Actor>) -> Option<AnyElement> {
    let actor = actor.filter(|actor| actor.is_bot)?;
    let selector = format!("bot-{place}-{}", actor.login);
    Some(
        div()
            .debug_selector(move || selector)
            .child(BotChip::new())
            .into_any_element(),
    )
}
