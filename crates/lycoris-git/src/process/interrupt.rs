//! `Interrupt`: cooperative cancellation for blocking reads and subprocesses.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A shared cancellation flag.
///
/// Blocking engine calls take `&Interrupt` and stop soon after it is set: gix reads check it
/// between steps (gix receives the flag itself), and the process runner terminates the
/// subprocess's whole process group. A task that owns work keeps an [`InterruptOnDrop`], so
/// dropping the task cancels the blocking call it started.
#[derive(Clone, Debug, Default)]
pub struct Interrupt(Arc<AtomicBool>);

impl Interrupt {
    /// A flag that is not set.
    pub fn new() -> Interrupt {
        Interrupt::default()
    }

    /// Sets the flag. Idempotent.
    pub fn interrupt(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether the flag is set.
    pub fn is_interrupted(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// A guard that sets the flag when dropped.
    pub fn on_drop(&self) -> InterruptOnDrop {
        InterruptOnDrop(self.clone())
    }

    /// The underlying flag, for gix APIs that take an `Arc<AtomicBool>`.
    pub(crate) fn flag(&self) -> &Arc<AtomicBool> {
        &self.0
    }
}

/// Sets its [`Interrupt`] when dropped.
#[derive(Debug)]
pub struct InterruptOnDrop(Interrupt);

impl Drop for InterruptOnDrop {
    fn drop(&mut self) {
        self.0.interrupt();
    }
}
