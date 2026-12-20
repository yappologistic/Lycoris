//! The checks of a commit as the app shows them: [`ChecksView`] (a tier-1 item, used by the
//! pull request detail's Checks tab) draws the workflow → job → step tree and other apps'
//! check runs, and opens a job's log in the Actions screen. The status glyphs, durations and
//! ages, and the annotation rows, are shared with the Actions screen.

pub(crate) mod annotations;
pub(crate) mod status;
mod view;

pub use view::ChecksView;
