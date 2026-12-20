//! Reviewing pull requests: the review threads on diff lines, shared by the
//! conversation timeline and the Files tab, and the pending review with its composer and
//! suggestions.
//!
//! | Module | What it is |
//! |---|---|
//! | [`threads`] | [`ReviewThreads`] (one pull request's threads, ready to draw) and [`ReviewThreadBlock`] (one thread, in the timeline or under its diff lines) |
//! | [`suggestions`] | A suggestion block from selected lines, applied locally or on GitHub |
//! | [`submit`] | [`SubmitReviewPanel`]: the summary, the verdict, Submit review (Ctrl+Shift+Enter) and Discard review |
//!
//! Modules append their `mod` and `pub use` lines here, one package's lines together.

pub mod threads;

pub use threads::{
    EditorAccess, NextThread, PreviousThread, PullHead, ReplyField, ReplySend, ReviewThreadBlock,
    ReviewThreads, ReviewThreadsEvent, SuggestionState, ThreadFilter, ThreadFilterBar,
    reply_composers,
};

// Finishing a review and suggested changes.
pub mod submit;
pub mod suggestions;
pub use submit::{OpenReview, REVIEW_CHANGES, SubmitReviewEvent, SubmitReviewPanel};
