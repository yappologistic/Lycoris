//! Applying `[git] hidden_refs`: the ref namespaces left out of branch lists, history
//! and decorations, edited in Settings → Git.
//!
//! [`init`] hands the list to the workspace before any repository opens and again whenever
//! the settings change it (from the Git page, or a hand edit picked up on window focus).
//! Open repositories then read their refs once more; nothing else is re-read, and a settings
//! change that leaves the list alone does nothing. Hiding only filters what is listed: no
//! ref is ever changed or deleted.

use gpui::{App, Entity};
use lycoris_git::HiddenRefs;
use lycoris_state::SettingsModel;

use crate::AppState;

/// Applies the settings' hidden namespaces now and whenever they change.
pub(crate) fn init(settings: &Entity<SettingsModel>, cx: &mut App) {
    let mut applied = settings.read(cx).settings().git.hidden_ref_prefixes();
    apply(&applied, cx);
    cx.observe(settings, move |settings, cx| {
        let prefixes = settings.read(cx).settings().git.hidden_ref_prefixes();
        if prefixes != applied {
            apply(&prefixes, cx);
            applied = prefixes;
        }
    })
    .detach();
}

fn apply(prefixes: &[String], cx: &mut App) {
    let hidden = HiddenRefs::new(prefixes.iter().map(String::as_str));
    let workspace = AppState::global(cx).workspace.clone();
    workspace.update(cx, |workspace, cx| workspace.set_hidden_refs(hidden, cx));
}
