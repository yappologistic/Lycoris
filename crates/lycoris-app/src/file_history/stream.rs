//! A long git read's results on their way from its background thread to a view: in batches,
//! at most one per frame, and stopped the moment the view lets go.
//!
//! Blame, file history and line history print thousands of results over seconds. The view
//! must show the first ones at once without redrawing for each: [`spawn`] runs the read on
//! the background executor with a [`BatchSink`], and hands the view everything that arrived
//! since the last frame as one batch (one `apply` call, so one notify), then waits for the
//! next frame before it looks again. What git prints meanwhile joins the next batch. Once
//! the read has ended and its last results are delivered there is nothing to wait for:
//! `done` runs in the same turn, not a frame later.
//!
//! The returned [`StreamTask`] is the read's lifetime: dropping it sets the read's
//! [`Interrupt`] (the engine kills git's process group) and drops both tasks, so no result
//! reaches the view afterwards and no git process outlives it. A view keeps the task in a
//! field, replaces it to start another read (latest wins) and clears it when it closes.
//!
//! # Threading
//!
//! `read` runs on the background executor and may block; `apply` and `done` run on the UI
//! thread inside an update of the view.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::channel::oneshot;
use gpui::{AppContext as _, AsyncWindowContext, Context, Task, Window};
use lycoris_git::{Interrupt, InterruptOnDrop};
use parking_lot::Mutex;

/// Where a background read puts its results. Cheap to call from the read's own thread.
#[derive(Debug)]
pub(crate) struct BatchSink<T> {
    queue: Arc<Mutex<Vec<T>>>,
    wake: UnboundedSender<()>,
    /// Set when the sink is dropped: nothing more will be pushed.
    ended: Arc<AtomicBool>,
}

impl<T> Drop for BatchSink<T> {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::Release);
    }
}

impl<T> BatchSink<T> {
    /// Adds `item` to the batch being gathered, waking the view when it is the batch's first.
    pub(crate) fn push(&self, item: T) {
        let first = {
            let mut queue = self.queue.lock();
            queue.push(item);
            queue.len() == 1
        };
        if first {
            // The view is gone when this fails; the read is then being interrupted anyway.
            let _ = self.wake.unbounded_send(());
        }
    }
}

/// The view's end: everything pushed since it last looked, as one batch.
#[derive(Debug)]
pub(crate) struct Batches<T> {
    queue: Arc<Mutex<Vec<T>>>,
    wake: UnboundedReceiver<()>,
    ended: Arc<AtomicBool>,
}

impl<T> Batches<T> {
    /// Waits for results and takes all of them. `None` once the sink is gone and nothing is
    /// left: the read has ended.
    pub(crate) async fn next(&mut self) -> Option<Vec<T>> {
        loop {
            let batch = std::mem::take(&mut *self.queue.lock());
            if !batch.is_empty() {
                return Some(batch);
            }
            if self.wake.next().await.is_none() {
                let rest = std::mem::take(&mut *self.queue.lock());
                return (!rest.is_empty()).then_some(rest);
            }
        }
    }

    /// Whether the sink is gone and everything it pushed has been taken: no batch will
    /// follow.
    pub(crate) fn is_over(&self) -> bool {
        self.ended.load(Ordering::Acquire) && self.queue.lock().is_empty()
    }
}

/// A connected sink and receiver.
pub(crate) fn batches<T>() -> (BatchSink<T>, Batches<T>) {
    let queue = Arc::new(Mutex::new(Vec::new()));
    let ended = Arc::new(AtomicBool::new(false));
    let (wake, woken) = unbounded();
    (
        BatchSink {
            queue: Arc::clone(&queue),
            wake,
            ended: Arc::clone(&ended),
        },
        Batches {
            queue,
            wake: woken,
            ended,
        },
    )
}

/// A running read and its delivery to the view. Dropping it interrupts the read and stops
/// the delivery (module docs).
#[derive(Debug)]
pub(crate) struct StreamTask {
    // Declared first so the interrupt is set before the tasks are dropped.
    _interrupt: InterruptOnDrop,
    _deliver: Task<()>,
}

/// Starts `read` in the background and delivers what it pushes to `apply`, one batch per
/// frame at most, then its return value to `done` after the last batch.
pub(crate) fn spawn<V, T, R>(
    window: &Window,
    cx: &mut Context<'_, V>,
    read: impl FnOnce(&BatchSink<T>, &Interrupt) -> R + Send + 'static,
    apply: impl Fn(&mut V, Vec<T>, &mut Context<'_, V>) + 'static,
    done: impl FnOnce(&mut V, R, &mut Context<'_, V>) + 'static,
) -> StreamTask
where
    V: 'static,
    T: Send + 'static,
    R: Send + 'static,
{
    let interrupt = Interrupt::new();
    let guard = interrupt.on_drop();
    let (sink, mut batches) = batches();
    // The sink moves into the read and is dropped with it: that ends `batches`.
    let reading = cx.background_spawn(async move { read(&sink, &interrupt) });
    let deliver = cx.spawn_in(window, async move |this, cx| {
        while let Some(batch) = batches.next().await {
            if this.update(cx, |this, cx| apply(this, batch, cx)).is_err() {
                return;
            }
            // The last batch needs no frame after it.
            if batches.is_over() {
                break;
            }
            next_frame(cx).await;
        }
        let result = reading.await;
        this.update(cx, |this, cx| done(this, result, cx)).ok();
    });
    StreamTask {
        _interrupt: guard,
        _deliver: deliver,
    }
}

/// Resolves when the window starts its next frame (at once when the window is gone).
async fn next_frame(cx: &mut AsyncWindowContext) {
    let (started, frame) = oneshot::channel();
    let scheduled = cx.update(|window, _| {
        window.on_next_frame(move |_, _| {
            let _ = started.send(());
        });
    });
    if scheduled.is_ok() {
        let _ = frame.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_pushed_between_two_looks_is_one_batch() {
        let (sink, mut batches) = batches();
        for item in 0..100 {
            sink.push(item);
        }
        let first = futures::executor::block_on(batches.next());
        assert_eq!(first.map(|batch| batch.len()), Some(100));
        sink.push(100);
        sink.push(101);
        assert!(!batches.is_over(), "the sink may still push");
        drop(sink);
        assert!(!batches.is_over(), "two results wait to be taken");
        assert_eq!(
            futures::executor::block_on(batches.next()),
            Some(vec![100, 101])
        );
        assert!(batches.is_over());
        assert_eq!(futures::executor::block_on(batches.next()), None);
    }

    #[test]
    fn a_sink_dropped_with_nothing_pushed_ends_the_stream() {
        let (sink, mut batches) = batches::<u8>();
        drop(sink);
        assert_eq!(futures::executor::block_on(batches.next()), None);
    }
}
