//! "Copy as patch" and "Save as patch…": History's selected commits as one mailbox
//! (`git format-patch --stdout`), made on a background thread. The clipboard or the file is
//! written once git is done, so a long selection never holds up a frame.

use std::sync::Arc;

use bstr::ByteSlice as _;
use gpui::{App, AppContext as _, ClipboardItem, Entity, Task};
use lycoris_git::{GitError, Interrupt, Oid, Repository};
use lycoris_state::{NewNotice, RepositoryModel};

use crate::notices;

/// "1 commit", "3 commits".
pub(crate) fn commits_text(count: usize) -> String {
    if count == 1 {
        "1 commit".to_owned()
    } else {
        format!("{count} commits")
    }
}

/// The file name the save dialog suggests: the commit's short id for one commit, the
/// newest one's with the count for several (`a1b2c3d.patch`, `a1b2c3d-3-commits.patch`).
pub(crate) fn suggested_name(commits: &[Oid]) -> String {
    match commits {
        [] => "commits.patch".to_owned(),
        [one] => format!("{}.patch", one.short(7)),
        [newest, ..] => format!("{}-{}-commits.patch", newest.short(7), commits.len()),
    }
}

/// What both entry points say when the selection holds no patch.
const NOTHING_TO_EXPORT: &str = "Merge commits have no patch";

/// How many commits `mailbox` holds: its `From <id> Mon Sep 17 00:00:00 2001` lines, the
/// fixed line `git format-patch` starts each one with. Fewer than were selected when merge
/// commits were among them.
fn commits_in(mailbox: &[u8]) -> usize {
    mailbox
        .lines()
        .filter(|line| line.starts_with(b"From ") && line.ends_with(b" Mon Sep 17 00:00:00 2001"))
        .count()
}

/// Makes the mailbox of `commits` (newest first) off the UI thread.
fn format(
    repository: Arc<Repository>,
    commits: Vec<Oid>,
    cx: &App,
) -> Task<Result<Vec<u8>, GitError>> {
    cx.background_spawn(async move { repository.format_patch(&commits, &Interrupt::new()) })
}

/// Copies `commits` (newest first) to the clipboard as one patch, once git has made it.
pub(crate) fn copy_as_patch(
    model: &Entity<RepositoryModel>,
    commits: Vec<Oid>,
    cx: &mut App,
) -> Task<()> {
    let read = model.read(cx);
    let repo = read.id;
    let Some(repository) = read.repository().cloned() else {
        return Task::ready(());
    };
    let made = format(repository, commits, cx);
    cx.spawn(async move |cx| {
        let notice = match made.await {
            Ok(patch) if patch.is_empty() => {
                NewNotice::info(format!("{NOTHING_TO_EXPORT}; nothing was copied"))
            }
            Ok(patch) => {
                let count = commits_in(&patch);
                let text = patch.to_str_lossy().into_owned();
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
                NewNotice::success(format!("Copied {} as a patch", commits_text(count)))
            }
            Err(error) => NewNotice::error("Couldn't make the patch").detail(error.to_string()),
        };
        cx.update(|cx| notices::post(notice.scope(repo), cx));
    })
}

/// Asks where to save `commits` (newest first) as a patch, then writes it there.
pub(crate) fn save_as_patch(
    model: &Entity<RepositoryModel>,
    commits: Vec<Oid>,
    cx: &mut App,
) -> Task<()> {
    let read = model.read(cx);
    let repo = read.id;
    let Some(repository) = read.repository().cloned() else {
        return Task::ready(());
    };
    let folder = repository.work_dir().to_owned();
    let answer = cx.prompt_for_new_path(&folder, Some(&suggested_name(&commits)));
    cx.spawn(async move |cx| {
        let target = match answer.await {
            Ok(Ok(Some(path))) => path,
            Ok(Ok(None)) | Err(_) => return,
            Ok(Err(error)) => {
                tracing::warn!(%error, "the save dialog failed");
                let notice = NewNotice::error("Couldn't open the save dialog")
                    .detail(format!("{error:#}"))
                    .scope(repo);
                cx.update(|cx| notices::post(notice, cx));
                return;
            }
        };
        let written = cx
            .background_spawn({
                let target = target.clone();
                async move { write_patch(&repository, &commits, &target) }
            })
            .await;
        let name = target
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let notice = match written {
            Ok(0) => NewNotice::info(format!("{NOTHING_TO_EXPORT}; nothing was saved")),
            Ok(count) => NewNotice::success(format!("Saved {} to {name}", commits_text(count))),
            Err(message) => NewNotice::error(format!("Couldn't save {name}")).detail(message),
        };
        cx.update(|cx| notices::post(notice.scope(repo), cx));
    })
}

/// Makes the patch and writes it to `target`, and says how many commits it holds. A
/// selection without a patch (merge commits alone) writes no file. Blocks.
fn write_patch(
    repository: &Repository,
    commits: &[Oid],
    target: &std::path::Path,
) -> Result<usize, String> {
    let patch = repository
        .format_patch(commits, &Interrupt::new())
        .map_err(|error| error.to_string())?;
    let count = commits_in(&patch);
    if count > 0 {
        std::fs::write(target, patch).map_err(|error| error.to_string())?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_suggested_name_says_which_commits() {
        let newest: Oid = "ab".repeat(20).parse().unwrap();
        let older: Oid = "cd".repeat(20).parse().unwrap();
        assert_eq!(suggested_name(&[newest]), "abababa.patch");
        assert_eq!(suggested_name(&[newest, older]), "abababa-2-commits.patch");
        assert_eq!(commits_text(1), "1 commit");
        assert_eq!(commits_text(50), "50 commits");
    }

    #[test]
    fn commits_are_counted_by_the_line_each_one_starts_with() {
        let mailbox = b"From 0123456789abcdef0123456789abcdef01234567 Mon Sep 17 00:00:00 2001\n\
            From: A <a@b>\nSubject: [PATCH 1/2] One\n\nFrom here on, body text\n\
            From 1123456789abcdef0123456789abcdef01234567 Mon Sep 17 00:00:00 2001\n\
            From: A <a@b>\nSubject: [PATCH 2/2] Two\n";
        assert_eq!(commits_in(mailbox), 2);
        assert_eq!(commits_in(b""), 0);
    }
}
