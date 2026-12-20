//! The notice centre: dedupe, logging with the source chain, toast timing, banners.

use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext};
use lycoris_state::{InlineTarget, NewNotice, NoticeAction, NoticeCenter, NoticeEvent, Placement};

use crate::support::capture_logs;

fn center(cx: &mut TestAppContext) -> Entity<NoticeCenter> {
    cx.new(|_| NoticeCenter::new())
}

fn post(center: &Entity<NoticeCenter>, notice: NewNotice, cx: &mut TestAppContext) {
    center.update(cx, |center, cx| {
        center.post(notice, cx);
    });
}

fn titles(center: &Entity<NoticeCenter>, cx: &mut TestAppContext) -> Vec<String> {
    center.read_with(cx, |center, _| {
        center
            .notices()
            .iter()
            .map(|notice| notice.title.to_string())
            .collect()
    })
}

/// The error a failing background job reports, with a cause underneath.
#[derive(Debug, thiserror::Error)]
#[error("could not fetch from origin")]
struct FetchFailed(#[source] std::io::Error);

#[gpui::test]
fn the_same_error_posted_again_counts_a_repeat_instead_of_a_second_notice(cx: &mut TestAppContext) {
    let center = center(cx);
    let failure = || {
        NewNotice::error("Couldn't fetch")
            .detail("fatal: unable to access")
            .placement(Placement::Banner)
    };

    let first = center.update(cx, |center, cx| center.post(failure(), cx));
    let second = center.update(cx, |center, cx| center.post(failure(), cx));
    let third = center.update(cx, |center, cx| center.post(failure(), cx));

    assert_eq!(first, second);
    assert_eq!(first, third);
    center.read_with(cx, |center, _| {
        assert_eq!(center.notices().len(), 1);
        assert_eq!(center.notices()[0].repeats, 3);
    });

    // Newer output replaces the old: the same failure's details vary.
    post(
        &center,
        NewNotice::error("Couldn't fetch")
            .detail("fatal: repository not found")
            .placement(Placement::Banner),
        cx,
    );
    center.read_with(cx, |center, _| {
        assert_eq!(center.notices().len(), 1);
        assert_eq!(
            center.notices()[0].detail.as_deref(),
            Some("fatal: repository not found")
        );
    });

    // A different title, placement or scope is a different problem.
    post(&center, NewNotice::error("Couldn't fetch"), cx);
    post(
        &center,
        NewNotice::error("Couldn't push").placement(Placement::Banner),
        cx,
    );
    assert_eq!(titles(&center, cx).len(), 3);
}

#[gpui::test]
fn every_occurrence_is_logged_with_the_source_chain(cx: &mut TestAppContext) {
    let center = center(cx);
    let error = FetchFailed(std::io::Error::other("connection reset by peer"));

    let logs = capture_logs(|| {
        for _ in 0..2 {
            post(
                &center,
                NewNotice::error("Couldn't fetch").caused_by(&error),
                cx,
            );
        }
    });

    let lines: Vec<&str> = logs.lines().filter(|line| line.contains("ERROR")).collect();
    assert_eq!(lines.len(), 2, "one log line per occurrence:\n{logs}");
    for line in lines {
        assert!(line.contains("Couldn't fetch"), "{line}");
        assert!(line.contains("could not fetch from origin"), "{line}");
        assert!(line.contains("connection reset by peer"), "{line}");
    }
    let detail = center.read_with(cx, |center, _| center.notices()[0].detail.clone());
    assert_eq!(
        detail.as_deref(),
        Some("could not fetch from origin\ncaused by: connection reset by peer"),
        "the chain is the detail when none was given"
    );
}

#[gpui::test]
fn a_toast_disappears_after_five_seconds_or_eight_with_an_action(cx: &mut TestAppContext) {
    let center = center(cx);
    post(&center, NewNotice::info("Cloned lycoris"), cx);

    cx.executor().advance_clock(Duration::from_millis(4_900));
    assert_eq!(titles(&center, cx), ["Cloned lycoris"]);
    cx.executor().advance_clock(Duration::from_millis(200));
    assert_eq!(titles(&center, cx), Vec::<String>::new());

    post(
        &center,
        NewNotice::success("Created #12").action(NoticeAction::Open("https://x/12".into())),
        cx,
    );
    cx.executor().advance_clock(Duration::from_millis(7_900));
    assert_eq!(titles(&center, cx), ["Created #12"]);
    cx.executor().advance_clock(Duration::from_millis(200));
    assert_eq!(titles(&center, cx), Vec::<String>::new());
}

#[gpui::test]
fn toasts_show_one_at_a_time_and_the_next_gets_its_full_time(cx: &mut TestAppContext) {
    let center = center(cx);
    post(&center, NewNotice::info("First"), cx);
    cx.executor().advance_clock(Duration::from_secs(3));
    post(&center, NewNotice::info("Second"), cx);

    let current = |cx: &mut TestAppContext| {
        center.read_with(cx, |center, _| {
            center.current_toast().map(|toast| toast.title.to_string())
        })
    };
    assert_eq!(current(cx).as_deref(), Some("First"));

    cx.executor().advance_clock(Duration::from_millis(2_100));
    assert_eq!(current(cx).as_deref(), Some("Second"));
    // The second toast's five seconds start only now.
    cx.executor().advance_clock(Duration::from_millis(4_800));
    assert_eq!(current(cx).as_deref(), Some("Second"));
    cx.executor().advance_clock(Duration::from_millis(300));
    assert_eq!(current(cx), None);
}

#[gpui::test]
fn hovering_a_toast_pauses_it_and_leaving_restarts_it(cx: &mut TestAppContext) {
    let center = center(cx);
    let id = center.update(cx, |center, cx| center.post(NewNotice::info("Pushed"), cx));
    cx.executor().advance_clock(Duration::from_secs(4));

    center.update(cx, |center, cx| center.set_toast_hovered(id, true, cx));
    cx.executor().advance_clock(Duration::from_secs(30));
    assert_eq!(titles(&center, cx), ["Pushed"]);

    center.update(cx, |center, cx| center.set_toast_hovered(id, false, cx));
    cx.executor().advance_clock(Duration::from_millis(4_900));
    assert_eq!(titles(&center, cx), ["Pushed"], "a full five seconds again");
    cx.executor().advance_clock(Duration::from_millis(200));
    assert_eq!(titles(&center, cx), Vec::<String>::new());
}

#[gpui::test]
fn reposting_a_showing_toast_restarts_its_timer(cx: &mut TestAppContext) {
    let center = center(cx);
    post(&center, NewNotice::warning("Offline"), cx);
    cx.executor().advance_clock(Duration::from_secs(4));
    post(&center, NewNotice::warning("Offline"), cx);
    cx.executor().advance_clock(Duration::from_secs(4));
    assert_eq!(titles(&center, cx), ["Offline"]);
    cx.executor().advance_clock(Duration::from_secs(2));
    assert_eq!(titles(&center, cx), Vec::<String>::new());
}

#[gpui::test]
fn banners_and_inline_notices_stay_until_dismissed(cx: &mut TestAppContext) {
    let center = center(cx);
    let field = InlineTarget("publish.name".into());
    let banner = center.update(cx, |center, cx| {
        center.post(
            NewNotice::warning("Signed out of @octo").placement(Placement::Banner),
            cx,
        )
    });
    post(
        &center,
        NewNotice::error("Name already exists").placement(Placement::Inline(field.clone())),
        cx,
    );

    cx.executor().advance_clock(Duration::from_secs(600));
    center.read_with(cx, |center, _| {
        assert_eq!(center.banners(None).count(), 1);
        assert_eq!(center.inline(&field).count(), 1);
        assert_eq!(center.current_toast(), None);
    });

    let removed = center.update(cx, |center, cx| center.dismiss(banner, cx));
    assert!(removed);
    assert_eq!(titles(&center, cx), ["Name already exists"]);
    let removed_again = center.update(cx, |center, cx| center.dismiss(banner, cx));
    assert!(!removed_again);
}

#[gpui::test]
fn events_report_posts_repeats_and_dismissals(cx: &mut TestAppContext) {
    let center = center(cx);
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let recorded = events.clone();
    let _subscription = cx.update(|cx| {
        cx.subscribe(&center, move |_, event: &NoticeEvent, _| {
            recorded.borrow_mut().push(*event);
        })
    });

    let id = center.update(cx, |center, cx| {
        center.post(
            NewNotice::info("Deleted branch topic").detail("abc1234"),
            cx,
        )
    });
    center.update(cx, |center, cx| {
        center.post(
            NewNotice::info("Deleted branch topic").detail("abc1234"),
            cx,
        );
    });
    cx.executor().advance_clock(Duration::from_secs(6));

    assert_eq!(
        *events.borrow(),
        [
            NoticeEvent::Posted(id),
            NoticeEvent::Repeated(id),
            NoticeEvent::Dismissed(id)
        ]
    );
}

#[gpui::test]
fn a_notice_carries_one_primary_button_first_and_secondary_ones_after(cx: &mut TestAppContext) {
    let center = center(cx);
    let custom = |name: &'static str| NoticeAction::Custom(name.into());
    // Built in any order, the primary button is shown first.
    let notice = NewNotice::warning("Rebasing topic: ready to continue")
        .action(custom("Skip commit"))
        .primary(custom("Continue rebase"))
        .action(custom("Abort rebase"))
        .placement(Placement::Banner);
    let id = center.update(cx, |center, cx| center.post(notice, cx));

    center.read_with(cx, |center, _| {
        let notice = center.get(id).unwrap();
        assert_eq!(notice.primary_action(), Some(&custom("Continue rebase")));
        assert_eq!(
            notice.secondary_actions(),
            [custom("Skip commit"), custom("Abort rebase")]
        );
        assert_eq!(
            notice.actions,
            [
                custom("Continue rebase"),
                custom("Skip commit"),
                custom("Abort rebase")
            ]
        );
    });

    // Without a primary button every button is secondary.
    let plain = NewNotice::error("Couldn't push")
        .action(NoticeAction::CopyDetails)
        .placement(Placement::Banner);
    let plain = center.update(cx, |center, cx| center.post(plain, cx));
    center.read_with(cx, |center, _| {
        let notice = center.get(plain).unwrap();
        assert_eq!(notice.primary_action(), None);
        assert_eq!(notice.secondary_actions(), [NoticeAction::CopyDetails]);
    });
}

#[gpui::test]
fn a_new_primary_button_makes_a_new_notice(cx: &mut TestAppContext) {
    // The banner of a merge that went from "Resolve" to "Continue merge" is a different
    // offer, not a repeat of the first.
    let center = center(cx);
    let custom = |name: &'static str| NoticeAction::Custom(name.into());
    let title = "Merging main into topic";
    post(
        &center,
        NewNotice::warning(title)
            .action(custom("Next"))
            .placement(Placement::Banner),
        cx,
    );
    post(
        &center,
        NewNotice::warning(title)
            .primary(custom("Next"))
            .placement(Placement::Banner),
        cx,
    );
    assert_eq!(titles(&center, cx), [title, title]);
}
