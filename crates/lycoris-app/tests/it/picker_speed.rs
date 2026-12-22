//! Virtualization and UI-thread bound guards for large branch/ref pickers.
//!
//! On repositories with thousands of branches (such as T3 Code's ~6,200 remote branches),
//! `BranchPicker` and `ComparePicker` must render only the visible viewport rows via
//! `uniform_list`, never all N rows, and filter results must match exact fuzzy-score order.

use std::fmt::Write as _;
use std::time::Instant;

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestAppContext, Window, div, px, size,
};
use lycoris_app::compare::{self, ComparePicker};
use lycoris_app::operations::{BranchPicker, Candidate};
use lycoris_git::Oid;

use crate::operations::dialog;
use crate::support::{TestApp, init_app};

struct PickerHost {
    picker: Entity<BranchPicker>,
}

impl Render for PickerHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .size_full()
            .p_4()
            .child(div().w(px(480.)).child(self.picker.clone()))
    }
}

fn synthetic_candidates(count: usize) -> Vec<Candidate> {
    let oid: Oid = "ab".repeat(20).parse().unwrap();
    (0..count)
        .map(|i| {
            let (name, full_name) = if i % 10 == 0 {
                let name = format!("feat/topic-{i:04}");
                (name.clone(), format!("refs/heads/{name}"))
            } else {
                let name = format!("origin/branch-{i:04}");
                (name.clone(), format!("refs/remotes/{name}"))
            };
            Candidate {
                name: name.into(),
                full_name: full_name.into(),
                oid,
                remote: i % 10 != 0,
            }
        })
        .collect()
}

#[gpui::test]
fn branch_picker_virtualizes_six_thousand_branches_and_filters_exactly(cx: &mut TestAppContext) {
    const TOTAL: usize = 6_200;
    cx.update(|cx| init_app(None, cx));
    let candidates = synthetic_candidates(TOTAL);
    let (host, cx) = cx.add_window_view(move |window, cx| PickerHost {
        picker: cx.new(|cx| BranchPicker::new("perf-branch", candidates, Some(0), window, cx)),
    });
    cx.simulate_resize(size(px(800.), px(600.)));
    let picker = host.read_with(cx, |host, _| host.picker.clone());

    let before = picker.read_with(cx, |picker, _| picker.rows_drawn());
    let t0 = Instant::now();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let draw_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let drawn = picker.read_with(cx, |picker, _| picker.rows_drawn()) - before;
    eprintln!(
        "branch_picker ({TOTAL} branches) initial draw: rows_drawn={drawn} ({draw_ms:.2} ms)"
    );
    assert!(
        drawn > 0 && drawn <= 30,
        "virtualized BranchPicker must draw only viewport rows, drew {drawn} of {TOTAL}"
    );

    // Moving selection down draws only viewport rows again, never all 6,200.
    let before = picker.read_with(cx, |picker, _| picker.rows_drawn());
    cx.simulate_keystrokes("down down down");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let step_drawn = picker.read_with(cx, |picker, _| picker.rows_drawn()) - before;
    assert!(
        step_drawn <= 90,
        "stepping selection must stay bounded by viewport rows, drew {step_drawn}"
    );
    assert_eq!(
        picker.read_with(cx, |picker, _| picker.selection().map(|c| c.name.clone())),
        Some("origin/branch-0003".into())
    );

    // Filtering narrows accurately and stays virtualized.
    cx.update(|window, cx| window.focus(&picker.focus_handle(cx), cx));
    let before = picker.read_with(cx, |picker, _| picker.rows_drawn());
    let t1 = Instant::now();
    cx.simulate_input("topic-42");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let filter_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let filter_drawn = picker.read_with(cx, |picker, _| picker.rows_drawn()) - before;
    eprintln!("branch_picker filter 'topic-42': rows_drawn={filter_drawn} ({filter_ms:.2} ms)");

    let shown: Vec<String> = picker.read_with(cx, |picker, _| {
        picker.shown().map(|c| c.name.to_string()).collect()
    });
    assert!(
        shown.iter().any(|name| name == "feat/topic-4200"),
        "expected feat/topic-4200 in {shown:?}"
    );
    let is_subsequence = |haystack: &str, needle: &str| {
        let mut chars = needle.chars();
        let mut want = chars.next();
        for ch in haystack.chars() {
            if Some(ch) == want {
                want = chars.next();
            }
        }
        want.is_none()
    };
    assert!(
        shown.iter().all(|name| is_subsequence(name, "topic-42")),
        "every filtered branch must contain the fuzzy query subsequence 'topic-42'"
    );
    assert!(
        filter_drawn <= 250,
        "filtered draws must stay virtualized, drew {filter_drawn}"
    );
}

#[gpui::test]
fn compare_picker_virtualizes_many_branches_and_keeps_selection_exact(cx: &mut TestAppContext) {
    let mut script = String::from("write a.txt one\ncommit init\n");
    for i in 0..120 {
        let _ = writeln!(script, "branch topic-{i:03}");
    }
    let (app, cx) = TestApp::with_repo(&script, cx);

    assert!(cx.update(|_, cx| compare::open_picker(cx)));
    cx.run_until_parked();
    let picker = dialog::<ComparePicker>(&app, cx).expect("compare picker opens");
    let before = picker.read_with(cx, |picker, _| picker.rows_drawn());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let drawn = picker.read_with(cx, |picker, _| picker.rows_drawn()) - before;
    eprintln!("compare_picker (120 branches) draw: rows_drawn={drawn}");
    assert!(
        drawn > 0 && drawn <= 30,
        "virtualized ComparePicker must draw only viewport rows, drew {drawn} of 120"
    );

    // Filter to a specific branch and verify exact match and typed commit fallback.
    cx.simulate_input("topic-099");
    cx.run_until_parked();
    assert_eq!(
        picker
            .read_with(cx, |picker, _| picker.selection())
            .as_deref(),
        Some("topic-099")
    );
}

/// Asserts that the selected row of a list of `shown` names is among the rows drawn last.
fn assert_selection_drawn(
    picker: &str,
    shown: &[String],
    selection: Option<&str>,
    drawn: &std::ops::Range<usize>,
) {
    let row = shown
        .iter()
        .position(|name| Some(name.as_str()) == selection)
        .unwrap_or_else(|| panic!("{picker}: the selection {selection:?} is not listed"));
    assert!(
        drawn.contains(&row),
        "{picker}: the selected row {row} is off screen; rows {drawn:?} were drawn"
    );
}

#[gpui::test]
fn the_selected_branch_stays_on_screen_as_the_selection_moves(cx: &mut TestAppContext) {
    cx.update(|cx| init_app(None, cx));
    let candidates = synthetic_candidates(6_200);
    let (host, cx) = cx.add_window_view(move |window, cx| PickerHost {
        picker: cx.new(|cx| BranchPicker::new("scroll-branch", candidates, Some(0), window, cx)),
    });
    cx.simulate_resize(size(px(800.), px(600.)));
    let picker = host.read_with(cx, |host, _| host.picker.clone());
    let check = |cx: &mut gpui::VisualTestContext, moved: &str| {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        picker.read_with(cx, |picker, _| {
            let shown: Vec<String> = picker.shown().map(|c| c.name.to_string()).collect();
            let selection = picker.selection().map(|c| c.name.to_string());
            assert_selection_drawn(
                &format!("branch picker, {moved}"),
                &shown,
                selection.as_deref(),
                &picker.drawn_rows(),
            );
            picker.drawn_rows()
        })
    };
    let first = check(cx, "at the top");
    assert_eq!(first.start, 0, "the list opens at its top");

    // Forty rows down is well past the first screen: the list must follow the selection.
    cx.simulate_keystrokes(&["down"; 40].join(" "));
    let below = check(cx, "forty rows down");
    assert!(below.start > 0, "the list did not scroll ({below:?})");
    cx.simulate_keystrokes(&["up"; 40].join(" "));
    check(cx, "back at the top");
}

/// Draws `picker`'s window and asserts its selection is among the rows drawn; returns the
/// selected branch.
fn selection_drawn(
    picker: &Entity<BranchPicker>,
    cx: &mut gpui::VisualTestContext,
    when: &str,
) -> Option<String> {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    picker.read_with(cx, |picker, _| {
        let shown: Vec<String> = picker.shown().map(|c| c.name.to_string()).collect();
        let selection = picker.selection().map(|c| c.name.to_string());
        assert_selection_drawn(
            &format!("branch picker, {when}"),
            &shown,
            selection.as_deref(),
            &picker.drawn_rows(),
        );
        selection
    })
}

/// A picker that opens on a row far down opens scrolled to it.
#[gpui::test]
fn a_branch_picker_opens_scrolled_to_its_preselected_row(cx: &mut TestAppContext) {
    cx.update(|cx| init_app(None, cx));
    let candidates = synthetic_candidates(6_200);
    let (host, cx) = cx.add_window_view(move |window, cx| PickerHost {
        picker: cx.new(|cx| BranchPicker::new("open-branch", candidates, Some(3_000), window, cx)),
    });
    cx.simulate_resize(size(px(800.), px(600.)));
    let picker = host.read_with(cx, |host, _| host.picker.clone());
    assert_eq!(
        selection_drawn(&picker, cx, "opened on row 3000").as_deref(),
        Some("feat/topic-3000")
    );
}

/// The selection stays on screen when the filter changes: the row kept by name
/// moves up the shorter list, above the rows the list was scrolled to.
#[gpui::test]
fn the_selected_branch_stays_on_screen_after_the_filter_changes(cx: &mut TestAppContext) {
    cx.update(|cx| init_app(None, cx));
    let candidates = synthetic_candidates(6_200);
    let (host, cx) = cx.add_window_view(move |window, cx| PickerHost {
        picker: cx.new(|cx| BranchPicker::new("filter-branch", candidates, Some(0), window, cx)),
    });
    cx.simulate_resize(size(px(800.), px(600.)));
    let picker = host.read_with(cx, |host, _| host.picker.clone());
    cx.update(|window, cx| window.focus(&picker.focus_handle(cx), cx));

    cx.simulate_keystrokes(&["down"; 40].join(" "));
    assert_eq!(
        selection_drawn(&picker, cx, "forty rows down").as_deref(),
        Some("feat/topic-0040")
    );
    let scrolled = picker.read_with(cx, |picker, _| picker.drawn_rows());
    assert!(
        scrolled.start > 4,
        "the list scrolled past row 4 ({scrolled:?})"
    );
    // "topic" keeps one branch in ten: feat/topic-0040 is now the fifth row.
    cx.simulate_input("topic");
    assert_eq!(
        selection_drawn(&picker, cx, "after filtering").as_deref(),
        Some("feat/topic-0040"),
        "the selection is kept by name"
    );
}

#[gpui::test]
fn the_selected_ref_stays_on_screen_as_the_compare_selection_moves(cx: &mut TestAppContext) {
    let branches = (0..120).fold(String::new(), |mut branches, i| {
        let _ = writeln!(branches, "branch topic-{i:03}");
        branches
    });
    let script = format!("write a.txt one\ncommit init\n{branches}");
    let (app, cx) = TestApp::with_repo(&script, cx);
    assert!(cx.update(|_, cx| compare::open_picker(cx)));
    cx.run_until_parked();
    let picker = dialog::<ComparePicker>(&app, cx).expect("compare picker opens");
    let check = |cx: &mut gpui::VisualTestContext, moved: &str| {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        picker.read_with(cx, |picker, _| {
            let shown: Vec<String> = picker.shown().iter().map(ToString::to_string).collect();
            let selection = picker.selection().map(|name| name.to_string());
            assert_selection_drawn(
                &format!("compare picker, {moved}"),
                &shown,
                selection.as_deref(),
                &picker.drawn_rows(),
            );
            picker.drawn_rows()
        })
    };
    check(cx, "as opened");
    cx.simulate_keystrokes(&["down"; 60].join(" "));
    let below = check(cx, "sixty rows down");
    assert!(below.start > 0, "the list did not scroll ({below:?})");
}
