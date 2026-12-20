//! Ticking a task list checkbox by editing the text it came from, as GitHub does: the one
//! character between the brackets changes and nothing else.

/// `text` with the task checkbox whose character sits at byte `offset` flipped: `[ ]`
/// becomes `[x]` and any ticked box (`[x]`, `[X]`) becomes `[ ]`. Exactly one byte changes.
///
/// `offset` comes from [`ListItem::task_offset`](crate::ListItem::task_offset) of
/// [`parse`](crate::parse)`(text)`. Returns `None` when `offset` is not a checkbox in `text`
/// (for instance because the text changed since it was parsed), so a stale click never
/// edits the wrong character.
pub fn toggle_task(text: &str, offset: usize) -> Option<String> {
    let bytes = text.as_bytes();
    let inside = *bytes.get(offset)?;
    let open = offset.checked_sub(1).and_then(|before| bytes.get(before));
    if open != Some(&b'[') || bytes.get(offset + 1) != Some(&b']') || !inside.is_ascii() {
        return None;
    }
    let flipped = if inside == b' ' { "x" } else { " " };
    let mut toggled = String::with_capacity(text.len());
    // Both sides of `offset` are ASCII brackets, so these are character boundaries.
    toggled.push_str(text.get(..offset)?);
    toggled.push_str(flipped);
    toggled.push_str(text.get(offset + 1..)?);
    Some(toggled)
}
