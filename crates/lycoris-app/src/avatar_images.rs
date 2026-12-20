//! The app's one cache of decoded avatars.
//!
//! GPUI keeps every picture an `img` loads for the whole session, decoded and again in each
//! window's atlas, unless the element names a cache. Avatars are the pictures there is no end
//! of: every author of every row, comment, review and picker. They all draw through one
//! [`BoundedImageCache`] of [`DECODED_BUDGET`] bytes, least recently drawn dropped first, so
//! a session left running for days holds the pictures on screen and a few screens back, not
//! everyone it ever showed. A dropped picture loads again when it is next drawn, from the
//! avatar client's disk cache (`lycoris_state::AvatarClient`), without a request.
//!
//! [`images`] makes the cache at start and shares it with `lycoris_ui::Avatar`, which looks
//! it up itself. A cache provided to the shell's root element would not do: GPUI hands such a
//! cache to the elements laid out and painted inside the provider, but not to the layers it
//! draws deferred (menus, pickers, hover cards) nor to list rows, which are laid out while
//! the list is prepainted.
//!
//! The pictures themselves are small: an avatar asks GitHub for the size it is drawn at
//! (`lycoris-ui`'s `avatar_url`), so the budget holds a few thousand of them.

use std::time::Duration;

use gpui::{App, Entity};
use lycoris_ui::BoundedImageCache;

/// The decoded bytes of avatars kept in memory. A 20-pixel avatar at scale 2 is 6.4 KB and
/// the largest drawn (32 pixels at scale 2) is 16 KiB, so this holds between one and two and a
/// half thousand people; a picture a server sends unscaled (460 pixels, 0.8 MiB) still leaves
/// room for the ones beside it.
pub const DECODED_BUDGET: usize = 16 * 1024 * 1024;
/// How long a picture that failed to load waits before it is asked again.
pub const RETRY_AFTER: Duration = Duration::from_mins(2);

/// The cache every avatar draws through, made and shared with `lycoris_ui::Avatar` on first
/// use. The app state asks for it at start, so no avatar is drawn before it exists.
pub fn images(cx: &mut App) -> Entity<BoundedImageCache> {
    if let Some(images) = BoundedImageCache::of_avatars(cx) {
        return images;
    }
    let images = BoundedImageCache::new(DECODED_BUDGET, RETRY_AFTER, cx);
    BoundedImageCache::share_with_avatars(&images, cx);
    images
}
