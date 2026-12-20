//! Hover cards: resting the pointer on a reference to an issue, a pull request or a person
//! shows a card about it.
//!
//! The card waits for the pointer to rest, so crossing a reference costs nothing; what a
//! list or an earlier hover already knows is shown without asking GitHub again.
//!
//! GitHub answers are the fixtures of `links`; nothing goes to the network.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Modifiers, TestAppContext, VisualTestContext, point, px};
use lycoris_app::{HOVER_DELAY, HoverCard, shown_hovercard};
use lycoris_github::ReplayTransport;
use serde_json::{Value, json};

use crate::issues;
use crate::links::{
    ISSUE, MENTION, an_issue, described, kind_of, kind_reads, link_position, redraw,
};
use crate::pull_request_detail::{open, signed_in};
use crate::pull_requests::graphql;

/// GitHub's answer to "who is `login`"
/// (<https://docs.github.com/en/graphql/reference/objects#user>).
fn grace() -> String {
    graphql(
        "HovercardUser",
        json!({ "login": "grace" }),
        json!({
            "rateLimit": issues::rate_limit(),
            "user": {
                "login": "grace", "name": "Grace Hopper", "company": "Example Navy",
                "avatarUrl": "",
            },
        }),
    )
}

/// How often GitHub was asked who somebody is.
fn user_reads(transport: &Arc<ReplayTransport>) -> usize {
    transport
        .requests()
        .iter()
        .filter(|request| request.url().path() == "/graphql")
        .filter_map(|request| serde_json::from_slice::<Value>(request.body_bytes()).ok())
        .filter(|body| body["operationName"] == "HovercardUser")
        .count()
}

/// Moves the pointer onto the link that starts the task item beginning with `item`.
fn point_at(item: &str, cx: &mut VisualTestContext) {
    let inside = link_position(item, cx);
    cx.simulate_mouse_move(inside, None, Modifiers::none());
    cx.run_until_parked();
}

/// Moves the pointer off every text.
fn point_away(cx: &mut VisualTestContext) {
    cx.simulate_mouse_move(point(px(2.), px(2.)), None, Modifiers::none());
    cx.run_until_parked();
}

fn rest(time: Duration, cx: &mut VisualTestContext) {
    cx.executor().advance_clock(time);
    cx.run_until_parked();
}

fn card(cx: &mut VisualTestContext) -> Option<HoverCard> {
    cx.update(|_, cx| shown_hovercard(cx))
}

/// The number and title of the item the card is about.
fn item(cx: &mut VisualTestContext) -> Option<(u64, String)> {
    match card(cx)? {
        HoverCard::Item(item) => Some((item.number, item.title)),
        HoverCard::User(_) => None,
    }
}

#[gpui::test]
fn a_card_shows_after_the_pointer_rests_and_a_second_hover_asks_nothing(cx: &mut TestAppContext) {
    let mut rest_of = described();
    rest_of.push(kind_of("ada", "widgets", 12, &an_issue(12)));
    let (_app, transport, cx) = signed_in(rest_of, cx);
    open(cx);

    // Crossing the reference shows nothing and asks nothing.
    point_at(ISSUE, cx);
    rest(HOVER_DELAY.saturating_sub(Duration::from_millis(1)), cx);
    assert_eq!(card(cx), None, "the card waits for the pointer to rest");
    assert_eq!(kind_reads(&transport), 0);
    point_away(cx);
    rest(HOVER_DELAY * 3, cx);
    assert_eq!(card(cx), None);
    assert_eq!(
        kind_reads(&transport),
        0,
        "a pointer passing by costs nothing"
    );

    // Resting on it shows the card, drawn under the reference.
    point_at(ISSUE, cx);
    rest(HOVER_DELAY, cx);
    assert_eq!(item(cx), Some((12, "The widget stops spinning".to_owned())));
    assert_eq!(kind_reads(&transport), 1);
    redraw(cx);
    let drawn = cx
        .debug_bounds("hovercard-item-12")
        .expect("the card is drawn");
    let pointer = link_position(ISSUE, cx);
    assert!(
        drawn.top() > pointer.y,
        "the card is under the reference: {drawn:?} against {pointer:?}"
    );

    // It goes with the pointer, and comes back without another request.
    point_away(cx);
    assert_eq!(card(cx), None);
    redraw(cx);
    assert_eq!(cx.debug_bounds("hovercard-item-12"), None);
    point_at(ISSUE, cx);
    rest(HOVER_DELAY, cx);
    assert_eq!(item(cx).map(|(number, _)| number), Some(12));
    assert_eq!(kind_reads(&transport), 1, "the answer is remembered");

    // A key press is the end of it too.
    cx.simulate_keystrokes("f8");
    cx.run_until_parked();
    assert_eq!(card(cx), None);
}

#[gpui::test]
fn a_reference_to_an_item_a_list_shows_asks_nothing(cx: &mut TestAppContext) {
    // The Issues list's reads only: no issue is opened, so its detail is never asked.
    let mut rest_of = vec![
        issues::probe(),
        issues::open_page(&[issues::row(12, "The widget stops spinning")], true),
    ];
    rest_of.extend(described());
    let (_app, transport, cx) = signed_in(rest_of, cx);
    // The Issues list has read its rows, issue 12 among them.
    cx.simulate_keystrokes("ctrl-4");
    cx.run_until_parked();
    open(cx);

    point_at(ISSUE, cx);
    rest(HOVER_DELAY, cx);
    assert_eq!(item(cx), Some((12, "The widget stops spinning".to_owned())));
    assert_eq!(kind_reads(&transport), 0, "the row says all the card shows");
}

#[gpui::test]
fn a_mention_shows_the_person_after_one_read(cx: &mut TestAppContext) {
    let mut rest_of = described();
    rest_of.push(grace());
    let (_app, transport, cx) = signed_in(rest_of, cx);
    open(cx);

    point_at(MENTION, cx);
    rest(HOVER_DELAY, cx);
    let Some(HoverCard::User(user)) = card(cx) else {
        panic!("the card of a person shows, not {:?}", card(cx));
    };
    assert_eq!(user.login, "grace");
    assert_eq!(user.name.as_deref(), Some("Grace Hopper"));
    assert_eq!(user.company.as_deref(), Some("Example Navy"));
    assert_eq!(user_reads(&transport), 1);
    redraw(cx);
    assert!(cx.debug_bounds("hovercard-user-grace").is_some());

    point_away(cx);
    assert_eq!(card(cx), None);
    point_at(MENTION, cx);
    rest(HOVER_DELAY, cx);
    assert!(matches!(card(cx), Some(HoverCard::User(_))));
    assert_eq!(user_reads(&transport), 1, "the answer is remembered");
}

/// A card is one account's view of GitHub: when the accounts change, what a token read is
/// forgotten rather than shown under whoever answers for the host next.
#[gpui::test]
fn cards_are_forgotten_when_their_account_signs_out(cx: &mut TestAppContext) {
    let mut rest_of = described();
    rest_of.push(grace());
    let (_app, transport, cx) = signed_in(rest_of, cx);
    open(cx);
    point_at(MENTION, cx);
    rest(HOVER_DELAY, cx);
    assert_eq!(user_reads(&transport), 1);
    let remembers_grace = |cx: &mut VisualTestContext| {
        let model = cx
            .update(|_, cx| lycoris_app::hovercards_model(cx))
            .expect("the hover card model");
        model.read_with(cx, |model, _| model.user("github.com", "grace").is_some())
    };
    assert!(remembers_grace(cx), "remembered while the account stays");
    point_away(cx);

    let (session, key) = crate::support::app_state(cx, |state, cx| {
        let key = state.session.read(cx).accounts()[0].key.clone();
        (state.session.clone(), key)
    });
    let task = session.update(cx, |session, cx| session.sign_out(&key, None, cx));
    cx.run_until_parked();
    cx.foreground_executor().block_test(task);
    cx.run_until_parked();

    assert!(
        !remembers_grace(cx),
        "read with the token of the account that left"
    );
}
