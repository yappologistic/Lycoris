//! The branches each repository checked out most recently, kept between openings of the
//! switcher. The popover's first frame lists them from here, so Ctrl+B ↓ Enter typed in one
//! go returns to the previous branch rather than to whatever sorts first alphabetically.
//!
//! The title-bar button refreshes the list on the background executor whenever the active
//! repository's `HEAD` or branches change, and the popover refreshes it again when it opens.

use std::collections::HashMap;

use bstr::BString;
use gpui::{App, AsyncApp, Entity, Global, Task};
use lycoris_state::RepositoryModel;
use lycoris_store::RepoId;

use crate::screens::branches::sections;

/// The last list read for each repository, newest checkout first.
#[derive(Default)]
struct RecentBranches(HashMap<RepoId, Vec<BString>>);

impl Global for RecentBranches {}

/// The list last read for `repo`; empty before the first read.
pub(super) fn cached(repo: RepoId, cx: &App) -> Vec<BString> {
    cx.try_global::<RecentBranches>()
        .and_then(|recent| recent.0.get(&repo).cloned())
        .unwrap_or_default()
}

/// Reads `model`'s recent branches again and remembers them; resolves to the new list. Keep
/// the task: dropping it cancels the read.
pub(super) fn refresh(model: &Entity<RepositoryModel>, cx: &mut App) -> Task<Vec<BString>> {
    let repo = model.read(cx).id;
    let read = sections::load_recent(model, cx);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let recent = read.await;
        cx.update(|cx| {
            cx.default_global::<RecentBranches>()
                .0
                .insert(repo, recent.clone());
        });
        recent
    })
}
