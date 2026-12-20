//! Design tokens and the theme the whole UI reads from.
//!
//! This crate is the only place colours, type styles, spacing, radii and fixed sizes are
//! defined; components and screens read them through [`ActiveTheme::theme`] and the
//! [`metrics`] constants and never write literal colours. The values are the design system's
//! tokens and match the approved designs.
//!
//! - [`Theme`]: the resolved [`Colors`] of one colour theme plus the user's [`Typography`].
//! - [`ThemePreference`]: what the user picked (follow the desktop, light or dark). The app
//!   calls [`Theme::sync`] at startup and whenever the desktop appearance changes.
//! - [`ThemeId`] and [`ThemeSelection`]: the colour themes (Lycoris's own and popular editor
//!   themes, each mapped onto every token) and the user's dark and light pick; see the
//!   `themes` module docs for how a theme is built and how to add one.
//! - [`Accent`] and [`AccentColor`]: the accent colour, a curated one or the desktop's; any
//!   accent keeps the contrast of the designed azure tokens.
//! - [`Density`]: the three row densities (compact, default, comfortable) and the sizes that
//!   move with them; views read them through [`Theme`]'s accessors.
//! - [`Elevation`]: the shadows of floating surfaces (tooltips, toasts, menus, dialogs).
//! - [`motion`]: animation durations and easing curves.
//! - [`Assets`]: GPUI's `AssetSource` over the embedded files in `lycoris-assets`, and
//!   [`load_bundled_fonts`] to register the bundled fonts before the first frame.
//!
//! # Boundary
//!
//! Knows GPUI types but nothing about git, GitHub, windows or screens.
//!
//! # Invariants
//!
//! Every text/background pair the design lists in its contrast table keeps the
//! documented WCAG ratio; the tests recompute them from the tokens. Every named theme keeps
//! the WCAG AA floors (body text 4.5:1 on every surface it is drawn on, secondary text,
//! diff text on diff fills, visible focus rings); its tests list each palette value moved
//! to get there.

mod accent;
mod assets;
mod colors;
mod density;
mod elevation;
pub mod metrics;
pub mod motion;
mod theme;
mod themes;
mod typography;

pub use accent::{Accent, AccentColor};
pub use assets::{Assets, load_bundled_fonts};
pub use colors::Colors;
pub use density::Density;
pub use elevation::{Elevation, selected_segment_shadow, sheet_shadow};
pub use theme::{ActiveTheme, Appearance, ColorblindDiffs, Theme, ThemePreference};
pub use themes::{ThemeId, ThemeSelection};
pub use typography::{TypeStyle, Typography};
