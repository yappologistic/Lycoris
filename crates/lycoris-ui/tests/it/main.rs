//! Integration tests for the component library: behaviour on GPUI's test platform, and the
//! component gallery rendered through the headless GPU renderer (`screens`).

mod button;
// Has helpers outside `#[test]` functions, test code for the same reason as `screens`.
#[cfg(test)]
mod diff_view;
// DiffView annotations (blocks, markers, line ranges); helpers outside tests.
#[cfg(test)]
mod diff_annotations;
mod forms;
// FilterMenuButton; helpers outside `#[test]` functions.
#[cfg(test)]
mod filter_menu;
mod image_cache;
// Holds helpers outside `#[test]` functions, test code for the same reason as `screens`.
#[cfg(test)]
mod lazy_row;
mod list;
// Has helpers outside `#[test]` functions, test code for the same reason as `screens`.
#[cfg(test)]
mod log_view;
mod menu;
// Transitions, frame by frame; helpers outside `#[test]` functions.
#[cfg(test)]
mod motion;
mod nav;
mod overlays;
// Holds helpers outside `#[test]` functions: marked as test code so the test lint
// exceptions (unwrap, expect) apply to them too.
#[cfg(test)]
mod screens;
// Shared helpers, test code for the same reason as `screens`.
#[cfg(test)]
mod support;
mod text_area;
#[cfg(test)]
mod text_area_speed;
mod text_input;
// Tests that catch mutants the other tests let survive.
#[cfg(test)]
mod log_view_errors;
// The code view's line cursor and gutter slot; helpers outside `#[test]` functions.
#[cfg(test)]
mod code_view;
// Generative diff rendering invariants across layouts, wrap, tabs, invalid UTF-8.
#[cfg(test)]
mod diff_render_invariants;
// Component invariants, leaks and per-frame performance guards.
#[cfg(test)]
mod invariants;
