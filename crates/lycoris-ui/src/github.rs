//! GitHub chips: the small indicators every GitHub screen shares.
//!
//! - [`StatePill`] and [`StateIcon`]: a pull request's or issue's [`ItemState`], as the one
//!   chip of a detail header or the leading icon of a list row.
//! - [`LabelChip`] and [`LabelChips`]: GitHub labels as neutral outlined chips whose only
//!   colour is an 8 px dot in the label's own colour (no badge rainbows).
//! - [`AvatarStack`]: up to a few overlapping avatars of [`Person`]s, then "+N".
//! - [`CiDot`]: a commit's combined checks ([`CiState`]) as a status dot beside its summary.
//! - [`ReviewDecision`]: a pull request's [`ReviewState`] as an icon and its word.
//! - [`BotChip`]: "bot" beside a bot account's name.
//!
//! They take plain data, never `lycoris-github` models: the app maps its models to these
//! enums, so this crate stays free of GitHub. Every state has its own shape or word as well as
//! its colour, so none relies on colour alone.

mod avatars;
mod bot;
mod checks;
mod labels;
mod review;
mod state;

pub use avatars::{AvatarStack, Person};
pub use bot::{BOT_WORD, BotChip};
pub use checks::{CiDot, CiState};
pub use labels::{LabelChip, LabelChips, label_color};
pub use review::{ReviewDecision, ReviewState};
pub use state::{ItemState, StateIcon, StatePill};
